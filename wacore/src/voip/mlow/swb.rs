//! Optional receive adapter for applications that consume encoded MLow audio.
use super::decoder::{MAX_PACKET_SAMPS, MlowDecoder, MlowFrameReport};
use super::multiframe::{is_multiframe, split_multiframe};
use super::red::depack_split_red;
use super::toc::{MlowToc, parse_mlow_toc};
use crate::voip::rtp::RTP_PAYLOAD_TYPE_MLOW_RED;
use crate::voip::{AudioCodec, AudioRtpProfile, EncodedAudioFrame};

/// Application-provided mono MLow decoder.
///
/// Implement this on a local wrapper around the application's codec. Treat all
/// compressed input as untrusted, including when calling native code.
pub trait MlowSwbBackend: Sized {
    /// Start a fresh stream at 16,000 or 32,000 Hz. The decoder must handle
    /// 10, 20, 60 and 120 ms frames at the requested rate using one history.
    /// Return None if the rate is unavailable.
    fn new(sample_rate: u32) -> Option<Self>;

    /// Decode one complete frame (TOC included) to normalized mono PCM. On
    /// rejection return None and keep the predictor at the last good frame.
    fn decode(&mut self, frame: &[u8]) -> Option<Vec<f32>>;
}

/// One sub-frame in playout order. A packet can contain more than one rate.
#[derive(Debug)]
pub struct MlowPcmFrame {
    /// Start of this sub-frame on the 16 kHz RTP clock, including wraparound.
    pub timestamp: u32,
    /// PCM rate in Hz, independent of the RTP clock.
    pub sample_rate: u32,
    /// Mono samples at the declared rate, including silence on concealment.
    pub samples: Vec<f32>,
    /// Outcome for this sub-frame only. The built-in decoder counts internal
    /// 20 ms frames and the backend counts complete frames. Use the sample
    /// count and rate to measure duration.
    pub report: MlowFrameReport,
}

/// Per-stream decoder for clients using encoded audio on direct calls.
/// Each rate keeps its own predictor across duration and rate changes.
/// Backend availability is checked once per rate until reset. If unavailable
/// at 16 kHz, [MlowDecoder] handles 20, 60 and 120 ms frames and 10 ms frames
/// are concealed. The application handles resampling and playout. Encoded
/// endpoints also require an application-provided transmit source. Route
/// Opus separately, even when it arrives on the shared audio payload type.
///
/// ```
/// use wacore::voip::{EncodedAudioFrame, mlow::{MlowSwbBackend, MlowSwbDecoder}};
///
/// fn receive<B: MlowSwbBackend>(decoder: &mut MlowSwbDecoder<B>,
///     packet: &EncodedAudioFrame, mut play: impl FnMut(u32, u32, &[f32])) {
///     if let Some(frames) = decoder.decode(packet) {
///         for frame in frames {
///             play(frame.timestamp, frame.sample_rate, &frame.samples);
///         }
///     }
/// }
/// ```
pub struct MlowSwbDecoder<B> {
    wideband: Option<Decoder<B>>,
    superwideband: Option<Decoder<B>>,
}

enum Decoder<B> {
    Builtin(Box<MlowDecoder>),
    External(B),
    Unsupported,
}

impl<B: MlowSwbBackend> Default for MlowSwbDecoder<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B: MlowSwbBackend> MlowSwbDecoder<B> {
    pub fn new() -> Self {
        Self {
            wideband: None,
            superwideband: None,
        }
    }

    /// Call on a source change or stream discontinuity.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Feed one MLow payload in sequence order. Returns None for an unsupported
    /// format or invalid envelope before advancing either decoder. Individual
    /// body failures instead occupy their declared duration with silence.
    /// Only a zero main time offset is supported for SplitRed.
    pub fn decode(&mut self, packet: &EncodedAudioFrame) -> Option<Vec<MlowPcmFrame>> {
        if packet.codec != AudioCodec::Mlow
            || packet.format.rtp_profile != AudioRtpProfile::Mlow
            || packet.format.channels != 1
            || packet.format.rtp_clock_rate != 16_000
            || !packet.format.is_valid()
            || packet.payload_type > 127
            || !packet.format.accepts_rtp_payload_type(packet.payload_type)
        {
            return None;
        }
        let main = match packet.payload_type {
            RTP_PAYLOAD_TYPE_MLOW_RED => {
                let main = depack_split_red(&packet.data).ok()?;
                // Do not guess at the time unit of a nonzero main offset.
                if main.time_code != 0 {
                    return None;
                }
                main.data
            }
            _ => &packet.data[..],
        };
        if !is_multiframe(main) {
            let toc = mono_toc(main)?;
            return Some(vec![self.decode_one(main, toc, packet.timestamp)]);
        }

        // The timestamp names the LAST sub-frame. Validate the entire envelope
        // first, including mixed durations, before touching predictor history.
        let frames = split_multiframe(main).ok()?;
        let mut total = 0;
        let mut last_start = 0;
        for frame in &frames {
            last_start = total;
            total += mono_toc(frame)?.frame_ms as u32 * 16;
        }
        if total as usize > MAX_PACKET_SAMPS {
            return None;
        }
        let mut timestamp = packet.timestamp.wrapping_sub(last_start);
        let mut output = Vec::with_capacity(frames.len());
        for frame in frames {
            let toc = parse_mlow_toc(frame[0]);
            output.push(self.decode_one(frame, toc, timestamp));
            timestamp = timestamp.wrapping_add(toc.frame_ms as u32 * 16);
        }
        Some(output)
    }

    fn decode_one(&mut self, frame: &[u8], toc: MlowToc, timestamp: u32) -> MlowPcmFrame {
        let sample_rate = toc.sample_rate as u32;
        let count = (sample_rate / 1000) as usize * toc.frame_ms as usize;
        let mut report = MlowFrameReport::default();
        let samples = if toc.sid {
            report.inactive_or_sid = 1;
            vec![0.0; count]
        } else if let Some((pcm, outcome)) = self.decode_active(frame, sample_rate, count) {
            report = outcome;
            pcm
        } else {
            report.concealed = 1;
            vec![0.0; count]
        };
        MlowPcmFrame {
            timestamp,
            sample_rate,
            samples,
            report,
        }
    }

    fn decode_active(
        &mut self,
        frame: &[u8],
        sample_rate: u32,
        count: usize,
    ) -> Option<(Vec<f32>, MlowFrameReport)> {
        if !(2..=1276).contains(&frame.len()) {
            return None;
        }
        let slot = match sample_rate {
            16_000 => &mut self.wideband,
            32_000 => &mut self.superwideband,
            _ => return None,
        };
        match slot.get_or_insert_with(|| match B::new(sample_rate) {
            Some(backend) => Decoder::External(backend),
            None if sample_rate == 16_000 => Decoder::Builtin(Box::default()),
            None => Decoder::Unsupported,
        }) {
            Decoder::Unsupported => None,
            Decoder::Builtin(_) if count == 160 => None,
            Decoder::Builtin(decoder) => {
                let pcm = decoder.decode(frame);
                Some((pcm, decoder.take_frame_report()))
            }
            Decoder::External(backend) => {
                let pcm = backend.decode(frame)?;
                if !valid_pcm(&pcm, count) {
                    // A contract violation can advance this rate's predictor.
                    *slot = None;
                    return None;
                }
                Some((pcm, external_report()))
            }
        }
    }
}

fn external_report() -> MlowFrameReport {
    MlowFrameReport {
        decoded: 1,
        ..MlowFrameReport::default()
    }
}

fn valid_pcm(samples: &[f32], count: usize) -> bool {
    samples.len() == count && samples.iter().all(|s| (-1.0..=1.0).contains(s))
}

fn mono_toc(frame: &[u8]) -> Option<MlowToc> {
    let header = *frame.first()?;
    let toc = parse_mlow_toc(header);
    // A nested envelope must not turn into a SID, even for a truncated header.
    (!toc.std_opus && !toc.stereo && header & 0x82 != 0x82).then_some(toc)
}

#[cfg(test)]
mod tests {
    use super::super::{MlowSwbDuplex, MlowSwbEncoder};
    use super::*;
    use crate::voip::rtp::{RTP_PAYLOAD_TYPE_MLOW, RTP_PAYLOAD_TYPE_MLOW_SEPARATE};
    use crate::voip::{AudioFormat, MlowEncoder};
    use bytes::Bytes;

    // Track which predictor was used, without linking a codec into wacore.
    struct Probe {
        rate: u32,
        history: u8,
    }
    impl MlowSwbBackend for Probe {
        fn new(rate: u32) -> Option<Self> {
            Some(Self { rate, history: 0 })
        }

        fn decode(&mut self, frame: &[u8]) -> Option<Vec<f32>> {
            let toc = parse_mlow_toc(frame[0]);
            assert_eq!(self.rate, toc.sample_rate as u32);
            assert!(!toc.sid && !toc.stereo && !toc.std_opus);
            let count = self.rate as usize / 1000 * toc.frame_ms as usize;
            match frame[1] {
                0 => None,
                1 => Some(vec![0.0; count - 1]),
                2 => Some(vec![f32::NAN; count]),
                3 => Some(vec![1.01; count]),
                _ => {
                    self.history += 1;
                    Some(vec![f32::from(self.history) / 8.0; count])
                }
            }
        }
    }

    fn packet(data: &[u8]) -> EncodedAudioFrame {
        EncodedAudioFrame::builder()
            .format(AudioFormat::MLOW_16KHZ_60MS)
            .codec(AudioCodec::Mlow)
            .data(Bytes::copy_from_slice(data))
            .payload_type(RTP_PAYLOAD_TYPE_MLOW)
            .sequence_number(1)
            .timestamp(80)
            .marker(false)
            .build()
    }

    #[test]
    fn native_rates_and_durations() {
        for (header, rate, count) in [
            (0x40, 16_000, 160),
            (0x60, 32_000, 320),
            (0x68, 32_000, 640),
            (0x70, 32_000, 1920),
            (0x78, 32_000, 3840),
        ] {
            let mut d = MlowSwbDecoder::<Probe>::new();
            let mut p = packet(&[header, 7]);
            p.payload_type = RTP_PAYLOAD_TYPE_MLOW_SEPARATE;
            let frames = d.decode(&p).unwrap();
            assert_eq!(frames.len(), 1);
            let f = &frames[0];
            assert_eq!(
                (f.timestamp, f.sample_rate, f.samples.len()),
                (80, rate, count)
            );
            assert_eq!(f.report.decoded, 1);
        }
    }

    #[test]
    fn wideband_duration_switches_keep_one_predictor() {
        let mut d = MlowSwbDecoder::<Probe>::new();
        let mut timestamp = 0u32;
        for (i, (toc, frame_ms)) in [(0x40, 10), (0x48, 20), (0x50, 60), (0x58, 120), (0x40, 10)]
            .into_iter()
            .enumerate()
        {
            let mut p = packet(&[toc, 7]);
            p.timestamp = timestamp;
            let frames = d.decode(&p).unwrap();
            assert_eq!(frames[0].timestamp, timestamp);
            assert_eq!(frames[0].sample_rate, 16_000);
            assert_eq!(frames[0].samples.len(), frame_ms * 16);
            assert!(
                frames[0]
                    .samples
                    .iter()
                    .all(|sample| *sample == (i + 1) as f32 / 8.0)
            );
            assert_eq!(frames[0].report.decoded, 1);
            timestamp += frame_ms as u32 * 16;
        }
    }

    #[test]
    fn negotiated_bare_payload_type_and_split_red() {
        let mut d = MlowSwbDecoder::<Probe>::new();
        let mut p = packet(&[0x60, 7]);
        p.format.rtp_payload_type = 110;
        assert!(d.decode(&p).is_none());
        p.payload_type = 110;
        assert_eq!(d.decode(&p).unwrap()[0].samples[0], 0.125);

        p.payload_type = RTP_PAYLOAD_TYPE_MLOW_SEPARATE;
        assert_eq!(d.decode(&p).unwrap()[0].samples[0], 0.25);
        p.payload_type = 109;
        assert!(d.decode(&p).is_none());
        p.format.rtp_payload_type = 128;
        p.payload_type = 128;
        assert!(d.decode(&p).is_none());
        p.payload_type = RTP_PAYLOAD_TYPE_MLOW_SEPARATE;
        assert!(d.decode(&p).is_none());
        p.format = AudioFormat::MLOW_16KHZ_60MS;
        p.format.sample_rate = 0;
        assert!(d.decode(&p).is_none());
        p.format = AudioFormat::MLOW_16KHZ_60MS;

        p.format.rtp_payload_type = RTP_PAYLOAD_TYPE_MLOW_RED;
        p.payload_type = RTP_PAYLOAD_TYPE_MLOW_RED;
        assert!(d.decode(&p).is_none()); // Bare payload cannot bypass SplitRed.
        p.data = Bytes::from_static(&[0, 0x60, 7]);
        assert_eq!(d.decode(&p).unwrap()[0].samples[0], 0.375);
    }

    #[test]
    fn red_main_uses_last_subframe_timestamp_on_wrap() {
        let mut d = MlowSwbDecoder::<Probe>::new();
        let mut p = packet(&[
            0x80, 2, 0, 0x60, 7, 0xa2, 3, 2, 2, 0x60, 7, 0x68, 7, 0x40, 7,
        ]);
        p.payload_type = RTP_PAYLOAD_TYPE_MLOW_RED;
        let frames = d.decode(&p).unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].timestamp, 80u32.wrapping_sub(480));
        assert_eq!(frames[1].timestamp, 80u32.wrapping_sub(320));
        assert_eq!(frames[2].timestamp, 80);
        assert_eq!(frames[0].samples, vec![0.125; 320]);
        assert_eq!(frames[1].samples, vec![0.25; 640]);
        assert_eq!(frames[2].samples, vec![0.125; 160]);
    }

    #[test]
    fn reject_unknown_red_offset_without_advancing_history() {
        let mut d = MlowSwbDecoder::<Probe>::new();
        let mut p = packet(&[1, 0x60, 7]);
        p.payload_type = RTP_PAYLOAD_TYPE_MLOW_RED;
        assert!(d.decode(&p).is_none());
        p.data = Bytes::from_static(&[0, 0x60, 7]);
        let frames = d.decode(&p).unwrap();
        assert_eq!(frames[0].timestamp, p.timestamp);
        assert_eq!(frames[0].samples[0], 0.125);
    }

    #[test]
    fn refuse_invalid_envelopes_before_advancing_the_first_frame() {
        let mut d = MlowSwbDecoder::<Probe>::new();
        for bad in [
            &[][..],
            &[0xa2],
            &[0xa2, 2, 20],
            &[0xa2, 2, 2, 0x60, 7, 0x78, 7],
            &[0xa2, 2, 2, 0x60, 7, 0x61, 7],
            &[0xa2, 1, 0xa2, 1, 0x60, 7],
            &[0xc0, 7],
        ] {
            assert!(d.decode(&packet(bad)).is_none());
        }
        let mut p = packet(&[0x60, 7]);
        p.codec = AudioCodec::Opus;
        assert!(d.decode(&p).is_none());
        p.codec = AudioCodec::Mlow;
        p.format.rtp_clock_rate = 48_000;
        assert!(d.decode(&p).is_none());
        let mut red = packet(&[0x80]);
        red.payload_type = RTP_PAYLOAD_TYPE_MLOW_RED;
        assert!(d.decode(&red).is_none());
        assert!(d.wideband.is_none() && d.superwideband.is_none());
    }

    #[test]
    fn rejected_switch_and_sid_preserve_history_until_reset() {
        let mut d = MlowSwbDecoder::<Probe>::new();
        let p = packet(&[0x60, 7]);
        assert_eq!(d.decode(&p).unwrap()[0].samples[0], 0.125);
        for data in [&[0x40, 0][..], &[0x60, 0], &[0x60], &[0x60; 1277]] {
            let frames = d.decode(&packet(data)).unwrap();
            assert_eq!(frames[0].report.concealed, 1);
            assert_eq!(
                frames[0].samples,
                vec![0.0; if data[0] == 0x40 { 160 } else { 320 }]
            );
        }
        let sid = d.decode(&packet(&[0xb0])).unwrap();
        assert_eq!(sid[0].report.inactive_or_sid, 1);
        assert_eq!(sid[0].samples, vec![0.0; 1920]);
        assert_eq!(d.decode(&p).unwrap()[0].samples[0], 0.25);
        d.reset();
        assert_eq!(d.decode(&p).unwrap()[0].samples[0], 0.125);
    }

    #[test]
    fn invalid_backend_output_is_concealed_and_its_state_discarded() {
        let mut d = MlowSwbDecoder::<Probe>::new();
        for bad in 1..=3 {
            let p = packet(&[0x60, 7]);
            assert_eq!(d.decode(&p).unwrap()[0].samples[0], 0.125);
            let frames = d.decode(&packet(&[0x60, bad])).unwrap();
            assert_eq!(frames[0].report.concealed, 1);
            assert_eq!(frames[0].samples, vec![0.0; 320]);
        }
    }

    #[test]
    fn rate_switches_and_invalid_output_isolate_predictors() {
        let mut d = MlowSwbDecoder::<Probe>::new();
        for (toc, body, expected) in [
            (0x40, 7, 0.125),
            (0x60, 7, 0.125),
            (0x50, 7, 0.25),
            (0x70, 7, 0.25),
            (0x40, 1, 0.0),
            (0x60, 7, 0.375),
            (0x40, 7, 0.125),
        ] {
            assert_eq!(
                d.decode(&packet(&[toc, body])).unwrap()[0].samples[0],
                expected
            );
        }
        d.reset();
        for toc in [0x40, 0x60] {
            assert_eq!(d.decode(&packet(&[toc, 7])).unwrap()[0].samples[0], 0.125);
        }
    }

    struct SuperwidebandOnly(Probe);

    impl MlowSwbBackend for SuperwidebandOnly {
        fn new(sample_rate: u32) -> Option<Self> {
            if sample_rate == 32_000 {
                Probe::new(sample_rate).map(Self)
            } else {
                None
            }
        }

        fn decode(&mut self, frame: &[u8]) -> Option<Vec<f32>> {
            self.0.decode(frame)
        }
    }

    #[test]
    fn ordinary_wideband_matches_the_builtin_decoder_when_backend_is_unavailable() {
        let mut d = MlowSwbDecoder::<SuperwidebandOnly>::new();
        let mut control = MlowDecoder::new();
        let mut encoder = MlowEncoder::new();
        let p = packet(&[0x60, 7]);
        d.decode(&p).unwrap();
        for i in 0..3 {
            let payload = encoder.encode(&[0.05; 960]).unwrap();
            let frames = d.decode(&packet(&payload)).unwrap();
            assert_eq!(frames[0].samples, control.decode(&payload));
            assert_eq!(frames[0].report, control.take_frame_report());
            assert_ne!(frames[0].report.decoded, 0);

            let short = d.decode(&packet(&[0x40, 7])).unwrap();
            assert_eq!(short[0].samples, vec![0.0; 160]);
            assert_eq!(short[0].report.concealed, 1);
            assert_eq!(d.decode(&p).unwrap()[0].samples[0], (i + 2) as f32 / 8.0);
        }
        d.reset();
        assert_eq!(d.decode(&p).unwrap()[0].samples[0], 0.125);
    }

    struct Sender;
    impl MlowSwbEncoder for Sender {
        fn new() -> Option<Self> {
            Some(Self)
        }
        fn encode(&mut self, pcm: &[i16; 1920]) -> Option<Bytes> {
            match pcm[0] {
                0 => Some(Bytes::from_static(&[0x70, 7])),
                1 => None,
                2 => Some(Bytes::from_static(&[0x50, 7])),
                3 => Some(Bytes::from_static(&[0x70])),
                4 => Some(Bytes::from_static(&[0x71, 7])),
                _ => Some(Bytes::from_static(&[0xf0, 7])),
            }
        }
    }

    fn direct(seq: u16) -> EncodedAudioFrame {
        let mut p = packet(&[0x70, 7]);
        p.authenticated_voice_ssrc = Some(10);
        p.sequence_number = seq;
        p.timestamp = u32::from(seq).wrapping_mul(960);
        p
    }

    fn ready() -> MlowSwbDuplex<Probe, Sender> {
        let mut d = MlowSwbDuplex::default();
        for i in 1..=3 {
            d.decode(&direct(i), u64::from(i) * 60, true).unwrap();
        }
        d
    }

    #[test]
    fn swb_requires_both_capability_and_fresh_media() {
        let mut d = MlowSwbDuplex::<Probe, Sender>::default();
        let pcm = [0; 1920];
        for i in 0..6 {
            let now = u64::from(i) * 60;
            d.decode(&direct(i), now, i >= 3).unwrap();
            assert_eq!(d.encode(&pcm, now, true).is_some(), i == 5);
        }
        assert!(d.encode(&pcm, 899, true).is_some());
        assert!(d.encode(&pcm, 900, true).is_none());
        assert!(ready().encode(&pcm, 180, false).is_none());
        assert!(ready().encode(&pcm, 179, true).is_none());
        let mut d = ready();
        d.reset_sender();
        assert!(d.encode(&pcm, 180, true).is_none());
        for value in 1..=5 {
            let mut d = ready();
            assert!(d.encode(&[value; 1920], 180, true).is_none());
            assert!(d.encode(&pcm, 181, true).is_none());
        }
    }

    #[test]
    fn swb_loses_evidence_on_discontinuities_and_invalid_input() {
        for case in 0..13 {
            let mut d = ready();
            let mut p = direct(4);
            match case {
                0 => p.authenticated_voice_ssrc = None,
                1 => p.authenticated_voice_ssrc = Some(20),
                2 => p.pid = Some(1),
                3 => p.sequence_number = 3,
                4 => p.sequence_number = 5,
                5 => p.timestamp += 1,
                6 => p.data = Bytes::from_static(&[0x50, 7]),
                7 => p.data = Bytes::from_static(&[0x70, 0]),
                8 => p.data = Bytes::from_static(&[0xb0]),
                9 => p.data = Bytes::from_static(&[0xc0, 7]),
                10 => p.data = Bytes::new(),
                11 => p.codec = AudioCodec::Opus,
                _ => p.data = Bytes::from_static(&[0xa2, 2, 2, 0x70, 7, 0x50, 7]),
            }
            let frames = d.decode(&p, 240, true);
            if matches!(case, 0 | 2 | 3) {
                assert!(frames.is_none());
            }
            assert!(d.encode(&[0; 1920], 240, true).is_none(), "case {case}");
        }
    }

    #[test]
    fn swb_counts_envelopes_once_across_both_wraps() {
        let mut d = MlowSwbDuplex::<Probe, Sender>::default();
        for i in 0..3u16 {
            let mut p = direct(u16::MAX.wrapping_add(i));
            p.data = Bytes::from_static(&[0xa2, 2, 2, 0x60, 7, 0x60, 7]);
            p.timestamp = 0u32.wrapping_sub(160).wrapping_add(u32::from(i) * 320);
            let now = u64::from(i) * 20;
            assert_eq!(d.decode(&p, now, true).unwrap().len(), 2);
            assert_eq!(d.encode(&[0; 1920], now, true).is_some(), i == 2);
        }
    }
}
