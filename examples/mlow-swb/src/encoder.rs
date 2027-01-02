//! Native mono SWB send. The returned packet includes the MLow TOC.
use super::{Block, Range, initialize};
use std::ffi::c_void;

// smpl_structs.h at 93e91a7. Keep even unused control and output fields.
#[repr(C)]
#[derive(Default)]
struct EncoderControl {
    channels: i32,
    internal_channels: i32,
    api_hz: i32,
    max_hz: i32,
    min_hz: i32,
    packet_ms: i32,
    bitrate: i32,
    secondary_rate: i32,
    main_rate: i32,
    fec_rate: i32,
    loss_percent: i32,
    complexity: i32,
    secondary_complexity: i32,
    inband_fec: i32,
    lbrr_coded: i32,
    dtx: i32,
    cbr: i32,
    max_bits: i32,
    to_mono: i32,
    opus_can_switch: i32,
    reduced_dependency: i32,
    highpass_hz: i32,
    subframe_importance: f32,
    flatness_threshold: i32,
    noise_speed: i32,
    vad_non_binary: i32,
    vad_sharpness: i32,
    fec_compensation: i32,
    internal_hz: i32,
    prev_hz: i32,
    allow_switch: i32,
    stereo_width: i32,
    switch_ready: i32,
    signal_type: i32,
    offset: i32,
}
const _: () = assert!(size_of::<EncoderControl>() == 140);

unsafe extern "C" {
    fn smpl_Get_Encoder_Size(size: *mut i32) -> i32;
    fn smpl_InitEncoder(state: *mut c_void, ctrl: *mut EncoderControl) -> i32;
    fn swb_ec_enc_init(ec: *mut Range, buf: *mut u8, size: u32);
    fn swb_ec_enc_done(ec: *mut Range);
    fn smpl_Encode(
        state: *mut c_void,
        ctrl: *mut EncoderControl,
        input: *const i16,
        samples: i32,
        ec: *mut Range,
        toc: *mut u8,
        bytes: *mut i32,
        prefill: i32,
        activity: i32,
    ) -> i32;
}

/// One channel, one call. Native state holds pointers into its own allocation,
/// so never clone or resize the storage after initialization.
pub(super) struct Encoder {
    state: Box<[Block]>,
    ctrl: EncoderControl,
    packet: [u8; 1275],
}

impl Encoder {
    pub(super) fn new() -> Option<Self> {
        initialize()?;
        let mut size = 0;
        // SAFETY: initialized library and writable size out-parameter.
        if unsafe { smpl_Get_Encoder_Size(&mut size) } != 0 || size <= 0 {
            return None;
        }
        let mut enc = Self {
            state: vec![Block([0; 64]); (size as usize).div_ceil(64)].into_boxed_slice(),
            ctrl: EncoderControl::default(),
            packet: [0; 1275],
        };
        enc.reset().then_some(enc)
    }

    /// Discard analysis history at mute boundaries.
    fn reset(&mut self) -> bool {
        self.ctrl = EncoderControl {
            channels: 1,
            internal_channels: 1,
            api_hz: 32_000,
            internal_hz: 32_000,
            max_hz: 32_000,
            min_hz: 32_000,
            packet_ms: 60,
            bitrate: 24_000,
            complexity: 5,
            highpass_hz: 35,
            max_bits: 1274 * 8,
            ..Default::default()
        };
        // SAFETY: exclusive, aligned state of at least the native allocation size.
        unsafe { smpl_InitEncoder(self.state.as_mut_ptr().cast(), &mut self.ctrl) == 0 }
    }

    pub(super) fn encode(&mut self, pcm: &[i16], target_bps: u32) -> Option<&[u8]> {
        if pcm.len() != 1920 || !(16_000..=28_000).contains(&target_bps) {
            return None;
        }
        self.ctrl.bitrate = target_bps as i32;
        let mut ec = Range::default();
        self.packet.fill(0);
        let mut size = self.packet.len() as i32;
        let (toc, body) = self.packet.split_first_mut()?;
        // SAFETY: SMPL consumes exactly 60 ms of mono PCM synchronously.
        // The range writer is bounded to the disjoint payload following the TOC.
        unsafe {
            swb_ec_enc_init(&mut ec, body.as_mut_ptr(), body.len() as u32);
            if smpl_Encode(
                self.state.as_mut_ptr().cast(),
                &mut self.ctrl,
                pcm.as_ptr(),
                1920,
                &mut ec,
                toc,
                &mut size,
                0,
                1,
            ) != 0
            {
                return None;
            }
            swb_ec_enc_done(&mut ec);
        }
        if ec.error != 0 || *toc & 0xb9 != 0x30 || size < 2 {
            return None;
        }
        self.packet.get(..size as usize)
    }
}
