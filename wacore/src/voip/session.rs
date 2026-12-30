//! Call state machine and the media pipeline composition (Opus payload to RTP WARP header to
//! E2E SRTP protect, and the reverse). The byte-level crypto/framing lives in the sibling
//! `wacore::voip` modules; this stitches it together. Pure logic: no socket, clock, or runtime.
use crate::types::byte_roles::CallKey;

use super::e2e_srtp::{
    E2eSrtpKeys, RecvRocTracker, RocTracker, append_warp_mi_tag_in_place, crypt_payload,
    crypt_payload_in_place, derive_e2e_keys, derive_e2e_keys_from_raw, derive_srtcp_keys,
    derive_srtcp_keys_from_raw, protect_srtcp, unprotect_srtcp, verify_warp_mi_tag,
};
use super::fec::{FecHeader, RTP_PAYLOAD_TYPE_VIDEO_FEC, VideoFecSender};
use super::fec_receive::{InboundFec, InboundFecStats, Released};
use super::h264::{
    H264_MAX_AU_BYTES, H264Depacketizer, H264DepacketizerStats, PacketizedAu, au_has_idr,
    packetize_au,
};
use super::rtcp::{
    RtcpReceptionReport, RtcpSenderStats, WHATSAPP_RTCP_CNAME_LEN,
    build_whatsapp_multi_receiver_report_with_sdes, build_whatsapp_multi_sender_report_with_sdes,
    build_whatsapp_picture_loss_indication, build_whatsapp_receiver_report_with_sdes,
    build_whatsapp_rtcp_cname, build_whatsapp_sender_report_with_sdes,
    build_whatsapp_source_description, parse_rtcp_sender_ssrc,
};
use super::rtp::{
    RTP_FIXED_HEADER_LEN, RtpHeader, RtpStream, VIDEO_CLOCK_RATE, VIDEO_MEDIA_FRAME_INFO_DELTA,
    VIDEO_MEDIA_FRAME_INFO_IDR, VideoRtpStream, WHATSAPP_RTP_EXTENSION_PROFILE,
    encode_rtp_header_into, parse_rtp_header, rtp_header_byte_length, rtp_timestamp_after,
    video_short_offset, video_short_offset_range,
};
use super::ssrc::format_e2e_srtp_participant_id;
use crate::voip_control::VideoFecConfig;

// Call identity and lifecycle now live in the neutral contract, because the call flow must name a
// session with the engine off. Re-exported here so `crate::voip::session::{CallSession, ...}` and
// `crate::voip::{CallSession, ...}` keep resolving for every existing consumer.
pub use crate::voip_control::signaling::{CallDirection, CallPhase, CallSession};

const SRTCP_INDEX_MASK: u32 = 0x7fff_ffff;
const SRTCP_INDEX_HALF_RANGE: u32 = 1 << 30;
const SRTCP_REPLAY_WINDOW_BITS: u32 = 64;
const SRTCP_REPLAY_STREAM_CAP: usize = 16;

#[derive(Default)]
struct SrtcpReplayWindow {
    highest: Option<u32>,
    seen: u64,
}

impl SrtcpReplayWindow {
    fn accept(&mut self, index: u32) -> bool {
        let index = index & SRTCP_INDEX_MASK;
        let Some(highest) = self.highest else {
            self.highest = Some(index);
            self.seen = 1;
            return true;
        };
        let forward = index.wrapping_sub(highest) & SRTCP_INDEX_MASK;
        if forward == 0 {
            return false;
        }
        if forward < SRTCP_INDEX_HALF_RANGE {
            self.seen = if forward >= SRTCP_REPLAY_WINDOW_BITS {
                1
            } else {
                (self.seen << forward) | 1
            };
            self.highest = Some(index);
            return true;
        }
        let behind = highest.wrapping_sub(index) & SRTCP_INDEX_MASK;
        if behind >= SRTCP_REPLAY_WINDOW_BITS {
            return false;
        }
        let bit = 1u64 << behind;
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        true
    }
}

#[derive(Default)]
struct SrtcpReplayState {
    streams: Vec<(u32, SrtcpReplayWindow)>,
}

impl SrtcpReplayState {
    fn accept(&mut self, sender_ssrc: u32, index: u32) -> bool {
        if let Some((_, window)) = self
            .streams
            .iter_mut()
            .find(|(ssrc, _)| *ssrc == sender_ssrc)
        {
            return window.accept(index);
        }
        if self.streams.len() >= SRTCP_REPLAY_STREAM_CAP {
            return false;
        }
        let mut window = SrtcpReplayWindow::default();
        let accepted = window.accept(index);
        self.streams.push((sender_ssrc, window));
        accepted
    }
}

/// How long a just-retired video SSRC stays ignorable, in authenticated packets of either stream.
///
/// The window a renumbering's stragglers arrive in is a network reordering window -- milliseconds --
/// and 15fps video puts a handful of packets in one. Sized well above that and far below any real
/// gap, so it covers the overlap without outliving it: a stream still arriving after this many
/// packets is not a straggler, it is the peer's current stream, and it takes the depacketizer back.
const RETIRED_SSRC_GRACE_PACKETS: u32 = 64;

/// Consecutive packets a retired SSRC must deliver, once its grace has expired, before it takes the
/// depacketizer back.
///
/// Expiring the grace must not turn ONE very late packet into a commitment to its stream: reclaiming
/// on a single straggler makes the peer's actual current stream the retired one, and it is then
/// ignored for a whole fresh grace window -- a video freeze caused by the straggler the grace exists
/// to absorb. A resumed stream keeps arriving and clears this in a few packets; a lone latecomer
/// never does. Any packet from the stream in possession resets the count, so only an uninterrupted
/// run counts.
/// How many previously-left SSRCs are remembered; see `retired_ssrcs`.
const RETIRED_SSRC_MEMORY: usize = 4;

const RETIRED_SSRC_RESUME_PACKETS: u32 = 3;

pub(super) const SRTP_REPLAY_WINDOW_BITS: u64 = 64;
/// Concurrent inbound RTP streams tracked per pipeline, matching [`SRTCP_REPLAY_STREAM_CAP`].
///
/// One is the norm. A peer that renumbers its SSRC mid-call adds a second, and the bound keeps a
/// peer that renumbers on every packet from growing this without limit.
pub(super) const SRTP_REPLAY_STREAM_CAP: usize = 16;

/// Per-SSRC inbound RTP state: rollover counter and replay window.
///
/// Both are indexed by sequence number, and a sequence number only means something within one
/// stream. Sharing them across SSRCs is what the RTCP side already avoids: two interleaved streams
/// would each look to the other like a huge jump backwards, so roughly half the packets would fail
/// their tag or be rejected as replays. Silently, and only for a peer that happens to use two
/// SSRCs.
#[derive(Default)]
struct SrtpRecvStreams {
    /// The first stream, held inline.
    ///
    /// A 1:1 call has exactly one inbound SSRC, so this is the case that runs on every packet of
    /// every call. Spilling it to the heap to serve a second stream that usually never arrives puts
    /// an allocation on the first packet of every call, and measured, that allocation was the entire
    /// cost of making this per-SSRC in the first place.
    primary: Option<(u32, RecvRocTracker, SrtpReplayWindow)>,
    /// Streams past the first, allocated only if a peer really does renumber or use several SSRCs.
    overflow: Vec<(u32, RecvRocTracker, SrtpReplayWindow)>,
}

impl SrtpRecvStreams {
    /// The rollover counter to authenticate `seq` against, WITHOUT allocating anything.
    ///
    /// A stream never seen before estimates from a fresh counter, which is what one would answer
    /// anyway. Nothing is allocated here on purpose; see [`Self::commit_mut`].
    fn estimate_roc(&self, ssrc: u32, seq: u16) -> u32 {
        self.primary
            .iter()
            .chain(self.overflow.iter())
            .find(|(known, _, _)| *known == ssrc)
            .map_or_else(
                || RecvRocTracker::default().estimate_roc(seq),
                |(_, roc, _)| roc.estimate_roc(seq),
            )
    }

    /// Borrow the state for an AUTHENTICATED packet's SSRC, creating it on first sight.
    ///
    /// Called only after the WARP MI tag verifies, which is the point: the SSRC comes from the
    /// unauthenticated RTP header, so allocating on sight would let anyone able to inject datagrams
    /// spend the whole table on forged SSRCs before the peer's first real packet and leave the call
    /// permanently deaf.
    ///
    /// `None` once the stream cap is reached, which drops the packet rather than evicting a live
    /// stream: evicting would reset a rollover counter that a real stream is still using. Reaching
    /// the cap now requires that many distinct SSRCs to have each produced a packet with a valid tag.
    fn commit_mut(&mut self, ssrc: u32) -> Option<(&mut RecvRocTracker, &mut SrtpReplayWindow)> {
        if let Some(index) = self
            .overflow
            .iter()
            .position(|(known, _, _)| *known == ssrc)
        {
            let (_, roc, replay) = &mut self.overflow[index];
            return Some((roc, replay));
        }
        if self.primary.is_none() || matches!(self.primary, Some((known, _, _)) if known == ssrc) {
            let (_, roc, replay) = self.primary.get_or_insert((
                ssrc,
                RecvRocTracker::default(),
                SrtpReplayWindow::default(),
            ));
            return Some((roc, replay));
        }
        if self.overflow.len() + 1 >= SRTP_REPLAY_STREAM_CAP {
            return None;
        }
        self.overflow
            .push((ssrc, RecvRocTracker::default(), SrtpReplayWindow::default()));
        let (_, roc, replay) = self.overflow.last_mut().expect("just pushed");
        Some((roc, replay))
    }

    /// Accept an AUTHENTICATED packet's `(ssrc, seq)` at the rollover counter `roc` estimated for
    /// it: `false` for a replay, or once the stream cap is reached. On acceptance the counter
    /// advances, so the next packet of the stream is estimated from this one.
    fn take(&mut self, ssrc: u32) -> Self {
        let mut taken = Self::default();
        if matches!(self.primary, Some((known, _, _)) if known == ssrc) {
            taken.primary = self.primary.take();
        }
        if let Some(index) = self
            .overflow
            .iter()
            .position(|(known, _, _)| *known == ssrc)
        {
            taken.overflow.push(self.overflow.remove(index));
        }
        taken
    }

    fn accept(&mut self, ssrc: u32, seq: u16, roc: u32) -> bool {
        let Some((recv_roc, recv_replay)) = self.commit_mut(ssrc) else {
            return false;
        };
        if !recv_replay.accept((u64::from(roc) << 16) | u64::from(seq)) {
            return false;
        }
        recv_roc.commit_roc(roc, seq);
        true
    }
}

#[derive(Default)]
struct SrtpReplayWindow {
    highest: Option<u64>,
    seen: u64,
}

impl SrtpReplayWindow {
    fn accept(&mut self, index: u64) -> bool {
        let Some(highest) = self.highest else {
            self.highest = Some(index);
            self.seen = 1;
            return true;
        };
        if index > highest {
            let forward = index - highest;
            self.seen = if forward >= SRTP_REPLAY_WINDOW_BITS {
                1
            } else {
                (self.seen << forward) | 1
            };
            self.highest = Some(index);
            return true;
        }
        let behind = highest - index;
        if behind >= SRTP_REPLAY_WINDOW_BITS {
            return false;
        }
        let bit = 1u64 << behind;
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        true
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SrtcpSenderConfig {
    profile_extension: bool,
    force_sender_report: bool,
}

/// Per-stream RTCP Sender-Report state.
struct SrtcpSender {
    keys: E2eSrtpKeys,
    cname: [u8; WHATSAPP_RTCP_CNAME_LEN],
    index: u32,
    packets_sent: u32,
    octets_sent: u32,
    profile_extension: bool,
    /// Always send a Sender Report, even in an interval with no transmission. Web takes this
    /// from a stream setting (its rtcp config byte 120); no settings source reaches this crate
    /// yet, so production builds it off. It is not the profile-extension bit, which only marks
    /// the packet layout.
    force_sender_report: bool,
    /// Transmitted packet total as of the last interval whose Sender Report was committed.
    /// An interval that transmitted anything sends an SR; a silent one sends an RR.
    last_report_tx_total: u32,
    /// A Sender Report went out in the current interval. Committing moves the TX total above,
    /// so several reports in one interval (a group sender's per-participant blocks) all take
    /// the same form.
    sender_report_pending: bool,
}

impl SrtcpSender {
    fn new(
        call_key: crate::voip::e2e_srtp::SrtpKeyMaterial<'_>,
        self_lid: &str,
        cname: [u8; WHATSAPP_RTCP_CNAME_LEN],
        config: SrtcpSenderConfig,
    ) -> Option<Self> {
        Some(Self::from_keys(
            call_key.derive_srtcp_keys(&format_e2e_srtp_participant_id(self_lid))?,
            cname,
            config,
        ))
    }

    fn from_keys(
        keys: E2eSrtpKeys,
        cname: [u8; WHATSAPP_RTCP_CNAME_LEN],
        config: SrtcpSenderConfig,
    ) -> Self {
        Self {
            keys,
            cname,
            // libSRTP increments its SRTCP sender index before protecting the first packet.
            index: 1,
            packets_sent: 0,
            octets_sent: 0,
            profile_extension: config.profile_extension,
            force_sender_report: config.force_sender_report,
            last_report_tx_total: 0,
            sender_report_pending: false,
        }
    }

    fn record(&mut self, packets: u32, octets: usize) {
        self.packets_sent = self.packets_sent.wrapping_add(packets);
        self.octets_sent = self.octets_sent.wrapping_add(octets as u32);
    }

    fn replace_keys(&mut self, keys: E2eSrtpKeys) {
        self.keys = keys;
    }

    fn protect(&mut self, ssrc: u32, plain: &[u8]) -> Vec<u8> {
        let out = protect_srtcp(&self.keys, ssrc, self.index, plain);
        self.index = self.index.wrapping_add(1);
        out
    }

    /// Build and SRTCP-protect a Picture Loss Indication naming `media_ssrc`.
    ///
    /// On this sender's own profile, like every other report it emits: the bit
    /// is a property of the session, not of the packet kind.
    fn picture_loss_indication(&mut self, ssrc: u32, media_ssrc: u32) -> Vec<u8> {
        self.protect(
            ssrc,
            &build_whatsapp_picture_loss_indication(ssrc, media_ssrc, self.profile_extension),
        )
    }

    fn source_description(&mut self, ssrc: u32) -> Vec<u8> {
        self.protect(
            ssrc,
            &build_whatsapp_source_description(ssrc, &self.cname, self.profile_extension),
        )
    }

    /// Whether this interval takes the Sender Report form. Committing a pending form happens
    /// once per interval in [`Self::finish_report_interval`], so every packet of a partitioned
    /// multi-session report in the same interval takes the same form.
    fn sender_report_form(&mut self) -> bool {
        let sender_report =
            self.force_sender_report || self.packets_sent != self.last_report_tx_total;
        if sender_report {
            self.sender_report_pending = true;
        }
        sender_report
    }

    /// Build and SRTCP-protect this interval's single-session report for `ssrc` at wall-clock
    /// `now_ms`. Call [`Self::finish_report_interval`] once the interval's reports are out.
    fn sender_report(
        &mut self,
        ssrc: u32,
        rtp_timestamp: u32,
        now_ms: u64,
        report: Option<&RtcpReceptionReport>,
    ) -> Vec<u8> {
        let plain = if self.sender_report_form() {
            let stats = RtcpSenderStats {
                packets_sent: self.packets_sent,
                octets_sent: self.octets_sent,
                rtp_timestamp,
            };
            build_whatsapp_sender_report_with_sdes(
                ssrc,
                &stats,
                now_ms,
                &self.cname,
                report,
                self.profile_extension,
            )
        } else {
            build_whatsapp_receiver_report_with_sdes(
                ssrc,
                &self.cname,
                report,
                self.profile_extension,
            )
        };
        self.protect(ssrc, &plain)
    }

    /// Build and SRTCP-protect one packet of this interval's multi-session report for `ssrc`.
    /// The caller partitions sessions to the per-packet limit and calls
    /// [`Self::finish_report_interval`] once every packet of the interval is out.
    fn multi_sender_report(
        &mut self,
        ssrc: u32,
        rtp_timestamp: u32,
        now_ms: u64,
        reports: &[RtcpReceptionReport],
    ) -> Vec<u8> {
        let plain = if self.sender_report_form() {
            let stats = RtcpSenderStats {
                packets_sent: self.packets_sent,
                octets_sent: self.octets_sent,
                rtp_timestamp,
            };
            build_whatsapp_multi_sender_report_with_sdes(
                ssrc,
                &stats,
                now_ms,
                &self.cname,
                reports,
                self.profile_extension,
            )
        } else {
            build_whatsapp_multi_receiver_report_with_sdes(
                ssrc,
                &self.cname,
                reports,
                self.profile_extension,
            )
        };
        self.protect(ssrc, &plain)
    }

    /// Close the current report interval: a Sender Report sent in it commits the TX total it
    /// carried, so the next silent interval falls back to Receiver Reports.
    fn finish_report_interval(&mut self) {
        if self.sender_report_pending {
            self.last_report_tx_total = self.packets_sent;
            self.sender_report_pending = false;
        }
    }
}

/// Composes the outbound (protect) and inbound (unprotect) media pipeline for E2E 1:1.
/// SFrame is omitted (default-off on send; plain Opus inside WAHKDF SRTP).
pub struct MediaPipeline {
    send_keys: E2eSrtpKeys,
    recv_keys: E2eSrtpKeys,
    warp_mi_tag_len: usize,
    rtp: RtpStream,
    send_roc: RocTracker,
    recv_streams: SrtpRecvStreams,
    /// Rollover and replay state for the peer's other streams under the same keys: its video FEC,
    /// retransmission and app-data packets, which the audio profile does not decode but which can
    /// carry its audio piggybacked. Kept apart from `recv_streams` so they cannot take a slot an
    /// audio stream needs.
    aux_recv_streams: SrtpRecvStreams,
    /// Video receive state before a plane exists, transferred by [`VideoPipeline::adopt_recv_state`].
    video_recv_streams: SrtpRecvStreams,
    srtcp: SrtcpSender,
    recv_srtcp_keys: E2eSrtpKeys,
    recv_srtcp_replay: SrtcpReplayState,
    /// Where our audio's media clock stood on the engine's clock, for Sender Reports: the last
    /// packet's timestamp, the next one's, and when the audio behind it was handed over.
    audio_clock_anchor: Option<(u32, u32, u64)>,
}

pub(crate) struct AppDataRecvState(SrtpRecvStreams);

pub(crate) struct SendRekey {
    rtp: E2eSrtpKeys,
    rtcp: E2eSrtpKeys,
}

/// Borrowed inputs for [`MediaPipeline::new`]. `self_lid`/`peer_lid` are the E2E-SRTP
/// participant JIDs (normalized inside `new`).
#[derive(Clone, Copy)]
pub struct MediaPipelineParams<'a> {
    pub key_material: crate::voip::e2e_srtp::SrtpKeyMaterial<'a>,
    pub self_lid: &'a str,
    pub peer_lid: &'a str,
    pub ssrc: u32,
    pub samples_per_packet: u32,
    pub warp_mi_tag_len: usize,
}

impl MediaPipeline {
    /// Derive both directions from the 32-byte callKey. The HKDF `info` is the *sender's* own
    /// participant id, so send keys come from our self LID and recv keys from the peer LID
    /// (SFrame uses the opposite convention). JIDs are normalized with the E2E-SRTP
    /// participant-id rule (keep an existing `:device`, bare `@lid` becomes `:0@lid`), which
    /// must match the form the peer derives our SSRC from.
    /// Returns `None` when `call_key` is shorter than 32 bytes (a malformed peer callKey).
    pub fn new(p: &MediaPipelineParams<'_>) -> Option<Self> {
        let mut entropy = [0u8; 12];
        entropy[6..10].copy_from_slice(&p.ssrc.to_be_bytes());
        if let Some(call_prefix) = p.key_material.as_slice().get(..2) {
            entropy[10..].copy_from_slice(call_prefix);
        }
        Self::new_with_rtcp_cname(p, build_whatsapp_rtcp_cname(&entropy))
    }

    pub(crate) fn new_with_rtcp_cname(
        p: &MediaPipelineParams<'_>,
        rtcp_cname: [u8; WHATSAPP_RTCP_CNAME_LEN],
    ) -> Option<Self> {
        Self::new_with_rtcp_cname_and_config(
            p,
            rtcp_cname,
            SrtcpSenderConfig {
                profile_extension: false,
                force_sender_report: false,
            },
        )
    }

    pub(crate) fn new_with_rtcp_cname_and_config(
        p: &MediaPipelineParams<'_>,
        rtcp_cname: [u8; WHATSAPP_RTCP_CNAME_LEN],
        sender_config: SrtcpSenderConfig,
    ) -> Option<Self> {
        // The WARP MI tag is sliced from the 20-byte HMAC-SHA1 digest; a relay-advertised length
        // above 20 (or zero) would panic on the first packet, so reject it at setup instead.
        if !(1..=20).contains(&p.warp_mi_tag_len) {
            return None;
        }
        Some(Self {
            send_keys: p
                .key_material
                .derive_e2e_keys(&format_e2e_srtp_participant_id(p.self_lid))?,
            recv_keys: p
                .key_material
                .derive_e2e_keys(&format_e2e_srtp_participant_id(p.peer_lid))?,
            warp_mi_tag_len: p.warp_mi_tag_len,
            rtp: RtpStream::new(p.ssrc, p.samples_per_packet, false),
            send_roc: RocTracker::default(),
            recv_streams: SrtpRecvStreams::default(),
            aux_recv_streams: SrtpRecvStreams::default(),
            video_recv_streams: SrtpRecvStreams::default(),
            srtcp: SrtcpSender::new(p.key_material, p.self_lid, rtcp_cname, sender_config)?,
            audio_clock_anchor: None,
            recv_srtcp_keys: p
                .key_material
                .derive_srtcp_keys(&format_e2e_srtp_participant_id(p.peer_lid))?,
            recv_srtcp_replay: SrtcpReplayState::default(),
        })
    }

    pub fn send_ssrc(&self) -> u32 {
        self.rtp.ssrc
    }

    pub(crate) fn set_send_ssrc(&mut self, ssrc: u32) {
        self.rtp.ssrc = ssrc;
    }

    /// Select the negotiated audio RTP payload type without resetting sequence/timestamp state.
    pub fn set_audio_payload_type(&mut self, payload_type: u8) -> bool {
        self.rtp.set_payload_type(payload_type)
    }

    /// Select MLOW's TOC-aware DTX and marker behavior independently from the shared payload type.
    pub fn set_audio_mlow_profile(&mut self, enabled: bool) {
        self.rtp.set_mlow_profile(enabled);
    }

    /// An SRTCP-protected Sender Report for the audio stream (our send SSRC), or the accumulated
    /// packet/octet totals since the call began. Emitted periodically by the engine.
    ///
    /// `wallclock_ms` and `monotonic_ms` are one instant on the two clocks. The report's RTP
    /// timestamp is our audio's media clock at that instant: a frame's first sample was taken one
    /// frame before it was handed over, so the next packet's timestamp stands for the hand-over,
    /// and the clock runs on from there at `clock_rate`.
    pub(crate) fn audio_sender_report(
        &mut self,
        wallclock_ms: u64,
        monotonic_ms: u64,
        clock_rate: u32,
        report: Option<&RtcpReceptionReport>,
    ) -> Vec<u8> {
        let timestamp = self.audio_report_timestamp(monotonic_ms, clock_rate);
        self.srtcp
            .sender_report(self.rtp.ssrc, timestamp, wallclock_ms, report)
    }

    /// One SRTCP-protected packet of the audio stream's multi-session report. The caller
    /// partitions `reports` to the per-packet limit and closes the interval once all are out.
    pub(crate) fn audio_sender_report_multi(
        &mut self,
        wallclock_ms: u64,
        monotonic_ms: u64,
        clock_rate: u32,
        reports: &[RtcpReceptionReport],
    ) -> Vec<u8> {
        let timestamp = self.audio_report_timestamp(monotonic_ms, clock_rate);
        self.srtcp
            .multi_sender_report(self.rtp.ssrc, timestamp, wallclock_ms, reports)
    }

    /// Close the audio report interval after its reports for this tick went out.
    pub(crate) fn finish_audio_report_interval(&mut self) {
        self.srtcp.finish_report_interval();
    }

    /// Our audio's RTP timestamp at `monotonic_ms`, for [`Self::audio_sender_report`].
    pub(crate) fn audio_report_timestamp(&self, monotonic_ms: u64, clock_rate: u32) -> u32 {
        self.audio_clock_anchor
            .filter(|_| clock_rate > 0)
            .map_or(self.rtp.rtp_timestamp(), |(_, next, at)| {
                rtp_timestamp_after(next, monotonic_ms.saturating_sub(at), clock_rate)
            })
    }

    /// Note that audio handed to the engine at `now_ms` may have sent a packet; when it did, the
    /// Sender Reports measure our audio clock from it.
    pub(crate) fn note_audio_handed_over(&mut self, now_ms: u64) {
        let Some((sent, next)) = self.rtp.sent_and_next_timestamp() else {
            return;
        };
        if self
            .audio_clock_anchor
            .is_none_or(|(anchored, _, _)| anchored != sent)
        {
            self.audio_clock_anchor = Some((sent, next, now_ms));
        }
    }

    /// The native client sends this once when the audio RTCP session is associated.
    pub fn audio_source_description(&mut self) -> Vec<u8> {
        self.srtcp.source_description(self.rtp.ssrc)
    }

    /// Caller-side: re-derive the recv keys for the device that actually answered. We dial the base
    /// callee LID, but a multi-device callee answers from one device (e.g. `:2`) and encrypts under
    /// its OWN participant id; keeping the base-LID recv keys decrypts every inbound frame to garbage.
    /// Send keys are untouched (they key on our self LID). The recv ROC resets: the answerer's RTP
    /// stream is fresh, so a stale `s_l` would mis-guess the index of its first packets. Returns
    /// `false` only on a malformed `call_key` (a setup invariant already checked in [`new`](Self::new)).
    pub fn rekey_recv(&mut self, call_key: &CallKey, answering_peer_lid: &str) -> bool {
        let participant_id = format_e2e_srtp_participant_id(answering_peer_lid);
        let Some(keys) = derive_e2e_keys(call_key, &participant_id) else {
            return false;
        };
        let Some(srtcp_keys) = derive_srtcp_keys(call_key, &participant_id) else {
            return false;
        };
        self.recv_keys = keys;
        self.recv_srtcp_keys = srtcp_keys;
        self.recv_streams = SrtpRecvStreams::default();
        self.aux_recv_streams = SrtpRecvStreams::default();
        self.video_recv_streams = SrtpRecvStreams::default();
        self.recv_srtcp_replay = SrtcpReplayState::default();
        true
    }

    /// Install a transaction-wide group epoch for outbound RTP and SRTCP.
    ///
    /// RTP sequence/timestamp/ROC and SRTCP index/CNAME/statistics are preserved.
    pub fn rekey_send_from_raw(
        &mut self,
        raw_epoch: &crate::types::byte_roles::GroupEpochKey,
        self_lid: &str,
    ) -> bool {
        let Some(rekey) = Self::prepare_send_rekey(raw_epoch, self_lid) else {
            return false;
        };
        self.commit_send_rekey(rekey);
        true
    }

    pub(crate) fn prepare_send_rekey(
        raw_epoch: &crate::types::byte_roles::GroupEpochKey,
        self_lid: &str,
    ) -> Option<SendRekey> {
        let participant_id = format_e2e_srtp_participant_id(self_lid);
        Some(SendRekey {
            rtp: derive_e2e_keys_from_raw(raw_epoch, &participant_id)?,
            rtcp: derive_srtcp_keys_from_raw(raw_epoch, &participant_id)?,
        })
    }

    pub(crate) fn commit_send_rekey(&mut self, rekey: SendRekey) {
        self.send_keys = rekey.rtp;
        self.srtcp.replace_keys(rekey.rtcp);
    }

    /// Install a transaction-wide group epoch for one peer without resetting
    /// its authenticated RTP ROC or SRTCP replay windows.
    pub fn rekey_recv_from_raw_preserving_roc(
        &mut self,
        raw_epoch: &crate::types::byte_roles::GroupEpochKey,
        peer_lid: &str,
    ) -> bool {
        let participant_id = format_e2e_srtp_participant_id(peer_lid);
        let Some(recv_keys) = derive_e2e_keys_from_raw(raw_epoch, &participant_id) else {
            return false;
        };
        let Some(srtcp_keys) = derive_srtcp_keys_from_raw(raw_epoch, &participant_id) else {
            return false;
        };
        self.recv_keys = recv_keys;
        self.recv_srtcp_keys = srtcp_keys;
        true
    }

    /// Outbound: wrap an Opus payload in an RTP WARP header, E2E-SRTP encrypt, append the WARP MI tag.
    pub fn protect_audio(&mut self, opus_payload: &[u8]) -> Vec<u8> {
        let header = self.rtp.next_packet(opus_payload, false);
        let roc = self.send_roc.advance(header.sequence_number);
        self.srtcp.record(1, opus_payload.len());
        protect_srtp_packet(
            &self.send_keys,
            &header,
            roc,
            self.warp_mi_tag_len,
            opus_payload,
        )
    }

    /// Inbound: verify the WARP MI tag, parse the header, decrypt the payload.
    /// The ROC is derived per-packet from the recv tracker (RFC 3711 guess-index), so the keystream
    /// stays aligned with the sender's across 16-bit seq wraps even under reorder/loss.
    ///
    /// The tag is authenticated (constant-time) against the *estimated* ROC BEFORE
    /// that ROC is committed, so an on-path relay can't fold unauthenticated packets
    /// into the rollover counter and permanently desync the receiver (RFC 3711
    /// §3.3.1 requires the index update to follow authentication).
    pub fn unprotect_audio(&mut self, packet: &[u8]) -> Option<(RtpHeader, Vec<u8>)> {
        self.unprotect_audio_checked(packet).ok()
    }

    pub(crate) fn unprotect_audio_checked(
        &mut self,
        packet: &[u8],
    ) -> Result<(RtpHeader, Vec<u8>), SrtpReceiveError> {
        let (header, mut payload) = unprotect_srtp_packet_checked(
            &self.recv_keys,
            &mut self.recv_streams,
            self.warp_mi_tag_len,
            packet,
        )?;
        if !super::rtp::strip_rtp_padding(packet, &mut payload) {
            return Err(SrtpReceiveError::InvalidPadding);
        }
        Ok((header, payload))
    }

    /// Accept an audio packet the peer carried inside another of its packets, which authenticated
    /// as a whole: the same replay and rollover state as [`Self::unprotect_audio`], keyed by the
    /// carried packet's own SSRC and sequence number.
    ///
    /// `false` for audio already accepted, standalone or carried. A peer can send the same audio
    /// packet in more than one carrier, and every copy past the first would be decoded again. And
    /// the rollover counter follows the carried audio, so standalone audio after a wrap that only
    /// carried packets saw is still read at the counter it was protected with.
    pub(crate) fn accept_carried_audio(&mut self, header: &RtpHeader) -> bool {
        let roc = self
            .recv_streams
            .estimate_roc(header.ssrc, header.sequence_number);
        // There is no inner tag to reject a guessed index before the local origin.
        // Committing it would put the replay maximum near 2^48 and reject later audio.
        if roc == u32::MAX {
            return false;
        }
        self.recv_streams
            .accept(header.ssrc, header.sequence_number, roc)
    }

    /// Authenticate and decrypt one of the peer's packets that is not audio for this pipeline: a
    /// packet on its FEC, retransmission or app-data streams. Same keys and tag as the audio, which
    /// is what the peer protects all of its streams with, but its own per-SSRC replay state.
    ///
    /// The point is the audio such a packet can carry piggybacked; the caller splits it off.
    pub(crate) fn unprotect_auxiliary(
        &mut self,
        packet: &[u8],
    ) -> Result<(RtpHeader, Vec<u8>), SrtpReceiveError> {
        unprotect_srtp_packet_checked(
            &self.recv_keys,
            &mut self.aux_recv_streams,
            self.warp_mi_tag_len,
            packet,
        )
    }

    /// Authenticate and decrypt one of the peer's video packets while the call has no video plane,
    /// for the audio it carries.
    pub(crate) fn unprotect_video_without_plane(
        &mut self,
        packet: &[u8],
    ) -> Result<(RtpHeader, Vec<u8>), SrtpReceiveError> {
        unprotect_srtp_packet_checked(
            &self.recv_keys,
            &mut self.video_recv_streams,
            self.warp_mi_tag_len,
            packet,
        )
    }

    pub(crate) fn take_aux_recv_state(&mut self, ssrc: u32) -> AppDataRecvState {
        AppDataRecvState(self.aux_recv_streams.take(ssrc))
    }

    pub(crate) fn install_recv_state(&mut self, state: AppDataRecvState) {
        self.recv_streams = state.0;
    }

    /// Authenticate and decrypt peer SRTCP using the sender SSRC left clear on the wire.
    pub fn unprotect_rtcp(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        let sender_ssrc = parse_rtcp_sender_ssrc(packet)?;
        let (plain, index) = unprotect_srtcp(&self.recv_srtcp_keys, sender_ssrc, packet)?;
        self.recv_srtcp_replay
            .accept(sender_ssrc, index)
            .then_some(plain)
    }
}

/// Shared outbound SRTP step for the audio and video pipelines: build the whole
/// protected packet -- RTP header, AES-CTR ciphertext, WARP MI tag -- inside one
/// allocation sized exactly for it. The payload is copied in once and encrypted where
/// it lands, so a send costs one `Vec` per packet rather than one per stage, which is
/// what the video path (~40 packets per frame, ~1200/s at 30 fps) actually pays.
fn protect_srtp_packet(
    send_keys: &E2eSrtpKeys,
    header: &RtpHeader,
    roc: u32,
    warp_mi_tag_len: usize,
    payload: &[u8],
) -> Vec<u8> {
    let mut packet = Vec::with_capacity(header.byte_size() + payload.len() + warp_mi_tag_len);
    encode_rtp_header_into(header, &mut packet);
    let payload_start = packet.len();
    packet.extend_from_slice(payload);
    crypt_payload_in_place(
        send_keys,
        header.ssrc,
        header.sequence_number,
        roc,
        &mut packet[payload_start..],
    );
    append_warp_mi_tag_in_place(
        send_keys.auth_key.as_bytes(),
        &mut packet,
        roc,
        warp_mi_tag_len,
    );
    packet
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SrtpReceiveError {
    InvalidPacket,
    AuthenticationFailed,
    /// Replay window or stream capacity rejected an authenticated packet.
    Rejected,
    /// The shared receive step already succeeded, and the media layer then refused
    /// the packet for malformed RTP padding (RFC 3550 §5.1). Kept distinct from
    /// `InvalidPacket`, which describes failures of that earlier shared step, so
    /// callers never have to guess which stage rejected the packet.
    InvalidPadding,
}

/// Shared inbound SRTP step for the audio and video pipelines: verify the WARP
/// MI tag against the *estimated* ROC BEFORE committing it, then decrypt. The
/// order is load-bearing (RFC 3711 §3.3.1): an on-path relay must not be able
/// to fold unauthenticated packets into the rollover counter and permanently
/// desync the receiver.
fn unprotect_srtp_packet_checked(
    recv_keys: &E2eSrtpKeys,
    recv_streams: &mut SrtpRecvStreams,
    warp_mi_tag_len: usize,
    packet: &[u8],
) -> Result<(RtpHeader, Vec<u8>), SrtpReceiveError> {
    if packet.len() < RTP_FIXED_HEADER_LEN + warp_mi_tag_len {
        return Err(SrtpReceiveError::InvalidPacket);
    }
    let split = packet.len() - warp_mi_tag_len;
    let without_tag = &packet[..split];
    let received_tag = &packet[split..];
    let header = parse_rtp_header(without_tag).ok_or(SrtpReceiveError::InvalidPacket)?;
    let header_len = rtp_header_byte_length(without_tag).ok_or(SrtpReceiveError::InvalidPacket)?;
    if without_tag.len() <= header_len {
        return Err(SrtpReceiveError::InvalidPacket);
    }
    // Estimate against this SSRC's own counter without allocating for it. The SSRC is read from the
    // unauthenticated header, so committing state before the tag verifies would let anyone able to
    // inject datagrams fill the stream table with forged SSRCs and leave the call deaf.
    let roc = recv_streams.estimate_roc(header.ssrc, header.sequence_number);
    if !verify_warp_mi_tag(
        recv_keys.auth_key.as_bytes(),
        without_tag,
        roc,
        warp_mi_tag_len,
        received_tag,
    ) {
        return Err(SrtpReceiveError::AuthenticationFailed);
    }
    // Authenticated: only now is it safe to allocate state for this SSRC and advance its counter.
    if !recv_streams.accept(header.ssrc, header.sequence_number, roc) {
        return Err(SrtpReceiveError::Rejected);
    }
    let cipher = &without_tag[header_len..];
    let plain = crypt_payload(recv_keys, header.ssrc, header.sequence_number, roc, cipher);
    Ok((header, plain))
}

/// Video sibling of [`MediaPipeline`]: same E2E-SRTP keys (per participant, not
/// per media type) and WARP MI tag, but H.264 packetization on top and its own
/// SSRC/sequencer. One access unit fans out to N RTP packets on send and is
/// reassembled from them on receive.
type TimestampedAccessUnit = (u32, Vec<u8>, Option<u8>);
type VideoPacketResult = (RtpHeader, Vec<TimestampedAccessUnit>);
/// [`VideoPacketResult`], embedded audio if present, and authenticated payload bytes without padding.
type VideoPacketSplit = (
    RtpHeader,
    Vec<TimestampedAccessUnit>,
    Option<Vec<u8>>,
    usize,
);

/// A video packet rebuilt from the peer's repair packets, as the recovery ledger needs it. It
/// never enters reception statistics: the wire arrival that counts is the repair packet itself,
/// and the rebuilt sequence stays lost until its original arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecoveredVideoPacket {
    pub ssrc: u32,
    pub sequence_number: u16,
    pub timestamp: u32,
    /// Decrypted payload bytes as the original packet carried them.
    pub payload_bytes: usize,
}

/// Record one rebuilt packet for the recovery ledger. Inbound FEC calls this at reconstruction
/// time, before ordered release places the packet, so a packet still held behind a gap is
/// recorded when it is rebuilt.
fn push_recovered_video_packet(recovered: &mut Vec<RecoveredVideoPacket>, packet: &[u8]) {
    if let Some(header) = parse_rtp_header(packet)
        && let Some(header_len) = rtp_header_byte_length(packet)
    {
        recovered.push(RecoveredVideoPacket {
            ssrc: header.ssrc,
            sequence_number: header.sequence_number,
            timestamp: header.timestamp,
            payload_bytes: super::rtp::received_payload_len(packet, &packet[header_len..]),
        });
    }
}

/// What inbound reassembly did with authenticated video packets since the last
/// [`VideoPipeline::take_reassembly_stats`]: the depacketizer's own counters plus the stream
/// changes that happen before a packet reaches it. Counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoReassemblyStats {
    pub depacketizer: H264DepacketizerStats,
    /// Times reassembly moved from one peer SSRC to another. The first stream is not a switch.
    pub ssrc_switches: u32,
    /// Those switches that discarded a partial access unit the previous stream left behind.
    pub ssrc_switch_partial_dropped: u32,
    /// Packets from a retired SSRC ignored for their picture (their piggybacked audio is kept).
    pub retired_ssrc_ignored: u32,
    /// What holding and rebuilding did; zero unless the receive path holds packets behind gaps.
    pub fec: InboundFecStats,
}

pub struct VideoPipeline {
    send_keys: E2eSrtpKeys,
    recv_keys: E2eSrtpKeys,
    warp_mi_tag_len: usize,
    rtp: VideoRtpStream,
    send_roc: RocTracker,
    recv_streams: SrtpRecvStreams,
    depacketizer: H264Depacketizer,
    frame_orientation: Option<(u32, Option<u8>)>,
    // A signaling change invalidates inheritance but preserves explicit metadata in flight.
    frame_orientation_explicit: bool,
    inherit_frame_orientation: bool,
    /// SSRC whose fragments the depacketizer currently holds, once one has authenticated.
    ///
    /// The receive table tracks several SSRCs so a renumbering peer keeps its own rollover counter
    /// and replay window, but reassembly is one state machine keyed on sequence number and
    /// timestamp -- neither of which means anything across a stream boundary. Without this, a
    /// renumbered stream's restarted timestamps read as an old frame and its fragments splice onto
    /// the previous stream's.
    depacketizer_ssrc: Option<u32>,
    /// Every stream this one has left, newest last.
    ///
    /// A renumbering is not instantaneous on the wire: packets from the old SSRC keep arriving for
    /// a few milliseconds after the first packet of the new one. Each of those looks like another
    /// stream commitment, so without this they take the depacketizer back, discard whatever the new
    /// stream has half-assembled, and lose it again on the next new-SSRC fragment -- valid frames
    /// dropped for the whole overlap.
    ///
    /// Every one of them, not just the last: a peer that changes SSRC twice has two older streams
    /// that can still deliver a straggler, and one from the OLDER of them used to bypass both
    /// guards below -- the grace and the run -- because each only ever asked about the most recent.
    ///
    /// Bounded rather than permanent, in both senses. A late packet is late by milliseconds, so a
    /// short grace is enough and after it a stream may claim the depacketizer again by sustained
    /// delivery; retiring one forever would leave a peer that legitimately returns to a previous
    /// SSRC with no video at all. And the list itself is capped, so a peer that churns SSRCs cannot
    /// grow it without limit -- [`RETIRED_SSRC_MEMORY`] is well past what a call plausibly cycles
    /// through, and the oldest is dropped.
    retired_ssrcs: Vec<u32>,
    /// The retired SSRC the current run belongs to, so a run cannot be assembled out of packets
    /// from two different old streams.
    contender_ssrc: Option<u32>,
    packets_since_stream_change: u32,
    /// Consecutive packets from `contender_ssrc` since the last one from the stream in possession.
    retired_ssrc_run: u32,
    /// Stream-change counters; the depacketizer keeps its own. See [`VideoReassemblyStats`].
    ssrc_switches: u32,
    ssrc_switch_partial_dropped: u32,
    retired_ssrc_ignored: u32,
    /// Holds packets behind a gap and rebuilds lost ones from the peer's repair packets; used by
    /// [`Self::unprotect_video_packet_held`] only.
    inbound_fec: InboundFec,
    /// Audio piggybacked on packets rebuilt from repair packets, not yet taken.
    recovered_audio: Vec<Vec<u8>>,
    /// Video packets rebuilt since the previous call, for reception stats. Recorded at
    /// reconstruction time, so a packet still held for ordered release already counts.
    recovered_video_packets: Vec<RecoveredVideoPacket>,
    pkt_scratch: PacketizedAu,
    srtcp: SrtcpSender,
    /// Forward error correction for our video, once the call turns it on.
    fec: Option<VideoFecStream>,
    /// Capture times of the access units sent most recently with one, as (RTP timestamp, capture
    /// millisecond), newest last; what [`VideoPipeline::stamp_departure`] measures from.
    /// An access unit protected by FEC is not listed: the repair packets cover each packet's header
    /// as it was built, so a departure stamp would make the peer rebuild a lost packet with a
    /// corrupted offset.
    capture_times: std::collections::VecDeque<(u32, u64)>,
    /// The newest access unit's RTP timestamp and when its picture was taken on the engine's clock
    /// (when it was packetized, without a capture time), for Sender Reports.
    clock_anchor: Option<(u32, u64)>,
}

/// Our video's FEC stream: an SSRC, sequence numbers and rollover counter of its own, under the
/// video's send keys, which the peer authenticates every one of our streams with.
struct VideoFecStream {
    sender: VideoFecSender,
    ssrc: u32,
    seq: u16,
    roc: RocTracker,
    /// The plaintext of the video packet being protected, reused across packets.
    plain: Vec<u8>,
}

impl VideoFecStream {
    fn new(ssrc: u32, config: VideoFecConfig) -> Self {
        Self {
            sender: VideoFecSender::new(config),
            ssrc,
            // As the peer's own FEC streams number theirs.
            seq: 1,
            roc: RocTracker::default(),
            plain: Vec::new(),
        }
    }

    /// One repair packet, protected, for a group of the span `last` (a video packet's header)
    /// closed.
    ///
    /// It carries the RTP timestamp of the span's last packet, the one it follows, and always the marker, as WhatsApp's
    /// clients send theirs, and the same header extension as that packet minus its frame
    /// information, which describes a picture and this packet is not one.
    fn protect(
        &mut self,
        keys: &E2eSrtpKeys,
        warp_mi_tag_len: usize,
        last: &RtpHeader,
        payload: &[u8],
    ) -> Vec<u8> {
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        let roc = self.roc.advance(seq);
        let mut packet = Vec::with_capacity(28 + payload.len() + warp_mi_tag_len);
        packet.push(
            0x80 | if last.video_extension.is_some() {
                0x10
            } else {
                0
            },
        );
        packet.push(0x80 | RTP_PAYLOAD_TYPE_VIDEO_FEC);
        packet.extend_from_slice(&seq.to_be_bytes());
        packet.extend_from_slice(&last.timestamp.to_be_bytes());
        packet.extend_from_slice(&self.ssrc.to_be_bytes());
        if let Some(extension) = last.video_extension {
            packet.extend_from_slice(&WHATSAPP_RTP_EXTENSION_PROFILE.to_be_bytes());
            packet.extend_from_slice(&3u16.to_be_bytes());
            packet.push(0x51);
            packet.extend_from_slice(&extension.initial_bandwidth.to_be_bytes());
            packet.push(0x61);
            packet.extend_from_slice(&extension.short_offset.to_be_bytes());
            packet.push(0x91);
            packet.extend_from_slice(&extension.transport_sequence.to_be_bytes());
            packet.extend_from_slice(&[0; 3]);
        }
        let start = packet.len();
        packet.extend_from_slice(payload);
        crypt_payload_in_place(keys, self.ssrc, seq, roc, &mut packet[start..]);
        append_warp_mi_tag_in_place(keys.auth_key.as_bytes(), &mut packet, roc, warp_mi_tag_len);
        packet
    }
}

/// Access units whose capture times [`VideoPipeline`] keeps for stamping departures. The pacer
/// holds a few frames at most, so this outlasts every AU still queued behind it.
const VIDEO_CAPTURE_TIMES_KEPT: usize = 32;

/// Borrowed inputs for [`VideoPipeline::new`]. No `samples_per_packet`: the
/// video timestamp advances by a fixed per-AU stride instead.
#[derive(Clone, Copy)]
pub struct VideoPipelineParams<'a> {
    pub key_material: crate::voip::e2e_srtp::SrtpKeyMaterial<'a>,
    pub self_lid: &'a str,
    pub peer_lid: &'a str,
    pub ssrc: u32,
    pub ts_stride: u32,
    pub warp_mi_tag_len: usize,
}

impl VideoPipeline {
    pub fn new(p: &VideoPipelineParams<'_>) -> Option<Self> {
        let mut entropy = [0u8; 12];
        entropy[6..10].copy_from_slice(&p.ssrc.to_be_bytes());
        if let Some(call_prefix) = p.key_material.as_slice().get(..2) {
            entropy[10..].copy_from_slice(call_prefix);
        }
        Self::new_with_rtcp_cname(p, build_whatsapp_rtcp_cname(&entropy))
    }

    pub(crate) fn new_with_rtcp_cname(
        p: &VideoPipelineParams<'_>,
        rtcp_cname: [u8; WHATSAPP_RTCP_CNAME_LEN],
    ) -> Option<Self> {
        Self::new_with_rtcp_cname_and_config(
            p,
            rtcp_cname,
            SrtcpSenderConfig {
                profile_extension: true,
                force_sender_report: false,
            },
        )
    }

    pub(crate) fn new_with_rtcp_cname_and_config(
        p: &VideoPipelineParams<'_>,
        rtcp_cname: [u8; WHATSAPP_RTCP_CNAME_LEN],
        sender_config: SrtcpSenderConfig,
    ) -> Option<Self> {
        // A zero stride would leave every AU at timestamp 0 (an unusable stream); reject it at
        // setup rather than emit a frozen clock.
        if !(1..=20).contains(&p.warp_mi_tag_len) || p.ts_stride == 0 {
            return None;
        }
        Some(Self {
            send_keys: p
                .key_material
                .derive_e2e_keys(&format_e2e_srtp_participant_id(p.self_lid))?,
            recv_keys: p
                .key_material
                .derive_e2e_keys(&format_e2e_srtp_participant_id(p.peer_lid))?,
            warp_mi_tag_len: p.warp_mi_tag_len,
            rtp: VideoRtpStream::new(p.ssrc, p.ts_stride)?,
            send_roc: RocTracker::default(),
            recv_streams: SrtpRecvStreams::default(),
            depacketizer: H264Depacketizer::default(),
            frame_orientation: None,
            frame_orientation_explicit: false,
            inherit_frame_orientation: true,
            depacketizer_ssrc: None,
            retired_ssrcs: Vec::new(),
            contender_ssrc: None,
            packets_since_stream_change: 0,
            retired_ssrc_run: 0,
            ssrc_switches: 0,
            ssrc_switch_partial_dropped: 0,
            retired_ssrc_ignored: 0,
            inbound_fec: InboundFec::default(),
            recovered_audio: Vec::new(),
            recovered_video_packets: Vec::new(),
            pkt_scratch: PacketizedAu::default(),
            srtcp: SrtcpSender::new(p.key_material, p.self_lid, rtcp_cname, sender_config)?,
            fec: None,
            capture_times: std::collections::VecDeque::new(),
            clock_anchor: None,
        })
    }

    pub(crate) fn reset_send_fec(&mut self) {
        if let Some(fec) = self.fec.as_mut() {
            fec.sender.reset();
        }
    }

    /// Send forward error correction with our video on `ssrc`, configured by `config`. Called
    /// again it changes the configuration only: the stream keeps its SSRC, sequence numbers and
    /// rollover counter, which must never repeat under the same keys.
    pub(crate) fn configure_fec(&mut self, ssrc: u32, config: VideoFecConfig) {
        match self.fec.as_mut() {
            Some(fec) => fec.sender.set_config(config),
            None => self.fec = Some(VideoFecStream::new(ssrc, config)),
        }
    }

    /// The SSRC our video FEC goes out on, once FEC has been configured.
    pub fn fec_ssrc(&self) -> Option<u32> {
        self.fec.as_ref().map(|fec| fec.ssrc)
    }

    /// The fraction (in 256ths) of our video the peer's latest RTCP report says it lost, which
    /// picks how much FEC follows it.
    pub(crate) fn observe_send_loss(&mut self, fraction_lost: u8) {
        if let Some(fec) = self.fec.as_mut() {
            fec.sender.observe_loss(fraction_lost);
        }
    }

    /// Video packets per FEC packet at the moment, or `None` while no FEC is sent.
    pub fn fec_group_size(&self) -> Option<usize> {
        self.fec
            .as_ref()
            .filter(|fec| fec.sender.enabled())
            .map(|fec| fec.sender.group_size())
    }

    /// An SRTCP-protected Sender Report for the video stream.
    ///
    /// `wallclock_ms` and `monotonic_ms` are one instant on the two clocks. Our video's RTP
    /// timestamps follow capture, so the report maps the wall clock to the media clock from the
    /// newest picture's capture, not from its departure: pairing the report's send time with a
    /// capture-stamped timestamp would tell the peer every picture was taken later than it was,
    /// and it would hold our video behind our audio.
    pub(crate) fn video_sender_report(
        &mut self,
        wallclock_ms: u64,
        monotonic_ms: u64,
        report: Option<&RtcpReceptionReport>,
    ) -> Vec<u8> {
        let timestamp = self.report_timestamp(monotonic_ms);
        self.srtcp
            .sender_report(self.rtp.ssrc, timestamp, wallclock_ms, report)
    }

    /// One SRTCP-protected packet of the video stream's multi-session report. The caller
    /// partitions `reports` to the per-packet limit and closes the interval once all are out.
    pub(crate) fn video_sender_report_multi(
        &mut self,
        wallclock_ms: u64,
        monotonic_ms: u64,
        reports: &[RtcpReceptionReport],
    ) -> Vec<u8> {
        let timestamp = self.report_timestamp(monotonic_ms);
        self.srtcp
            .multi_sender_report(self.rtp.ssrc, timestamp, wallclock_ms, reports)
    }

    /// Close the video report interval after its reports for this tick went out.
    pub(crate) fn finish_video_report_interval(&mut self) {
        self.srtcp.finish_report_interval();
    }

    /// Our video's RTP timestamp at `monotonic_ms`, for [`Self::video_sender_report`].
    pub(crate) fn report_timestamp(&self, monotonic_ms: u64) -> u32 {
        self.clock_anchor
            .map_or(self.rtp.rtp_timestamp(), |(timestamp, at)| {
                rtp_timestamp_after(timestamp, monotonic_ms.saturating_sub(at), VIDEO_CLOCK_RATE)
            })
    }

    pub fn send_ssrc(&self) -> u32 {
        self.rtp.ssrc
    }

    /// The peer stream this pipeline is reassembling, once one has authenticated.
    ///
    /// What a PLI names, and therefore what the rate at which we complain about
    /// it belongs to: a caller holding both can tell a second complaint about
    /// one picture from the first about a new one.
    pub(crate) fn inbound_ssrc(&self) -> Option<u32> {
        self.depacketizer_ssrc
    }

    /// Ask the peer for a keyframe, or `None` when there is nobody to ask.
    ///
    /// Addressed to `depacketizer_ssrc`, the peer stream this pipeline is
    /// actually reassembling, rather than to any SSRC that has ever
    /// authenticated: a PLI naming a stream the peer has renumbered away from
    /// asks for a reset of something it no longer sends. Absent until the
    /// first packet authenticates, which is the honest answer -- before that
    /// there is no inbound stream to have lost.
    ///
    /// On the native video profile, and protected under our own SSRC, like
    /// every other report this sender emits.
    pub(crate) fn picture_loss_indication(&mut self) -> Option<Vec<u8>> {
        let media_ssrc = self.depacketizer_ssrc?;
        let ours = self.rtp.ssrc;
        Some(self.srtcp.picture_loss_indication(ours, media_ssrc))
    }

    /// A PLI naming `media_ssrc`: in a group call, one participant's stream.
    pub(crate) fn picture_loss_indication_for(&mut self, media_ssrc: u32) -> Vec<u8> {
        let ours = self.rtp.ssrc;
        self.srtcp.picture_loss_indication(ours, media_ssrc)
    }

    pub(crate) fn set_send_ssrc(&mut self, ssrc: u32) {
        self.rtp.ssrc = ssrc;
    }

    pub(crate) fn set_timestamp_stride(&mut self, ts_stride: u32) -> bool {
        self.rtp.set_timestamp_stride(ts_stride)
    }

    pub(crate) fn set_video_timestamp(&mut self, timestamp: u32) -> bool {
        self.rtp.set_timestamp(timestamp)
    }

    /// Same answering-device rekey as [`MediaPipeline::rekey_recv`]; the video
    /// recv keys are derived from the identical participant id, so they go
    /// stale together with the audio ones. The in-flight reassembly state is
    /// dropped: pre-rekey fragments decrypted to garbage anyway.
    pub fn rekey_recv(&mut self, call_key: &CallKey, answering_peer_lid: &str) -> bool {
        let Some(keys) = derive_e2e_keys(
            call_key,
            &format_e2e_srtp_participant_id(answering_peer_lid),
        ) else {
            return false;
        };
        self.recv_keys = keys;
        self.recv_streams = SrtpRecvStreams::default();
        self.reset_depacketizer();
        true
    }

    /// Rotate outbound video RTP/SRTCP keys while preserving stream counters.
    pub fn rekey_send_from_raw(
        &mut self,
        raw_epoch: &crate::types::byte_roles::GroupEpochKey,
        self_lid: &str,
    ) -> bool {
        let Some(rekey) = Self::prepare_send_rekey(raw_epoch, self_lid) else {
            return false;
        };
        self.commit_send_rekey(rekey);
        true
    }

    pub(crate) fn prepare_send_rekey(
        raw_epoch: &crate::types::byte_roles::GroupEpochKey,
        self_lid: &str,
    ) -> Option<SendRekey> {
        let participant_id = format_e2e_srtp_participant_id(self_lid);
        Some(SendRekey {
            rtp: derive_e2e_keys_from_raw(raw_epoch, &participant_id)?,
            rtcp: derive_srtcp_keys_from_raw(raw_epoch, &participant_id)?,
        })
    }

    pub(crate) fn commit_send_rekey(&mut self, rekey: SendRekey) {
        self.send_keys = rekey.rtp;
        self.srtcp.replace_keys(rekey.rtcp);
    }

    /// Rotate inbound video keys while preserving the peer's RTP ROC and
    /// in-flight depacketization state.
    pub fn rekey_recv_from_raw_preserving_roc(
        &mut self,
        raw_epoch: &crate::types::byte_roles::GroupEpochKey,
        peer_lid: &str,
    ) -> bool {
        let Some(recv_keys) =
            derive_e2e_keys_from_raw(raw_epoch, &format_e2e_srtp_participant_id(peer_lid))
        else {
            return false;
        };
        self.recv_keys = recv_keys;
        true
    }

    /// Drop what the depacketizer holds without forgetting which streams have
    /// left.
    ///
    /// For a change on *our* side -- a local video downgrade and resume -- where
    /// the peer is still the peer: [`Self::reset_depacketizer`] would also clear
    /// `retired_ssrcs`, and a straggler from a stream the peer renumbered away
    /// from would then take possession of a plane that has just come back, so
    /// anything addressed to the stream being reassembled would name a stream
    /// nobody is sending.
    /// The retired list is the only thing kept: it is a fact about the peer,
    /// which did not change. The run and grace counters are evidence about
    /// packets that arrived before the pause, and a reclaim part-way through one
    /// would otherwise be completed by fewer stragglers than it takes to earn.
    pub(crate) fn reset_reassembly(&mut self) {
        self.inbound_fec.reset();
        self.recovered_video_packets.clear();
        self.depacketizer.reset();
        self.frame_orientation = None;
        self.depacketizer_ssrc = None;
        self.contender_ssrc = None;
        self.packets_since_stream_change = 0;
        self.retired_ssrc_run = 0;
    }

    pub(crate) fn clear_frame_orientation(&mut self) {
        if self.depacketizer.holds_partial() {
            if !self.frame_orientation_explicit
                && let Some((_, orientation)) = self.frame_orientation.as_mut()
            {
                *orientation = None;
            }
            self.inherit_frame_orientation = false;
        } else {
            self.frame_orientation = None;
        }
    }

    pub(crate) fn reset_depacketizer(&mut self) {
        self.inbound_fec.reset();
        self.recovered_video_packets.clear();
        self.depacketizer.reset();
        self.frame_orientation = None;
        self.depacketizer_ssrc = None;
        self.retired_ssrcs.clear();
        self.contender_ssrc = None;
        self.packets_since_stream_change = 0;
        self.retired_ssrc_run = 0;
    }

    /// Hand back the reassembly counters accumulated since the previous call and start them again
    /// from zero, so the caller can fold them into totals that outlive this pipeline.
    pub fn take_reassembly_stats(&mut self) -> VideoReassemblyStats {
        VideoReassemblyStats {
            depacketizer: self.depacketizer.take_stats(),
            ssrc_switches: std::mem::take(&mut self.ssrc_switches),
            ssrc_switch_partial_dropped: std::mem::take(&mut self.ssrc_switch_partial_dropped),
            retired_ssrc_ignored: std::mem::take(&mut self.retired_ssrc_ignored),
            fec: self.inbound_fec.take_stats(),
        }
    }

    /// Outbound: packetize one Annex-B access unit and protect each RTP packet.
    ///
    /// With FEC configured the result also holds repair packets, payload type
    /// [`RTP_PAYLOAD_TYPE_VIDEO_FEC`] on the FEC SSRC, right behind the video packet that closes
    /// their span.
    pub fn protect_video(&mut self, au: &[u8]) -> Vec<Vec<u8>> {
        self.protect_video_captured(au, 0, None)
    }

    /// [`Self::protect_video`] for a picture captured at `captured_ms`, on the same millisecond
    /// clock as `now_ms`. Each packet's transmission offset is the time since capture as of now;
    /// [`Self::stamp_departure`] moves it on to when the packet actually leaves unless video FEC
    /// covers its header, in which case it keeps the packetization offset. Without a capture time
    /// the offset is zero.
    pub fn protect_video_captured(
        &mut self,
        au: &[u8],
        now_ms: u64,
        captured_ms: Option<u64>,
    ) -> Vec<Vec<u8>> {
        self.protect_video_oriented(au, now_ms, captured_ms, 0)
    }

    /// Put the same rotation on all fragments before FEC and packet protection.
    ///
    /// The rotation is a legacy `u8`: values above 3 keep the masking this
    /// path has always applied, so 0xff stamps rotation 3. That is wire
    /// compatibility for existing producers, not validation. New producers
    /// pass `VideoOrientation::frame_rotation` from
    /// `crate::voip_control::VideoOrientation`, which is 0..=3 by
    /// construction. Because the bits go on before FEC, a packet rebuilt
    /// from a repair packet carries the rotation its fragments carried.
    pub(crate) fn protect_video_oriented(
        &mut self,
        au: &[u8],
        now_ms: u64,
        captured_ms: Option<u64>,
        orientation: u8,
    ) -> Vec<Vec<u8>> {
        if au.len() > H264_MAX_AU_BYTES {
            return Vec::new();
        }
        // Taken out and put back so the fragment buffer's allocation lives for the whole
        // call while the loop below still has `&mut self` for the sequencer.
        let mut payloads = std::mem::take(&mut self.pkt_scratch);
        packetize_au(au, &mut payloads);
        let frame_type = if au_has_idr(au) {
            VIDEO_MEDIA_FRAME_INFO_IDR
        } else {
            VIDEO_MEDIA_FRAME_INFO_DELTA
        };
        let media_frame_info = frame_type | (orientation & 3);
        let short_offset = captured_ms.map_or(0, |captured| {
            video_short_offset(now_ms.saturating_sub(captured))
        });
        let mut packets = Vec::with_capacity(payloads.len());
        let mut fec = self.fec.as_mut().filter(|fec| fec.sender.enabled());
        if let Some(fec) = fec.as_mut() {
            fec.sender.begin_access_unit(payloads.len());
        }
        let last = payloads.len().saturating_sub(1);
        for (i, payload) in payloads.iter().enumerate() {
            let header =
                self.rtp
                    .next_video_packet_with_offset(i == last, media_frame_info, short_offset);
            if i == 0 {
                self.clock_anchor = Some((header.timestamp, captured_ms.unwrap_or(now_ms)));
            }
            if i == 0
                && fec.is_none()
                && let Some(captured) = captured_ms
            {
                if self.capture_times.len() == VIDEO_CAPTURE_TIMES_KEPT {
                    self.capture_times.pop_front();
                }
                self.capture_times.push_back((header.timestamp, captured));
            }
            let roc = self.send_roc.advance(header.sequence_number);
            self.srtcp.record(1, payload.len());
            packets.push(protect_srtp_packet(
                &self.send_keys,
                &header,
                roc,
                self.warp_mi_tag_len,
                payload,
            ));
            // The repair packets go right behind the packet that closes their span, so they reach
            // the peer while the picture they can repair is still being assembled.
            if let Some(fec) = fec.as_mut() {
                fec.plain.clear();
                encode_rtp_header_into(&header, &mut fec.plain);
                fec.plain.extend_from_slice(payload);
                for repair in fec.sender.push(&fec.plain) {
                    packets.push(fec.protect(
                        &self.send_keys,
                        self.warp_mi_tag_len,
                        &header,
                        &repair,
                    ));
                }
            }
        }
        self.pkt_scratch = payloads;
        packets
    }

    /// Restamp a packet [`Self::protect_video_captured`] built, as it leaves at `now_ms`: its
    /// transmission offset becomes the time from its picture's capture to now, and its tag is
    /// computed again over the new header. The offset sits in the authenticated header, so it
    /// cannot be stamped any later than this; the pacer may hold a keyframe's last packets for
    /// longer than a frame interval, which a stamp taken when the access unit was packetized
    /// would leave out.
    ///
    /// Returns `None`, and the packet stays as it is, unless it is one of ours from an access
    /// unit with a capture time and it still authenticates under the current send key (a key
    /// replaced since it was built must not be used to sign it).
    pub fn stamp_departure(&self, now_ms: u64, packet: &[u8]) -> Option<Vec<u8>> {
        let header = parse_rtp_header(packet)?;
        if header.ssrc != self.rtp.ssrc || header.video_extension.is_none() {
            return None;
        }
        let &(_, captured) = self
            .capture_times
            .iter()
            .rev()
            .find(|(timestamp, _)| *timestamp == header.timestamp)?;
        let range = video_short_offset_range(packet)?;
        let split = packet.len().checked_sub(self.warp_mi_tag_len)?;
        if split <= range.end {
            return None;
        }
        let roc = self.send_roc.roc_of(header.sequence_number);
        let (without_tag, tag) = packet.split_at(split);
        if !verify_warp_mi_tag(
            self.send_keys.auth_key.as_bytes(),
            without_tag,
            roc,
            self.warp_mi_tag_len,
            tag,
        ) {
            return None;
        }
        let offset = video_short_offset(now_ms.saturating_sub(captured));
        let mut stamped = Vec::with_capacity(packet.len());
        stamped.extend_from_slice(without_tag);
        stamped[range].copy_from_slice(&offset.to_be_bytes());
        append_warp_mi_tag_in_place(
            self.send_keys.auth_key.as_bytes(),
            &mut stamped,
            roc,
            self.warp_mi_tag_len,
        );
        Some(stamped)
    }

    /// Inbound: authenticate+decrypt one RTP packet and feed the depacketizer;
    /// the reassembled access unit is returned on the AU's marker packet.
    pub fn unprotect_video(&mut self, packet: &[u8]) -> Option<Vec<Vec<u8>>> {
        let completed = self.unprotect_video_packet(packet)?.1;
        (!completed.is_empty()).then_some(
            completed
                .into_iter()
                .map(|(_, access_unit, _)| access_unit)
                .collect(),
        )
    }

    /// Transfer video receive state collected before a plane existed. Starting fresh would lose
    /// its rollover counter and replay window, rejecting carriers after a wrap and accepting old
    /// carriers again.
    /// Both pipelines derive their receive keys from the same participant id.
    pub(crate) fn adopt_recv_state(&mut self, media: &mut MediaPipeline) {
        self.recv_streams = std::mem::take(&mut media.video_recv_streams);
    }

    /// Authenticate and decrypt a video packet while the plane is inactive, for the audio it
    /// carries, without reassembling the picture.
    pub(crate) fn unprotect_without_picture(
        &mut self,
        packet: &[u8],
    ) -> Result<(RtpHeader, Vec<u8>), SrtpReceiveError> {
        unprotect_srtp_packet_checked(
            &self.recv_keys,
            &mut self.recv_streams,
            self.warp_mi_tag_len,
            packet,
        )
    }

    pub(crate) fn unprotect_video_packet(&mut self, packet: &[u8]) -> Option<VideoPacketResult> {
        self.unprotect_video_packet_split(packet)
            .ok()
            .map(|(header, completed, _, _)| (header, completed))
    }

    /// [`Self::unprotect_video_packet`], also handing back the audio packet the video packet
    /// carried piggybacked (see [`WHATSAPP_RTP_EXTENSION_AUDIO_PIGGYBACK_ID`]).
    ///
    /// Only the video part reaches the depacketizer. Fed the whole payload, the audio would be read
    /// as the tail of an H.264 unit, which corrupts the slice it lands on, and the audio itself is
    /// lost: a WhatsApp client in a video call sends its speech this way whenever a video packet
    /// is going out.
    ///
    /// [`WHATSAPP_RTP_EXTENSION_AUDIO_PIGGYBACK_ID`]:
    ///     super::rtp::WHATSAPP_RTP_EXTENSION_AUDIO_PIGGYBACK_ID
    pub(crate) fn unprotect_video_packet_split(
        &mut self,
        packet: &[u8],
    ) -> Result<VideoPacketSplit, SrtpReceiveError> {
        self.unprotect_video_packet_inner(packet, None)
    }

    /// [`Self::unprotect_video_packet_split`] for a 1:1 call, whose peer protects its video with
    /// repair packets: the packets behind a sequence gap wait, up to a short hold, for the lost one
    /// to arrive late or be rebuilt by [`Self::repair_video`]. `now_ms` times the hold.
    pub(crate) fn unprotect_video_packet_held(
        &mut self,
        packet: &[u8],
        now_ms: u64,
    ) -> Result<VideoPacketSplit, SrtpReceiveError> {
        self.unprotect_video_packet_inner(packet, Some(now_ms))
    }

    /// A decrypted repair packet from the peer's video FEC stream. Returns the pictures that the
    /// packet it rebuilt, and those held behind it, complete, plus whether the repair was
    /// accepted under the stream being reassembled. Acceptance is what lets the caller count the
    /// repair's payload as received bytes; a rebuild counts only in the recovery ledger the
    /// pipeline records separately.
    pub(crate) fn repair_video(
        &mut self,
        payload: &[u8],
        now_ms: u64,
    ) -> (Vec<TimestampedAccessUnit>, bool) {
        let Some(ssrc) = self.depacketizer_ssrc else {
            return (Vec::new(), false);
        };
        let accepted =
            FecHeader::parse(payload).is_some_and(|(header, _)| header.protected_ssrc == ssrc);
        let inbound_fec = &mut self.inbound_fec;
        let recovered_packets = &mut self.recovered_video_packets;
        let ready = inbound_fec.repair_with(now_ms, ssrc, payload, &mut |packet: &[u8]| {
            push_recovered_video_packet(recovered_packets, packet);
        });
        (self.reassemble(ready), accepted)
    }

    /// When held video is due to be given up on, if any is held: [`Self::poll_video_hold`] is due
    /// then, though no packet arrives.
    pub(crate) fn video_hold_deadline(&self) -> Option<u64> {
        self.inbound_fec.deadline()
    }

    /// Give up on gaps whose hold ran out. Returns the pictures that completes.
    pub(crate) fn poll_video_hold(&mut self, now_ms: u64) -> Vec<TimestampedAccessUnit> {
        let ready = self.inbound_fec.poll(now_ms);
        self.reassemble(ready)
    }

    /// Audio that was piggybacked on video packets rebuilt from repair packets, oldest first. A
    /// received packet's audio goes out on arrival; a rebuilt one's only exists from here.
    pub(crate) fn take_recovered_audio(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.recovered_audio)
    }

    /// Video packets rebuilt from repair packets since the previous call, including packets
    /// reassembly has not released yet.
    pub(crate) fn take_recovered_video_packets(&mut self) -> Vec<RecoveredVideoPacket> {
        std::mem::take(&mut self.recovered_video_packets)
    }

    fn unprotect_video_packet_inner(
        &mut self,
        packet: &[u8],
        held_at: Option<u64>,
    ) -> Result<VideoPacketSplit, SrtpReceiveError> {
        let (header, mut payload) = unprotect_srtp_packet_checked(
            &self.recv_keys,
            &mut self.recv_streams,
            self.warp_mi_tag_len,
            packet,
        )?;
        let payload_len = super::rtp::received_payload_len(packet, &payload);
        // What a repair packet protects: the payload before its audio is split off.
        let payload_with_audio = if held_at.is_some() {
            payload.clone()
        } else {
            Vec::new()
        };
        let piggybacked_audio = super::rtp::split_whatsapp_audio_piggyback(packet, &mut payload);
        // Malformed padding on a non-piggybacked packet. The direct path must not hand this
        // packet to the depacketizer at all: an emptied payload carrying the marker bit
        // would complete the buffered access unit without this packet's data, which is
        // not what the marker meant. The held path keeps the authenticated bytes for FEC
        // parity and drops the packet in `reassemble` instead, so both paths agree on
        // the media outcome while only the direct path has no repair step to redo it.
        let invalid_padding =
            piggybacked_audio.is_none() && !super::rtp::strip_rtp_padding(packet, &mut payload);
        // Counted BEFORE the grace check, and for every authenticated packet including the ones that
        // check ignores. Counting only the stream that replaced the retired one would never expire
        // the grace in the case that matters: a peer that sends one packet on a new SSRC and then
        // goes back to the old one delivers nothing but ignored packets, so the window would stay
        // open and its video would be frozen for the rest of the call -- the permanent failure the
        // bound exists to avoid, arrived at from the other side.
        self.packets_since_stream_change = self.packets_since_stream_change.saturating_add(1);
        // Committing to a new stream discards what the previous one left half-assembled. Dropping a
        // partial access unit is the correct trade: the alternative is emitting one spliced from two
        // encoders' fragments, which decodes to garbage rather than to nothing.
        if self.depacketizer_ssrc == Some(header.ssrc) {
            // The stream in possession is still speaking, so whatever run the retired one had built
            // is not a resumption.
            self.retired_ssrc_run = 0;
        } else {
            // A straggler from the stream we just left is not a commitment to it -- see
            // `retired_ssrcs`. Its own access unit was discarded when we switched, so there is
            // nothing it can complete; it is counted as received and otherwise ignored.
            //
            // Past the grace it still is not a commitment on its own: reclaiming on one late packet
            // would make the peer's ACTUAL stream the retired one and freeze its video for a whole
            // new window. Only an uninterrupted run reclaims, which a resumed stream produces in a
            // few packets and a lone latecomer never does.
            //
            // Asked of EVERY stream this one has left, not only the last: with two older streams a
            // straggler from the older one met neither guard and took reassembly on its own. A
            // never-seen SSRC is not a straggler but a genuine stream change, and still commits at
            // once -- that is how streams change at all.
            if self.retired_ssrcs.contains(&header.ssrc) {
                if self.contender_ssrc != Some(header.ssrc) {
                    // A different old stream: it starts its own run rather than inheriting one.
                    self.contender_ssrc = Some(header.ssrc);
                    self.retired_ssrc_run = 0;
                }
                self.retired_ssrc_run = self.retired_ssrc_run.saturating_add(1);
                if self.packets_since_stream_change <= RETIRED_SSRC_GRACE_PACKETS
                    || self.retired_ssrc_run < RETIRED_SSRC_RESUME_PACKETS
                {
                    self.retired_ssrc_ignored = self.retired_ssrc_ignored.saturating_add(1);
                    // Its picture is ignored, but the audio it carries is the peer's current
                    // audio: the audio stream does not change with the video SSRC.
                    return Ok((header, Vec::new(), piggybacked_audio, payload_len));
                }
            }
            if self.depacketizer_ssrc.is_some() {
                self.ssrc_switches = self.ssrc_switches.saturating_add(1);
                if self.depacketizer.holds_partial() {
                    self.ssrc_switch_partial_dropped =
                        self.ssrc_switch_partial_dropped.saturating_add(1);
                }
                self.depacketizer.reset();
                self.inbound_fec.reset();
                self.frame_orientation = None;
            }
            if let Some(left) = self.depacketizer_ssrc {
                self.retired_ssrcs.retain(|ssrc| *ssrc != left);
                if self.retired_ssrcs.len() == RETIRED_SSRC_MEMORY {
                    self.retired_ssrcs.remove(0);
                }
                self.retired_ssrcs.push(left);
            }
            // The stream taking possession is no longer retired, whatever it was before.
            self.retired_ssrcs.retain(|ssrc| *ssrc != header.ssrc);
            self.depacketizer_ssrc = Some(header.ssrc);
            self.packets_since_stream_change = 0;
            self.retired_ssrc_run = 0;
            self.contender_ssrc = None;
        }
        let completed = match held_at {
            None => {
                let mut completed = Vec::new();
                if !invalid_padding {
                    self.depacketize(packet, &header, &payload, &mut completed);
                }
                completed
            }
            Some(now_ms) => {
                // As the sender protected it: the header as it arrived, then the whole decrypted
                // payload, any piggybacked audio included.
                let header_len = rtp_header_byte_length(packet).unwrap_or(RTP_FIXED_HEADER_LEN);
                let mut plain = Vec::with_capacity(header_len + payload.len() + 64);
                plain.extend_from_slice(&packet[..header_len]);
                plain.extend_from_slice(&payload_with_audio);
                let inbound_fec = &mut self.inbound_fec;
                let recovered_packets = &mut self.recovered_video_packets;
                let ready = inbound_fec.arrive_with(
                    now_ms,
                    header.sequence_number,
                    plain,
                    &mut |packet: &[u8]| {
                        push_recovered_video_packet(recovered_packets, packet);
                    },
                );
                self.reassemble(ready)
            }
        };
        Ok((header, completed, piggybacked_audio, payload_len))
    }

    /// Feed plaintext packets the hold released, in order.
    fn reassemble(&mut self, packets: Vec<Released>) -> Vec<TimestampedAccessUnit> {
        let mut completed = Vec::new();
        for Released {
            packet: plain,
            rebuilt,
        } in packets
        {
            let (Some(header), Some(header_len)) =
                (parse_rtp_header(&plain), rtp_header_byte_length(&plain))
            else {
                continue;
            };
            let mut payload = plain[header_len..].to_vec();
            let audio = super::rtp::split_whatsapp_audio_piggyback(&plain, &mut payload);
            if audio.is_none() && !super::rtp::strip_rtp_padding(&plain, &mut payload) {
                continue;
            }
            if rebuilt && let Some(audio) = audio {
                self.recovered_audio.push(audio);
            }
            self.depacketize(&plain, &header, &payload, &mut completed);
        }
        completed
    }

    /// Push one packet's video payload into reassembly; `packet` is read for its header only.
    fn depacketize(
        &mut self,
        packet: &[u8],
        header: &RtpHeader,
        payload: &[u8],
        completed: &mut Vec<TimestampedAccessUnit>,
    ) {
        let first = self.depacketizer.push_with_time_offset(
            header.sequence_number,
            header.timestamp,
            super::rtp::parse_whatsapp_media_time_offset(packet),
            payload,
            header.marker,
        );
        // Keyed by the timestamp the depacketizer hands the picture out with, which is not the RTP
        // timestamp for a picture sharing its predecessor's.
        let previous = self.frame_orientation;
        if let Some(picture) = self.depacketizer.last_packet_timestamp() {
            let rotation = super::rtp::parse_whatsapp_media_frame_info(packet).map(|info| info & 3);
            match self.frame_orientation {
                Some((timestamp, ref mut orientation)) if timestamp == picture => {
                    if rotation.is_some() {
                        *orientation = rotation;
                        self.frame_orientation_explicit = true;
                        self.inherit_frame_orientation = true;
                    }
                }
                Some((timestamp, _)) if (picture.wrapping_sub(timestamp) as i32) <= 0 => {}
                // A peer leaves the extension off some pictures while its camera stays where it
                // was, so a new picture without one keeps the rotation the last one carried.
                // Falling back to the `<video>` stanza there instead made the picture swap
                // between the two sources twice a second.
                held => {
                    self.frame_orientation_explicit = rotation.is_some();
                    let rotation = rotation.or_else(|| {
                        self.inherit_frame_orientation
                            .then_some(held)
                            .flatten()
                            .and_then(|(_, rotation)| rotation)
                    });
                    self.inherit_frame_orientation = true;
                    self.frame_orientation = Some((picture, rotation));
                }
            }
        }
        // Ready AUs are drained after every push, so at most the previous unmarked
        // AU and the current AU complete here. Keep each one's own orientation.
        let mut next = first;
        while let Some((timestamp, au)) = next {
            let orientation = self
                .frame_orientation
                .filter(|(stamp, _)| *stamp == timestamp)
                .or_else(|| previous.filter(|(stamp, _)| *stamp == timestamp))
                .and_then(|(_, orientation)| orientation);
            completed.push((timestamp, au, orientation));
            next = self.depacketizer.pop_ready();
        }
    }
}

#[cfg(test)]
mod replay_stream_tests {
    use super::*;

    // A sequence number only means something inside one stream. With a shared window two
    // interleaved SSRCs each look to the other like a huge jump, and roughly half the packets are
    // rejected as replays -- silently, and only for a peer that happens to use two SSRCs.
    #[test]
    fn interleaved_ssrcs_do_not_reject_each_other() {
        let mut streams = SrtpRecvStreams::default();
        for seq in 0..64u64 {
            for ssrc in [0xAAAA_0001u32, 0xBBBB_0002] {
                let (_, replay) = streams.commit_mut(ssrc).expect("within the cap");
                assert!(
                    replay.accept(seq),
                    "ssrc {ssrc:#x} seq {seq} must be accepted on its own timeline"
                );
            }
        }
    }

    #[test]
    fn a_replay_within_one_stream_is_still_rejected() {
        let mut streams = SrtpRecvStreams::default();
        let (_, replay) = streams.commit_mut(1).expect("first stream");
        assert!(replay.accept(10));
        assert!(!replay.accept(10), "a repeat is a replay");
        assert!(replay.accept(11));
    }

    // Dropping past the cap rather than evicting: eviction would reset a rollover counter a live
    // stream is still using, turning a bounded resource into a correctness bug.
    #[test]
    fn the_stream_table_is_bounded_and_refuses_rather_than_evicting() {
        let mut streams = SrtpRecvStreams::default();
        for ssrc in 0..SRTP_REPLAY_STREAM_CAP as u32 {
            assert!(streams.commit_mut(ssrc).is_some());
        }
        assert!(
            streams.commit_mut(9999).is_none(),
            "past the cap the packet is dropped"
        );
        assert!(
            streams.commit_mut(0).is_some(),
            "an established stream keeps its state"
        );
    }

    // Each stream keeps its own rollover counter, so one stream wrapping cannot move another's.
    #[test]
    fn each_stream_keeps_its_own_rollover_counter() {
        let mut streams = SrtpRecvStreams::default();
        let (roc_a, _) = streams.commit_mut(1).expect("stream a");
        roc_a.commit_roc(0, 0xffff);
        let (roc_a, _) = streams.commit_mut(1).expect("stream a again");
        assert_eq!(roc_a.estimate_roc(0x0001), 1, "stream a wrapped");
        let (roc_b, _) = streams.commit_mut(2).expect("stream b");
        assert_eq!(
            roc_b.estimate_roc(0x0001),
            0,
            "stream b must not inherit another stream's wrap"
        );
    }
}

#[cfg(test)]
mod tests;
