//! Opt-in receive-led uplink for direct, encoded MLow voice calls.
use super::toc::parse_mlow_toc;
use super::{MlowPcmFrame, MlowSwbBackend, MlowSwbDecoder};
use crate::voip::{AudioFormat, EncodedAudioFrame};
use bytes::Bytes;

/// One encoder history per uninterrupted run of 32 kHz audio.
pub trait MlowSwbEncoder: Sized {
    /// Return None if the encoder is unavailable.
    fn new() -> Option<Self>;
    /// One 60 ms mono packet including the TOC, without RTP or RED.
    fn encode(&mut self, pcm: &[i16; 1920]) -> Option<Bytes>;
}

struct Stream {
    ssrc: u32,
    seq: u16,
    next_timestamp: u32,
    observed_ms: u64,
    consecutive: u8,
}

impl Stream {
    fn fresh(&self, now_ms: u64) -> bool {
        now_ms
            .checked_sub(self.observed_ms)
            .is_some_and(|age| age < 600)
    }
}

/// Experimental compatibility heuristic, not a negotiated codec mode.
/// The peer's ability to send SWB does not establish that it can receive it.
/// If both peers wait for SWB, neither will upgrade. Use only on a known
/// compatible direct call and never share an instance across calls.
///
/// Supply monotonic times in milliseconds. Pass the current result of
/// `CallHandle::direct_peer_supports_mlow()` at both boundaries. The application
/// owns packet ordering, mute, microphone conversion and wideband fallback.
/// The RTP clock stays at 16 kHz (960 ticks per 60 ms).
pub struct MlowSwbDuplex<D, E> {
    decoder: MlowSwbDecoder<D>,
    stream: Option<Stream>,
    encoder: Option<E>,
    failed: bool,
}

impl<D: MlowSwbBackend, E: MlowSwbEncoder> Default for MlowSwbDuplex<D, E> {
    fn default() -> Self {
        Self {
            decoder: MlowSwbDecoder::new(),
            stream: None,
            encoder: None,
            failed: false,
        }
    }
}

impl<D: MlowSwbBackend, E: MlowSwbEncoder> MlowSwbDuplex<D, E> {
    /// Forget stream history after a handover or codec change. A failed
    /// encoder stays retired until a new call creates a new instance.
    pub fn reset(&mut self) {
        self.decoder.reset();
        self.stream = None;
        self.encoder = None;
    }

    /// Call on mute and discard queued microphone data in the application.
    pub fn reset_sender(&mut self) {
        self.encoder = None;
        if let Some(s) = &mut self.stream {
            s.consecutive = 0;
        }
    }

    /// Feed each packet once, in playout order. A multi-frame envelope
    /// contributes at most one observation. Invalid authentication metadata
    /// never reaches the codec. Non-MLow packets need their normal decoder.
    pub fn decode(
        &mut self,
        packet: &EncodedAudioFrame,
        now_ms: u64,
        peer_mlow: bool,
    ) -> Option<Vec<MlowPcmFrame>> {
        let Some(ssrc) = packet.authenticated_voice_ssrc.filter(|_| {
            packet.format == AudioFormat::MLOW_16KHZ_60MS
                && packet.sender.is_none()
                && packet.device.is_none()
                && packet.pid.is_none()
        }) else {
            self.reset();
            return None;
        };
        if let Some(s) = &self.stream {
            if s.ssrc != ssrc || !s.fresh(now_ms) {
                self.reset();
            } else if !matches!(packet.sequence_number.wrapping_sub(s.seq), 1..=32767) {
                // A late duplicate must not rewind the decoder or extend freshness.
                self.reset_sender();
                return None;
            }
        }
        let Some(frames) = self.decoder.decode(packet) else {
            self.reset();
            return None;
        };
        let (first, last) = frames.first().zip(frames.last())?;
        // Durations are validated by MlowSwbDecoder. Its timestamps include
        // the offset to the start of a multi-frame packet, even across wrap.
        let next_timestamp = last
            .timestamp
            .wrapping_add(last.samples.len() as u32 * 16_000 / last.sample_rate);
        let previous = self.stream.as_ref().filter(|s| {
            s.seq.wrapping_add(1) == packet.sequence_number && s.next_timestamp == first.timestamp
        });
        let consecutive = if peer_mlow
            && frames
                .iter()
                .all(|f| f.sample_rate == 32_000 && f.report.decoded > 0)
        {
            previous.map_or(1, |s| s.consecutive.saturating_add(1))
        } else {
            0
        };
        if consecutive < 3 {
            self.encoder = None;
        }
        self.stream = Some(Stream {
            ssrc,
            seq: packet.sequence_number,
            next_timestamp,
            observed_ms: now_ms,
            consecutive,
        });
        Some(frames)
    }

    /// Try one SWB packet after three consecutive decoded packets. On None
    /// send the same audio through the negotiated base encoder instead.
    /// Do not call this when muted or when the selected codec is not MLow.
    pub fn encode(&mut self, pcm: &[i16; 1920], now_ms: u64, peer_mlow: bool) -> Option<Bytes> {
        if !peer_mlow || !self.stream.as_ref().is_some_and(|s| s.fresh(now_ms)) {
            self.reset_sender();
            return None;
        }
        if self.failed || self.stream.as_ref()?.consecutive < 3 {
            return None;
        }
        if self.encoder.is_none() {
            self.encoder = E::new();
        }
        let packet = self
            .encoder
            .as_mut()
            .and_then(|e| e.encode(pcm))
            .filter(|p| {
                if !(2..=1276).contains(&p.len()) {
                    return false;
                }
                let toc = parse_mlow_toc(p[0]);
                !toc.std_opus
                    && !toc.sid
                    && !toc.stereo
                    && toc.sample_rate == 32_000
                    && toc.frame_ms == 60
            });
        if packet.is_none() {
            self.failed = true;
            self.encoder = None;
        }
        packet
    }
}
