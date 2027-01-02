//! Minimal binding to the pinned SMPL codec. One native sample rate per
//! instance. Never feed an RTP header, RED wrapper, SID or Opus escape here.
//!
//! This example runs on synthetic data only. Set MLOW_REFERENCE_DIR to
//! a clean local checkout of edgardmessias/opus_mlow at
//! 93e91a74c0a2af610d8313a85e2c811081a73f93. Run
//! `cargo test -p mlow-swb-example --lib`. No C code enters wacore.
//! The reference implementation has not been audited for network use.
#![cfg(smpl_reference)]

use bytes::Bytes;
use std::{ffi::c_void, sync::OnceLock};
use wacore::voip::mlow::{MlowSwbBackend, MlowSwbDuplex, MlowSwbEncoder};

/// Offline reference backend for experiments with synthetic inputs.
/// Only available in this unpublished example when explicitly built
/// against the pinned native library. No codec is registered globally.
pub fn reference_duplex() -> MlowSwbDuplex<impl MlowSwbBackend, impl MlowSwbEncoder> {
    MlowSwbDuplex::<Decoder, Encoder>::default()
}

#[repr(C)]
#[derive(Default)]
struct Range {
    buf: *mut u8,
    storage: u32,
    end_offs: u32,
    end_window: u32,
    nend_bits: i32,
    nbits_total: i32,
    offs: u32,
    rng: u32,
    val: u32,
    ext: u32,
    rem: i32,
    error: i32,
}

#[repr(C)]
struct Control {
    channels: i32,
    internal_channels: i32,
    output_hz: i32,
    internal_hz: i32,
    duration_ms: i32,
    lpc_postfilter: i32,
    last_channel: i32,
}

unsafe extern "C" {
    fn smpl_CreateCodec() -> i32;
    fn smpl_Get_Decoder_Size(n: *mut i32) -> i32;
    fn smpl_InitDecoder(state: *mut c_void) -> i32;
    fn swb_ec_dec_init(ec: *mut Range, input: *mut u8, n: u32);
    fn smpl_Decode(
        state: *mut c_void,
        ctrl: *mut Control,
        loss: i32,
        new_packet: i32,
        ec: *mut Range,
        toc: u8,
        output: *mut i16,
        n: *mut i32,
    ) -> i32;
    fn smpl_check_end_result(ec: *mut c_void) -> i32;
}

#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Block([u8; 64]);

mod encoder;
use encoder::Encoder;

fn initialize() -> Option<()> {
    static READY: OnceLock<bool> = OnceLock::new();
    // SAFETY: initialize the shared tables once across send and receive.
    // Never free them while an instance might still be using them.
    READY
        .get_or_init(|| unsafe { smpl_CreateCodec() == 0 })
        .then_some(())
}

struct Decoder {
    hz: i32,
    state: Vec<Block>,
    backup: Vec<Block>,
}

impl Decoder {
    fn new(hz: i32) -> Option<Self> {
        if !matches!(hz, 16_000 | 32_000) {
            return None;
        }
        initialize()?;
        static SIZE: OnceLock<Option<usize>> = OnceLock::new();
        // SAFETY: the codec is initialized and size is writable.
        let n = (*SIZE.get_or_init(|| unsafe {
            let mut size = 0;
            (smpl_Get_Decoder_Size(&mut size) == 0 && size > 0).then_some(size as usize)
        }))?;
        let mut state = vec![Block([0; 64]); n.div_ceil(64)];
        // SAFETY: aligned, owned, zeroed storage at least the requested size.
        if unsafe { smpl_InitDecoder(state.as_mut_ptr().cast()) } != 0 {
            return None;
        }
        Some(Self {
            hz,
            backup: state.clone(),
            state,
        })
    }

    /// Decode one bounded mono packet at its native rate. A rejected packet
    /// must not alter the pitch, excitation or synthesis of the next one.
    fn decode(&mut self, packet: &[u8]) -> Option<Vec<f32>> {
        let (&toc, body) = packet.split_first()?;
        if toc & 0x81 != 0
            || !(1..=1275).contains(&body.len())
            || self.hz != 16_000 * (1 + i32::from((toc >> 5) & 1))
        {
            return None;
        }
        let ms = [10, 20, 60, 120][usize::from((toc >> 3) & 3)];
        let expected = self.hz / 1000 * ms;
        let mut control = Control {
            channels: 1,
            internal_channels: 1,
            output_hz: self.hz,
            internal_hz: self.hz,
            duration_ms: ms,
            lpc_postfilter: 0,
            last_channel: 1,
        };
        let mut ec = Range::default();
        let mut payload = body.to_vec();
        let mut output = [0i16; 3840];
        let mut count = expected;
        self.backup.copy_from_slice(&self.state);
        // SAFETY: the pinned ec_ctx and smpl_DecControlStruct layouts are
        // mirrored above. Input stays live throughout; mono 120 ms at 32 kHz
        // is the maximum output. The state is exclusive, with no file I/O
        // or external allocations owned by the decoder in this configuration.
        let ok = unsafe {
            swb_ec_dec_init(&mut ec, payload.as_mut_ptr(), payload.len() as u32);
            smpl_Decode(
                self.state.as_mut_ptr().cast(),
                &mut control,
                0,
                1,
                &mut ec,
                toc,
                output.as_mut_ptr(),
                &mut count,
            ) == 0
                && count == expected
                && smpl_check_end_result((&raw mut ec).cast()) == 0
        };
        if !ok {
            self.state.copy_from_slice(&self.backup);
            return None;
        }
        Some(
            output[..count as usize]
                .iter()
                .map(|&s| f32::from(s) / 32768.0)
                .collect(),
        )
    }
}

impl MlowSwbBackend for Decoder {
    fn new(rate: u32) -> Option<Self> {
        Self::new(rate.try_into().ok()?)
    }

    fn decode(&mut self, frame: &[u8]) -> Option<Vec<f32>> {
        self.decode(frame)
    }
}

impl MlowSwbEncoder for Encoder {
    fn new() -> Option<Self> {
        Self::new()
    }

    fn encode(&mut self, pcm: &[i16; 1920]) -> Option<Bytes> {
        self.encode(pcm, 24_000).map(Bytes::copy_from_slice)
    }
}

#[test]
fn reference_uplink_round_trip() {
    use wacore::voip::{AudioCodec, AudioFormat, EncodedAudioFrame};
    let mut peer = Encoder::new().unwrap();
    let mut receiver = Decoder::new(32_000).unwrap();
    let mut duplex = reference_duplex();
    let mut sent = 0;
    let mut energy = 0.0;
    for i in 0..12u16 {
        let now = u64::from(i) * 60;
        let pcm = std::array::from_fn(|j| {
            let t = (usize::from(i) * 1920 + j) as f32 / 32_000.0;
            (9000.0 * (std::f32::consts::TAU * 437.0 * t).sin()) as i16
        });
        let packet = EncodedAudioFrame::builder()
            .format(AudioFormat::MLOW_16KHZ_60MS)
            .codec(AudioCodec::Mlow)
            .payload_type(120)
            .authenticated_voice_ssrc(1)
            .sequence_number(i)
            .timestamp(u32::from(i) * 960)
            .marker(false)
            .data(Bytes::copy_from_slice(peer.encode(&pcm, 24_000).unwrap()))
            .build();
        let frames = duplex.decode(&packet, now, true).unwrap();
        assert_eq!(frames[0].report.decoded, 1);
        assert_eq!(frames[0].samples.len(), 1920);
        if i == 6 {
            duplex.reset_sender();
        }
        let tx = duplex.encode(&pcm, now, true);
        assert_eq!(tx.is_some(), matches!(i, 2..=5 | 9..=11));
        if let Some(tx) = tx {
            let decoded = receiver.decode(&tx).unwrap();
            assert_eq!(decoded.len(), 1920);
            energy += decoded.iter().map(|s| s * s).sum::<f32>();
            sent += 1;
        }
    }
    assert_eq!(sent, 7);
    assert!(energy > 1.0);
    assert!(duplex.encode(&[0; 1920], 1260, true).is_none());
}
