//! Direct-call PCM playout. RTP reception observes arrival order, while the
//! predictive decoder consumes each stream in sequence order.
use super::{AudioCodec, Millis, PLAYOUT_DRAIN, PLAYOUT_MS};
use crate::voip::codec_probe::{SpeechTiming, WINDOW};
use crate::voip::rtp::RtpHeader;
use crate::voip::{audio::opus_toc_from_mlow, opus_packet::shape_with_toc};
use std::collections::VecDeque;

// Two speaker ticks give a late repair time to arrive while keeping
// the wait shorter than a normal 60 ms MLow packet.
const HOLD_MS: Millis = 2 * PLAYOUT_MS;
// Four 10 ms packets span that window. Cap allocation capacity as well
// as packet count so a burst can pin at most 16 KiB of speech payloads.
const MAX_HELD_SPEECH: usize = 4;
const MAX_HELD_BYTES: usize = 4096;
// After a stall, skip speech older than the normal PCM latency ceiling.
// At 16 kHz the queue holds 16 samples per millisecond.
const MAX_AGE_MS: Millis = (super::PLAYOUT_CAP / 16) as Millis;
// Every queued entry owns a distinct sequence in the replay window.
pub(super) const RELEASE_BUDGET: usize = WINDOW as usize + 1;

pub(super) struct Packet {
    pub header: RtpHeader,
    pub payload: Payload,
    pub arrived: Millis,
}

pub(super) enum Payload {
    Speech(Vec<u8>),
    OpusLoss,
}

pub(super) struct Arrival {
    pub header: RtpHeader,
    pub payload: Option<Payload>,
}

pub(super) enum Wake {
    Arrival(Arrival),
    Deadline { next_playout: Millis },
    BatchEnd,
}

#[derive(Default)]
pub(super) struct Release {
    arrival: Option<Arrival>,
    due: Option<u16>,
    before_underrun: Option<u16>,
    speech: Option<u16>,
}

impl Release {
    fn allows(&self, seq: u16, next: u16, codec: AudioCodec, needs_audio: bool) -> bool {
        let covers = |end: Option<u16>| end.is_some_and(|n| n.wrapping_sub(seq) as i16 >= 0);
        seq == next
            || covers(self.due)
            || (needs_audio && covers(self.before_underrun))
            // A codec correction can strand Opus behind a second gap.
            // Stop at the last speech packet so trailing loss markers
            // leave earlier speech a chance to arrive.
            || (codec == AudioCodec::Opus && covers(self.speech))
    }

    // Giving up on a repair early only helps if this tick can actually
    // start playback. A short packet can still leave the queue priming.
    pub fn check_priming(&mut self, media: &super::MediaState, switches: u16) {
        let Some(pcm) = &media.pcm else { return };
        let (Some(_), Some(cursor)) = (self.before_underrun, &pcm.order.last) else {
            return;
        };
        let mut playout = pcm.playout;
        let mut samples = pcm.packet_samps;
        let mut queued = pcm.jitter.len();
        if queued >= playout.required(samples) {
            return;
        }
        let mut format = media.active_format;
        let candidates = pcm
            .order
            .held
            .iter()
            .filter_map(|packet| match &packet.payload {
                Payload::Speech(bytes) => Some(bytes.as_slice()),
                Payload::OpusLoss => None,
            });
        let inspect =
            switches < super::CODEC_FLAP_LIMIT && media.codec_probe.can_decide(candidates, format);
        let mut span = cursor.timing.preview(media.audio.format);
        let mut probe = media.codec_probe.clone();
        let mut retained = queued - pcm.concealment.iter().map(|r| r.len()).sum::<usize>();
        let mut mlow_cadence = pcm.decoder.last_packet_samps();
        let mut next = cursor.timing.sequence.wrapping_add(1);
        for packet in &pcm.order.held {
            let seq = packet.header.sequence_number;
            while next != seq && cursor.timing.is_skipped(next) {
                next = next.wrapping_add(1);
            }
            if !self.allows(seq, next, format.codec, queued < playout.required(samples)) {
                break;
            }
            next = seq.wrapping_add(1);
            let output = match &packet.payload {
                Payload::OpusLoss => samples,
                Payload::Speech(bytes) => {
                    let interval = span(packet.header);
                    let pt = packet.header.payload_type;
                    let codec = format.inbound_codec(pt, bytes);
                    let escape = codec == AudioCodec::Opus && format.payload_is_mlow_escape(bytes);
                    let count = match codec {
                        AudioCodec::Mlow => {
                            let (output, report) = super::mlow::MlowDecoder::preview_packet(
                                bytes,
                                pt == super::RTP_PAYLOAD_TYPE_MLOW_RED,
                                &mut mlow_cadence,
                                inspect,
                            );
                            samples = mlow_cadence;
                            if let Some(report) = report {
                                if report.produced() {
                                    retained += output;
                                }
                                if report.decoded > 0 {
                                    queued += output;
                                    continue;
                                }
                            }
                            output
                        }
                        AudioCodec::Opus if media.foreign_audio.is_some() => {
                            let shape = if escape {
                                let Ok(toc) = opus_toc_from_mlow(bytes) else {
                                    continue;
                                };
                                shape_with_toc(toc, &bytes[1..])
                            } else {
                                crate::voip::opus_packet_shape(bytes)
                            };
                            samples = shape
                                .and_then(|s| s.total_samples(format.rtp_clock_rate))
                                .unwrap_or(format.samples_per_frame)
                                as usize;
                            // Only the stateful decoder can tell speech from a
                            // rejection. Its replacement fills this slot but
                            // cannot be counted on to survive a codec change.
                            samples
                        }
                        AudioCodec::Opus => 0,
                    };
                    // A content correction drops only replacement intervals.
                    if inspect
                        && !escape
                        && let Some(to) = probe.observe(
                            bytes,
                            format.codec,
                            interval,
                            format.rtp_clock_rate,
                            format.rtp_timestamp_step,
                        )
                        && let Some(target) = media.audio.format.sibling_for(to)
                    {
                        format = target;
                        queued = retained;
                        if queued == 0 {
                            playout.after_purge();
                        }
                        continue;
                    }
                    count
                }
            };
            queued += output;
        }
        if queued < playout.required(samples) {
            self.before_underrun = None;
        }
    }
}

#[derive(Default)]
pub(super) struct Order {
    last: Option<Cursor>,
    held: VecDeque<Packet>,
    retired: Vec<Retired>,
    returning: Option<u32>,
}

struct Retired {
    ssrc: u32,
    sequence: u16,
    left: Millis,
}

struct Cursor {
    timing: SpeechTiming,
    latest_arrival: Millis,
}

impl Order {
    pub fn has_held(&self) -> bool {
        !self.held.is_empty()
    }

    pub fn discard_for_switch(&mut self, stats: &mut super::CallMediaStats) {
        self.discard_matching(stats, |_| true);
        self.returning = None;
    }

    fn discard_matching(
        &mut self,
        stats: &mut super::CallMediaStats,
        discard: impl Fn(&Packet) -> bool,
    ) {
        let Some(last) = self.last.as_mut() else {
            return;
        };
        // SRTP already accepted these slots. No retransmit can fill them.
        self.held.retain(|packet| {
            if !discard(packet) {
                return true;
            }
            last.timing.mark_skipped(packet.header);
            stats.audio_reorder_dropped = stats.audio_reorder_dropped.saturating_add(1);
            false
        });
    }

    pub fn accepts_repair(&self, header: RtpHeader, payload: &[u8]) -> bool {
        self.last
            .as_ref()
            .is_none_or(|last| last.timing.accepts_repair(header, payload))
    }

    fn discard_held(&mut self, stats: &mut super::CallMediaStats) {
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
        self.last
            .as_ref()
            .is_some_and(|last| last.timing.ssrc != ssrc)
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
            let advancing = (header.sequence_number.wrapping_sub(old.sequence) as i16) > 0;
            // One delayed packet can look like a handover. Require fresh
            // progress from the old source and a missed interval on the
            // active one before discarding its queued speech.
            if !advancing
                || self.returning != Some(old.ssrc)
                || now.saturating_sub(last.latest_arrival) < cadence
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
            ssrc: last.timing.ssrc,
            sequence: self
                .held
                .back()
                .map_or(last.timing.sequence, |p| p.header.sequence_number),
            left: now,
        });
        self.discard_held(stats);
        self.last = None;
        true
    }

    fn offer(
        &mut self,
        arrival: Arrival,
        now: Millis,
        codec: AudioCodec,
        stats: &mut super::CallMediaStats,
    ) -> Option<Packet> {
        let h = arrival.header;
        let packet = |payload| Packet {
            header: h,
            payload,
            arrived: now,
        };
        let Some(last) = &mut self.last else {
            // Only valid speech may establish the sequence after a rekey.
            return arrival
                .payload
                .filter(|p| matches!(p, Payload::Speech(_)))
                .map(packet);
        };
        if last.timing.ssrc != h.ssrc {
            return None;
        }
        let delta = h.sequence_number.wrapping_sub(last.timing.sequence) as i16;
        if delta <= 0 {
            if arrival.payload.is_some() {
                stats.audio_reorder_dropped = stats.audio_reorder_dropped.saturating_add(1);
            }
            return None;
        }
        let Some(payload) = arrival.payload else {
            last.latest_arrival = last.latest_arrival.max(now);
            self.returning = None;
            last.timing.mark_skipped(h);
            return None;
        };
        last.timing.expire_before(h.sequence_number);
        let packet = packet(payload);
        let step = h.sequence_number.wrapping_sub(last.timing.sequence);
        if step == 1 {
            return Some(packet);
        }
        if let Payload::Speech(bytes) = &packet.payload {
            // Keep native Opus latency unchanged. MLow waits to protect its
            // predictor only for gaps that fit the queue. Bypassing a
            // nonempty queue could skip earlier speech.
            if self.held.is_empty()
                && (codec == AudioCodec::Opus || usize::from(step) > MAX_HELD_SPEECH + 1)
            {
                return Some(packet);
            }
            if bytes.capacity() > MAX_HELD_BYTES {
                last.timing.mark_skipped(h);
                stats.audio_reorder_dropped = stats.audio_reorder_dropped.saturating_add(1);
                return None;
            }
        }
        // The SRTP replay window already excluded duplicates. Sort only
        // within a short forward window so both RTP counters may wrap.
        let index = self.held.partition_point(|p| {
            p.header.sequence_number.wrapping_sub(last.timing.sequence) < step
        });
        last.latest_arrival = last.latest_arrival.max(packet.arrived);
        self.returning = None;
        self.held.insert(index, packet);
        None
    }

    pub fn begin(&mut self, now: Millis, wake: Wake, stats: &mut super::CallMediaStats) -> Release {
        if !self.held.is_empty() {
            self.discard_matching(stats, |p| now.saturating_sub(p.arrived) > MAX_AGE_MS);
        }
        let mut release = Release::default();
        if let Wake::Arrival(arrival) = wake {
            release.arrival = Some(arrival);
            return release;
        }
        // Arrival times can run backwards in sequence order. Locate the last
        // slot each trigger can release before draining the queue.
        for p in &self.held {
            let seq = p.header.sequence_number;
            if matches!(p.payload, Payload::Speech(_)) {
                release.speech = Some(seq);
            }
            if let Wake::Deadline { next_playout } = wake {
                if now.saturating_sub(p.arrived) >= HOLD_MS {
                    release.due = Some(seq);
                } else if next_playout.saturating_sub(p.arrived) > HOLD_MS {
                    release.before_underrun = Some(seq);
                }
            }
        }
        release
    }

    pub fn ready(
        &mut self,
        now: Millis,
        release: &mut Release,
        codec: AudioCodec,
        needs_audio: bool,
        stats: &mut super::CallMediaStats,
    ) -> Option<Packet> {
        // Deliver accepted speech before advancing the window past it.
        if let Some(arrival) = &release.arrival
            && let Some(first) = self.held.front()
            && first.header.ssrc == arrival.header.ssrc
            && arrival
                .header
                .sequence_number
                .wrapping_sub(first.header.sequence_number) as i16
                >= WINDOW as i16
        {
            return self.held.pop_front();
        }
        let speech = matches!(
            release.arrival.as_ref().and_then(|a| a.payload.as_ref()),
            Some(Payload::Speech(_))
        );
        if let Some(arrival) = release.arrival.take()
            && let Some(packet) = self.offer(arrival, now, codec, stats)
        {
            return Some(packet);
        }
        // Loss markers retain no payload. They must neither displace
        // speech nor disappear before the decoder accounts for them.
        if speech && self.held.len() >= MAX_HELD_SPEECH {
            release.due = self
                .held
                .iter()
                .rev()
                .filter(|p| matches!(p.payload, Payload::Speech(_)))
                .nth(MAX_HELD_SPEECH - 1)
                .map(|p| p.header.sequence_number);
        }
        let seq = self.held.front()?.header.sequence_number;
        let next = self.last.as_ref()?.timing.sequence.wrapping_add(1);
        // Recheck the cushion after each decode. One release can cover this
        // tick and leave the next gap open for repairs.
        if release.allows(seq, next, codec, needs_audio) {
            return self.held.pop_front();
        }
        None
    }

    pub fn commit(&mut self, packet: &Packet, format: super::AudioFormat) -> Option<u32> {
        let Packet {
            header, arrived, ..
        } = *packet;
        self.returning = None;
        let Some(last) = self
            .last
            .as_mut()
            .filter(|last| last.timing.ssrc == header.ssrc)
        else {
            self.last = Some(Cursor {
                timing: SpeechTiming::new(header),
                latest_arrival: arrived,
            });
            return None;
        };
        let span = match packet.payload {
            Payload::Speech(_) => last.timing.speech(header, format),
            Payload::OpusLoss => {
                last.timing.conceal(header);
                None
            }
        };
        last.latest_arrival = last.latest_arrival.max(arrived);
        span
    }
}

// Blend over 5 ms to soften the splice while leaving 15 ms of the
// returning block untouched. The same window scores candidate periods.
const OVERLAP: usize = 80;
// Cover up to two missing 60 ms packets before a repeated pitch can
// turn a longer pause into a sustained buzz.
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
        // At 16 kHz, lags of 40 to 240 samples cover about 67 to 400 Hz
        // within one block of history.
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
        // Require the repeat to halve the squared error of silence.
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
