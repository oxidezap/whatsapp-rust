//! Direct-call PCM playout. RTP reception observes arrival order, while the
//! predictive decoder consumes each stream in sequence order.
use super::{AudioCodec, Millis, PLAYOUT_DRAIN, PLAYOUT_MS};
use crate::voip::rtp::RtpHeader;

const HOLD_MS: Millis = 2 * PLAYOUT_MS;
pub(super) const MAX_HELD: usize = 4;
const MAX_HELD_BYTES: usize = 4096;
const MAX_AGE_MS: Millis = (super::PLAYOUT_CAP / 16) as Millis;

pub(super) struct Packet {
    pub header: RtpHeader,
    pub encoded: Vec<u8>,
    pub arrived: Millis,
}

pub(super) enum Wake {
    Arrival(Option<Packet>),
    Deadline,
}

#[derive(Default)]
pub(super) struct Order {
    last: Option<Cursor>,
    held: Vec<Packet>,
    retired: Vec<Retired>,
    returning: Option<u32>,
}

struct Retired {
    ssrc: u32,
    sequence: u16,
    left: Millis,
}

struct Cursor {
    ssrc: u32,
    sequence: u16,
    timestamp: u32,
    arrived: Millis,
    // Bit zero names sequence + 1. Padding and failed SFrames consume
    // sequence numbers but cannot advance past a still-recoverable gap.
    skipped: u64,
}

impl Cursor {
    fn new(header: RtpHeader, arrived: Millis) -> Self {
        Self {
            ssrc: header.ssrc,
            sequence: header.sequence_number,
            timestamp: header.timestamp,
            arrived,
            skipped: 0,
        }
    }

    fn skip_contiguous(&mut self) {
        let slots = self.skipped.trailing_ones();
        self.sequence = self.sequence.wrapping_add(slots as u16);
        self.skipped = self.skipped.checked_shr(slots).unwrap_or(0);
    }
}

impl Order {
    // Native Opus bypasses the hold. Its RTP position still bounds repairs
    // after a negotiated change back to MLow on the same stream.
    pub fn note_native(&mut self, header: RtpHeader, now: Millis) {
        if self.accepts_repair(header) {
            self.returning = None;
            self.commit(header, now);
        }
    }

    pub fn accepts_repair(&self, header: RtpHeader) -> bool {
        self.last.as_ref().is_none_or(|last| {
            last.ssrc != header.ssrc
                || ((header.timestamp.wrapping_sub(last.timestamp) as i32) > 0
                    && (header.sequence_number.wrapping_sub(last.sequence) as i16) > 0)
        })
    }

    pub fn skip(&mut self, header: RtpHeader) {
        if let Some(last) = &mut self.last
            && last.ssrc == header.ssrc
            && let Some(bit) = 1u64.checked_shl(u32::from(
                header
                    .sequence_number
                    .wrapping_sub(last.sequence.wrapping_add(1)),
            ))
        {
            last.skipped |= bit;
            last.skip_contiguous();
        }
    }

    pub fn discard_held(&mut self, stats: &mut super::CallMediaStats) {
        stats.audio_reorder_dropped = stats
            .audio_reorder_dropped
            .saturating_add(self.held.len() as u32);
        self.held.clear();
        self.returning = None;
    }

    pub fn reset(&mut self, stats: &mut super::CallMediaStats) {
        self.discard_held(stats);
        self.last = None;
        self.retired.clear();
    }

    pub fn changes_source(&self, ssrc: u32) -> bool {
        self.last.as_ref().is_some_and(|last| last.ssrc != ssrc)
    }

    pub fn switch_source(
        &mut self,
        header: RtpHeader,
        now: Millis,
        cadence: Millis,
        stats: &mut super::CallMediaStats,
    ) -> bool {
        let Some(last) = &self.last else { return true };
        self.retired
            .retain(|old| now.saturating_sub(old.left) < MAX_AGE_MS);
        if let Some(old) = self.retired.iter_mut().find(|old| old.ssrc == header.ssrc) {
            // A packet waiting for a predecessor is evidence of live speech
            // even though the decoder cannot advance to it yet.
            let latest = self
                .held
                .iter()
                .fold(last.arrived, |at, p| at.max(p.arrived));
            let advancing = (header.sequence_number.wrapping_sub(old.sequence) as i16) > 0;
            if !advancing
                || self.returning != Some(old.ssrc)
                || now.saturating_sub(latest) < cadence
            {
                if advancing {
                    old.sequence = header.sequence_number;
                    self.returning = Some(old.ssrc);
                }
                stats.audio_reorder_dropped = stats.audio_reorder_dropped.saturating_add(1);
                return false;
            }
            self.retired.retain(|old| old.ssrc != header.ssrc);
        }
        if self.retired.len() == crate::voip::session::SRTP_REPLAY_STREAM_CAP - 1 {
            self.retired.remove(0);
        }
        self.retired.push(Retired {
            ssrc: last.ssrc,
            sequence: self
                .held
                .last()
                .map_or(last.sequence, |p| p.header.sequence_number),
            left: now,
        });
        self.discard_held(stats);
        self.last = None;
        true
    }

    pub fn offer(&mut self, packet: Packet, stats: &mut super::CallMediaStats) -> Option<Packet> {
        let h = packet.header;
        let Some(last) = &self.last else {
            return Some(packet);
        };
        debug_assert_eq!(last.ssrc, h.ssrc);
        let step = h.sequence_number.wrapping_sub(last.sequence);
        if step as i16 <= 0 {
            stats.audio_reorder_dropped = stats.audio_reorder_dropped.saturating_add(1);
            return None;
        }
        self.returning = None;
        if step == 1 || (usize::from(step) > MAX_HELD + 1 && self.held.is_empty()) {
            return Some(packet);
        }
        if packet.encoded.capacity() > MAX_HELD_BYTES {
            stats.audio_reorder_dropped = stats.audio_reorder_dropped.saturating_add(1);
            return None;
        }
        // The SRTP replay window already excluded duplicates. Sort only
        // within a short forward window so both RTP counters may wrap.
        let index = self
            .held
            .partition_point(|p| p.header.sequence_number.wrapping_sub(last.sequence) < step);
        self.held.insert(index, packet);
        None
    }

    pub fn ready(
        &mut self,
        now: Millis,
        wake: &mut Wake,
        codec: AudioCodec,
        stats: &mut super::CallMediaStats,
    ) -> Option<Packet> {
        if let Wake::Arrival(slot) = wake
            && let Some(packet) = slot.take()
        {
            return Some(packet);
        }
        if self.held.is_empty() {
            return None;
        }
        let before = self.held.len();
        self.held
            .retain(|p| now.saturating_sub(p.arrived) <= MAX_AGE_MS);
        stats.audio_reorder_dropped = stats
            .audio_reorder_dropped
            .saturating_add((before - self.held.len()) as u32);
        let first = self.held.first()?;
        let next = self.last.as_ref()?.sequence.wrapping_add(1);
        // The same timer can release several video repairs. Give them all
        // a chance to fill gaps before timing out a still-missing sequence.
        let due = matches!(wake, Wake::Deadline)
            && self
                .held
                .iter()
                .any(|p| now.saturating_sub(p.arrived) >= HOLD_MS);
        if codec == AudioCodec::Mlow
            && first.header.sequence_number != next
            && self.held.len() < MAX_HELD
            && !due
        {
            return None;
        }
        Some(self.held.remove(0))
    }

    pub fn commit(&mut self, header: RtpHeader, arrived: Millis) -> Option<u32> {
        let mut next = Cursor::new(header, arrived);
        let previous = self.last.take().filter(|last| last.ssrc == header.ssrc);
        if let Some(last) = &previous {
            let distance = header.sequence_number.wrapping_sub(last.sequence);
            next.skipped = last.skipped.checked_shr(u32::from(distance)).unwrap_or(0);
            next.skip_contiguous();
            next.arrived = next.arrived.max(last.arrived);
        }
        self.last = Some(next);
        let span = header.timestamp.wrapping_sub(previous?.timestamp);
        (span > 0 && span <= 16_000).then_some(span)
    }
}

const OVERLAP: usize = 80;
const FADE_SAMPLES: usize = 6 * PLAYOUT_DRAIN;

#[derive(Default)]
pub(super) struct Continuation {
    tail: Vec<i16>,
    repeat: Option<Repeat>,
}

struct Repeat {
    lag: usize,
    emitted: usize,
}

impl Continuation {
    // Find a recent period whose final 5 ms matches the end of the last
    // real block. Never loop noise or a silent block into a long gap.
    fn period(&self) -> Option<usize> {
        let end = self.tail.len().checked_sub(OVERLAP)?;
        let last = &self.tail[end..];
        let energy = last.iter().map(|&x| i64::from(x).pow(2)).sum::<i64>();
        if energy == 0 || last.iter().all(|&x| x == last[0]) {
            return None;
        }
        let (error, lag) = (40..=end)
            .map(|lag| {
                let error = last
                    .iter()
                    .zip(&self.tail[end - lag..])
                    .map(|(&a, &b)| (i64::from(a) - i64::from(b)).pow(2))
                    .sum::<i64>();
                (error, lag)
            })
            .min()?;
        (error < energy / 2).then_some(lag)
    }

    fn sample(&self, index: usize, lag: usize) -> i16 {
        let x = self.tail[self.tail.len() - lag + index % lag];
        (i32::from(x) * FADE_SAMPLES.saturating_sub(index) as i32 / FADE_SAMPLES as i32) as i16
    }

    pub fn missing(&mut self) -> Option<Vec<i16>> {
        if self.repeat.is_none() {
            self.repeat = Some(Repeat {
                lag: self.period()?,
                emitted: 0,
            });
        }
        let state = self.repeat.as_mut()?;
        if state.emitted >= FADE_SAMPLES {
            self.clear();
            return None;
        }
        let start = state.emitted;
        let lag = state.lag;
        state.emitted += PLAYOUT_DRAIN;
        Some(
            (start..start + PLAYOUT_DRAIN)
                .map(|i| self.sample(i, lag))
                .collect(),
        )
    }

    pub fn received(&mut self, block: &mut [i16], at_end: bool) {
        if let Some(state) = self.repeat.take()
            && block.iter().any(|&x| x != 0)
        {
            for (i, x) in block.iter_mut().take(OVERLAP).enumerate() {
                let prev = self.sample(state.emitted + i, state.lag);
                *x = ((i32::from(prev) * (OVERLAP - i) as i32 + i32::from(*x) * i as i32)
                    / OVERLAP as i32) as i16;
            }
        }
        self.tail.clear();
        if at_end {
            self.tail.extend_from_slice(block);
        }
    }

    pub fn clear(&mut self) {
        self.tail.clear();
        self.repeat = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_audio_fades_out_and_never_restarts_itself() {
        let mut history = Continuation::default();
        for _ in 0..2 {
            let mut tone: Vec<i16> = (0..PLAYOUT_DRAIN)
                .map(|i| if i % 80 < 40 { i16::MAX } else { i16::MIN })
                .collect();
            history.received(&mut tone, true);
            let mut energy = u64::MAX;
            for _ in 0..6 {
                let block = history.missing().unwrap();
                assert_eq!(block.len(), PLAYOUT_DRAIN);
                let next = block.iter().map(|&s| i64::from(s).pow(2) as u64).sum();
                assert!(next < energy);
                energy = next;
            }
            assert!(history.missing().is_none());
            assert!(history.missing().is_none());
        }
    }

    #[test]
    fn silence_is_not_repeated_or_blended_with_previous_speech() {
        let mut history = Continuation::default();
        let mut silence = [0; PLAYOUT_DRAIN];
        history.received(&mut silence, true);
        assert!(history.missing().is_none());
        let mut tone: Vec<i16> = (0..PLAYOUT_DRAIN)
            .map(|i| (12000.0 * (i as f32 * 0.07).sin()) as i16)
            .collect();
        history.received(&mut tone, true);
        assert!(history.missing().is_some());
        history.received(&mut silence, true);
        assert_eq!(silence, [0; PLAYOUT_DRAIN]);
        assert!(history.missing().is_none());
    }
}
