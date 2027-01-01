//! Optional receive-side playout for direct, 16 kHz mono MLow calls.
//!
//! MLow and its health/probe accounting stay in the engine. Feed the resulting
//! PCM to NetEq's L16 adapter on the original RTP timeline. This is local
//! framing only: no L16 packets are sent or negotiated. Reordering here can
//! correct playout order but cannot undo changes to MLow's decoder history.
use std::sync::Arc;

use neteq::api::{AudioFrame, Config, NetEq, RtpPacketInfo, SdpAudioFormat, SimulatedClock};

use super::media_stats::{CallMediaStats, Millis};
use super::rtp::RtpHeader;

const LOCAL_PT: u8 = 96;
const BLOCK: usize = 160;
const MAX_DELAY_MS: i32 = 400;
const START_MS: Millis = 60;
const IDLE_MS: Millis = 600;

pub(super) struct Receiver {
    eq: NetEq,
    clock: SimulatedClock,
    frame: AudioFrame,
    bytes: Vec<u8>,
    source: Option<Source>,
    retired: Vec<Retired>,
    candidate: Option<Source>,
    resume_after: Option<u16>,
    first_ms: Option<Millis>,
    last_ms: Millis,
    newest_ts: u32,
    late_drops: u64,
    last_pull: Option<Millis>,
}

#[derive(Clone, Copy)]
struct Source {
    ssrc: u32,
    sequence: u16,
    duration_ms: u8,
}

struct Retired {
    source: Source,
    switched: Millis,
}

impl Source {
    fn advances(self, sequence: u16) -> bool {
        (sequence.wrapping_sub(self.sequence) as i16) > 0
    }
}

fn micros(ms: Millis) -> i64 {
    i64::try_from(ms.saturating_mul(1000)).unwrap_or(i64::MAX)
}

impl Receiver {
    pub(super) fn new() -> Option<Box<Self>> {
        let clock = SimulatedClock::new(0);
        let mut eq = NetEq::builder(Config {
            sample_rate_hz: 16_000,
            max_delay_ms: MAX_DELAY_MS,
            max_packets_in_buffer: 40,
            enable_muted_state: true,
            ..Config::default()
        })
        .clock(Arc::new(clock.clone()))
        .build();
        if !eq.register_payload_type(i32::from(LOCAL_PT), &SdpAudioFormat::new("L16", 16_000, 1)) {
            return None;
        }
        Some(Box::new(Self {
            eq,
            clock,
            frame: AudioFrame::new(),
            bytes: Vec::with_capacity(3840),
            source: None,
            retired: Vec::new(),
            candidate: None,
            resume_after: None,
            first_ms: None,
            last_ms: 0,
            newest_ts: 0,
            late_drops: 0,
            last_pull: None,
        }))
    }

    pub(super) fn flush(&mut self, stats: &mut CallMediaStats) {
        self.eq.flush_buffers();
        // A stalled speaker invalidates queued PCM, not the identity of the
        // last source. A delayed packet can arrive after the buffer was flushed.
        self.first_ms = None;
        self.last_pull = None;
        stats.neteq_buffer_ms = 0;
        stats.neteq_target_ms = 0;
        self.publish_totals(stats);
        stats.neteq_resets = stats.neteq_resets.saturating_add(1);
    }

    pub(super) fn started(&self) -> bool {
        self.source.is_some()
    }

    pub(super) fn changes_source(&self, ssrc: u32) -> bool {
        self.source.is_some_and(|current| current.ssrc != ssrc)
    }

    pub(super) fn count_drop(&mut self, stats: &mut CallMediaStats) {
        self.late_drops = self.late_drops.saturating_add(1);
        stats.neteq_discarded_packets = stats.neteq_discarded_packets.saturating_add(1);
    }

    pub(super) fn reject_retired(
        &mut self,
        now: Millis,
        header: RtpHeader,
        stats: &mut CallMediaStats,
    ) -> bool {
        let Some(retired) = self.retired.iter_mut().find(|old| {
            old.source.ssrc == header.ssrc && now.saturating_sub(old.switched) < IDLE_MS
        }) else {
            return false;
        };
        // Remember the newest arrival even if decoding fails. Until the
        // active stream advances, a retry only has to beat the candidate
        // that opened this attempt. After insert() clears it, delayed
        // packets must beat the newest arrival to start another attempt.
        let advances = retired.source.advances(header.sequence_number);
        if advances {
            retired.source.sequence = header.sequence_number;
        }
        if let Some(candidate) = self.candidate
            && candidate.ssrc == header.ssrc
            && candidate.advances(header.sequence_number)
            && let Some(active) = self.source
            && now.saturating_sub(self.last_ms) >= u64::from(active.duration_ms)
        {
            return false;
        }
        if advances {
            self.candidate = Some(retired.source);
        }
        self.count_drop(stats);
        true
    }

    pub(super) fn reject_late(
        &mut self,
        now: Millis,
        header: RtpHeader,
        samples: usize,
        stats: &mut CallMediaStats,
    ) -> bool {
        if self.changes_source(header.ssrc) || now.saturating_sub(self.last_ms) > IDLE_MS {
            return false;
        }
        let stale = match self.first_ms {
            Some(first) if !self.stalled(now, first) => {
                self.resume_after
                    .is_some_and(|floor| (header.sequence_number.wrapping_sub(floor) as i16) <= 0)
                    || ((header.timestamp.wrapping_sub(self.newest_ts) as i32) <= 0
                        && self.depth_ms() + samples.div_ceil(16) > MAX_DELAY_MS as usize)
            }
            _ => self
                .source
                .is_some_and(|s| !s.advances(header.sequence_number)),
        };
        if stale {
            self.count_drop(stats);
        }
        stale
    }

    fn depth_ms(&self) -> usize {
        usize::from(self.eq.current_network_statistics().current_buffer_size_ms)
    }

    fn publish_totals(&self, stats: &mut CallMediaStats) {
        let totals = self.eq.lifetime_statistics();
        stats.neteq_concealed_samples = totals.concealed_samples;
        stats.neteq_accelerated_samples = totals.removed_samples_for_acceleration;
        stats.neteq_expanded_samples = totals.inserted_samples_for_deceleration;
        stats.neteq_discarded_packets = totals.packets_discarded.saturating_add(self.late_drops);
    }

    fn publish(&self, stats: &mut CallMediaStats) {
        self.publish_totals(stats);
        stats.neteq_target_ms = self.eq.target_delay_ms().max(0) as u32;
        stats.neteq_buffer_ms = self.depth_ms() as u32;
    }

    fn stalled(&self, now: Millis, first: Millis) -> bool {
        // A partial pull must not refresh the age of an entire queued packet.
        // Even a single missed 200 ms stretch is well outside normal jitter
        // in this local driver. Re-prime instead of resuming old audio.
        now.saturating_sub(self.last_pull.unwrap_or(first)) >= 200
    }

    pub(super) fn insert(
        &mut self,
        now: Millis,
        header: RtpHeader,
        samples: impl ExactSizeIterator<Item = i16>,
        stats: &mut CallMediaStats,
    ) -> bool {
        if !(1..=1920).contains(&samples.len()) {
            stats.neteq_errors = stats.neteq_errors.saturating_add(1);
            return false;
        }
        if self.reject_late(now, header, samples.len(), stats) {
            return false;
        }
        self.clock.set_time_us(micros(now));
        let incoming_ms = samples.len().div_ceil(16);
        let newer = (header.timestamp.wrapping_sub(self.newest_ts) as i32) > 0;
        if let Some(first) = self.first_ms {
            let before = self.depth_ms();
            if self.changes_source(header.ssrc)
                || self.stalled(now, first)
                || now.saturating_sub(self.last_ms) > IDLE_MS
            {
                self.flush(stats);
            } else if before + incoming_ms > MAX_DELAY_MS as usize {
                // NetEq exposes no head trim. Consume only the excess in 10 ms
                // blocks. Bound work to one maximum packet even during loss,
                // when a pull can produce PLC without draining queued samples.
                let mut depth = before;
                for _ in 0..12 {
                    if depth + incoming_ms <= MAX_DELAY_MS as usize {
                        break;
                    }
                    if self.eq.get_audio(&mut self.frame, None).is_err() {
                        stats.neteq_errors = stats.neteq_errors.saturating_add(1);
                        break;
                    }
                    depth = self.depth_ms();
                }
                if depth + incoming_ms > MAX_DELAY_MS as usize {
                    self.flush(stats);
                    depth = 0;
                }
                stats.playout_trimmed_samples = stats
                    .playout_trimmed_samples
                    .saturating_add((before.saturating_sub(depth) * 16) as u32);
            }
        }
        let local = neteq::api::RtpHeader {
            marker_bit: header.marker,
            payload_type: LOCAL_PT,
            sequence_number: header.sequence_number,
            timestamp: header.timestamp,
            ssrc: header.ssrc,
        };
        self.bytes.clear();
        for sample in samples {
            self.bytes.extend_from_slice(&sample.to_be_bytes());
        }
        let info = RtpPacketInfo::new(&local, Some(micros(now)));
        if self.eq.insert_packet(&local, &self.bytes, info).is_err() {
            stats.neteq_errors = stats.neteq_errors.saturating_add(1);
            self.flush(stats);
            return false;
        }
        if self.first_ms.is_none() || newer {
            self.newest_ts = header.timestamp;
        }
        if self.first_ms.is_none() {
            self.resume_after = self
                .source
                .filter(|s| s.ssrc == header.ssrc && now.saturating_sub(self.last_ms) <= IDLE_MS)
                .map(|s| s.sequence);
        }
        if let Some(previous) = self.source
            && previous.ssrc != header.ssrc
        {
            self.retired.retain(|old| {
                old.source.ssrc != header.ssrc && now.saturating_sub(old.switched) < IDLE_MS
            });
            if now.saturating_sub(self.last_ms) <= IDLE_MS {
                if self.retired.len() == super::session::SRTP_REPLAY_STREAM_CAP - 1 {
                    self.retired.remove(0);
                }
                self.retired.push(Retired {
                    source: previous,
                    switched: now,
                });
            }
        }
        // A reordered packet can fill a gap but cannot set the next arrival deadline.
        if self.first_ms.is_none()
            || self
                .source
                .is_none_or(|current| current.advances(header.sequence_number))
        {
            self.source = Some(Source {
                ssrc: header.ssrc,
                sequence: header.sequence_number,
                duration_ms: incoming_ms as u8,
            });
            self.candidate = None;
            // Once the SRTP replay window has moved past the flush boundary,
            // no packet from before the stall can reach playout.
            if self.resume_after.is_some_and(|floor| {
                u64::from(header.sequence_number.wrapping_sub(floor))
                    >= super::session::SRTP_REPLAY_WINDOW_BITS
            }) {
                self.resume_after = None;
            }
            self.last_ms = now;
        }
        self.first_ms.get_or_insert(now);
        self.publish(stats);
        true
    }

    /// The driver expects a 20 ms slice, NetEq produces 10 ms per pull.
    pub(super) fn render(&mut self, now: Millis, stats: &mut CallMediaStats) -> Vec<i16> {
        let mut out = vec![0; 2 * BLOCK];
        let Some(first) = self.first_ms else {
            return out;
        };
        // Do not replay stale speech on resume, or generate PLC throughout a long DTX gap.
        if now.saturating_sub(self.last_ms) > IDLE_MS || self.stalled(now, first) {
            self.flush(stats);
            return out;
        }
        if now.saturating_sub(first) < START_MS {
            return out;
        }
        self.last_pull = Some(now);
        self.clock.set_time_us(micros(now));
        for chunk in out.as_chunks_mut::<BLOCK>().0 {
            if self.eq.get_audio(&mut self.frame, None).is_err() || self.frame.data().len() != BLOCK
            {
                stats.neteq_errors = stats.neteq_errors.saturating_add(1);
                self.flush(stats);
                break;
            }
            chunk.copy_from_slice(self.frame.data());
            stats.neteq_pulls = stats.neteq_pulls.saturating_add(1);
        }
        self.publish(stats);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(i: u16) -> RtpHeader {
        RtpHeader {
            ssrc: 1,
            payload_type: 120,
            marker: i == 0,
            sequence_number: u16::MAX.wrapping_add(i),
            timestamp: (u32::MAX - 479).wrapping_add(u32::from(i) * 960),
            extension_word: None,
            video_extension: None,
        }
    }

    #[test]
    fn retired_sources_are_bounded_and_expire_independently() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        let cap = super::super::session::SRTP_REPLAY_STREAM_CAP;
        for i in 0..(2 * cap) {
            let packet = RtpHeader {
                ssrc: i as u32,
                ..header(0)
            };
            assert!(rx.insert(i as u64, packet, [1; 960].into_iter(), &mut stats));
            assert_eq!(rx.retired.len(), i.min(cap - 1));
        }
        let oldest = RtpHeader {
            ssrc: cap as u32,
            ..header(0)
        };
        let next = RtpHeader {
            ssrc: oldest.ssrc + 1,
            ..header(0)
        };
        let expiry = cap as u64 + 1 + IDLE_MS;
        assert!(rx.reject_retired(expiry - 1, oldest, &mut stats));
        assert!(!rx.reject_retired(expiry, oldest, &mut stats));
        assert!(rx.reject_retired(expiry, next, &mut stats));
    }

    #[test]
    fn neteq_wraps_stream_clocks_and_stops_after_idle() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        assert_eq!(rx.render(0, &mut stats), vec![0; 320]);
        for tick in 0..30 {
            let now = tick * 20;
            if tick % 3 == 0 {
                rx.insert(
                    now,
                    header((tick / 3) as u16),
                    [2000; 960].into_iter(),
                    &mut stats,
                );
            }
            let out = rx.render(now, &mut stats);
            assert_eq!(out.len(), 320);
            if tick > 3 {
                assert!(out.iter().any(|&v| v != 0));
            }
        }
        assert_eq!(stats.neteq_errors, 0);
        assert_eq!(stats.neteq_resets, 0);
        // The renderer still runs through a long gap with no new packets.
        for tick in 30..60 {
            rx.render(tick * 20, &mut stats);
        }
        let pulls = stats.neteq_pulls;
        assert_eq!(rx.render(1200, &mut stats), vec![0; 320]);
        assert_eq!(stats.neteq_pulls, pulls);
        assert_eq!(stats.neteq_resets, 1);
        assert_eq!(stats.neteq_buffer_ms, 0);
        rx.insert(1220, header(25), [1000; 960].into_iter(), &mut stats);
        assert!(rx.render(1280, &mut stats).iter().any(|&v| v != 0));
    }

    #[test]
    fn reordered_packets_do_not_replace_the_active_source_cadence() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        rx.insert(0, header(0), [1000; 960].into_iter(), &mut stats);
        let other = |i| RtpHeader {
            ssrc: 2,
            ..header(i)
        };
        rx.insert(20, other(2), [1000; 1920].into_iter(), &mut stats);
        rx.insert(30, other(1), [1000; 320].into_iter(), &mut stats);
        assert!(rx.reject_retired(139, header(1), &mut stats));
        assert!(rx.reject_retired(140, header(1), &mut stats));
        assert!(!rx.reject_retired(140, header(2), &mut stats));
        rx.insert(140, other(4), [1000; 320].into_iter(), &mut stats);
        assert!(rx.reject_retired(159, header(1), &mut stats));
        assert!(rx.reject_retired(159, header(2), &mut stats));
        assert!(rx.reject_retired(159, header(3), &mut stats));
        assert!(!rx.reject_retired(160, header(4), &mut stats));
        assert!(rx.reject_retired(161, header(0), &mut stats));
    }

    #[test]
    fn neteq_drops_stale_audio_on_source_change_or_device_stall() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        rx.insert(0, header(0), [3000; 960].into_iter(), &mut stats);
        rx.render(60, &mut stats);
        let mut next = header(1);
        next.ssrc = 2;
        rx.insert(80, next, [0; 960].into_iter(), &mut stats);
        for tick in 4..10 {
            assert_eq!(rx.render(tick * 20, &mut stats), vec![0; 320]);
        }
        assert_eq!(stats.neteq_resets, 1);
        assert_eq!(rx.render(700, &mut stats), vec![0; 320]);
        assert_eq!(stats.neteq_resets, 2);
        assert_eq!(stats.neteq_errors, 0);
    }

    #[test]
    fn neteq_bounds_bursts_and_supports_long_packets() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        for i in 0..50 {
            rx.insert(0, header(i * 2), [1000; 1920].into_iter(), &mut stats);
            assert!(rx.eq.current_network_statistics().current_buffer_size_ms <= 400);
        }
        assert!(stats.playout_trimmed_samples > 0);
        assert!(rx.render(60, &mut stats).iter().any(|&v| v != 0));
        assert_eq!(stats.neteq_errors, 0);
    }

    #[test]
    fn neteq_late_packet_cannot_evict_fresh_audio() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        for i in 1..=6 {
            rx.insert(0, header(i), [2500; 960].into_iter(), &mut stats);
        }
        rx.insert(10, header(0), [-2500; 960].into_iter(), &mut stats);
        assert_eq!(stats.neteq_resets, 0);
        assert_eq!(stats.neteq_discarded_packets, 1);
        let out = rx.render(60, &mut stats);
        assert!(out.into_iter().map(i64::from).sum::<i64>() > 0);
    }

    #[test]
    fn neteq_a_partial_pull_does_not_keep_old_audio_alive() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        rx.insert(0, header(0), [2500; 960].into_iter(), &mut stats);
        assert!(rx.render(60, &mut stats).iter().any(|&s| s != 0));
        assert_eq!(rx.render(450, &mut stats), vec![0; 320]);
        assert_eq!(stats.neteq_resets, 1);
    }

    #[test]
    fn neteq_reorders_pcm_across_wrap_before_the_first_pull() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        for (i, level) in [(0, 1000), (2, 3000), (1, -2000)] {
            rx.insert(0, header(i), [level; 960].into_iter(), &mut stats);
        }
        let levels: Vec<_> = (3..12)
            .map(|tick| {
                rx.render(tick * 20, &mut stats)
                    .into_iter()
                    .map(i64::from)
                    .sum::<i64>()
            })
            .collect();
        assert!(
            levels[1] > 0 && levels[4] < 0 && levels[7] > 0,
            "{levels:?}"
        );
    }
    #[test]
    fn neteq_publishes_depth_before_the_first_pull() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        rx.insert(0, header(0), [2000; 960].into_iter(), &mut stats);
        assert!(stats.neteq_buffer_ms >= 60);
        rx.render(20, &mut stats);
        assert!(stats.neteq_buffer_ms >= 60);
        rx.insert(25, header(1), [2000; 960].into_iter(), &mut stats);
        assert!(stats.neteq_buffer_ms >= 120);
        rx.flush(&mut stats);
        assert_eq!((stats.neteq_buffer_ms, stats.neteq_target_ms), (0, 0));
    }

    #[test]
    fn trimming_across_a_gap_counts_only_queued_audio_before_any_render() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        rx.insert(0, header(0), [1200; 320].into_iter(), &mut stats);
        for i in [2, 4, 6] {
            rx.insert(0, header(i), [1200; 1920].into_iter(), &mut stats);
        }
        let before = stats.neteq_buffer_ms;
        rx.insert(0, header(8), [1200; 1920].into_iter(), &mut stats);
        let totals = rx.eq.lifetime_statistics();
        assert!(totals.concealed_samples > 0);
        assert_eq!(stats.neteq_concealed_samples, totals.concealed_samples);
        assert_eq!(stats.neteq_discarded_packets, totals.packets_discarded);
        assert_eq!(stats.neteq_resets, 0);
        assert_eq!(
            stats.playout_trimmed_samples,
            (before + 120 - stats.neteq_buffer_ms) * 16
        );
        assert!((1..1920).contains(&stats.playout_trimmed_samples));
        assert_eq!(stats.neteq_pulls, 0);
    }

    #[test]
    fn neteq_small_overflow_keeps_speech_and_original_start_time() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        for i in 0..7 {
            rx.insert(i as u64 * 5, header(i), [2400; 960].into_iter(), &mut stats);
        }
        assert_eq!(stats.neteq_resets, 0);
        assert!((360..=400).contains(&stats.neteq_buffer_ms));
        assert!(rx.render(60, &mut stats).iter().any(|&s| s != 0));
        assert_eq!(stats.neteq_errors, 0);
    }
    #[test]
    fn overflow_flush_counts_the_remaining_queue() {
        let mut rx = Receiver::new().unwrap();
        let mut stats = CallMediaStats::default();
        rx.insert(0, header(0), [1200; 560].into_iter(), &mut stats);
        for i in [2, 4, 6] {
            rx.insert(0, header(i), [1200; 1920].into_iter(), &mut stats);
        }
        let before = stats.neteq_buffer_ms;
        rx.insert(0, header(8), [1200; 1920].into_iter(), &mut stats);
        assert_eq!(stats.neteq_resets, 1);
        assert_eq!(stats.playout_trimmed_samples, before * 16);
    }
}
