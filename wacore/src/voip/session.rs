//! Call state machine and the media pipeline composition (Opus payload to RTP WARP header to
//! E2E SRTP protect, and the reverse). The byte-level crypto/framing lives in the sibling
//! `wacore::voip` modules; this stitches it together. Pure logic: no socket, clock, or runtime.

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

const SRTP_REPLAY_WINDOW_BITS: u64 = 64;
/// Concurrent inbound RTP streams tracked per pipeline, matching [`SRTCP_REPLAY_STREAM_CAP`].
///
/// One is the norm. A peer that renumbers its SSRC mid-call adds a second, and the bound keeps a
/// peer that renumbers on every packet from growing this without limit.
const SRTP_REPLAY_STREAM_CAP: usize = 16;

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
        // `matches!` before the borrow: taking `&mut self.primary` inside the condition would hold
        // it across the fallthrough and the borrow checker would reject the overflow path below.
        if self.primary.is_none() || matches!(self.primary, Some((known, _, _)) if known == ssrc) {
            let (_, roc, replay) = self.primary.get_or_insert((
                ssrc,
                RecvRocTracker::default(),
                SrtpReplayWindow::default(),
            ));
            return Some((roc, replay));
        }
        if let Some(index) = self
            .overflow
            .iter()
            .position(|(known, _, _)| *known == ssrc)
        {
            let (_, roc, replay) = &mut self.overflow[index];
            return Some((roc, replay));
        }
        // The cap counts every tracked stream, the inline one included.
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
        call_key: &[u8],
        self_lid: &str,
        cname: [u8; WHATSAPP_RTCP_CNAME_LEN],
        config: SrtcpSenderConfig,
    ) -> Option<Self> {
        Some(Self::from_keys(
            derive_srtcp_keys(call_key, &format_e2e_srtp_participant_id(self_lid))?,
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

pub(crate) struct SendRekey {
    rtp: E2eSrtpKeys,
    rtcp: E2eSrtpKeys,
}

/// Borrowed inputs for [`MediaPipeline::new`]. `self_lid`/`peer_lid` are the E2E-SRTP
/// participant JIDs (normalized inside `new`).
#[derive(Clone, Copy)]
pub struct MediaPipelineParams<'a> {
    pub call_key: &'a [u8],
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
        if let Some(call_prefix) = p.call_key.get(..2) {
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
            send_keys: derive_e2e_keys(p.call_key, &format_e2e_srtp_participant_id(p.self_lid))?,
            recv_keys: derive_e2e_keys(p.call_key, &format_e2e_srtp_participant_id(p.peer_lid))?,
            warp_mi_tag_len: p.warp_mi_tag_len,
            rtp: RtpStream::new(p.ssrc, p.samples_per_packet, false),
            send_roc: RocTracker::default(),
            recv_streams: SrtpRecvStreams::default(),
            aux_recv_streams: SrtpRecvStreams::default(),
            video_recv_streams: SrtpRecvStreams::default(),
            srtcp: SrtcpSender::new(p.call_key, p.self_lid, rtcp_cname, sender_config)?,
            audio_clock_anchor: None,
            recv_srtcp_keys: derive_srtcp_keys(
                p.call_key,
                &format_e2e_srtp_participant_id(p.peer_lid),
            )?,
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
    pub fn rekey_recv(&mut self, call_key: &[u8], answering_peer_lid: &str) -> bool {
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
    pub fn rekey_send_from_raw(&mut self, raw_epoch: &[u8], self_lid: &str) -> bool {
        let Some(rekey) = Self::prepare_send_rekey(raw_epoch, self_lid) else {
            return false;
        };
        self.commit_send_rekey(rekey);
        true
    }

    pub(crate) fn prepare_send_rekey(raw_epoch: &[u8], self_lid: &str) -> Option<SendRekey> {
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
    pub fn rekey_recv_from_raw_preserving_roc(&mut self, raw_epoch: &[u8], peer_lid: &str) -> bool {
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
    append_warp_mi_tag_in_place(&send_keys.auth_key, &mut packet, roc, warp_mi_tag_len);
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
        &recv_keys.auth_key,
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
        append_warp_mi_tag_in_place(&keys.auth_key, &mut packet, roc, warp_mi_tag_len);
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
    pub call_key: &'a [u8],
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
        if let Some(call_prefix) = p.call_key.get(..2) {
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
            send_keys: derive_e2e_keys(p.call_key, &format_e2e_srtp_participant_id(p.self_lid))?,
            recv_keys: derive_e2e_keys(p.call_key, &format_e2e_srtp_participant_id(p.peer_lid))?,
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
            srtcp: SrtcpSender::new(p.call_key, p.self_lid, rtcp_cname, sender_config)?,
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
    pub fn rekey_recv(&mut self, call_key: &[u8], answering_peer_lid: &str) -> bool {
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
    pub fn rekey_send_from_raw(&mut self, raw_epoch: &[u8], self_lid: &str) -> bool {
        let Some(rekey) = Self::prepare_send_rekey(raw_epoch, self_lid) else {
            return false;
        };
        self.commit_send_rekey(rekey);
        true
    }

    pub(crate) fn prepare_send_rekey(raw_epoch: &[u8], self_lid: &str) -> Option<SendRekey> {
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
    pub fn rekey_recv_from_raw_preserving_roc(&mut self, raw_epoch: &[u8], peer_lid: &str) -> bool {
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
            &self.send_keys.auth_key,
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
            &self.send_keys.auth_key,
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
mod tests {
    use super::*;
    use crate::voip::e2e_srtp::SRTCP_AUTH_TAG_LEN;
    use crate::voip::warp::WARP_MI_TAG_LEN;
    use wacore_binary::{Jid, Server};

    fn peer() -> Jid {
        Jid::new("222222222222222", Server::Lid)
    }
    fn creator() -> Jid {
        Jid::new("111111111111111", Server::Lid).with_device(1)
    }

    #[test]
    fn outgoing_lifecycle() {
        let mut s = CallSession::new_outgoing("CID", peer(), creator());
        assert_eq!(s.phase(), CallPhase::Idle);
        assert!(s.transition_to(CallPhase::Calling));
        assert!(s.transition_to(CallPhase::Ringing));
        assert!(s.transition_to(CallPhase::Connecting));
        assert!(s.transition_to(CallPhase::Active));
        assert!(s.is_active());
        // Illegal jump is rejected.
        assert!(!s.transition_to(CallPhase::Calling));
        assert!(s.transition_to(CallPhase::Ended));
        assert!(s.is_ended());
        // Nothing advances after Ended.
        assert!(!s.transition_to(CallPhase::Active));
    }

    #[test]
    fn incoming_starts_ringing_and_cannot_call() {
        let mut s = CallSession::new_incoming("CID", peer(), creator());
        assert_eq!(s.phase(), CallPhase::Ringing);
        // Incoming can't go to Calling.
        assert!(!s.transition_to(CallPhase::Calling));
        assert!(s.transition_to(CallPhase::Connecting));
        assert!(s.transition_to(CallPhase::Active));
    }

    #[test]
    fn call_link_waiting_room_advances_to_connecting_but_not_back() {
        let mut session = CallSession::new_outgoing("LINK", peer(), creator());
        assert!(session.transition_to(CallPhase::Calling));
        assert!(session.transition_to(CallPhase::WaitingRoom));
        assert!(session.transition_to(CallPhase::Connecting));
        assert!(!session.transition_to(CallPhase::WaitingRoom));
    }

    #[test]
    fn forward_progress_may_skip_phases_but_not_go_backward() {
        // An accepted outgoing call commonly skips Ringing (Calling -> Connecting) and an immediate
        // accept can reach Active directly. Both are forward progress and must be allowed.
        let mut s = CallSession::new_outgoing("CID", peer(), creator());
        assert!(s.transition_to(CallPhase::Calling));
        assert!(
            s.transition_to(CallPhase::Connecting),
            "Calling->Connecting (ringing skipped) must be allowed"
        );
        assert!(s.transition_to(CallPhase::Active));

        let mut s2 = CallSession::new_outgoing("CID2", peer(), creator());
        assert!(s2.transition_to(CallPhase::Calling));
        assert!(
            s2.transition_to(CallPhase::Active),
            "Calling->Active (immediate accept) must be allowed"
        );

        // Idle still leaves only to Calling (outgoing), and backward moves stay rejected.
        let mut s3 = CallSession::new_outgoing("CID3", peer(), creator());
        assert!(
            !s3.transition_to(CallPhase::Connecting),
            "Idle cannot skip straight to Connecting"
        );
        assert!(s3.transition_to(CallPhase::Calling));
        assert!(s3.transition_to(CallPhase::Active));
        assert!(
            !s3.transition_to(CallPhase::Connecting),
            "no backward Active->Connecting"
        );
        assert!(
            !s3.transition_to(CallPhase::Ringing),
            "no backward Active->Ringing"
        );
    }

    #[test]
    fn media_pipeline_round_trips_composition() {
        // Same LID both directions so the loopback exercises header+crypt+tag stitching. This
        // cannot catch a send/recv direction inversion (the scheme is symmetric between two
        // equally-configured peers); `protect_uses_self_lid_for_send` guards that.
        let call_key: Vec<u8> = (0u8..32).collect();
        let lid = "222222222222222:0@lid";
        let params = MediaPipelineParams {
            call_key: &call_key,
            self_lid: lid,
            peer_lid: lid,
            ssrc: 0x12345678,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        };
        let mut tx = MediaPipeline::new(&params).unwrap();
        let mut rx = MediaPipeline::new(&params).unwrap();

        let opus = vec![0x48u8, 0x11, 0x22, 0x33, 0x44, 0x55];
        let packet = tx.protect_audio(&opus);
        // First packet: seq=1 gives roc=0.
        let (header, payload) = rx.unprotect_audio(&packet).unwrap();
        assert_eq!(header.sequence_number, 1);
        assert_eq!(header.ssrc, 0x12345678);
        assert_eq!(header.payload_type, 120);
        assert_eq!(payload, opus);
    }

    #[test]
    fn protect_uses_self_lid_for_send() {
        // The outbound keystream must be keyed by our *self* LID (the sender's id) so a real
        // WhatsApp peer, which derives its recv keys from our LID, can decrypt us. An inversion
        // back to the peer LID would re-key this body and break interop (was the garbled-audio /
        // reconnect bug). Round-trip tests can't see this; pinning the ciphertext can.
        let call_key: Vec<u8> = (0u8..32).collect();
        let self_lid = "111111111111111:0@lid";
        let peer_lid = "222222222222222:0@lid";
        let ssrc = 0x12345678u32;
        let mut pipe = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid,
            peer_lid,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        let opus = vec![0x10u8, 0x21, 0x32, 0x43];
        let packet = pipe.protect_audio(&opus);

        let without_tag = &packet[..packet.len() - WARP_MI_TAG_LEN];
        let header_len = rtp_header_byte_length(without_tag).unwrap();
        let body = &without_tag[header_len..];
        // First packet is seq=1, roc=0.
        let expect = crypt_payload(
            &derive_e2e_keys(&call_key, self_lid).unwrap(),
            ssrc,
            1,
            0,
            &opus,
        );
        assert_eq!(
            body,
            expect.as_slice(),
            "send must encrypt under the self LID"
        );
        // And NOT under the peer LID (the inverted form).
        let inverted = crypt_payload(
            &derive_e2e_keys(&call_key, peer_lid).unwrap(),
            ssrc,
            1,
            0,
            &opus,
        );
        assert_ne!(body, inverted.as_slice());
    }

    #[test]
    fn recv_uses_peer_lid_for_recv() {
        // The recv keystream must be keyed by the PEER's LID: a real peer encrypts under its own
        // (self) LID, which is our peer LID. A round-trip test can't catch a recv-direction key
        // inversion because the scheme is symmetric; this pins the direction.
        let call_key: Vec<u8> = (0u8..32).collect();
        let self_lid = "111111111111111:0@lid";
        let peer_lid = "222222222222222:0@lid";
        let ssrc = 0x12345678u32;

        // Our recv pipe (keys self=self_lid / peer=peer_lid).
        let mut us = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid,
            peer_lid,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        // The peer's send pipe is OUR mirror: its self LID is our peer LID.
        let mut peer_tx = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: peer_lid,
            peer_lid: self_lid,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();

        let opus = vec![0x48u8, 0x01, 0x02, 0x03, 0x04, 0x05];
        let from_peer = peer_tx.protect_audio(&opus);
        let (_, recovered) = us
            .unprotect_audio(&from_peer)
            .expect("peer packet must decrypt under our recv (peer-LID) keys");
        assert_eq!(recovered, opus, "recv must use the peer-LID keystream");

        // A packet a mis-keyed peer would send under OUR self LID must NOT recover: that proves the
        // recv side is not silently keyed by the self LID.
        let mut self_keyed_tx = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid,
            peer_lid,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        let wrong = self_keyed_tx.protect_audio(&opus);
        let mut us2 = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid,
            peer_lid,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        assert!(
            us2.unprotect_audio(&wrong).is_none(),
            "recv must reject a self-LID-keyed packet (its MI tag fails to authenticate)"
        );
    }

    // The recv keystream is HKDF'd over the FULL peer LID INCLUDING the device suffix, so the caller
    // must key its recv path to the device that ANSWERS, not the base/dialed LID. A multi-device callee
    // whose companion (e.g. `:2`) answers sends under `derive(self=...:2)`; if the caller still keys
    // recv from the base `...:0` (the dialed LID), every inbound frame decrypts to garbage. This is the
    // rust↔rust "choppy audio" root cause (an Android phone answers from `:0`, so it never tripped).
    #[test]
    fn recv_keys_must_match_the_answering_device_lid() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let caller = "111111111111111:0@lid";
        let callee_base = "222222222222222:0@lid";
        let callee_answering = "222222222222222:2@lid"; // the companion that actually answered
        let ssrc = 0x12345678;
        let opus = vec![0x50u8, 0x11, 0x22, 0x33, 0x44, 0x55];

        // The answering companion's send pipe: self = its OWN device LID `:2`.
        let mut answerer_tx = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: callee_answering,
            peer_lid: caller,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        let from_answerer = answerer_tx.protect_audio(&opus);

        // Wrong keying: caller keys recv from the dialed BASE LID `:0`. The frame's
        // MI tag (keyed by the answering device) fails to authenticate, so it's rejected.
        let mut caller_base = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: caller,
            peer_lid: callee_base,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        assert!(
            caller_base.unprotect_audio(&from_answerer).is_none(),
            "base-LID recv keys must reject a companion-device-keyed frame"
        );

        // FIX: caller keys recv from the ANSWERING device LID `:2` -> recovers cleanly.
        let mut caller_fixed = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: caller,
            peer_lid: callee_answering,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        let (_, recovered) = caller_fixed.unprotect_audio(&from_answerer).unwrap();
        assert_eq!(
            recovered, opus,
            "recv keys derived from the answering device LID must recover the frame"
        );
    }

    // The fix: `rekey_recv` switches the caller's recv keys from the base LID to the answering device,
    // so a companion's frames that decrypted to garbage start decrypting cleanly. Also asserts send keys
    // are untouched (the round-trip the OTHER way still works after a rekey).
    #[test]
    fn rekey_recv_recovers_companion_keyed_frame() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let caller = "111111111111111:0@lid";
        let callee_base = "222222222222222:0@lid";
        let callee_answering = "222222222222222:2@lid";
        let ssrc = 0x12345678;
        let opus = vec![0x50u8, 0x11, 0x22, 0x33, 0x44, 0x55];

        // The companion that answers keys its send by its OWN device LID.
        let mut answerer_tx = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: callee_answering,
            peer_lid: caller,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();

        // Caller starts keyed to the dialed BASE LID (the bug state): the companion
        // frame's MI tag doesn't authenticate under the base-LID recv keys -> rejected.
        let mut caller_pipe = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: caller,
            peer_lid: callee_base,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        let frame1 = answerer_tx.protect_audio(&opus);
        assert!(
            caller_pipe.unprotect_audio(&frame1).is_none(),
            "pre-rekey: a companion-keyed frame is rejected"
        );

        // Rekey to the answering device; a subsequent frame now recovers cleanly.
        assert!(caller_pipe.rekey_recv(&call_key, callee_answering));
        let frame2 = answerer_tx.protect_audio(&opus);
        let (_, recovered) = caller_pipe.unprotect_audio(&frame2).unwrap();
        assert_eq!(
            recovered, opus,
            "post-rekey: the companion's frames decrypt"
        );

        // Send keys were not touched: our outbound still round-trips to a peer keyed on us.
        let mut peer_rx = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: callee_answering,
            peer_lid: caller,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        let ours = caller_pipe.protect_audio(&opus);
        let (_, got) = peer_rx.unprotect_audio(&ours).unwrap();
        assert_eq!(got, opus, "rekey_recv must not disturb send keys");
    }

    // An unauthenticated packet (bad WARP MI tag — an on-path relay can't forge it
    // without the SRTP auth key) is rejected and must NOT fold the recv rollover
    // counter, so a following legit frame still decrypts (RFC 3711 §3.3.1).
    #[test]
    fn forged_packet_is_rejected_and_does_not_desync_roc() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let ssrc = 0x0BADF00D;
        let opus = vec![0x50u8, 1, 2, 3, 4, 5, 6, 7];

        let params = |self_lid, peer_lid| MediaPipelineParams {
            call_key: &call_key,
            self_lid,
            peer_lid,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        };
        let mut tx = MediaPipeline::new(&params(a, b)).unwrap();
        let mut rx = MediaPipeline::new(&params(b, a)).unwrap();

        // Legit frame seeds the recv tracker and decrypts cleanly.
        let f0 = tx.protect_audio(&opus);
        assert_eq!(rx.unprotect_audio(&f0).unwrap().1, opus);
        let base_seq = u16::from_be_bytes([f0[2], f0[3]]);

        // Forge a far-AHEAD packet: rewrite the RTP sequence field (bytes 2..4) to a
        // forward jump the pre-fix guess_roc would have folded into s_l. The rewrite
        // also invalidates the MI tag, so authentication rejects the packet.
        let mut forged = tx.protect_audio(&opus);
        forged[2..4].copy_from_slice(&base_seq.wrapping_add(0x4000).to_be_bytes());
        assert!(
            rx.unprotect_audio(&forged).is_none(),
            "an unauthenticated far-ahead packet must be rejected, not fold the ROC"
        );

        // The rejected packet left the recv tracker untouched, so a subsequent legit
        // frame still decrypts. (The exact roc-bump staircase is pinned by
        // e2e_srtp::unauthenticated_staircase_cannot_advance_roc_without_commit.)
        let f2 = tx.protect_audio(&opus);
        assert_eq!(
            rx.unprotect_audio(&f2).unwrap().1,
            opus,
            "recv keystream survives an injected forged packet"
        );
    }

    // A relay-advertised non-4 WARP MI tag length must round-trip: the tag the sender appends and the
    // bytes the receiver strips must agree, or all inbound media silently fails to decode. Threads a
    // configurable length through both pipelines and proves a payload survives at 6 and at the default 4.
    #[test]
    fn rejects_out_of_range_warp_mi_tag_len() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let lid = "222222222222222:0@lid";
        let params = |tag_len| MediaPipelineParams {
            call_key: &call_key,
            self_lid: lid,
            peer_lid: lid,
            ssrc: 0x12345678,
            samples_per_packet: 960,
            warp_mi_tag_len: tag_len,
        };
        // The tag is a prefix of a 20-byte HMAC-SHA1 digest, so a longer one cannot exist and a
        // zero-length one would authenticate every packet. Rejecting both here is what keeps
        // `append_warp_mi_tag_in_place`'s clamp unreachable from a built pipeline.
        assert!(MediaPipeline::new(&params(21)).is_none());
        assert!(MediaPipeline::new(&params(0)).is_none());
        assert!(MediaPipeline::new(&params(WARP_MI_TAG_LEN)).is_some());
        assert!(MediaPipeline::new(&params(20)).is_some());

        // The video pipeline shares the tag helpers, so it has to reject the same range --
        // otherwise the audio guard alone would leave the send-side clamp reachable.
        let video = |tag_len| VideoPipelineParams {
            warp_mi_tag_len: tag_len,
            ..video_params(&call_key, lid, lid)
        };
        assert!(VideoPipeline::new(&video(21)).is_none());
        assert!(VideoPipeline::new(&video(0)).is_none());
        assert!(VideoPipeline::new(&video(WARP_MI_TAG_LEN)).is_some());
        assert!(VideoPipeline::new(&video(20)).is_some());
    }

    // Our video FEC authenticates under the keys the peer reads all our streams with, on its own
    // stream, and what it carries rebuilds a lost video packet exactly as it was protected.
    // The receiving half: a packet lost from a picture is rebuilt from the repair packets that
    // follow it, and the picture comes out exactly as a lossless receiver assembles it.
    #[test]
    fn a_held_receiver_rebuilds_a_lost_packet_from_the_peers_repair() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let me = "111111111111111:0@lid";
        let peer = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
        tx.configure_fec(0x0bad_f00d, VideoFecConfig::default());
        let mut rx_media = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: peer,
            peer_lid: me,
            ssrc: 0x0102_0304,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        let mut lossless = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
        let mut held = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

        let mut packets = tx.protect_video(&video_au(20_000));
        packets.extend(tx.protect_video(&video_au(20_000)));
        let mut expected = Vec::new();
        let mut rebuilt = Vec::new();
        let mut video_seen = 0;
        for (now, packet) in (0u64..).zip(&packets) {
            if packet[1] & 0x7f == RTP_PAYLOAD_TYPE_VIDEO_FEC {
                let (_, payload) = rx_media.unprotect_auxiliary(packet).unwrap();
                rebuilt.extend(held.repair_video(&payload, now).0);
                continue;
            }
            expected.extend(lossless.unprotect_video_packet_split(packet).unwrap().1);
            video_seen += 1;
            if video_seen == 3 {
                continue; // lost on the way
            }
            rebuilt.extend(held.unprotect_video_packet_held(packet, now).unwrap().1);
        }
        assert!(!expected.is_empty());
        assert_eq!(rebuilt, expected);
        let stats = held.take_reassembly_stats().fec;
        assert_eq!(stats.packets_recovered, 1);
        assert_eq!(stats.gaps_skipped, 0);
    }

    // A packet rebuilt behind a second gap is still held for ordered release, but reception
    // statistics need its metadata at reconstruction time. Waiting for release makes the next
    // report count a received packet as lost.
    #[test]
    fn recovered_video_metadata_is_available_before_ordered_release() {
        use crate::voip::fec::encode_fec_payload;
        use crate::voip::rtp::received_payload_len;

        let call_key: Vec<u8> = (0u8..32).collect();
        let me = "111111111111111:0@lid";
        let peer = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
        let mut plain_rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

        let packets = tx.protect_video(&video_au(20_000));
        assert!(packets.len() >= 5, "the AU must span at least five packets");
        let mut plaintexts = Vec::new();
        for packet in &packets {
            let (_, payload) = plain_rx.unprotect_without_picture(packet).unwrap();
            let header_len = rtp_header_byte_length(packet).unwrap();
            let mut plain = packet[..header_len].to_vec();
            plain.extend_from_slice(&payload);
            plaintexts.push(plain);
        }
        let sequence = |index: usize| parse_rtp_header(&packets[index]).unwrap().sequence_number;

        rx.unprotect_video_packet_held(&packets[0], 0).unwrap();
        // Packets 1 and 2 are missing. Packets 3 and 4 wait behind them.
        rx.unprotect_video_packet_held(&packets[3], 10).unwrap();
        rx.unprotect_video_packet_held(&packets[4], 11).unwrap();
        assert!(rx.take_recovered_video_packets().is_empty());

        let repair = encode_fec_payload(&[&plaintexts[2], &plaintexts[3], &plaintexts[4]]).unwrap();
        let completed = rx.repair_video(&repair, 20).0;
        assert!(
            completed.is_empty(),
            "packet 2 waits behind missing packet 1"
        );

        let recovered = rx.take_recovered_video_packets();
        assert_eq!(recovered.len(), 1, "packet 2 counts when it is rebuilt");
        assert_eq!(recovered[0].sequence_number, sequence(2));
        assert_eq!(
            recovered[0].ssrc,
            parse_rtp_header(&plaintexts[2]).unwrap().ssrc
        );
        let header_len = rtp_header_byte_length(&plaintexts[2]).unwrap();
        assert_eq!(
            recovered[0].payload_bytes,
            received_payload_len(&plaintexts[2], &plaintexts[2][header_len..])
        );

        // Packet 1 arriving releases packets 1 to 4. Packet 2 must not count again.
        rx.unprotect_video_packet_held(&packets[1], 30).unwrap();
        assert!(rx.take_recovered_video_packets().is_empty());
        assert_eq!(rx.take_reassembly_stats().fec.packets_recovered, 1);
    }

    // A repair short of two packets waits in pending. The late original that completes its group
    // rebuilds the other missing packet during that arrival, and the rebuilt packet still waits
    // behind packet 1. Its metadata is taken at that reconstruction, not at release.
    #[test]
    fn recovered_video_metadata_is_taken_when_a_late_original_enables_a_pending_repair() {
        use crate::voip::fec::encode_fec_payload;
        use crate::voip::rtp::received_payload_len;

        let call_key: Vec<u8> = (0u8..32).collect();
        let me = "111111111111111:0@lid";
        let peer = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
        let mut plain_rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

        let packets = tx.protect_video(&video_au(30_000));
        assert!(packets.len() >= 6, "the AU must span at least six packets");
        let mut plaintexts = Vec::new();
        for packet in &packets {
            let (_, payload) = plain_rx.unprotect_without_picture(packet).unwrap();
            let header_len = rtp_header_byte_length(packet).unwrap();
            let mut plain = packet[..header_len].to_vec();
            plain.extend_from_slice(&payload);
            plaintexts.push(plain);
        }
        let sequence = |index: usize| parse_rtp_header(&packets[index]).unwrap().sequence_number;

        rx.unprotect_video_packet_held(&packets[0], 0).unwrap();
        // Packets 1, 2 and 5 are missing. Packets 3 and 4 wait behind them.
        rx.unprotect_video_packet_held(&packets[3], 10).unwrap();
        rx.unprotect_video_packet_held(&packets[4], 11).unwrap();

        let repair = encode_fec_payload(&[
            &plaintexts[2],
            &plaintexts[3],
            &plaintexts[4],
            &plaintexts[5],
        ])
        .unwrap();
        assert!(rx.repair_video(&repair, 20).0.is_empty());
        assert!(rx.take_recovered_video_packets().is_empty());

        // Packet 5 arriving enables the pending repair to rebuild packet 2.
        rx.unprotect_video_packet_held(&packets[5], 30).unwrap();

        let recovered = rx.take_recovered_video_packets();
        assert_eq!(recovered.len(), 1, "packet 2 counts when it is rebuilt");
        assert_eq!(recovered[0].sequence_number, sequence(2));
        assert_eq!(
            recovered[0].ssrc,
            parse_rtp_header(&plaintexts[2]).unwrap().ssrc
        );
        let header_len = rtp_header_byte_length(&plaintexts[2]).unwrap();
        assert_eq!(
            recovered[0].payload_bytes,
            received_payload_len(&plaintexts[2], &plaintexts[2][header_len..])
        );

        // Packet 1 arriving releases packets 1 to 5. Packet 2 must not count again.
        rx.unprotect_video_packet_held(&packets[1], 40).unwrap();
        assert!(rx.take_recovered_video_packets().is_empty());
        assert_eq!(rx.take_reassembly_stats().fec.packets_recovered, 1);
    }

    // Packets of a multi-slice picture arrive out of order -- its marker before slices sent
    // ahead of it, and the next picture's first packet before this one's last -- within the hold.
    // The picture still comes out whole, once, and the next one after it: no late slice is
    // discarded as belonging to a picture already completed.
    #[test]
    fn a_held_receiver_keeps_reordered_slices_of_a_multislice_picture() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let me = "111111111111111:0@lid";
        let peer = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
        // Three slices of one P picture, the middle one fragmented, then a one-slice picture.
        let slice = |first_mb: u8, len: usize| {
            let mut nal = vec![0x41, first_mb];
            nal.extend((0..len).map(|i| (i % 251) as u8 | 1));
            nal
        };
        let annex_b = |nals: &[Vec<u8>]| {
            nals.iter()
                .flat_map(|nal| [&[0, 0, 0, 1][..], nal].concat())
                .collect::<Vec<u8>>()
        };
        // `first_mb_in_slice` 0, 1 and 2.
        let picture = annex_b(&[slice(0x80, 300), slice(0x40, 3_000), slice(0x60, 300)]);
        let next = annex_b(&[slice(0x80, 200)]);
        // A picture before them, in order, so the stream is under way.
        let before = annex_b(&[slice(0x80, 100)]);
        let mut completed = Vec::new();
        for packet in tx.protect_video(&before) {
            let (_, aus, _, _) = rx.unprotect_video_packet_held(&packet, 0).unwrap();
            completed.extend(aus.into_iter().map(|(_, au, _)| au));
        }
        let mut packets = tx.protect_video(&picture);
        assert!(packets.len() >= 5, "the middle slice spans FU-A fragments");
        let last = packets.len() - 1;
        packets.extend(tx.protect_video(&next));
        // Marker first, then the rest of the picture backwards, with the next picture's packet
        // ahead of the picture's first.
        let mut order: Vec<usize> = (0..=last).rev().collect();
        order.insert(last, last + 1);
        for (now, index) in (0u64..).zip(order) {
            completed.extend(
                rx.unprotect_video_packet_held(&packets[index], now * 5)
                    .unwrap()
                    .1
                    .into_iter()
                    .map(|(_, au, _)| au),
            );
        }
        assert_eq!(completed, [before, picture, next]);
        let stats = rx.take_reassembly_stats();
        assert_eq!(stats.depacketizer.packets_completed_timestamp, 0);
        assert_eq!(stats.depacketizer.packets_stale_timestamp, 0);
        assert_eq!(stats.fec.gaps_skipped, 0);
    }

    // A received carrier's audio went out when it arrived; a rebuilt one's never did, and is
    // handed over from reassembly instead.
    #[test]
    fn audio_on_a_rebuilt_carrier_is_handed_over() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let mut rx = VideoPipeline::new(&video_params(
            &call_key,
            "222222222222222:0@lid",
            "111111111111111:0@lid",
        ))
        .unwrap();
        use crate::voip::rtp::RTP_PAYLOAD_TYPE_H264;
        let media = [0x41, 1, 2, 3];
        let audio = [0x80, 120, 0, 9, 0, 0, 0, 1, 0, 0, 0, 2, 0xf8, 0xff];
        // 0xdebe with one word: the audio piggyback element, naming where the audio starts.
        let mut carrier = vec![
            0x90,
            RTP_PAYLOAD_TYPE_H264,
            0,
            7,
            0,
            0,
            0x23,
            0x28,
            0,
            0,
            0,
            5,
        ];
        carrier.extend_from_slice(&[0xde, 0xbe, 0, 1, 0x71, 0, media.len() as u8, 0]);
        carrier.extend_from_slice(&media);
        carrier.extend_from_slice(&audio);
        rx.reassemble(vec![Released {
            packet: carrier.clone(),
            rebuilt: false,
        }]);
        assert!(rx.take_recovered_audio().is_empty());
        rx.reassemble(vec![Released {
            packet: carrier,
            rebuilt: true,
        }]);
        assert_eq!(rx.take_recovered_audio(), vec![audio.to_vec()]);
    }

    #[test]
    fn video_fec_authenticates_on_its_own_stream_and_rebuilds_a_lost_packet() {
        use crate::voip::fec::{FecHeader, recover_packet};

        let call_key: Vec<u8> = (0u8..32).collect();
        let me = "111111111111111:0@lid";
        let peer = "222222222222222:0@lid";
        let fec_ssrc = 0x0bad_f00d;
        let mut tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
        tx.configure_fec(fec_ssrc, VideoFecConfig::default());
        assert_eq!(tx.fec_ssrc(), Some(fec_ssrc));
        // The peer's side: its audio pipeline reads our auxiliary streams, its video ours.
        let mut rx_media = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: peer,
            peer_lid: me,
            ssrc: 0x0102_0304,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        let mut rx_video = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

        let packets = tx.protect_video(&video_au(20_000));
        let mut plaintexts = Vec::new();
        let mut repairs = Vec::new();
        for packet in &packets {
            if packet[1] & 0x7f == RTP_PAYLOAD_TYPE_VIDEO_FEC {
                let (header, payload) = rx_media
                    .unprotect_auxiliary(packet)
                    .expect("FEC authenticates under our send keys");
                assert_eq!(header.ssrc, fec_ssrc);
                assert!(header.marker);
                assert_eq!(
                    Some(header.timestamp),
                    plaintexts
                        .last()
                        .map(|p: &Vec<u8>| parse_rtp_header(p).unwrap().timestamp),
                    "the timestamp of the packet it follows"
                );
                assert_eq!(
                    rtp_header_byte_length(packet),
                    Some(28),
                    "the video's header extension, as WhatsApp's FEC carries it"
                );
                repairs.push(payload);
            } else {
                let (_, payload) = rx_video
                    .unprotect_without_picture(packet)
                    .expect("video authenticates");
                let header_len = rtp_header_byte_length(packet).unwrap();
                let mut plain = packet[..header_len].to_vec();
                plain.extend_from_slice(&payload);
                plaintexts.push(plain);
            }
        }
        // A picture too large for one span of sixteen: whole spans, two interleaved groups each,
        // and the rest carried over to the next picture.
        let spans = plaintexts.len() / 16;
        assert!(spans >= 1 && plaintexts.len() % 16 != 0);
        assert_eq!(repairs.len(), 2 * spans);
        let mut protected = std::collections::HashSet::new();
        for (index, repair) in repairs.iter().enumerate() {
            let (header, _) = FecHeader::parse(repair).unwrap();
            assert_eq!(header.protected_ssrc, tx.send_ssrc());
            let members: Vec<u16> = header.protected().collect();
            assert!(
                members
                    .windows(2)
                    .all(|pair| pair[1].wrapping_sub(pair[0]) == 2),
                "an interleaved group's members are two apart"
            );
            let group: Vec<&Vec<u8>> = plaintexts
                .iter()
                .filter(|p| members.contains(&parse_rtp_header(p).unwrap().sequence_number))
                .collect();
            assert_eq!(group.len(), members.len());
            for sequence in &members {
                assert!(protected.insert(*sequence), "{sequence} protected twice");
            }
            // Lose a different packet of each group.
            let lost = index % group.len();
            let received: Vec<&[u8]> = group
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != lost)
                .map(|(_, p)| p.as_slice())
                .collect();
            assert_eq!(
                recover_packet(repair, &received).as_deref(),
                Some(group[lost].as_slice()),
                "group {index}"
            );
        }
        assert_eq!(
            protected.len(),
            16 * spans,
            "every video packet of a closed span is protected once"
        );
    }

    #[test]
    fn non_default_warp_mi_tag_len_round_trips() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let lid = "222222222222222:0@lid";
        let opus = vec![0x48u8, 0x11, 0x22, 0x33, 0x44, 0x55];

        for tag_len in [WARP_MI_TAG_LEN, 6] {
            let params = MediaPipelineParams {
                call_key: &call_key,
                self_lid: lid,
                peer_lid: lid,
                ssrc: 0x12345678,
                samples_per_packet: 960,
                warp_mi_tag_len: tag_len,
            };
            let mut tx = MediaPipeline::new(&params).unwrap();
            let mut rx = MediaPipeline::new(&params).unwrap();
            let packet = tx.protect_audio(&opus);
            let (_, payload) = rx
                .unprotect_audio(&packet)
                .unwrap_or_else(|| panic!("tag_len {tag_len} must round-trip"));
            assert_eq!(payload, opus, "tag_len {tag_len} payload must survive");
        }

        // A mismatched recv tag length strips the wrong byte count and corrupts the payload, which is
        // exactly the failure this config plumbing prevents.
        let base = MediaPipelineParams {
            call_key: &call_key,
            self_lid: lid,
            peer_lid: lid,
            ssrc: 0x12345678,
            samples_per_packet: 960,
            warp_mi_tag_len: 6,
        };
        let mut tx = MediaPipeline::new(&base).unwrap();
        let mut rx = MediaPipeline::new(&MediaPipelineParams {
            warp_mi_tag_len: 4,
            ..base
        })
        .unwrap();
        let packet = tx.protect_audio(&opus);
        let mismatched = rx.unprotect_audio(&packet).map(|(_, p)| p);
        assert_ne!(
            mismatched.as_deref(),
            Some(opus.as_slice()),
            "a recv/send tag-length mismatch must NOT recover the payload"
        );
    }

    #[test]
    fn srtcp_recv_rekeys_to_the_answering_device() {
        use crate::voip::rtcp::build_compact_rtcp_208;

        let call_key: Vec<u8> = (0u8..32).collect();
        let caller = "111111111111111:0@lid";
        let callee_base = "222222222222222:0@lid";
        let callee_answering = "222222222222222:2@lid";
        let params = MediaPipelineParams {
            call_key: &call_key,
            self_lid: caller,
            peer_lid: callee_base,
            ssrc: 0x0102_0304,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        };
        let mut caller_rx = MediaPipeline::new(&params).unwrap();
        let peer_ssrc = 0x1122_3344;
        let plain = build_compact_rtcp_208(peer_ssrc, params.ssrc);
        let peer_keys = derive_srtcp_keys(&call_key, callee_answering).unwrap();
        let protected = protect_srtcp(&peer_keys, peer_ssrc, 0, &plain);

        assert!(caller_rx.unprotect_rtcp(&protected).is_none());
        assert!(caller_rx.rekey_recv(&call_key, callee_answering));
        assert_eq!(
            caller_rx.unprotect_rtcp(&protected).as_deref(),
            Some(plain.as_slice())
        );
    }

    #[test]
    fn group_epoch_rotates_rtp_and_srtcp_without_resetting_stream_counters() {
        let old_epoch = [0x11; 32];
        let new_epoch = [0x22; 32];
        let alice = "100001:1@lid";
        let bob = "200002:2@lid";
        let ssrc = 0x1234_5678;
        let params = |key, self_lid, peer_lid| MediaPipelineParams {
            call_key: key,
            self_lid,
            peer_lid,
            ssrc,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        };
        let mut tx = MediaPipeline::new(&params(&old_epoch, alice, bob)).unwrap();
        let mut rx = MediaPipeline::new(&params(&old_epoch, bob, alice)).unwrap();
        let mut old_rx = MediaPipeline::new(&params(&old_epoch, bob, alice)).unwrap();
        let payload = [0x50, 1, 2, 3, 4, 5, 6, 7];

        let before = tx.protect_audio(&payload);
        let before_header = parse_rtp_header(&before).unwrap();
        assert_eq!(rx.unprotect_audio(&before).unwrap().1, payload);
        assert!(
            rx.unprotect_audio(&before).is_none(),
            "an authenticated RTP packet must be delivered only once"
        );
        let first_rtcp = tx.audio_sender_report(1_000, 1_000, 16_000, None);
        assert!(rx.unprotect_rtcp(&first_rtcp).is_some());
        let first_index = u32::from_be_bytes(
            first_rtcp
                [first_rtcp.len() - SRTCP_AUTH_TAG_LEN - 4..first_rtcp.len() - SRTCP_AUTH_TAG_LEN]
                .try_into()
                .unwrap(),
        ) & 0x7fff_ffff;

        assert!(tx.rekey_send_from_raw(&new_epoch, alice));
        assert!(rx.rekey_recv_from_raw_preserving_roc(&new_epoch, alice));
        let mut reset_sender = MediaPipeline::new(&params(&new_epoch, alice, bob)).unwrap();
        assert!(
            rx.unprotect_audio(&reset_sender.protect_audio(&[0x51; 8]))
                .is_none(),
            "an ordinary epoch rekey must preserve the authenticated RTP replay window"
        );
        let after = tx.protect_audio(&payload);
        let after_header = parse_rtp_header(&after).unwrap();
        assert_eq!(
            after_header.sequence_number,
            before_header.sequence_number.wrapping_add(1)
        );
        assert_eq!(
            after_header.timestamp,
            before_header.timestamp.wrapping_add(960)
        );
        assert_eq!(rx.unprotect_audio(&after).unwrap().1, payload);
        assert!(old_rx.unprotect_audio(&after).is_none());

        let second_rtcp = tx.audio_sender_report(2_000, 2_000, 16_000, None);
        assert!(rx.unprotect_rtcp(&second_rtcp).is_some());
        let second_index = u32::from_be_bytes(
            second_rtcp[second_rtcp.len() - SRTCP_AUTH_TAG_LEN - 4
                ..second_rtcp.len() - SRTCP_AUTH_TAG_LEN]
                .try_into()
                .unwrap(),
        ) & 0x7fff_ffff;
        assert_eq!(second_index, first_index.wrapping_add(1));
    }

    #[test]
    fn srtcp_replay_window_handles_reorder_and_index_wrap() {
        let mut window = SrtcpReplayWindow::default();
        assert!(window.accept(100));
        assert!(window.accept(102));
        assert!(window.accept(101));
        assert!(
            !window.accept(101),
            "a reordered packet is accepted only once"
        );
        assert!(window.accept(40), "the oldest in-window packet is accepted");
        assert!(
            !window.accept(38),
            "packets outside the 64-index window are stale"
        );

        let mut wrapping = SrtcpReplayWindow::default();
        assert!(wrapping.accept(0x7fff_fffe));
        assert!(wrapping.accept(0x7fff_ffff));
        assert!(wrapping.accept(0));
        assert!(wrapping.accept(1));
        assert!(!wrapping.accept(0x7fff_ffff));
    }

    #[test]
    fn srtcp_replay_is_rejected_only_after_authentication() {
        use crate::voip::rtcp::build_compact_rtcp_208;

        let call_key: Vec<u8> = (0u8..32).collect();
        let caller = "111111111111111:0@lid";
        let peer = "222222222222222:0@lid";
        let params = MediaPipelineParams {
            call_key: &call_key,
            self_lid: caller,
            peer_lid: peer,
            ssrc: 0x0102_0304,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        };
        let mut receiver = MediaPipeline::new(&params).unwrap();
        let peer_keys = derive_srtcp_keys(&call_key, peer).unwrap();
        let sender = 0x1122_3344;
        let plain = build_compact_rtcp_208(sender, params.ssrc);
        let packet = |index| protect_srtcp(&peer_keys, sender, index, &plain);

        assert_eq!(
            receiver.unprotect_rtcp(&packet(5)).as_deref(),
            Some(&plain[..])
        );
        assert!(receiver.unprotect_rtcp(&packet(5)).is_none());

        let mut forged = packet(6);
        *forged.last_mut().unwrap() ^= 1;
        assert!(receiver.unprotect_rtcp(&forged).is_none());
        assert_eq!(
            receiver.unprotect_rtcp(&packet(6)).as_deref(),
            Some(&plain[..]),
            "a forged packet must not consume the authenticated index"
        );

        assert_eq!(
            receiver.unprotect_rtcp(&packet(8)).as_deref(),
            Some(&plain[..])
        );
        assert_eq!(
            receiver.unprotect_rtcp(&packet(7)).as_deref(),
            Some(&plain[..])
        );
        assert!(receiver.unprotect_rtcp(&packet(7)).is_none());
        assert_eq!(
            receiver.unprotect_rtcp(&packet(80)).as_deref(),
            Some(&plain[..])
        );
        assert!(receiver.unprotect_rtcp(&packet(10)).is_none());

        let other_sender = 0x5566_7788;
        let other_plain = build_compact_rtcp_208(other_sender, params.ssrc);
        let other = protect_srtcp(&peer_keys, other_sender, 5, &other_plain);
        assert_eq!(
            receiver.unprotect_rtcp(&other).as_deref(),
            Some(&other_plain[..]),
            "replay state is independent per sender SSRC"
        );
    }

    fn video_params<'a>(
        call_key: &'a [u8],
        self_lid: &'a str,
        peer_lid: &'a str,
    ) -> VideoPipelineParams<'a> {
        VideoPipelineParams {
            call_key,
            self_lid,
            peer_lid,
            ssrc: 0x0055_AA33,
            ts_stride: crate::voip::rtp::VIDEO_TS_STRIDE_15FPS,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        }
    }

    /// A synthetic Annex-B AU big enough to force FU-A fragmentation.
    fn video_au(nal_len: usize) -> Vec<u8> {
        let mut au = vec![0, 0, 0, 1, 0x65];
        au.extend((0..nal_len).map(|i| (i % 251) as u8));
        au
    }

    // The report form follows transmission in the interval: silence sends an RR, any video sent
    // sends an SR, and forcing sends an SR even in silence. The reception extension rides both
    // forms at block offsets 24 (bytes) and 44 (rate).
    #[test]
    fn report_form_follows_transmission_in_the_interval() {
        use crate::voip::e2e_srtp::{derive_srtcp_keys, unprotect_srtcp};
        use crate::voip::rtcp::{RTCP_PT_RR, RTCP_PT_SR};

        let key: Vec<u8> = (0..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let own_ssrc = tx.send_ssrc();
        let transport = derive_srtcp_keys(&key, a).unwrap();
        let report = RtcpReceptionReport {
            ssrc: 0x1234_5678,
            fraction_lost: 85,
            cumulative_lost: 1,
            extended_highest_sequence: 23,
            jitter: 0,
            last_sender_report: 0,
            delay_since_last_sender_report: 0,
            bytes_received: 100,
            receive_rate_bps: 9_940,
            session_bwe: 6_789,
        };
        let plain = |tx: &mut VideoPipeline, at: u64| {
            let protected = tx.video_sender_report(at, at, Some(&report));
            unprotect_srtcp(&transport, own_ssrc, &protected).unwrap().0
        };

        let silent = plain(&mut tx, 1_000);
        assert_eq!(silent[1], RTCP_PT_RR, "nothing sent yet");
        assert_eq!(silent.len(), 56 + 32, "RR block plus SDES");
        assert_eq!(silent[12], 85);
        assert_eq!(&silent[32..36], &100u32.to_be_bytes());
        assert_eq!(&silent[52..56], &9_940u32.to_be_bytes());
        tx.finish_video_report_interval();

        let _ = tx.protect_video(&video_au(100));
        let active = plain(&mut tx, 2_500);
        assert_eq!(active[1], RTCP_PT_SR, "video went out in this interval");
        assert_eq!(active.len(), 76 + 32, "SR block plus SDES");
        assert_eq!(&active[52..56], &100u32.to_be_bytes());
        assert_eq!(&active[72..76], &9_940u32.to_be_bytes());
        tx.finish_video_report_interval();

        let silent_again = plain(&mut tx, 4_000);
        assert_eq!(silent_again[1], RTCP_PT_RR, "the SR committed its TX total");
        tx.finish_video_report_interval();

        let mut forced_tx = VideoPipeline::new_with_rtcp_cname_and_config(
            &video_params(&key, a, b),
            [0u8; WHATSAPP_RTCP_CNAME_LEN],
            SrtcpSenderConfig {
                profile_extension: true,
                force_sender_report: true,
            },
        )
        .unwrap();
        let forced = plain(&mut forced_tx, 5_500);
        assert_eq!(
            forced[1], RTCP_PT_SR,
            "forcing overrides the silent interval"
        );
    }

    #[test]
    fn multi_report_form_follows_transmission_in_the_interval() {
        use crate::voip::e2e_srtp::{derive_srtcp_keys, unprotect_srtcp};
        use crate::voip::rtcp::{RTCP_PT_RR, RTCP_PT_SR, summarize_rtcp};

        let key: Vec<u8> = (0..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let own_ssrc = tx.send_ssrc();
        let transport = derive_srtcp_keys(&key, a).unwrap();
        let reports = [
            RtcpReceptionReport {
                ssrc: 0x1234_5678,
                fraction_lost: 85,
                cumulative_lost: 1,
                extended_highest_sequence: 23,
                jitter: 0,
                last_sender_report: 0,
                delay_since_last_sender_report: 0,
                bytes_received: 100,
                receive_rate_bps: 9_940,
                session_bwe: 6_789,
            },
            RtcpReceptionReport {
                ssrc: 0x2345_6789,
                fraction_lost: 0,
                cumulative_lost: 0,
                extended_highest_sequence: 7,
                jitter: 0,
                last_sender_report: 0,
                delay_since_last_sender_report: 0,
                bytes_received: 200,
                receive_rate_bps: 19_880,
                session_bwe: 7_789,
            },
        ];
        let plain = |tx: &mut VideoPipeline, at: u64| {
            let protected = tx.video_sender_report_multi(at, at, &reports);
            unprotect_srtcp(&transport, own_ssrc, &protected).unwrap().0
        };

        let silent = plain(&mut tx, 1_000);
        assert_eq!(silent[1], RTCP_PT_RR, "nothing sent yet");
        assert_eq!(silent[0], 0x92, "video profile bit beside a count of two");
        assert_eq!(silent.len(), 8 + 2 * 32 + 32, "RR blocks plus SDES");
        assert_eq!(
            &silent[32..36],
            &100u32.to_be_bytes(),
            "first block bytes received"
        );
        assert_eq!(
            &silent[36..40],
            &6_789u32.to_be_bytes(),
            "first block session BWE"
        );
        assert_eq!(
            &silent[40..44],
            &0x2345_6789u32.to_be_bytes(),
            "second block SSRC"
        );
        assert_eq!(&silent[64..68], &200u32.to_be_bytes());
        assert_eq!(&silent[68..72], &7_789u32.to_be_bytes());
        let summary = summarize_rtcp(&silent).unwrap();
        assert_eq!(summary.report_blocks.len(), 2);
        assert!(
            summary
                .report_blocks
                .iter()
                .all(|block| block.profile_extension.len() == 8)
        );
        tx.finish_video_report_interval();

        let _ = tx.protect_video(&video_au(100));
        let active = plain(&mut tx, 2_500);
        assert_eq!(active[1], RTCP_PT_SR, "video went out in this interval");
        assert_eq!(active[0], 0x92);
        assert_eq!(active.len(), 28 + 2 * 32 + 32, "SR blocks plus SDES");
        assert_eq!(&active[52..56], &100u32.to_be_bytes());
        assert_eq!(&active[56..60], &6_789u32.to_be_bytes());
        let summary = summarize_rtcp(&active).unwrap();
        assert_eq!(summary.report_blocks.len(), 2);
        tx.finish_video_report_interval();

        let silent_again = plain(&mut tx, 4_000);
        assert_eq!(silent_again[1], RTCP_PT_RR, "the SR committed its TX total");
    }

    fn short_offsets(packets: &[Vec<u8>]) -> Vec<i16> {
        packets
            .iter()
            .map(|packet| {
                parse_rtp_header(packet)
                    .and_then(|header| header.video_extension)
                    .unwrap()
                    .short_offset
            })
            .collect()
    }

    #[test]
    fn captured_video_offsets_measure_to_packetization_then_departure() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();

        let packets = tx.protect_video_captured(&video_au(4000), 1_018, Some(1_000));
        assert!(packets.len() > 1);
        assert!(short_offsets(&packets).iter().all(|&offset| offset == 18));

        // Leaving 40 ms after packetizing: the offset moves on, and the receiver still
        // authenticates the packet and reads the new value.
        let stamped = packets
            .iter()
            .map(|packet| tx.stamp_departure(1_058, packet).unwrap())
            .collect::<Vec<_>>();
        assert!(short_offsets(&stamped).iter().all(|&offset| offset == 58));
        for (original, stamped) in packets.iter().zip(&stamped) {
            assert_eq!(original.len(), stamped.len());
            let header = rx.unprotect_video_packet(stamped).unwrap().0;
            assert_eq!(header.video_extension.unwrap().short_offset, 58);
        }

        // Stamping is from the packet as built, so a stamped packet can be stamped again.
        let again = tx.stamp_departure(1_060, &stamped[0]).unwrap();
        assert_eq!(short_offsets(&[again])[0], 60);
        // Clamped to the field's positive range.
        let late = tx.stamp_departure(1_000 + 40_000, &packets[0]).unwrap();
        assert_eq!(short_offsets(&[late])[0], i16::MAX);
    }

    #[test]
    fn uncaptured_or_foreign_video_is_not_restamped() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let mut other = VideoPipeline::new(&video_params(&[7u8; 32], a, b)).unwrap();

        let plain = tx.protect_video(&video_au(100));
        assert_eq!(short_offsets(&plain), [0]);
        assert_eq!(tx.stamp_departure(5_000, &plain[0]), None);

        // Same SSRC and RTP timestamp as a captured AU of ours, under another key: signing it
        // with ours would forge it.
        let ours = tx.protect_video_captured(&video_au(100), 10, Some(0));
        let _ = other.protect_video(&video_au(100));
        let foreign = other.protect_video(&video_au(100));
        let stream = |packet: &[u8]| parse_rtp_header(packet).map(|h| (h.ssrc, h.timestamp));
        assert_eq!(stream(&foreign[0]), stream(&ours[0]));
        assert!(tx.stamp_departure(20, &ours[0]).is_some());
        assert_eq!(tx.stamp_departure(20, &foreign[0]), None);
        assert_eq!(tx.stamp_departure(20, &[0u8; 8]), None);
    }

    // The repair packets cover each packet's header as it was built, so a packet under FEC keeps
    // its packetization offset: a departure stamp would rebuild a lost packet with a wrong one.
    #[test]
    fn video_under_fec_keeps_its_packetization_offset() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        tx.configure_fec(0x0bad_f00d, VideoFecConfig::default());
        let packets = tx.protect_video_captured(&video_au(4000), 1_018, Some(1_000));
        let media: Vec<_> = packets
            .iter()
            .filter(|packet| parse_rtp_header(packet).is_some_and(|h| h.ssrc == tx.send_ssrc()))
            .cloned()
            .collect();
        assert!(media.len() > 1);
        assert!(short_offsets(&media).iter().all(|&offset| offset == 18));
        assert!(
            media
                .iter()
                .all(|packet| tx.stamp_departure(1_058, packet).is_none())
        );
    }

    // A video Sender Report maps the wall clock to the media clock from the newest picture's
    // capture: 100 ms after a picture taken at 1 000 ms, the clock is 9 000 ticks past its
    // timestamp, however late the picture was packetized.
    #[test]
    fn video_report_timestamp_runs_from_capture() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        assert!(tx.set_video_timestamp(90_000));
        tx.protect_video_captured(&video_au(100), 1_060, Some(1_000));
        assert_eq!(tx.report_timestamp(1_100), 90_000 + 9_000);
        // Without a capture time, from when the picture was packetized.
        assert!(tx.set_video_timestamp(180_000));
        tx.protect_video_captured(&video_au(100), 2_000, None);
        assert_eq!(tx.report_timestamp(2_010), 180_000 + 900);
        // Across the timestamp's wrap.
        let mut wrapping = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        assert!(wrapping.set_video_timestamp(u32::MAX - 99));
        wrapping.protect_video_captured(&video_au(100), 3_000, Some(2_999));
        assert_eq!(wrapping.report_timestamp(3_001), 80);
    }

    // An audio frame's first sample was taken one frame before it was handed over, so the next
    // packet's timestamp stands for the hand-over and the report's clock runs on from it.
    #[test]
    fn audio_report_timestamp_runs_from_the_hand_over() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let lid = "222222222222222:0@lid";
        let mut tx = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: lid,
            peer_lid: lid,
            ssrc: 0x12345678,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        // Nothing sent yet: the stream's own timestamp, as before.
        tx.note_audio_handed_over(500);
        assert_eq!(tx.audio_report_timestamp(1_000, 16_000), 0);
        let _ = tx.protect_audio(&[0x48, 1, 2, 3]);
        tx.note_audio_handed_over(1_000);
        assert_eq!(tx.audio_report_timestamp(1_000, 16_000), 960);
        assert_eq!(tx.audio_report_timestamp(1_030, 16_000), 960 + 480);
        // A hand-over that sent nothing moves no anchor.
        tx.note_audio_handed_over(1_020);
        assert_eq!(tx.audio_report_timestamp(1_030, 16_000), 960 + 480);
        let _ = tx.protect_audio(&[0x48, 1, 2, 3]);
        tx.note_audio_handed_over(1_060);
        assert_eq!(tx.audio_report_timestamp(1_060, 16_000), 1_920);
    }

    #[test]
    fn outbound_rotation_round_trips_on_every_idr_and_delta_fragment() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
        for orientation in [1, 3, 2, 0, 0xff] {
            for (nal, kind) in [(0x65, 0x08), (0x41, 0x00)] {
                let mut au = video_au(3000);
                au[4] = nal;
                let packets = tx.protect_video_oriented(&au, 0, None, orientation);
                assert!(packets.len() > 1);
                let mut pictures = Vec::new();
                for packet in packets {
                    let header = parse_rtp_header(&packet).unwrap();
                    assert_eq!(
                        header.video_extension.unwrap().media_frame_info,
                        kind | (orientation & 3)
                    );
                    pictures.extend(rx.unprotect_video_packet(&packet).unwrap().1);
                }
                assert_eq!(pictures.len(), 1);
                assert_eq!(pictures[0].1, au);
                assert_eq!(pictures[0].2, Some(orientation & 3));
            }
        }
    }

    // A rotated multi-fragment AU loses one media packet on the wire. The
    // sender's repair packets rebuild it, and the picture that comes out is
    // the sender's AU byte for byte, at the sender's timestamp and rotation.
    // The rebuilt packet's own media-frame-info byte is checked too, because
    // the reassembled picture's rotation alone would also pass if a surviving
    // fragment supplied the bits and the rebuilt packet lost its extension.
    // The control receiver gets the same surviving media packets and no
    // repair, and never delivers that AU.
    #[test]
    fn fec_repair_restores_a_rotated_multi_fragment_picture() {
        use crate::voip::rtp::RTP_PAYLOAD_TYPE_H264;
        use crate::voip_control::VideoOrientation;

        let key: Vec<u8> = (0u8..32).collect();
        let me = "111111111111111:0@lid";
        let peer = "222222222222222:0@lid";
        // Signaling 1 stamps rotation 3 on its pictures. Signaling 3 stamps 1.
        for (signaling, nal, kind) in [(1u8, 0x65u8, 0x08u8), (3, 0x41, 0x00)] {
            let rotation = VideoOrientation::from_signaling(signaling)
                .expect("quarter turns in range")
                .frame_rotation();
            let mut tx = VideoPipeline::new(&video_params(&key, me, peer)).unwrap();
            tx.configure_fec(
                0x0bad_f00d,
                VideoFecConfig::builder()
                    .clean_group(2)
                    .lossy_group(2)
                    .clean_interleave(1)
                    .lossy_interleave(1)
                    .build(),
            );
            let mut au = video_au(20_000);
            au[4] = nal;
            let packets = tx.protect_video_oriented(&au, 0, None, rotation);
            let media: Vec<&Vec<u8>> = packets
                .iter()
                .filter(|packet| packet[1] & 0x7f == RTP_PAYLOAD_TYPE_H264)
                .collect();
            assert!(
                media.len() >= 5,
                "the AU must span at least five media packets"
            );
            assert!(
                packets
                    .iter()
                    .any(|packet| packet[1] & 0x7f == RTP_PAYLOAD_TYPE_VIDEO_FEC),
                "the sender must emit repair packets for this AU"
            );
            let timestamp = parse_rtp_header(media[0]).unwrap().timestamp;
            for packet in &media {
                assert_eq!(
                    parse_rtp_header(packet)
                        .unwrap()
                        .video_extension
                        .unwrap()
                        .media_frame_info,
                    kind | rotation,
                    "every fragment carries the IDR/delta bit and the rotation"
                );
            }
            // The third media fragment never arrives.
            let lost = 2usize;
            let lost_sequence = parse_rtp_header(media[lost]).unwrap().sequence_number;

            let mut rx_media = MediaPipeline::new(&MediaPipelineParams {
                call_key: &key,
                self_lid: peer,
                peer_lid: me,
                ssrc: 0x0102_0304,
                samples_per_packet: 960,
                warp_mi_tag_len: WARP_MI_TAG_LEN,
            })
            .unwrap();
            let mut held = VideoPipeline::new(&video_params(&key, peer, me)).unwrap();
            let mut control = VideoPipeline::new(&video_params(&key, peer, me)).unwrap();

            let mut rebuilt = Vec::new();
            let mut control_pictures = Vec::new();
            let mut seen_media = 0usize;
            // The media-frame-info byte of the rebuilt lost packet itself,
            // captured through the same callback `repair_video` counts with.
            let mut rebuilt_lost_info = None;
            for (now, packet) in (0u64..).zip(&packets) {
                if packet[1] & 0x7f == RTP_PAYLOAD_TYPE_VIDEO_FEC {
                    let (_, payload) = rx_media.unprotect_auxiliary(packet).unwrap();
                    let ssrc = held
                        .inbound_ssrc()
                        .expect("the first media packet established the stream");
                    let mut rebuilt_packets: Vec<Vec<u8>> = Vec::new();
                    let ready = held.inbound_fec.repair_with(
                        now,
                        ssrc,
                        &payload,
                        &mut |packet: &[u8]| rebuilt_packets.push(packet.to_vec()),
                    );
                    for packet in &rebuilt_packets {
                        let header = parse_rtp_header(packet).expect("a rebuilt packet parses");
                        if header.sequence_number == lost_sequence {
                            rebuilt_lost_info = Some(
                                header
                                    .video_extension
                                    .expect("the rebuilt packet kept its extension")
                                    .media_frame_info,
                            );
                        }
                    }
                    rebuilt.extend(held.reassemble(ready));
                    continue;
                }
                let index = seen_media;
                seen_media += 1;
                if index == lost {
                    continue;
                }
                rebuilt.extend(held.unprotect_video_packet_held(packet, now).unwrap().1);
                control_pictures
                    .extend(control.unprotect_video_packet_held(packet, now).unwrap().1);
            }
            assert_eq!(
                rebuilt,
                vec![(timestamp, au.clone(), Some(rotation))],
                "repair rebuilds the lost fragment at the sender's timestamp and rotation"
            );
            assert_eq!(
                rebuilt_lost_info,
                Some(kind | rotation),
                "the rebuilt lost packet carries its own IDR/delta bit and rotation"
            );
            assert!(
                control_pictures.is_empty(),
                "without repair the same surviving packets never complete the AU"
            );
            assert_eq!(held.take_reassembly_stats().fec.packets_recovered, 1);
            assert_eq!(control.take_reassembly_stats().fec.packets_recovered, 0);
        }
    }

    #[test]
    fn frame_orientation_survives_camera_changes_and_timestamp_boundaries() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
        let mut previous = None;
        for info in 0..=255u8 {
            let mut header = tx.rtp.next_video_packet(true, info);
            header.marker = info % 2 != 0;
            let packet =
                protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
            let completed = rx.unprotect_video_packet(&packet).unwrap().1;
            let mut expected = Vec::new();
            if let Some((stamp, orientation)) = previous.take() {
                expected.push((stamp, vec![0, 0, 0, 1, 0x65, 0x88], Some(orientation)));
            }
            if header.marker {
                expected.push((
                    header.timestamp,
                    vec![0, 0, 0, 1, 0x65, 0x88],
                    Some(info & 3),
                ));
            } else {
                previous = Some((header.timestamp, info & 3));
            }
            assert_eq!(completed, expected, "info={info:#04x}");
        }

        let mut header = tx.rtp.next_video_packet(true, 3);
        header.video_extension = None;
        let packet = protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
        assert_eq!(
            rx.unprotect_video_packet(&packet).unwrap().1[0].2,
            Some(3),
            "a picture without the extension keeps the rotation the last one carried"
        );
    }

    // A phone held still in landscape leaves the frame-info extension off some pictures. Those
    // keep the rotation the pictures around them carry instead of falling back to the signaling
    // value, which made the remote picture swap between 90 and 270 degrees twice a second.
    #[test]
    fn pictures_without_the_extension_hold_the_last_rotation() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
        let mut send = |info: Option<u8>| {
            let mut header = tx.rtp.next_video_packet(true, info.unwrap_or(0));
            if info.is_none() {
                header.video_extension = None;
            }
            let packet =
                protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
            let completed = rx.unprotect_video_packet(&packet).unwrap().1;
            assert_eq!(completed.len(), 1);
            completed[0].2
        };
        assert_eq!(
            send(None),
            None,
            "nothing to hold before the first extension"
        );
        let rotations: Vec<_> = [Some(3), None, Some(3), None, None, Some(3)]
            .into_iter()
            .map(&mut send)
            .collect();
        assert_eq!(rotations, [Some(3); 6]);
        // A real turn still shows at once, and is what holds from then on.
        assert_eq!(send(Some(0)), Some(0));
        assert_eq!(send(None), Some(0));
    }

    // A picture an iPhone sent on its predecessor's RTP timestamp, told apart by a media time
    // offset one frame interval later: reassembled as its own access unit, with its own rotation.
    #[test]
    fn picture_on_a_shared_timestamp_keeps_its_own_timestamp_and_rotation() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
        let mut send = |info: u8, offset: i16, timestamp: u32| {
            let mut header = tx.rtp.next_video_packet(true, info);
            header.timestamp = timestamp;
            if let Some(extension) = header.video_extension.as_mut() {
                extension.short_offset = offset;
            }
            let packet =
                protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
            rx.unprotect_video_packet(&packet).unwrap().1
        };
        let au = vec![0, 0, 0, 1, 0x65, 0x88];
        assert_eq!(send(1, 12, 9000), vec![(9000, au.clone(), Some(1))]);
        assert_eq!(
            send(2, 79, 9000),
            vec![(9000 + 67 * 90, au.clone(), Some(2))],
            "the second picture is neither discarded nor given the first one's rotation"
        );
        assert_eq!(send(3, 12, 21_000), vec![(21_000, au, Some(3))]);
    }

    #[test]
    fn frame_orientation_preserves_presence_across_fragments_and_rejects_forgery() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
        for (index, (first, last, expected)) in [
            (Some(0), None, Some(0)),
            (None, Some(3), Some(3)),
            (Some(1), Some(1), Some(1)),
            // No extension on either packet: the previous picture's rotation holds.
            (None, None, Some(1)),
        ]
        .into_iter()
        .enumerate()
        {
            let timestamp = index as u32 * 6000;
            for (marker, info) in [(false, first), (true, last)] {
                let mut header = tx.rtp.next_video_packet(marker, info.unwrap_or(0));
                header.timestamp = timestamp;
                if info.is_none() {
                    header.video_extension = None;
                }
                let payload: &[u8] = if marker {
                    &[0x7c, 0x45, 0x99]
                } else {
                    &[0x7c, 0x85, 0x88]
                };
                let packet =
                    protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, payload);
                let held = rx.frame_orientation;
                let mut forged = packet.clone();
                *forged.last_mut().unwrap() ^= 1;
                assert!(rx.unprotect_video_packet(&forged).is_none());
                assert_eq!(
                    rx.frame_orientation, held,
                    "forgery cannot change orientation or fall back"
                );
                let completed = rx.unprotect_video_packet(&packet).unwrap().1;
                if marker {
                    assert_eq!(
                        completed,
                        [(timestamp, vec![0, 0, 0, 1, 0x65, 0x88, 0x99], expected)]
                    );
                } else {
                    assert!(completed.is_empty());
                }
            }
        }
    }

    #[test]
    fn frame_info_only_packets_preserve_authenticated_rotation() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
        for info in 0..=255u8 {
            for marker in [false, true] {
                let mut header = tx.rtp.next_video_packet(marker, info);
                header.video_extension = None;
                header.extension_word = Some(u32::from_be_bytes([0x30, info, 0, 0]));
                let payload: &[u8] = if marker {
                    &[0x7c, 0x45, 0x99]
                } else {
                    &[0x7c, 0x85, 0x88]
                };
                let packet =
                    protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, payload);
                let held = rx.frame_orientation;
                let mut forged = packet.clone();
                forged[17] ^= 3;
                assert!(rx.unprotect_video_packet(&forged).is_none());
                assert_eq!(rx.frame_orientation, held);
                let completed = rx.unprotect_video_packet(&packet).unwrap().1;
                if marker {
                    assert_eq!(
                        completed,
                        [(
                            header.timestamp,
                            vec![0, 0, 0, 1, 0x65, 0x88, 0x99],
                            Some(info & 3)
                        )]
                    );
                } else {
                    assert!(completed.is_empty());
                }
            }
        }
    }

    #[test]
    fn frame_orientation_follows_wrap_reorder_and_stream_resets() {
        let key = [42u8; 32];
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&key, b, a)).unwrap();
        let au = vec![0, 0, 0, 1, 0x65, 0x88];
        for (timestamp, marker, info, expected) in [
            (u32::MAX - 5, false, 1, vec![]),
            (2, false, 3, vec![(u32::MAX - 5, au.clone(), Some(1))]),
            (u32::MAX - 4, true, 2, vec![]),
            (
                3,
                true,
                0,
                vec![(2, au.clone(), Some(3)), (3, au.clone(), Some(0))],
            ),
        ] {
            let mut header = tx.rtp.next_video_packet(marker, info);
            header.timestamp = timestamp;
            let packet =
                protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
            assert_eq!(rx.unprotect_video_packet(&packet).unwrap().1, expected);
        }
        for reset in 0..4 {
            let mut header = tx.rtp.next_video_packet(false, 3);
            let packet =
                protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
            assert!(rx.unprotect_video_packet(&packet).unwrap().1.is_empty());
            match reset {
                0 => rx.reset_reassembly(),
                1 => rx.reset_depacketizer(),
                2 => assert!(rx.rekey_recv(&key, a)),
                _ => header.ssrc ^= 0x100,
            }
            header.sequence_number += 1;
            header.marker = true;
            header.video_extension = None;
            let packet =
                protect_srtp_packet(&tx.send_keys, &header, 0, WARP_MI_TAG_LEN, &[0x65, 0x88]);
            assert_eq!(
                rx.unprotect_video_packet(&packet).unwrap().1,
                [(header.timestamp, au.clone(), None)],
                "reset {reset}"
            );
            tx.rtp.next_video_packet(true, 0);
        }
    }

    #[test]
    fn video_pipeline_round_trips_multi_packet_au() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

        let au = video_au(3000);
        let packets = tx.protect_video(&au);
        assert!(packets.len() >= 4, "3KB AU must fragment into FU-A packets");
        let mut got = None;
        for (i, p) in packets.iter().enumerate() {
            let out = rx.unprotect_video(p);
            if i < packets.len() - 1 {
                assert!(out.is_none(), "AU must only complete on the marker packet");
            } else {
                got = out;
            }
        }
        assert_eq!(got, Some(vec![au]), "AU must reassemble byte-identical");
        assert!(
            rx.unprotect_video(packets.last().unwrap()).is_none(),
            "replaying the marker packet must not redeliver the completed access unit"
        );

        // Second AU keeps flowing (sequencer + ROC state stay consistent).
        let au2 = video_au(100);
        let packets2 = tx.protect_video(&au2);
        assert_eq!(packets2.len(), 1);
        assert_eq!(rx.unprotect_video(&packets2[0]), Some(vec![au2]));
    }

    // The receive table authenticates a renumbered stream on its own rollover counter and replay
    // window, but reassembly is keyed on the RTP timestamp, which restarts with the stream. Without
    // committing the depacketizer to one SSRC at a time, the replacement stream's first frames read
    // as reordered packets of the old one and the video freezes for as long as the peer keeps its
    // new numbering -- which is forever.
    #[test]
    fn video_renumbering_peer_is_reassembled_on_its_own_timeline() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
        let mut renumbered = {
            let mut params = video_params(&call_key, a, b);
            params.ssrc ^= 0x0F0F_0F0F;
            VideoPipeline::new(&params).unwrap()
        };
        let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

        // Three AUs on the original stream carry its clock well past zero.
        for _ in 0..3 {
            let au = video_au(60);
            let packet = tx.protect_video(&au).pop().expect("one packet");
            assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));
        }
        // The replacement stream starts its own clock at zero.
        let au = video_au(60);
        let packet = renumbered.protect_video(&au).pop().expect("one packet");
        assert_eq!(
            rx.unprotect_video(&packet),
            Some(vec![au]),
            "a renumbered stream's first AU must not read as a reordered packet of the old one"
        );
    }

    // A renumbering is not instantaneous: packets from the old SSRC keep arriving while the new
    // stream is already sending. Each straggler used to look like another stream commitment, taking
    // the depacketizer back and discarding the fragments the new stream had assembled -- so the
    // frames spanning the overlap were lost, on a stream whose packets all authenticated.
    #[test]
    fn a_straggler_from_the_retired_stream_does_not_discard_the_new_one() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut old = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
        let mut new = {
            let mut params = video_params(&call_key, a, b);
            params.ssrc ^= 0x0F0F_0F0F;
            VideoPipeline::new(&params).unwrap()
        };
        let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

        // The old stream is established, and has one AU still in flight on the wire.
        let established = video_au(60);
        let packet = old.protect_video(&established).pop().expect("one packet");
        assert_eq!(rx.unprotect_video(&packet), Some(vec![established]));
        let straggler = old
            .protect_video(&video_au(60))
            .pop()
            .expect("the packet still in flight when the peer renumbers");

        // The new stream sends an AU large enough to span several packets.
        let au = video_au(4_000);
        let fragments = new.protect_video(&au);
        assert!(
            fragments.len() > 2,
            "the AU must span packets for the overlap to be observable"
        );

        // Its first fragments arrive, then the straggler, then the rest.
        for fragment in &fragments[..fragments.len() - 1] {
            assert_eq!(rx.unprotect_video(fragment), None, "still assembling");
        }
        assert_eq!(
            rx.unprotect_video(&straggler),
            None,
            "the straggler completes nothing: its own AU went with the stream it belonged to"
        );
        assert_eq!(
            rx.unprotect_video(fragments.last().expect("marker packet")),
            Some(vec![au]),
            "the new stream's access unit must survive the overlap intact"
        );
    }

    // Every way a stream change costs a picture is counted: the switch, the partial access unit it
    // discards, and the stragglers from the stream it left.
    #[test]
    fn reassembly_counts_stream_switches_and_ignored_stragglers() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut old = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
        let mut new = {
            let mut params = video_params(&call_key, a, b);
            params.ssrc ^= 0x0F0F_0F0F;
            VideoPipeline::new(&params).unwrap()
        };
        let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

        // The first stream to arrive is not a switch.
        let au = video_au(60);
        let packet = old.protect_video(&au).pop().expect("one packet");
        assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));
        let first = rx.take_reassembly_stats();
        assert_eq!(first.ssrc_switches, 0);
        assert_eq!(first.depacketizer.access_units_completed, 1);

        // The old stream is part-way through an access unit when the new one takes over.
        let fragments = old.protect_video(&video_au(4_000));
        assert!(fragments.len() > 2);
        assert_eq!(rx.unprotect_video(&fragments[0]), None);
        let au = video_au(60);
        let packet = new.protect_video(&au).pop().expect("one packet");
        assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));
        // The rest of the old access unit arrives late and is ignored.
        for fragment in &fragments[1..] {
            assert_eq!(rx.unprotect_video(fragment), None);
        }

        let stats = rx.take_reassembly_stats();
        assert_eq!(stats.ssrc_switches, 1);
        assert_eq!(stats.ssrc_switch_partial_dropped, 1);
        assert_eq!(
            stats.retired_ssrc_ignored,
            u32::try_from(fragments.len() - 1).unwrap()
        );
        assert_eq!(stats.depacketizer.access_units_completed, 1);
        assert_eq!(
            rx.take_reassembly_stats(),
            VideoReassemblyStats::default(),
            "taking the counters starts them again from zero"
        );

        // A switch with nothing half-assembled discards nothing.
        let au = video_au(60);
        let mut third = {
            let mut params = video_params(&call_key, a, b);
            params.ssrc ^= 0x00FF_00FF;
            VideoPipeline::new(&params).unwrap()
        };
        let packet = third.protect_video(&au).pop().expect("one packet");
        assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));
        let stats = rx.take_reassembly_stats();
        assert_eq!(stats.ssrc_switches, 1);
        assert_eq!(stats.ssrc_switch_partial_dropped, 0);
    }

    // The grace has to end even when nothing but the retired stream arrives. A peer that sends one
    // packet on a new SSRC and then goes back to the old one delivers only ignored packets, so a
    // window counted in packets of the REPLACEMENT stream would never expire and that peer's video
    // would be frozen for the rest of the call -- the permanent failure the bound exists to avoid.
    #[test]
    fn a_stream_that_resumes_past_the_grace_reclaims_reassembly() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut original = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
        let mut replacement = {
            let mut params = video_params(&call_key, a, b);
            params.ssrc ^= 0x0F0F_0F0F;
            VideoPipeline::new(&params).unwrap()
        };
        let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

        let au = video_au(60);
        let packet = original.protect_video(&au).pop().expect("one packet");
        assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));

        // One packet on the replacement SSRC, then the peer goes back to the original stream.
        let au = video_au(60);
        let packet = replacement.protect_video(&au).pop().expect("one packet");
        assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));

        let mut delivered = 0;
        for _ in 0..(RETIRED_SSRC_GRACE_PACKETS + 4) {
            let au = video_au(60);
            let packet = original.protect_video(&au).pop().expect("one packet");
            if rx.unprotect_video(&packet) == Some(vec![au]) {
                delivered += 1;
            }
        }
        assert!(
            delivered >= 3,
            "the resumed stream must take reassembly back rather than stay ignored forever,              got {delivered} of {} delivered",
            RETIRED_SSRC_GRACE_PACKETS + 4
        );
    }

    // Expiring the grace must not turn ONE very late packet into a commitment to its stream. It
    // would make the peer's actual stream the retired one, and that stream is then ignored for a
    // whole fresh window -- a freeze caused by exactly the straggler the grace exists to absorb,
    // arrived at from a third side.
    #[test]
    fn a_lone_straggler_past_the_grace_does_not_take_reassembly_from_the_live_stream() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut original = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
        let mut replacement = {
            let mut params = video_params(&call_key, a, b);
            params.ssrc ^= 0x0F0F_0F0F;
            VideoPipeline::new(&params).unwrap()
        };
        let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

        let au = video_au(60);
        let packet = original.protect_video(&au).pop().expect("one packet");
        assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));

        // The peer renumbers and stays there, well past the grace.
        for _ in 0..(RETIRED_SSRC_GRACE_PACKETS + 4) {
            let au = video_au(60);
            let packet = replacement.protect_video(&au).pop().expect("one packet");
            let _ = rx.unprotect_video(&packet);
        }

        // One very late packet from the retired stream, then the live stream continues.
        let au = video_au(60);
        let straggler = original.protect_video(&au).pop().expect("one packet");
        let _ = rx.unprotect_video(&straggler);

        let mut delivered = 0;
        for _ in 0..8 {
            let au = video_au(60);
            let packet = replacement.protect_video(&au).pop().expect("one packet");
            if rx.unprotect_video(&packet) == Some(vec![au]) {
                delivered += 1;
            }
        }
        assert_eq!(
            delivered, 8,
            "the live stream must keep reassembly; one latecomer is not a resumption"
        );
    }

    // A local downgrade and resume drops possession, which is what the run being built was counted
    // against. Carried across the pause, two stragglers from a stream the peer had already
    // renumbered away from -- one either side of the reset -- completed a single reclaim between
    // them, and the resumed plane went to the stream nobody is sending.
    //
    // The live stream takes it back on its next packet, because the wrongly seated straggler
    // retired nothing on the way in, so this is one discarded access unit rather than a freeze.
    // The window matters anyway: a keyframe request made inside it names the wrong stream, which
    // is the one thing this feature exists to get right.
    #[test]
    fn a_resumed_plane_does_not_complete_a_reclaim_begun_before_it() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut original = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
        let mut replacement = {
            let mut params = video_params(&call_key, a, b);
            params.ssrc ^= 0x0F0F_0F0F;
            VideoPipeline::new(&params).unwrap()
        };
        let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

        let au = video_au(60);
        let packet = original.protect_video(&au).pop().expect("one packet");
        assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));

        // The peer renumbers and stays there, well past the grace.
        for _ in 0..(RETIRED_SSRC_GRACE_PACKETS + 4) {
            let au = video_au(60);
            let packet = replacement.protect_video(&au).pop().expect("one packet");
            let _ = rx.unprotect_video(&packet);
        }

        // Part of a run from the retired stream, one short of reclaiming.
        for _ in 0..(RETIRED_SSRC_RESUME_PACKETS - 1) {
            let au = video_au(60);
            let straggler = original.protect_video(&au).pop().expect("one packet");
            let _ = rx.unprotect_video(&straggler);
        }

        rx.reset_reassembly();

        // One more straggler must not finish what the pause interrupted: seating it would deliver
        // its access unit, which is what taking the plane looks like from here.
        let au = video_au(60);
        let straggler = original.protect_video(&au).pop().expect("one packet");
        assert_eq!(
            rx.unprotect_video(&straggler),
            None,
            "a straggler must not take the resumed plane on a run built before the reset"
        );

        let mut delivered = 0;
        for _ in 0..8 {
            let au = video_au(60);
            let packet = replacement.protect_video(&au).pop().expect("one packet");
            if rx.unprotect_video(&packet) == Some(vec![au]) {
                delivered += 1;
            }
        }
        assert_eq!(
            delivered, 8,
            "the stream the peer is actually sending must take the resumed plane"
        );
    }

    // The guard asked only about the MOST RECENTLY retired SSRC, so a peer that renumbered twice had
    // an older stream that met neither the grace nor the run: one straggler from it took reassembly
    // outright, and the live stream then froze for a whole fresh grace window.
    #[test]
    fn a_straggler_from_an_older_stream_does_not_take_reassembly_either() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut first = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
        let mut second = {
            let mut params = video_params(&call_key, a, b);
            params.ssrc ^= 0x0F0F_0F0F;
            VideoPipeline::new(&params).unwrap()
        };
        let mut third = {
            let mut params = video_params(&call_key, a, b);
            params.ssrc ^= 0x00FF_00FF;
            VideoPipeline::new(&params).unwrap()
        };
        let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

        let au = video_au(60);
        let packet = first.protect_video(&au).pop().expect("one packet");
        assert_eq!(rx.unprotect_video(&packet), Some(vec![au]));

        // Renumber once, then again, so `first` is now two streams back.
        for _ in 0..4 {
            let au = video_au(60);
            let packet = second.protect_video(&au).pop().expect("one packet");
            let _ = rx.unprotect_video(&packet);
        }
        for _ in 0..(RETIRED_SSRC_GRACE_PACKETS + 4) {
            let au = video_au(60);
            let packet = third.protect_video(&au).pop().expect("one packet");
            let _ = rx.unprotect_video(&packet);
        }

        // One very late packet from the OLDEST stream.
        let au = video_au(60);
        let straggler = first.protect_video(&au).pop().expect("one packet");
        let _ = rx.unprotect_video(&straggler);

        let mut delivered = 0;
        for _ in 0..8 {
            let au = video_au(60);
            let packet = third.protect_video(&au).pop().expect("one packet");
            if rx.unprotect_video(&packet) == Some(vec![au]) {
                delivered += 1;
            }
        }
        assert_eq!(
            delivered, 8,
            "an older stream's latecomer is no more a resumption than the last one's"
        );
    }

    #[test]
    fn video_pipeline_rejects_oversized_au_before_packetization() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let mut pipe = VideoPipeline::new(&video_params(
            &call_key,
            "111111111111111:0@lid",
            "222222222222222:0@lid",
        ))
        .unwrap();
        let oversized = vec![0u8; H264_MAX_AU_BYTES + 1];
        assert!(pipe.protect_video(&oversized).is_empty());

        let packet = pipe.protect_video(&video_au(10)).pop().unwrap();
        assert_eq!(parse_rtp_header(&packet).unwrap().sequence_number, 0);
    }

    #[test]
    fn video_pipeline_keeps_parameter_sets_first_on_the_wire() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();
        let au = [
            &[0, 0, 0, 1, 0x69, 0xf0][..],
            &[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f][..],
            &[0, 0, 0, 1, 0x68, 0xce, 0x06, 0xe2][..],
            &[0, 0, 0, 1, 0x65, 1, 2, 3][..],
        ]
        .concat();

        let packets = tx.protect_video(&au);
        let mut received = None;
        for packet in &packets {
            if let Some(frame) = rx.unprotect_video(packet) {
                received = Some(frame);
            }
        }

        let mut received = received.expect("marker packet completes the access unit");
        assert_eq!(received.len(), 1);
        let received = received.remove(0);
        assert_eq!(
            crate::voip::h264::split_annexb(&received)
                .map(crate::voip::h264::nal_unit_type)
                .collect::<Vec<_>>(),
            [7, 8, 5]
        );
    }

    #[test]
    fn video_protect_uses_self_lid_and_video_headers() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let self_lid = "111111111111111:0@lid";
        let peer_lid = "222222222222222:0@lid";
        let mut pipe = VideoPipeline::new(&video_params(&call_key, self_lid, peer_lid)).unwrap();
        let au = video_au(10);
        let packets = pipe.protect_video(&au);
        assert_eq!(packets.len(), 1);
        let packet = &packets[0];
        let without_tag = &packet[..packet.len() - WARP_MI_TAG_LEN];
        let header = parse_rtp_header(without_tag).unwrap();
        assert_eq!(header.payload_type, crate::voip::rtp::RTP_PAYLOAD_TYPE_H264);
        assert!(header.marker, "single-packet AU carries the marker");
        assert_eq!(header.sequence_number, 0, "video seq starts at 0");
        assert_eq!(
            header.video_extension.unwrap().media_frame_info,
            VIDEO_MEDIA_FRAME_INFO_IDR,
            "an IDR AU carries WhatsApp's keyframe bit without rotation"
        );

        // Pin the send keystream to the SELF lid (same inversion guard as audio).
        let header_len = rtp_header_byte_length(without_tag).unwrap();
        let body = &without_tag[header_len..];
        let nal = &au[4..];
        let expect = crypt_payload(
            &derive_e2e_keys(&call_key, self_lid).unwrap(),
            header.ssrc,
            0,
            0,
            nal,
        );
        assert_eq!(body, expect.as_slice(), "video send must key on self LID");
    }

    /// Lock the wire shape Android renders: an IDR AU leaves protect_video as
    /// STAP-A(SPS, PPS) plus slice packets, with PT 97, the keyframe bit on
    /// every fragment, and the marker on the last packet only. Production
    /// preview confirmed Android decodes from the first such IDR with no PLI
    /// storm, after never rendering the old single-NAL parameter sets.
    #[test]
    fn protected_idr_opens_with_stap_a_parameter_sets() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let self_lid = "111111111111111:0@lid";
        let peer_lid = "222222222222222:0@lid";
        let mut pipe = VideoPipeline::new(&video_params(&call_key, self_lid, peer_lid)).unwrap();
        let sps = [0x67, 0x42, 0xc0, 0x1f, 0x08, 0x80];
        let pps = [0x68, 0xce, 0x06, 0xe2];
        let mut au = vec![0, 0, 0, 1];
        au.extend_from_slice(&sps);
        au.extend_from_slice(&[0, 0, 0, 1]);
        au.extend_from_slice(&pps);
        au.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x01, 0x02, 0x03]);
        let packets = pipe.protect_video(&au);
        assert_eq!(packets.len(), 2, "STAP-A plus the IDR slice");

        let keys = derive_e2e_keys(&call_key, self_lid).unwrap();
        let first = &packets[0][..packets[0].len() - WARP_MI_TAG_LEN];
        let header = parse_rtp_header(first).unwrap();
        assert_eq!(header.payload_type, crate::voip::rtp::RTP_PAYLOAD_TYPE_H264);
        assert!(!header.marker, "only the last packet of the AU marks");
        assert_eq!(
            header.video_extension.unwrap().media_frame_info,
            VIDEO_MEDIA_FRAME_INFO_IDR
        );
        let header_len = rtp_header_byte_length(first).unwrap();
        let mut stap = vec![0x78]; // STAP-A, NRI 3: the unit tests pin the const mapping.
        stap.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        stap.extend_from_slice(&sps);
        stap.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        stap.extend_from_slice(&pps);
        let expect = crypt_payload(&keys, header.ssrc, 0, 0, &stap);
        assert_eq!(&first[header_len..], expect.as_slice());

        let last = &packets[1][..packets[1].len() - WARP_MI_TAG_LEN];
        let header = parse_rtp_header(last).unwrap();
        assert_eq!(header.payload_type, crate::voip::rtp::RTP_PAYLOAD_TYPE_H264);
        assert!(header.marker, "the AU closes with the marker");
        assert_eq!(
            header.video_extension.unwrap().media_frame_info,
            VIDEO_MEDIA_FRAME_INFO_IDR
        );
        let header_len = rtp_header_byte_length(last).unwrap();
        let expect = crypt_payload(&keys, header.ssrc, 1, 0, &[0x65, 0x01, 0x02, 0x03]);
        assert_eq!(&last[header_len..], expect.as_slice());
    }

    #[test]
    fn upright_video_frame_info_is_constant_across_every_au_fragment() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let mut pipe = VideoPipeline::new(&video_params(
            &call_key,
            "111111111111111:0@lid",
            "222222222222222:0@lid",
        ))
        .unwrap();

        let idr = video_au(3_000);
        let idr_packets = pipe.protect_video(&idr);
        assert!(idr_packets.len() > 1);
        assert!(idr_packets.iter().all(|packet| {
            parse_rtp_header(packet)
                .and_then(|header| header.video_extension)
                .is_some_and(|extension| extension.media_frame_info == 0x08)
        }));

        let mut delta = vec![0, 0, 0, 1, 0x41];
        delta.extend((0..3_000).map(|i| (i % 251) as u8));
        let delta_packets = pipe.protect_video(&delta);
        assert!(delta_packets.len() > 1);
        assert!(delta_packets.iter().all(|packet| {
            parse_rtp_header(packet)
                .and_then(|header| header.video_extension)
                .is_some_and(|extension| extension.media_frame_info == 0x00)
        }));
    }

    #[test]
    fn video_forged_tag_rejected_and_stream_survives() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let a = "111111111111111:0@lid";
        let b = "222222222222222:0@lid";
        let mut tx = VideoPipeline::new(&video_params(&call_key, a, b)).unwrap();
        let mut rx = VideoPipeline::new(&video_params(&call_key, b, a)).unwrap();

        let au = video_au(50);
        let packets = tx.protect_video(&au);
        let mut forged = packets[0].clone();
        let seq = u16::from_be_bytes([forged[2], forged[3]]);
        forged[2..4].copy_from_slice(&seq.wrapping_add(0x4000).to_be_bytes());
        assert!(
            rx.unprotect_video(&forged).is_none(),
            "tampered video packet must fail authentication"
        );
        assert_eq!(
            rx.unprotect_video(&packets[0]),
            Some(vec![au]),
            "legit packet still decrypts after the forgery"
        );
        // Garbage never panics.
        assert!(rx.unprotect_video(&[]).is_none());
        assert!(rx.unprotect_video(&[0xff; 9]).is_none());
    }

    #[test]
    fn video_rekey_recv_switches_to_answering_device() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let caller = "111111111111111:0@lid";
        let callee_base = "222222222222222:0@lid";
        let callee_answering = "222222222222222:2@lid";

        let mut answerer_tx =
            VideoPipeline::new(&video_params(&call_key, callee_answering, caller)).unwrap();
        let mut caller_rx =
            VideoPipeline::new(&video_params(&call_key, caller, callee_base)).unwrap();

        let au = video_au(60);
        let f1 = answerer_tx.protect_video(&au);
        assert!(
            caller_rx.unprotect_video(&f1[0]).is_none(),
            "base-LID keys must reject the companion's video"
        );
        assert!(caller_rx.rekey_recv(&call_key, callee_answering));
        let f2 = answerer_tx.protect_video(&au);
        assert_eq!(caller_rx.unprotect_video(&f2[0]), Some(vec![au]));
        // Malformed key refuses without clobbering state.
        assert!(!caller_rx.rekey_recv(&[0u8; 4], callee_answering));
    }

    #[test]
    fn video_pipeline_rejects_bad_setup() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let lid = "222222222222222:0@lid";
        let mut p = video_params(&call_key, lid, lid);
        p.warp_mi_tag_len = 0;
        assert!(VideoPipeline::new(&p).is_none());
        p.warp_mi_tag_len = 21;
        assert!(VideoPipeline::new(&p).is_none());
        let mut zero_stride = video_params(&call_key, lid, lid);
        zero_stride.ts_stride = 0;
        assert!(
            VideoPipeline::new(&zero_stride).is_none(),
            "a zero timestamp stride must be rejected"
        );
        let mut short = video_params(&[0u8; 8], lid, lid);
        short.warp_mi_tag_len = WARP_MI_TAG_LEN;
        assert!(
            VideoPipeline::new(&short).is_none(),
            "short callKey must be rejected"
        );
        // Empty AU produces no packets rather than a marker-only ghost.
        let mut ok = VideoPipeline::new(&video_params(&call_key, lid, lid)).unwrap();
        assert!(ok.protect_video(&[]).is_empty());
    }

    #[test]
    fn timed_video_input_preserves_a_capture_gap_in_rtp() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let lid = "222222222222222:0@lid";
        let stride = 6_000;
        let mut pipe = VideoPipeline::new(&VideoPipelineParams {
            call_key: &call_key,
            self_lid: lid,
            peer_lid: lid,
            ssrc: 0x1234_5678,
            ts_stride: stride,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        })
        .unwrap();
        let au = [0, 0, 0, 1, 0x65, 1, 2, 3];
        let first = parse_rtp_header(&pipe.protect_video(&au).pop().unwrap()).unwrap();
        assert_eq!(first.timestamp, 0);

        // The source captured one AU at the missing timestamp. Supplying the next capture clock
        // value keeps the RTP timeline at 3 * stride even though only two AUs reach this pipeline.
        pipe.set_video_timestamp(stride * 3);
        let after_gap = parse_rtp_header(&pipe.protect_video(&au).pop().unwrap()).unwrap();
        assert_eq!(after_gap.timestamp, stride * 3);
    }

    // The esp32 control/crypto plane. An embedded consumer with no UDP, no codec, and no audio
    // drives exactly this much of the call stack over its main WebSocket connection: the signaling
    // state machine plus E2E-SRTP key derivation. It never constructs the media engine and never
    // runs MLow. This pins that surface as pure sync logic (no runtime, no FFI), which is all the
    // esp32-S3 can do today; running the codec there is out of scope.
    #[test]
    fn esp32_control_plane_signaling_and_crypto_without_media() {
        // Signaling: drive an incoming call through its lifecycle.
        let peer = Jid::new("222222222222222", Server::Lid);
        let mut call = CallSession::new_incoming("CID", peer.clone(), peer);
        assert_eq!(call.phase(), CallPhase::Ringing);
        assert!(call.transition_to(CallPhase::Connecting));
        assert!(call.transition_to(CallPhase::Active));
        assert!(call.transition_to(CallPhase::Ended));

        // Crypto: derive the E2E-SRTP keys from the callKey. This is HKDF only (no codec, no FFI),
        // so it is viable on the esp32; building the pipeline does not encode or decode any audio.
        let call_key: Vec<u8> = (0u8..32).collect();
        let pipeline = MediaPipeline::new(&MediaPipelineParams {
            call_key: &call_key,
            self_lid: "111@lid",
            peer_lid: "222@lid",
            ssrc: 0x1234,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        });
        assert!(
            pipeline.is_some(),
            "key derivation must succeed on the control plane"
        );
    }

    fn protect_padded_srtp(
        send_keys: &E2eSrtpKeys,
        header: &RtpHeader,
        roc: u32,
        payload_with_padding: &[u8],
    ) -> Vec<u8> {
        let mut packet = Vec::new();
        encode_rtp_header_into(header, &mut packet);
        packet[0] |= 0x20;
        let payload_start = packet.len();
        packet.extend_from_slice(payload_with_padding);
        crypt_payload_in_place(
            send_keys,
            header.ssrc,
            header.sequence_number,
            roc,
            &mut packet[payload_start..],
        );
        append_warp_mi_tag_in_place(&send_keys.auth_key, &mut packet, roc, WARP_MI_TAG_LEN);
        packet
    }

    #[test]
    fn padded_audio_srtp_strips_rtp_padding_and_rejects_malformed_padding() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let lid = "222222222222222:0@lid";
        let params = MediaPipelineParams {
            call_key: &call_key,
            self_lid: lid,
            peer_lid: lid,
            ssrc: 0x1234_5678,
            samples_per_packet: 960,
            warp_mi_tag_len: WARP_MI_TAG_LEN,
        };
        let tx = MediaPipeline::new(&params).unwrap();
        let mut rx = MediaPipeline::new(&params).unwrap();

        let media = [0x48u8, 0x11, 0x22, 0x33, 0x44];
        let mut padded = media.to_vec();
        padded.extend_from_slice(&[0x00, 0x00, 0x03]);
        let header = |seq: u16| RtpHeader {
            marker: false,
            payload_type: crate::voip_control::audio_format::RTP_PAYLOAD_TYPE_MLOW_SEPARATE,
            sequence_number: seq,
            timestamp: u32::from(seq) * 960,
            ssrc: 0x1234_5678,
            extension_word: None,
            video_extension: None,
        };

        let pkt = protect_padded_srtp(&tx.send_keys, &header(1), 0, &padded);
        let (_, payload) = rx.unprotect_audio(&pkt).unwrap();
        assert_eq!(payload, media);

        // Padding-only packet (count == payload length) yields an empty media payload.
        let keepalive = protect_padded_srtp(&tx.send_keys, &header(2), 0, &[0x00, 0x00, 0x03]);
        let (_, empty) = rx.unprotect_audio(&keepalive).unwrap();
        assert!(empty.is_empty());

        // RFC 3550 §5.1: padding count of 0 or larger than the decrypted payload is invalid.
        let zero_pad = protect_padded_srtp(&tx.send_keys, &header(3), 0, &[0x48, 0x11, 0x00]);
        assert_eq!(
            rx.unprotect_audio_checked(&zero_pad),
            Err(SrtpReceiveError::InvalidPadding)
        );

        let oversized_pad = protect_padded_srtp(&tx.send_keys, &header(4), 0, &[0x48, 0x11, 0x05]);
        assert_eq!(
            rx.unprotect_audio_checked(&oversized_pad),
            Err(SrtpReceiveError::InvalidPadding)
        );
    }

    #[test]
    fn padded_non_piggybacked_video_strips_rtp_padding_in_both_direct_and_held_paths() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let me = "111111111111111:0@lid";
        let peer = "222222222222222:0@lid";
        let tx = VideoPipeline::new(&video_params(&call_key, me, peer)).unwrap();
        let mut direct_rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
        let mut held_rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

        let nal = [0x65u8, 0x88, 0x84, 0x21, 0xaa, 0xbb];
        let mut padded = nal.to_vec();
        padded.extend_from_slice(&[0x00, 0x00, 0x00, 0x04]);
        let header = RtpHeader {
            marker: true,
            payload_type: crate::voip::rtp::RTP_PAYLOAD_TYPE_H264,
            sequence_number: 1,
            timestamp: 90_000,
            ssrc: 0x5566_7788,
            extension_word: None,
            video_extension: None,
        };
        let pkt = protect_padded_srtp(&tx.send_keys, &header, 0, &padded);

        let mut expected_au = vec![0x00, 0x00, 0x00, 0x01];
        expected_au.extend_from_slice(&nal);

        let (_, direct_aus, audio, payload_len) =
            direct_rx.unprotect_video_packet_split(&pkt).unwrap();
        assert_eq!(audio, None);
        assert_eq!(payload_len, nal.len());
        assert_eq!(direct_aus, vec![(90_000, expected_au.clone(), None)]);

        let (_, held_aus, audio, payload_len) =
            held_rx.unprotect_video_packet_held(&pkt, 0).unwrap();
        assert_eq!(audio, None);
        assert_eq!(payload_len, nal.len());
        assert_eq!(held_aus, vec![(90_000, expected_au, None)]);
    }

    // Padded recovery at the post-validation seam the engine drives: plaintext packets
    // (already-received payloads paired with synthetic headers, no protected packet
    // built here) carry valid padding, one is lost, and the repair payload rebuilds
    // it through `repair_video`. The recovered access unit must equal the known
    // original bytes, and only appear once the repair lands.
    #[test]
    fn padded_plaintext_repair_rebuilds_the_lost_packet_byte_for_byte() {
        use crate::voip::fec::encode_fec_payload;

        let call_key: Vec<u8> = (0u8..32).collect();
        let me = "111111111111111:0@lid";
        let peer = "222222222222222:0@lid";
        let mut rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();
        let ssrc = 0x5566_7788u32;
        rx.depacketizer_ssrc = Some(ssrc);

        let au = video_au(6000);
        let mut packetized = PacketizedAu::default();
        packetize_au(&au, &mut packetized);
        assert!(
            packetized.len() >= 5,
            "the AU must span at least five packets"
        );
        let plains: Vec<Vec<u8>> = packetized
            .iter()
            .enumerate()
            .map(|(index, payload)| {
                let mut plain = Vec::new();
                encode_rtp_header_into(
                    &RtpHeader {
                        marker: index + 1 == packetized.len(),
                        payload_type: crate::voip::rtp::RTP_PAYLOAD_TYPE_H264,
                        sequence_number: 100 + index as u16,
                        timestamp: 90_000,
                        ssrc,
                        extension_word: None,
                        video_extension: None,
                    },
                    &mut plain,
                );
                plain.extend_from_slice(payload);
                plain[0] |= 0x20;
                plain.extend_from_slice(&[0x00, 0x00, 0x00, 0x04]);
                plain
            })
            .collect();

        let lost = 1usize;
        let repair = encode_fec_payload(&[
            &plains[lost],
            &plains[lost + 1],
            &plains[lost + 2],
        ])
        .expect("repair over the padded plaintext packets");

        let mut completed = Vec::new();
        for (index, plain) in plains.iter().enumerate() {
            if index == lost {
                continue;
            }
            let released = rx.inbound_fec.arrive(0, 100 + index as u16, plain.clone());
            completed.extend(rx.reassemble(released));
        }
        assert!(
            completed.is_empty(),
            "the lost packet keeps the picture incomplete until the repair arrives"
        );

        let (repaired, accepted) = rx.repair_video(&repair, 1);
        assert!(accepted);
        completed.extend(repaired);
        assert_eq!(completed, vec![(90_000, au, None)]);
    }

    // The held path's guard, exercised directly on generic plaintext payloads
    // in-process: a packet whose padding count is malformed is skipped before
    // depacketization, so its marker does not complete the buffered access unit,
    // and a later valid marker still completes it from the valid packets alone.
    #[test]
    fn reassemble_skips_invalid_padding_without_completing_the_access_unit() {
        let call_key: Vec<u8> = (0u8..32).collect();
        let me = "111111111111111:0@lid";
        let peer = "222222222222222:0@lid";
        let mut rx = VideoPipeline::new(&video_params(&call_key, peer, me)).unwrap();

        let nal1 = [0x65u8, 0x88, 0x11, 0x22];
        let nal2 = [0x65u8, 0x88, 0x33, 0x44];
        // The last byte doubles as the padding count: zero is malformed (RFC 3550 §5.1).
        let invalid_nal = [0x65u8, 0x88, 0x99, 0x00];
        let plain = |sequence_number: u16, marker: bool, payload: &[u8]| -> Vec<u8> {
            let mut packet = Vec::new();
            encode_rtp_header_into(
                &RtpHeader {
                    marker,
                    payload_type: crate::voip::rtp::RTP_PAYLOAD_TYPE_H264,
                    sequence_number,
                    timestamp: 90_000,
                    ssrc: 0x5566_7788,
                    extension_word: None,
                    video_extension: None,
                },
                &mut packet,
            );
            packet[0] |= 0x20;
            packet.extend_from_slice(payload);
            packet
        };
        let padded = |nal: &[u8]| -> Vec<u8> {
            let mut payload = nal.to_vec();
            payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x04]);
            payload
        };
        let released = |packet: Vec<u8>| Released {
            packet,
            rebuilt: false,
        };

        let mut expected_au = vec![0x00, 0x00, 0x00, 0x01];
        expected_au.extend_from_slice(&nal1);
        expected_au.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        expected_au.extend_from_slice(&nal2);

        assert!(rx
            .reassemble(vec![released(plain(100, false, &padded(&nal1)))])
            .is_empty());
        assert!(
            rx.reassemble(vec![released(plain(101, true, &invalid_nal))])
                .is_empty(),
            "the invalid packet's marker must not complete the access unit"
        );
        assert_eq!(
            rx.reassemble(vec![released(plain(102, true, &padded(&nal2)))]),
            vec![(90_000, expected_au, None)]
        );
    }
}
