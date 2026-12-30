//! Direct-call PCM playout. RTP reception observes arrival order, while the
//! predictive decoder consumes each stream in sequence order.
use super::{Millis, PLAYOUT_DRAIN, PLAYOUT_MS};
use crate::voip::rtp::RtpHeader;

const HOLD_MS: Millis = 2 * PLAYOUT_MS;
pub(super) const MAX_HELD: usize = 4;
const MAX_HELD_BYTES: usize = 4096;

pub(super) struct Packet {
    pub header: RtpHeader,
    pub encoded: Vec<u8>,
    pub arrived: Millis,
}

#[derive(Default)]
pub(super) struct Order {
    last: Option<Cursor>,
    held: Vec<Packet>,
}

struct Cursor {
    ssrc: u32,
    sequence: u16,
    timestamp: u32,
}

impl Order {
    pub fn started(&self) -> bool {
        self.last.is_some()
    }

    pub fn awaiting(&self, header: RtpHeader) -> bool {
        self.last.as_ref().is_some_and(|last| {
            last.ssrc == header.ssrc
                && (header.timestamp.wrapping_sub(last.timestamp) as i32) > 0
                && self.held.iter().any(|p| {
                    header.sequence_number.wrapping_sub(last.sequence)
                        < p.header.sequence_number.wrapping_sub(last.sequence)
                })
        })
    }

    pub fn reset(&mut self, stats: &mut super::CallMediaStats) {
        stats.audio_reorder_dropped = stats
            .audio_reorder_dropped
            .saturating_add(self.held.len() as u32);
        self.held.clear();
        self.last = None;
    }

    pub fn offer(&mut self, packet: Packet, stats: &mut super::CallMediaStats) -> Option<Packet> {
        let h = packet.header;
        let Some(last) = &self.last else {
            return Some(packet);
        };
        if last.ssrc != h.ssrc {
            self.reset(stats);
            return Some(packet);
        }
        let step = h.sequence_number.wrapping_sub(last.sequence);
        if step as i16 <= 0 {
            stats.audio_reorder_dropped = stats.audio_reorder_dropped.saturating_add(1);
            return None;
        }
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

    pub fn ready(&mut self, now: Millis) -> Option<Packet> {
        let first = self.held.first()?;
        let next = self.last.as_ref()?.sequence.wrapping_add(1);
        if first.header.sequence_number != next
            && self.held.len() < MAX_HELD
            && !self
                .held
                .iter()
                .any(|p| now.saturating_sub(p.arrived) >= HOLD_MS)
        {
            return None;
        }
        Some(self.held.remove(0))
    }

    pub fn commit(&mut self, header: RtpHeader) -> Option<u32> {
        let previous = self.last.replace(Cursor {
            ssrc: header.ssrc,
            sequence: header.sequence_number,
            timestamp: header.timestamp,
        })?;
        let span = header.timestamp.wrapping_sub(previous.timestamp);
        (previous.ssrc == header.ssrc && span > 0 && span <= 16_000).then_some(span)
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
