//! Per-call media counters and the audio-health watchdog.
//!
//! Issue #1105 stayed open for months because every discard on the receive path was silent: a
//! payload type we did not expect, an SRTP tag that did not verify, a codec frame the decoder
//! refused, and a jitter buffer trimming its own head all returned without leaving a trace. A call
//! that carried no audio and a call where nobody spoke produced identical observations.
//!
//! The rule this module exists to enforce: **every `return` that discards a peer's audio increments
//! exactly one named counter.** The setup guards that precede it (no media plane, no PCM state, a
//! call that is not the one this packet belongs to) are deliberately not counted: they fire before
//! a packet is a packet, and counting them would bury the discards that mean something. The counters
//! are per call and die with it, which is why they are not in
//! [`crate::stats::SessionStats`] — that surface describes the WhatsApp session socket, and
//! `agent_docs/observability.md` keeps the two apart deliberately.
//!
//! Everything here is `Copy` and allocation-free. The engine is sans-io and drives one call on one
//! task, so plain `u32` beats atomics; increments saturate rather than wrap so a pathological peer
//! cannot make a counter run backwards.

/// Monotonic milliseconds. The shell supplies it; the engine never reads a clock.
pub type Millis = u64;

/// Sentinel deadline meaning "no timer pending"; the shell waits only on I/O until the next input.
pub const NEVER: Millis = u64::MAX;

/// Counters for one call's media plane, snapshot by value.
///
/// Read through `CallEngine::media_stats()` or `CallHandle::media_stats()`. Fields are additive for
/// the life of the call; a consumer that wants a rate samples twice and subtracts.
///
/// This is the neutral [`MediaStats`](super::MediaStats) under its historical engine name: one
/// definition, so the engine's counters and the seam's cannot drift. [`MediaStatsCell`] publishes it
/// across the task boundary.
pub use super::MediaStats as CallMediaStats;

/// A snapshot of [`CallMediaStats`] the drive loop publishes for a consumer to read.
///
/// The engine keeps plain `u32` because it is sans-io and single-threaded; this is the one place the
/// numbers cross a task boundary. The drive loop republishes whenever a counter moved, which on a
/// live call is most iterations, since `rtp_received` moves on every authenticated packet. That is
/// an uncontended lock at roughly the packet rate; measured, it does not appear in a profile.
#[derive(Default)]
pub struct MediaStatsCell {
    stats: std::sync::Mutex<CallMediaStats>,
    connected: std::sync::Mutex<Option<super::MediaConnectedHook>>,
}

impl std::fmt::Debug for MediaStatsCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaStatsCell")
            .field("stats", &self.snapshot())
            .finish()
    }
}

impl MediaStatsCell {
    /// Overwrite the published snapshot. Called by the drive loop; a poisoned lock is ignored,
    /// since a stale diagnostic must never take a live call down.
    pub fn publish(&self, stats: CallMediaStats) {
        if let Ok(mut slot) = self.stats.lock() {
            *slot = stats;
        }
    }

    /// The most recent snapshot, or zeroes if the lock was poisoned or nothing has published yet.
    #[must_use]
    pub fn snapshot(&self) -> CallMediaStats {
        self.stats.lock().map(|slot| *slot).unwrap_or_default()
    }

    /// Install the backend's generation-scoped lifecycle hook before its driver starts.
    /// The hook is consumed once and must not retain the call registry strongly.
    pub fn on_media_connected(&self, hook: super::MediaConnectedHook) {
        *self.connected.lock().unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    /// Commit accepted media readiness before attempting public event delivery. The driver calls
    /// this once per engine. A false result suppresses the public event for a rejected generation.
    /// Without a hook a standalone engine may publish normally. The hook runs outside the cell
    /// lock so registry teardown cannot deadlock.
    pub fn notify_media_connected(&self) -> bool {
        let hook = self
            .connected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        hook.is_none_or(|hook| hook())
    }
}

/// Why a call is carrying no audio, as far as the engine can tell.
///
/// This is the neutral [`MediaSilenceReason`](super::MediaSilenceReason) under its historical engine
/// name, one definition so the engine and a foreign backend name the same reasons.
pub use super::MediaSilenceReason as AudioSilenceReason;

#[cfg(feature = "voip")]
/// What the watchdog decided on one evaluation.
///
/// Kept separate from `CallEvent` so this module does not depend on the engine's event enum; the
/// engine maps it. That also keeps the watchdog unit-testable without building a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioHealthAlarm {
    /// Audio RTP is arriving and none of it is becoming sound.
    Silent {
        silent_for_ms: Millis,
        rtp_received: u32,
        frames_produced: u32,
        dominant_reason: AudioSilenceReason,
    },
    /// No audio RTP has arrived for long enough that reception has stopped: either none ever
    /// arrived, or the peer's media stopped mid-call. A transport problem, not a codec one, and the
    /// two are split precisely because conflating them is how #1105 stayed open.
    Stalled { silent_for_ms: Millis },
}

#[cfg(feature = "voip")]
/// Evaluation cadence. Fine enough to catch the 2s window promptly, coarse enough that a call with
/// healthy audio pays one comparison per second.
const HEALTH_TICK_MS: Millis = 500;
#[cfg(feature = "voip")]
/// Sliding window over which "packets in, no audio out" is judged.
const SILENT_WINDOW_MS: Millis = 2_000;
#[cfg(feature = "voip")]
/// Packets that must land inside the window before silence is diagnosable; below this it is jitter,
/// not a diagnosis.
///
/// Sized by the SLOWEST cadence the receive path admits, not the common one. A 120 ms stream puts
/// only 16 or 17 packets in the window, so a minimum of 20 could never be met -- and because `poll`
/// rolls the window whenever the count falls short, such a call would stay silent forever without
/// ever producing an alarm. Twelve is 1.44 s of media at 120 ms and 0.72 s at 60 ms: still most of
/// the window in both, and still far above a jitter burst.
const SILENT_WINDOW_MIN_PACKETS: u32 = 12;
#[cfg(feature = "voip")]
/// No audio RTP at all for this long -- since media came up, or since the last packet -- is a
/// stalled reception.
const STALL_AFTER_MS: Millis = 3_000;
#[cfg(feature = "voip")]
/// Re-alarm cadence while the condition persists, so a truncated log still catches it.
const REALARM_MS: Millis = 10_000;

#[cfg(feature = "voip")]
/// Watches one call's audio for "connected but carrying nothing".
#[derive(Debug)]
pub(crate) struct AudioHealthWatch {
    /// When media came up. `NEVER` until then, which disables every rule below.
    started_at: Millis,
    /// Next evaluation deadline, folded into the engine's `poll_timeout`.
    deadline: Millis,
    window_start: Millis,
    window_rtp: u32,
    window_produced: u32,
    /// Authenticated padding-only keepalives inside the current window. Counted in
    /// `window_rtp` on arrival like every audio packet, but recorded here too: they
    /// intentionally carry no media, so they are neither production nor evidence of a
    /// silent peer. Only arrivals beyond these can diagnose silence.
    window_keepalive: u32,
    /// Arrivals since media came up, used only to tell "nothing arrived" from "nothing worked".
    total_arrivals: u32,
    /// When the last audio RTP packet arrived; `NEVER` until one does.
    ///
    /// The stall rule reads THIS rather than `total_arrivals`, because a call that goes deaf
    /// mid-way is the same failure as one that never heard anything and needs the same alarm.
    /// Keyed off "has anything ever arrived", one packet would disarm the rule for the rest of the
    /// call, and the window rule cannot cover the gap -- an empty window is below
    /// `SILENT_WINDOW_MIN_PACKETS`, so it resets without diagnosing anything.
    last_arrival: Millis,
    /// The counters as they stood when the current window opened.
    ///
    /// The alarm describes THIS window, so the reason has to come from what moved inside it. Read
    /// from the running totals instead, one concealed frame early in a call would keep naming the
    /// codec for every later silence, including one whose cause is somewhere else entirely.
    window_stats: CallMediaStats,
    /// Start of the current uninterrupted silence, for a monotonic `silent_for_ms`.
    silent_since: Option<Millis>,
    last_alarm_at: Option<Millis>,
    stall_reported: bool,
}

#[cfg(feature = "voip")]
impl Default for AudioHealthWatch {
    fn default() -> Self {
        Self {
            started_at: NEVER,
            deadline: NEVER,
            window_start: 0,
            window_rtp: 0,
            window_produced: 0,
            window_keepalive: 0,
            total_arrivals: 0,
            last_arrival: NEVER,
            window_stats: CallMediaStats::default(),
            silent_since: None,
            last_alarm_at: None,
            stall_reported: false,
        }
    }
}

#[cfg(feature = "voip")]
impl AudioHealthWatch {
    /// Arm the watchdog. Called when the relay accepts the allocate, which is the first moment
    /// inbound media is even possible.
    pub(crate) fn media_started(&mut self, now: Millis) {
        if self.started_at != NEVER {
            return;
        }
        self.started_at = now;
        self.window_start = now;
        self.deadline = now.saturating_add(HEALTH_TICK_MS);
    }

    /// The next evaluation deadline, or [`NEVER`] while disarmed.
    pub(crate) const fn deadline(&self) -> Millis {
        self.deadline
    }

    /// One audio RTP packet arrived, whether or not it went on to authenticate or decode.
    pub(crate) fn on_rtp(&mut self, now: Millis) {
        self.window_rtp = self.window_rtp.saturating_add(1);
        self.total_arrivals = self.total_arrivals.saturating_add(1);
        self.last_arrival = now;
        // Reception recovered, so a later stall is a new one and worth its own alarm.
        self.stall_reported = false;
    }

    pub(crate) fn on_audio_produced(&mut self) {
        self.window_produced = self.window_produced.saturating_add(1);
    }

    /// One authenticated padding-only keepalive arrived. The caller already counted
    /// the arrival through [`Self::on_rtp`]; this records only that the packet hauled
    /// no media, so production stays at zero while the silence rule discounts it.
    pub(crate) fn on_padding_only_keepalive(&mut self) {
        self.window_keepalive = self.window_keepalive.saturating_add(1);
    }

    /// Evaluate the two rules. Returns at most one alarm per call of this function.
    ///
    /// `stats` is read, never written: the watchdog decides *that* a call is silent, and the
    /// counters explain *why*.
    pub(crate) fn poll(&mut self, now: Millis, stats: &CallMediaStats) -> Option<AudioHealthAlarm> {
        if self.started_at == NEVER || now < self.deadline {
            return None;
        }
        self.deadline = now.saturating_add(HEALTH_TICK_MS);

        // Nothing is ARRIVING: a transport problem, distinct from packets arriving that we cannot
        // turn into sound. `window_rtp` counts arrivals rather than authenticated packets, so a
        // call whose every packet fails its tag falls through to the silence rule below with a full
        // window, which is where it belongs -- `dominant_reason` then names the failing tags.
        //
        // Measured from the last packet, falling back to when media came up. A call that has never
        // heard anything and one that went deaf ten seconds in are the same failure to the person
        // holding the phone, and the window rule below can diagnose neither: an empty window is
        // under `SILENT_WINDOW_MIN_PACKETS`, so it resets rather than alarming.
        let quiet_since = if self.last_arrival == NEVER {
            self.started_at
        } else {
            self.last_arrival
        };
        let elapsed = now.saturating_sub(quiet_since);
        if !self.stall_reported && elapsed >= STALL_AFTER_MS {
            self.stall_reported = true;
            return Some(AudioHealthAlarm::Stalled {
                silent_for_ms: elapsed,
            });
        }
        if self.total_arrivals == 0 {
            return None;
        }

        if now.saturating_sub(self.window_start) < SILENT_WINDOW_MS {
            return None;
        }
        let (rtp, produced, keepalive) =
            (self.window_rtp, self.window_produced, self.window_keepalive);
        // Captured BEFORE the window rolls: the silence being reported started when this window
        // did, not now. Taking it after would make every first alarm claim zero milliseconds of
        // silence despite the two full seconds that authorised it.
        let window_began = self.window_start;
        let window_opened_at = self.window_stats;
        self.window_start = now;
        self.window_rtp = 0;
        self.window_produced = 0;
        self.window_keepalive = 0;
        self.window_stats = *stats;

        // Padding-only keepalives arrived and authenticated, so the peer is speaking on
        // purpose with nothing to say. They are discounted from the arrival count rather
        // than credited as production: a window of real media packets that produced
        // nothing still alarms, a window of keepalives alone does not.
        let media_rtp = rtp.saturating_sub(keepalive);
        if produced > 0 || media_rtp < SILENT_WINDOW_MIN_PACKETS {
            // Audio is flowing, or too little media-carrying audio arrived to judge. Either way
            // the silence, if any, is not established, so the run resets and `silent_for_ms`
            // restarts on the next one.
            self.silent_since = None;
            self.last_alarm_at = None;
            return None;
        }

        let since = *self.silent_since.get_or_insert(window_began);
        let silent_for_ms = now.saturating_sub(since);
        let due = self
            .last_alarm_at
            .is_none_or(|at| now.saturating_sub(at) >= REALARM_MS);
        if !due {
            return None;
        }
        self.last_alarm_at = Some(now);
        // Reason selection reads a local copy of the window delta with keepalives
        // discounted from its reception count, matching the arrival discount above:
        // a failed-tag majority over media arrivals must not be outvoted by benign
        // keepalives in a denominator. Public counters and the alarm's own
        // `rtp_received` keep the unadjusted totals, as before.
        let mut delta = window_delta(stats, &window_opened_at);
        delta.rtp_received = delta.rtp_received.saturating_sub(keepalive);
        Some(AudioHealthAlarm::Silent {
            silent_for_ms,
            rtp_received: rtp,
            frames_produced: produced,
            dominant_reason: dominant_reason(&delta),
        })
    }
}

#[cfg(feature = "voip")]
/// What moved between the start of a window and its end.
///
/// Every field is monotonic, so a saturating subtraction is the whole story. Taking the delta is
/// what keeps the alarm about the silence being reported rather than about anything that went wrong
/// earlier in the same call and has since recovered.
fn window_delta(now: &CallMediaStats, then: &CallMediaStats) -> CallMediaStats {
    CallMediaStats {
        rtp_received: now.rtp_received.saturating_sub(then.rtp_received),
        rtp_payload_type_unexpected: now
            .rtp_payload_type_unexpected
            .saturating_sub(then.rtp_payload_type_unexpected),
        srtp_unprotect_failed: now
            .srtp_unprotect_failed
            .saturating_sub(then.srtp_unprotect_failed),
        sframe_decrypt_failed: now
            .sframe_decrypt_failed
            .saturating_sub(then.sframe_decrypt_failed),
        audio_frames_decoded: now
            .audio_frames_decoded
            .saturating_sub(then.audio_frames_decoded),
        audio_frames_delivered: now
            .audio_frames_delivered
            .saturating_sub(then.audio_frames_delivered),
        audio_frames_concealed: now
            .audio_frames_concealed
            .saturating_sub(then.audio_frames_concealed),
        mlow_off_point_dropped: now
            .mlow_off_point_dropped
            .saturating_sub(then.mlow_off_point_dropped),
        mlow_inactive_or_sid: now
            .mlow_inactive_or_sid
            .saturating_sub(then.mlow_inactive_or_sid),
        foreign_frames_decoded: now
            .foreign_frames_decoded
            .saturating_sub(then.foreign_frames_decoded),
        audio_frames_without_decoder: now
            .audio_frames_without_decoder
            .saturating_sub(then.audio_frames_without_decoder),
        outbound_frames_without_encoder: now
            .outbound_frames_without_encoder
            .saturating_sub(then.outbound_frames_without_encoder),
        #[cfg(feature = "voip-neteq")]
        neteq_pulls: now.neteq_pulls.saturating_sub(then.neteq_pulls),
        #[cfg(feature = "voip-neteq")]
        neteq_errors: now.neteq_errors.saturating_sub(then.neteq_errors),
        #[cfg(feature = "voip-neteq")]
        neteq_resets: now.neteq_resets.saturating_sub(then.neteq_resets),
        #[cfg(feature = "voip-neteq")]
        neteq_concealed_samples: now
            .neteq_concealed_samples
            .saturating_sub(then.neteq_concealed_samples),
        #[cfg(feature = "voip-neteq")]
        neteq_accelerated_samples: now
            .neteq_accelerated_samples
            .saturating_sub(then.neteq_accelerated_samples),
        #[cfg(feature = "voip-neteq")]
        neteq_expanded_samples: now
            .neteq_expanded_samples
            .saturating_sub(then.neteq_expanded_samples),
        #[cfg(feature = "voip-neteq")]
        neteq_discarded_packets: now
            .neteq_discarded_packets
            .saturating_sub(then.neteq_discarded_packets),
        #[cfg(feature = "voip-neteq")]
        neteq_target_ms: now.neteq_target_ms,
        #[cfg(feature = "voip-neteq")]
        neteq_buffer_ms: now.neteq_buffer_ms,
        playout_trimmed_samples: now
            .playout_trimmed_samples
            .saturating_sub(then.playout_trimmed_samples),
        inbound_pipe_dropped: now
            .inbound_pipe_dropped
            .saturating_sub(then.inbound_pipe_dropped),
        audio_sink_dropped: now
            .audio_sink_dropped
            .saturating_sub(then.audio_sink_dropped),
        video_sink_dropped: now
            .video_sink_dropped
            .saturating_sub(then.video_sink_dropped),
        peer_keyframe_requests: now
            .peer_keyframe_requests
            .saturating_sub(then.peer_keyframe_requests),
        relay_packet_unclassified: now
            .relay_packet_unclassified
            .saturating_sub(then.relay_packet_unclassified),
        forwarding_envelope_rejected: now
            .forwarding_envelope_rejected
            .saturating_sub(then.forwarding_envelope_rejected),
        // NOT a delta: the flap limit is a property of the whole call, and a probe that has latched
        // stays latched. Resetting it per window would let a thrashing call look settled.
        codec_switches: now.codec_switches,
        video_rtp_received: now
            .video_rtp_received
            .saturating_sub(then.video_rtp_received),
        video_srtp_unprotect_failed: now
            .video_srtp_unprotect_failed
            .saturating_sub(then.video_srtp_unprotect_failed),
        piggybacked_audio_received: now
            .piggybacked_audio_received
            .saturating_sub(then.piggybacked_audio_received),
        auxiliary_rtp_authenticated: now
            .auxiliary_rtp_authenticated
            .saturating_sub(then.auxiliary_rtp_authenticated),
        // NOT a delta either: it names a type, it does not count one.
        last_unexpected_payload_type: now.last_unexpected_payload_type,
        video_rtp_lost: now.video_rtp_lost.saturating_sub(then.video_rtp_lost),
        video_nack_requested: now
            .video_nack_requested
            .saturating_sub(then.video_nack_requested),
        video_retransmitted: now
            .video_retransmitted
            .saturating_sub(then.video_retransmitted),
        video_access_units_completed: now
            .video_access_units_completed
            .saturating_sub(then.video_access_units_completed),
        video_access_units_without_marker: now
            .video_access_units_without_marker
            .saturating_sub(then.video_access_units_without_marker),
        video_access_units_empty: now
            .video_access_units_empty
            .saturating_sub(then.video_access_units_empty),
        video_access_units_evicted: now
            .video_access_units_evicted
            .saturating_sub(then.video_access_units_evicted),
        video_rtp_stale_timestamp: now
            .video_rtp_stale_timestamp
            .saturating_sub(then.video_rtp_stale_timestamp),
        video_rtp_completed_timestamp: now
            .video_rtp_completed_timestamp
            .saturating_sub(then.video_rtp_completed_timestamp),
        video_access_units_shared_timestamp: now
            .video_access_units_shared_timestamp
            .saturating_sub(then.video_access_units_shared_timestamp),
        video_fu_dropped_sequence_gap: now
            .video_fu_dropped_sequence_gap
            .saturating_sub(then.video_fu_dropped_sequence_gap),
        video_fu_dropped_timestamp_boundary: now
            .video_fu_dropped_timestamp_boundary
            .saturating_sub(then.video_fu_dropped_timestamp_boundary),
        video_fu_dropped_unterminated: now
            .video_fu_dropped_unterminated
            .saturating_sub(then.video_fu_dropped_unterminated),
        video_fu_orphan_fragments: now
            .video_fu_orphan_fragments
            .saturating_sub(then.video_fu_orphan_fragments),
        video_nal_oversize_dropped: now
            .video_nal_oversize_dropped
            .saturating_sub(then.video_nal_oversize_dropped),
        video_payload_unusable: now
            .video_payload_unusable
            .saturating_sub(then.video_payload_unusable),
        video_ssrc_switches: now
            .video_ssrc_switches
            .saturating_sub(then.video_ssrc_switches),
        video_ssrc_switch_partial_dropped: now
            .video_ssrc_switch_partial_dropped
            .saturating_sub(then.video_ssrc_switch_partial_dropped),
        video_retired_ssrc_ignored: now
            .video_retired_ssrc_ignored
            .saturating_sub(then.video_retired_ssrc_ignored),
        video_fec_repairs_received: now
            .video_fec_repairs_received
            .saturating_sub(then.video_fec_repairs_received),
        video_fec_recovered: now
            .video_fec_recovered
            .saturating_sub(then.video_fec_recovered),
        video_fec_recovered_bytes: now
            .video_fec_recovered_bytes
            .saturating_sub(then.video_fec_recovered_bytes),
        video_fec_parity_matched: now
            .video_fec_parity_matched
            .saturating_sub(then.video_fec_parity_matched),
        video_fec_parity_mismatched: now
            .video_fec_parity_mismatched
            .saturating_sub(then.video_fec_parity_mismatched),
        video_fec_insufficient: now
            .video_fec_insufficient
            .saturating_sub(then.video_fec_insufficient),
        video_fec_late: now.video_fec_late.saturating_sub(then.video_fec_late),
        video_fec_rejected: now
            .video_fec_rejected
            .saturating_sub(then.video_fec_rejected),
        video_gaps_skipped: now
            .video_gaps_skipped
            .saturating_sub(then.video_gaps_skipped),
        video_packets_skipped: now
            .video_packets_skipped
            .saturating_sub(then.video_packets_skipped),
        video_packets_late: now
            .video_packets_late
            .saturating_sub(then.video_packets_late),
        video_fec_sent: now.video_fec_sent.saturating_sub(then.video_fec_sent),
        video_fec_bytes_sent: now
            .video_fec_bytes_sent
            .saturating_sub(then.video_fec_bytes_sent),
        video_reports_sent: now
            .video_reports_sent
            .saturating_sub(then.video_reports_sent),
        // NOT deltas: these are the values carried by the latest report, not counters.
        last_video_report_fraction_lost: now.last_video_report_fraction_lost,
        last_video_report_bytes_received: now.last_video_report_bytes_received,
        last_video_report_receive_rate_bps: now.last_video_report_receive_rate_bps,
    }
}

#[cfg(feature = "voip")]
/// Pick the most specific explanation the counters support.
///
/// Order matters and is not by magnitude: a build with no decoder explains everything downstream of
/// it, and a failing tag explains a frame count of zero far better than "the codec refused it".
fn dominant_reason(stats: &CallMediaStats) -> AudioSilenceReason {
    // First because it explains everything downstream of it and is the only one a consumer can fix,
    // by building with a decoder for the codec the peer negotiated.
    if stats.audio_frames_without_decoder > 0 {
        return AudioSilenceReason::NoDecoderForNegotiatedCodec;
    }
    // Dominance, not unanimity, which is what this function is named for. Requiring every packet in
    // the window to fail meant one that authenticated -- and was then concealed like any other
    // undecodable frame -- handed the blame to the codec, for a window whose real problem is tags.
    // A minority of failed tags on an otherwise healthy call still does not rename the reason.
    if stats.srtp_unprotect_failed > stats.rtp_received {
        return AudioSilenceReason::AuthenticationFailing;
    }
    // SRTP authenticating and SFrame not is still an authentication failure, and the counter names
    // it exactly. It needs its own condition because the one above cannot fire for it: SRTP
    // succeeded, so `rtp_received` is not zero. Ahead of the codec reasons because the ciphertext is
    // handed to the codec and shows up there as concealment -- the symptom, reported by the layer
    // that did nothing wrong.
    if stats.sframe_decrypt_failed > 0 {
        return AudioSilenceReason::AuthenticationFailing;
    }
    // Dominance here too, for the reason the SRTP branch above gives: one packet that authenticated
    // and was then concealed must not hand a window of profile mismatches to the codec.
    if stats.rtp_payload_type_unexpected > stats.rtp_received {
        return AudioSilenceReason::UnexpectedPayloadType;
    }
    if stats.codec_switches >= CODEC_FLAP_LIMIT {
        return AudioSilenceReason::CodecFlapping;
    }
    if stats.mlow_off_point_dropped > 0 || stats.audio_frames_concealed > 0 {
        return AudioSilenceReason::CodecRejectingFrames;
    }
    AudioSilenceReason::Unknown
}

#[cfg(feature = "voip")]
/// Switches past this in one call mean the evidence is contradicting itself; the probe latches and
/// the watchdog says so rather than letting the codec thrash for the whole call.
pub(crate) const CODEC_FLAP_LIMIT: u16 = 4;

#[cfg(all(test, feature = "voip"))]
mod tests {
    use super::*;

    fn armed(now: Millis) -> AudioHealthWatch {
        let mut watch = AudioHealthWatch::default();
        watch.media_started(now);
        watch
    }

    #[test]
    fn a_disarmed_watch_never_alarms() {
        let mut watch = AudioHealthWatch::default();
        assert_eq!(watch.deadline(), NEVER);
        assert_eq!(watch.poll(1_000_000, &CallMediaStats::default()), None);
    }

    #[test]
    fn no_rtp_at_all_stalls_once() {
        let mut watch = armed(0);
        let stats = CallMediaStats::default();
        assert_eq!(watch.poll(1_000, &stats), None, "under the stall deadline");
        let alarm = watch.poll(3_500, &stats).expect("stalled");
        assert!(matches!(
            alarm,
            AudioHealthAlarm::Stalled {
                silent_for_ms: 3_500
            }
        ));
        // A stalled call does not become more stalled; the consumer has the timestamp already.
        assert_eq!(watch.poll(9_000, &stats), None, "reported exactly once");
    }

    // A call that goes deaf mid-way is the same failure as one that never heard anything, and used
    // to be the one silence nothing could report: the stall rule was disarmed by the first packet
    // ever received, and the window rule resets on an empty window instead of alarming.
    #[test]
    fn reception_that_stops_mid_call_stalls_too() {
        let mut watch = armed(0);
        let mut stats = CallMediaStats::default();
        // Two seconds of a healthy call, audio coming out.
        for _ in 0..40 {
            watch.on_rtp(2_000);
            watch.on_audio_produced();
            stats.rtp_received += 1;
            stats.audio_frames_decoded += 1;
        }
        assert_eq!(watch.poll(2_100, &stats), None, "healthy");
        // The peer's media stops. Nothing arrives from here on.
        assert_eq!(watch.poll(4_500, &stats), None, "under the stall threshold");
        let alarm = watch.poll(5_200, &stats).expect("reception stalled");
        let AudioHealthAlarm::Stalled { silent_for_ms } = alarm else {
            panic!("expected Stalled, got {alarm:?}");
        };
        assert_eq!(
            silent_for_ms, 3_200,
            "measured from the last packet, not from when media came up"
        );
        assert_eq!(watch.poll(6_000, &stats), None, "reported once per stall");
        // Reception recovers and stops again: a second stall is a new fact, not a repeat.
        for _ in 0..40 {
            watch.on_rtp(7_000);
            watch.on_audio_produced();
            stats.rtp_received += 1;
            stats.audio_frames_decoded += 1;
        }
        assert_eq!(watch.poll(7_100, &stats), None, "recovered");
        assert!(
            matches!(
                watch.poll(10_500, &stats),
                Some(AudioHealthAlarm::Stalled { .. })
            ),
            "a stall after a recovery is its own alarm"
        );
    }

    #[test]
    fn packets_arriving_with_no_audio_out_alarms_and_repeats_on_cadence() {
        let mut watch = armed(0);
        let mut stats = CallMediaStats::default();
        let feed =
            |watch: &mut AudioHealthWatch, stats: &mut CallMediaStats, n: u32, at: Millis| {
                for _ in 0..n {
                    watch.on_rtp(at);
                    stats.rtp_received = stats.rtp_received.saturating_add(1);
                }
            };
        feed(&mut watch, &mut stats, 40, 2_100);
        stats.mlow_off_point_dropped = 40;
        let alarm = watch.poll(2_100, &stats).expect("silent");
        let AudioHealthAlarm::Silent {
            rtp_received,
            frames_produced,
            dominant_reason,
            ..
        } = alarm
        else {
            panic!("expected Silent, got {alarm:?}");
        };
        assert_eq!((rtp_received, frames_produced), (40, 0));
        assert_eq!(dominant_reason, AudioSilenceReason::CodecRejectingFrames);

        // Same condition inside the re-alarm window stays quiet.
        feed(&mut watch, &mut stats, 40, 4_500);
        assert_eq!(watch.poll(4_500, &stats), None, "inside the realarm window");
        feed(&mut watch, &mut stats, 40, 13_000);
        let repeat = watch.poll(13_000, &stats).expect("re-alarmed");
        let AudioHealthAlarm::Silent { silent_for_ms, .. } = repeat else {
            panic!("expected Silent, got {repeat:?}");
        };
        assert!(
            silent_for_ms >= 10_000,
            "silent_for_ms is monotonic across repeats, got {silent_for_ms}"
        );
    }

    #[test]
    fn one_decoded_frame_clears_the_run() {
        let mut watch = armed(0);
        let mut stats = CallMediaStats::default();
        for _ in 0..40 {
            watch.on_rtp(2_100);
            stats.rtp_received += 1;
        }
        watch.on_audio_produced();
        stats.audio_frames_decoded = 1;
        assert_eq!(watch.poll(2_100, &stats), None, "audio came out");
    }

    // A validated padding-only keepalive is benign activity with no media in it. It must
    // neither alarm as silence nor be credited as produced audio, and a later window of
    // real packets that produce nothing is still a silent peer.
    #[test]
    fn padding_only_keepalives_are_neither_silence_nor_production() {
        let mut watch = armed(0);
        let mut stats = CallMediaStats::default();
        for _ in 0..40 {
            watch.on_rtp(2_100);
            watch.on_padding_only_keepalive();
            stats.rtp_received += 1;
        }
        assert_eq!(watch.window_produced, 0, "a keepalive produces no audio");
        assert_eq!(
            watch.poll(2_100, &stats),
            None,
            "keepalives alone are a peer speaking with nothing to say"
        );

        // A mixed window below the media-carrying minimum stays quiet: the keepalives
        // are discounted, and what remains cannot diagnose silence yet.
        for _ in 0..30 {
            watch.on_rtp(4_200);
            watch.on_padding_only_keepalive();
            stats.rtp_received += 1;
        }
        for _ in 0..(SILENT_WINDOW_MIN_PACKETS - 1) {
            watch.on_rtp(4_200);
            stats.rtp_received += 1;
        }
        assert_eq!(
            watch.poll(4_200, &stats),
            None,
            "below the minimum of media-carrying arrivals is not a diagnosis"
        );

        // A mixed window at the minimum alarms on the media-carrying arrivals alone:
        // keepalives neither mask a silent peer nor count as produced audio.
        for _ in 0..30 {
            watch.on_rtp(6_300);
            watch.on_padding_only_keepalive();
            stats.rtp_received += 1;
        }
        for _ in 0..SILENT_WINDOW_MIN_PACKETS {
            watch.on_rtp(6_300);
            stats.rtp_received += 1;
        }
        let alarm = watch
            .poll(6_300, &stats)
            .expect("real media silence alarms");
        let AudioHealthAlarm::Silent {
            rtp_received,
            frames_produced,
            ..
        } = alarm
        else {
            panic!("expected Silent, got {alarm:?}");
        };
        assert_eq!(frames_produced, 0);
        assert_eq!(rtp_received, 30 + SILENT_WINDOW_MIN_PACKETS);
    }

    // Keepalives discount the denominator of the silence reason as well as the window
    // minimum: a majority of failures over media-carrying arrivals keeps its name
    // beside any number of benign keepalives, for both reasons that weigh failures
    // against receptions. The public reception total is untouched, and a window of
    // keepalives alone stays quiet (see the control above).
    #[test]
    fn keepalives_do_not_outvote_the_silence_reason() {
        let mut watch = armed(0);
        let mut stats = CallMediaStats::default();
        for _ in 0..30 {
            watch.on_rtp(2_100);
            watch.on_padding_only_keepalive();
            stats.rtp_received += 1;
        }
        for _ in 0..SILENT_WINDOW_MIN_PACKETS {
            watch.on_rtp(2_100);
            stats.srtp_unprotect_failed += 1;
        }
        let alarm = watch.poll(2_100, &stats).expect("mixed window alarms");
        let AudioHealthAlarm::Silent {
            rtp_received,
            frames_produced,
            dominant_reason,
            ..
        } = alarm
        else {
            panic!("expected Silent, got {alarm:?}");
        };
        assert_eq!(
            dominant_reason,
            AudioSilenceReason::AuthenticationFailing,
            "12 failed tags against a keepalive-only denominator of zero media receptions"
        );
        assert_eq!(
            rtp_received,
            30 + SILENT_WINDOW_MIN_PACKETS,
            "the alarm total keeps every arrival, keepalives included"
        );
        assert_eq!(frames_produced, 0);
        assert_eq!(stats.rtp_received, 30, "public counters are unchanged");

        // The wrong-profile reason, same shape: its comparison gets the same discount.
        let mut watch = armed(0);
        let mut stats = CallMediaStats::default();
        for _ in 0..30 {
            watch.on_rtp(2_100);
            watch.on_padding_only_keepalive();
            stats.rtp_received += 1;
        }
        for _ in 0..SILENT_WINDOW_MIN_PACKETS {
            watch.on_rtp(2_100);
            stats.rtp_payload_type_unexpected += 1;
        }
        let alarm = watch.poll(2_100, &stats).expect("mixed window alarms");
        let AudioHealthAlarm::Silent {
            dominant_reason, ..
        } = alarm
        else {
            panic!("expected Silent, got {alarm:?}");
        };
        assert_eq!(dominant_reason, AudioSilenceReason::UnexpectedPayloadType);
    }

    #[test]
    fn too_few_packets_in_the_window_is_jitter_not_a_diagnosis() {
        let mut watch = armed(0);
        let mut stats = CallMediaStats::default();
        for _ in 0..(SILENT_WINDOW_MIN_PACKETS - 1) {
            watch.on_rtp(2_100);
            stats.rtp_received += 1;
        }
        assert_eq!(watch.poll(2_100, &stats), None);
    }

    // The slowest cadence the receive path admits is the one that sets the minimum: a 120 ms stream
    // fits 16 or 17 packets in the 2 s window, so a threshold above that would make a permanently
    // silent 120 ms call the one case the watchdog can never report.
    #[test]
    fn a_120ms_stream_still_reaches_the_window_minimum() {
        let mut watch = armed(0);
        let mut stats = CallMediaStats::default();
        // 2 s of a 120 ms cadence, one packet short of the ideal count to allow for jitter.
        for _ in 0..16 {
            watch.on_rtp(2_100);
            stats.rtp_received += 1;
        }
        stats.audio_frames_concealed = 16;
        let alarm = watch.poll(2_100, &stats).expect("silent");
        assert!(
            matches!(
                alarm,
                AudioHealthAlarm::Silent {
                    dominant_reason: AudioSilenceReason::CodecRejectingFrames,
                    ..
                }
            ),
            "got {alarm:?}"
        );
    }

    // The alarm describes the window that produced it. Attributed from the running totals, one
    // concealed frame early in a call keeps naming the codec for every later silence -- including
    // one whose cause is somewhere else entirely, which is the wrong answer to the only question
    // this event exists to answer.
    #[test]
    fn the_reason_follows_the_window_that_alarmed_not_the_whole_call() {
        let mut watch = armed(0);
        let mut stats = CallMediaStats::default();
        // A codec problem early on, alarmed and then recovered.
        for _ in 0..40 {
            watch.on_rtp(2_100);
            stats.rtp_received += 1;
        }
        stats.audio_frames_concealed = 40;
        let first = watch.poll(2_100, &stats).expect("silent");
        assert!(matches!(
            first,
            AudioHealthAlarm::Silent {
                dominant_reason: AudioSilenceReason::CodecRejectingFrames,
                ..
            }
        ));
        // Audio flows again, which clears the run and the re-alarm cadence with it.
        for _ in 0..40 {
            watch.on_rtp(4_200);
            watch.on_audio_produced();
            stats.rtp_received += 1;
            stats.audio_frames_decoded += 1;
        }
        assert_eq!(watch.poll(4_200, &stats), None, "audio came out");
        // Now a different failure entirely: packets arrive and none of them authenticates. Nothing
        // was concealed in this window, so nothing here is the codec's doing.
        for _ in 0..40 {
            watch.on_rtp(6_300);
            stats.srtp_unprotect_failed += 1;
        }
        let second = watch.poll(6_300, &stats).expect("silent again");
        let AudioHealthAlarm::Silent {
            dominant_reason, ..
        } = second
        else {
            panic!("expected Silent, got {second:?}");
        };
        assert_eq!(
            dominant_reason,
            AudioSilenceReason::AuthenticationFailing,
            "the reason must describe this window, not the concealment two windows ago"
        );
    }

    // Requiring EVERY packet in the window to fail meant one that authenticated -- and was then
    // concealed like any other undecodable frame -- handed the blame to the codec, for a window
    // whose real problem is tags. Dominance is what this function is named for.
    #[test]
    fn one_authenticated_packet_does_not_make_a_window_of_failing_tags_a_codec_fault() {
        let mostly_failing = CallMediaStats {
            rtp_received: 1,
            srtp_unprotect_failed: 40,
            audio_frames_concealed: 1,
            ..CallMediaStats::default()
        };
        assert_eq!(
            dominant_reason(&mostly_failing),
            AudioSilenceReason::AuthenticationFailing,
            "40 failed tags against one success is an authentication problem"
        );

        // And the converse still holds: a minority of failed tags does not rename a codec fault.
        let mostly_fine = CallMediaStats {
            rtp_received: 40,
            srtp_unprotect_failed: 1,
            audio_frames_concealed: 40,
            ..CallMediaStats::default()
        };
        assert_eq!(
            dominant_reason(&mostly_fine),
            AudioSilenceReason::CodecRejectingFrames,
            "one bad tag on an otherwise authenticating stream explains nothing"
        );

        // The payload-type branch beside it had the same unanimity requirement, and the same
        // consequence: a window of profile mismatches handed to the codec on the strength of one
        // packet that authenticated and was then concealed.
        let mostly_wrong_profile = CallMediaStats {
            rtp_received: 1,
            rtp_payload_type_unexpected: 40,
            audio_frames_concealed: 1,
            ..CallMediaStats::default()
        };
        assert_eq!(
            dominant_reason(&mostly_wrong_profile),
            AudioSilenceReason::UnexpectedPayloadType,
            "40 packets on the wrong payload type is a profile problem"
        );
    }

    // The only reason a consumer can act on, so it outranks every downstream symptom.
    #[test]
    fn a_missing_decoder_outranks_everything_it_causes() {
        let stats = CallMediaStats {
            rtp_received: 100,
            audio_frames_without_decoder: 100,
            audio_frames_concealed: 100,
            mlow_off_point_dropped: 100,
            ..CallMediaStats::default()
        };
        assert_eq!(
            dominant_reason(&stats),
            AudioSilenceReason::NoDecoderForNegotiatedCodec
        );
    }

    // A call that cannot ENCODE must not report an inbound decoder problem. `AudioSilenceReason`
    // answers "why do we hear nothing", and the encode gap is the peer's problem, not ours.
    #[test]
    fn an_outbound_encode_gap_is_not_an_inbound_silence_reason() {
        let stats = CallMediaStats {
            rtp_received: 100,
            audio_frames_decoded: 100,
            outbound_frames_without_encoder: 100,
            ..CallMediaStats::default()
        };
        assert_ne!(
            dominant_reason(&stats),
            AudioSilenceReason::NoDecoderForNegotiatedCodec
        );
    }

    #[test]
    fn failing_tags_outrank_a_codec_explanation() {
        let stats = CallMediaStats {
            rtp_received: 0,
            srtp_unprotect_failed: 120,
            mlow_off_point_dropped: 5,
            ..CallMediaStats::default()
        };
        assert_eq!(
            dominant_reason(&stats),
            AudioSilenceReason::AuthenticationFailing
        );
    }

    // Packets arriving on a payload type the profile does not accept never authenticate, so
    // `rtp_received` stays zero and this is the only counter that explains the silence.
    #[test]
    fn an_unexpected_payload_type_is_named_when_nothing_authenticates() {
        let stats = CallMediaStats {
            rtp_received: 0,
            rtp_payload_type_unexpected: 200,
            ..CallMediaStats::default()
        };
        assert_eq!(
            dominant_reason(&stats),
            AudioSilenceReason::UnexpectedPayloadType
        );
    }

    #[test]
    fn flapping_outranks_frame_rejection() {
        let stats = CallMediaStats {
            rtp_received: 50,
            codec_switches: CODEC_FLAP_LIMIT,
            audio_frames_concealed: 50,
            ..CallMediaStats::default()
        };
        assert_eq!(dominant_reason(&stats), AudioSilenceReason::CodecFlapping);
    }

    #[test]
    fn audio_produced_covers_every_way_audio_reaches_a_consumer() {
        let pcm = CallMediaStats {
            audio_frames_decoded: 7,
            ..CallMediaStats::default()
        };
        let encoded = CallMediaStats {
            audio_frames_delivered: 9,
            ..CallMediaStats::default()
        };
        let rescued = CallMediaStats {
            foreign_frames_decoded: 4,
            ..CallMediaStats::default()
        };
        assert_eq!(pcm.audio_produced(), 7);
        assert_eq!(encoded.audio_produced(), 9);
        assert_eq!(
            rescued.audio_produced(),
            4,
            "a rescued call is carrying audio"
        );
    }

    // A stream long enough to saturate a counter must still be diagnosable: the alarm compares
    // against a minimum, so a pinned counter has to stay pinned rather than wrap to zero and make a
    // silent call look like a quiet one.
    #[test]
    fn a_saturated_arrival_count_still_reports_the_call_as_silent() {
        let mut watch = armed(0);
        watch.window_rtp = u32::MAX;
        watch.total_arrivals = u32::MAX;
        watch.on_rtp(2_100);
        assert_eq!(watch.window_rtp, u32::MAX, "pinned, not wrapped");
        let stats = CallMediaStats {
            rtp_received: u32::MAX,
            mlow_off_point_dropped: 1,
            ..CallMediaStats::default()
        };
        assert!(
            matches!(
                watch.poll(2_100, &stats),
                Some(AudioHealthAlarm::Silent { .. })
            ),
            "a saturated counter must not turn a silent call quiet"
        );
    }
}
