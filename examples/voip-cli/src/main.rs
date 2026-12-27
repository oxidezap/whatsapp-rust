//! VoIP example for testing the call stack.
//!
//! Audio is bridged to the system through `cpal` (cross-platform; ALSA on Linux,
//! CoreAudio on macOS, WASAPI on Windows). `cpal` is a dev-dependency, so it is
//! linked only for this example and never reaches consumers of the library.
//! VIDEO is bridged through `ffmpeg`/`ffplay` subprocesses (must be on PATH when
//! `--video` is used): ffmpeg encodes the webcam / a file / a test pattern to H.264
//! and ffplay renders the peer's stream — the library only transports encoded AUs.
//!
//! Subcommands (all accept a trailing `--video`):
//!
//! ```text
//! loopback [--video]  Mic → Opus → E2E-SRTP protect → unprotect → Opus → speaker.
//!                     Exercises the whole media stack locally; NO WhatsApp connection.
//!                     With --video: ffmpeg source → AU splitter → ffplay window instead.
//! listen [accept] [--video]  Connect, print incoming calls; reject (default) or accept.
//!                     With --video an accepted call answers with video media too.
//! call <jid> [--video]  Place a call; with --video it is a video call from the start.
//!
//! cargo run -p whatsapp-rust-voip-cli --release -- loopback
//! ```
//!
//! During a live call, single-key commands on stdin (terminal only): `v` toggles video
//! (upgrade / accept a pending peer request / downgrade), `q` hangs up.
//! Env: `WA_VIDEO_INPUT` = `testsrc` | file/URL | webcam device (default: OS webcam);
//! `WA_VIDEO_SINK` = `window` (default) | `file` | `none`; optional quality overrides:
//! `WA_VIDEO_SIZE`, `WA_VIDEO_FPS`, `WA_VIDEO_BITRATE_KBPS`, `WA_VIDEO_SINK_FPS`.
//! `WA_AUDIO_CODEC` = `mlow` (default when available) | `opus`.
//!
//! The inbound path is the library facade: `client.voip().accept(&call).audio(mic,
//! speaker).start()` returns a `CallHandle` and the library owns preaccept/accept signaling, callKey
//! decrypt, the relay socket, the sans-IO engine, and the task lifetime. This example only supplies
//! the cpal audio device / ffmpeg pipes and reacts to engine events.

// The usage line is this binary's output, not a diagnostic to route through `log`.
#![allow(clippy::print_stderr)]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Result, anyhow, bail};
#[cfg(feature = "voip-opus")]
use bytes::Bytes;
use log::{debug, error, info, warn};
use portable_atomic::AtomicU64;
use wacore::types::call::{CallAction, IncomingCall};
use wacore::types::events::{Event, EventHandler};
use wacore::voip::CallEvent;
#[cfg(all(feature = "voip-opus", feature = "voip-mlow"))]
use wacore::voip::MlowDecoder;
#[cfg(all(feature = "voip-opus", feature = "voip-mlow"))]
use wacore::voip::rtp::RTP_PAYLOAD_TYPE_MLOW_RED;
use whatsapp_rust::prelude::*;
#[cfg(feature = "voip-opus")]
use whatsapp_rust::voip::KeyframeUrgency;
use whatsapp_rust::voip::audio::{WaOpusDecoder, WaOpusEncoder};
#[cfg(feature = "voip-opus")]
use whatsapp_rust::voip::session::{MediaPipeline, MediaPipelineParams};
#[cfg(feature = "voip-opus")]
use whatsapp_rust::voip::{AudioCodec, EncodedAudioFrame};
use whatsapp_rust::voip::{
    AudioFormat, CallHandle, CallTermination, VideoState, VideoUpgradeToken,
};

mod video;
use video::VideoOpts;

const FRAME_SAMPLES: usize = 960; // 60 ms @ 16 kHz
const WA_RATE: u32 = 16_000;
#[cfg(feature = "voip-opus")]
const SSRC: u32 = 0x5741_0001;

#[cfg(not(any(feature = "voip-mlow", feature = "voip-opus")))]
compile_error!("enable at least one of voip-mlow or voip-opus");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioMode {
    #[cfg(feature = "voip-mlow")]
    Mlow,
    #[cfg(feature = "voip-opus")]
    OpusMlow,
    #[cfg(feature = "voip-opus")]
    OpusNative,
    #[cfg(feature = "voip-opus")]
    OpusRfc7587,
}

impl AudioMode {
    fn from_env() -> Result<Self> {
        let configured = std::env::var("WA_AUDIO_CODEC").ok();
        match configured
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            #[cfg(feature = "voip-mlow")]
            None | Some("mlow") => Ok(Self::Mlow),
            #[cfg(all(not(feature = "voip-mlow"), feature = "voip-opus"))]
            None => Self::opus_from_env(),
            #[cfg(feature = "voip-opus")]
            Some("opus") => Self::opus_from_env(),
            #[cfg(feature = "voip-opus")]
            Some("opus-pt111") => Ok(Self::OpusRfc7587),
            Some(other) => bail!(
                "WA_AUDIO_CODEC={other:?} is unavailable in this build; compile the matching \
                 voip-mlow/voip-opus feature"
            ),
        }
    }

    #[cfg(feature = "voip-opus")]
    fn opus_from_env() -> Result<Self> {
        match std::env::var("WA_AUDIO_PROFILE")
            .ok()
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("native") | Some("standard") | Some("pt120") => Ok(Self::OpusNative),
            Some("rfc7587") | Some("pt111") => Ok(Self::OpusRfc7587),
            Some("mlow") | Some("mlow-escape") => Ok(Self::OpusMlow),
            Some(other) => {
                bail!(
                    "unknown WA_AUDIO_PROFILE={other:?}; expected native (default), rfc7587, or mlow"
                )
            }
        }
    }

    fn name(self) -> &'static str {
        match self {
            #[cfg(feature = "voip-mlow")]
            Self::Mlow => "mlow",
            #[cfg(feature = "voip-opus")]
            Self::OpusMlow => "opus/mlow-escape",
            #[cfg(feature = "voip-opus")]
            Self::OpusNative => "opus-native/pt120",
            #[cfg(feature = "voip-opus")]
            Self::OpusRfc7587 => "opus-rfc7587/pt111",
        }
    }

    fn format(self) -> AudioFormat {
        match self {
            #[cfg(feature = "voip-mlow")]
            Self::Mlow => AudioFormat::MLOW_16KHZ_60MS,
            #[cfg(feature = "voip-opus")]
            Self::OpusMlow => AudioFormat::OPUS_MLOW_16KHZ_60MS,
            #[cfg(feature = "voip-opus")]
            Self::OpusNative => AudioFormat::OPUS_16KHZ_60MS,
            #[cfg(feature = "voip-opus")]
            Self::OpusRfc7587 => AudioFormat::OPUS_RFC7587_16KHZ_60MS,
        }
    }

    fn signaling_rate(self) -> u32 {
        self.format().signaling_rate
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let pid = std::process::id();
    // webrtc-sctp/-dtls log the DTLS Close Notify at the normal end of a call ("failed to read
    // packets on net_conn: Alert is Fatal or Close Notify"), which is benign teardown noise: the
    // call already ended via <terminate> and the disconnect is surfaced through CallEvent. Quiet
    // those crates to error so the demo output stays clean; RUST_LOG still overrides this.
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,webrtc_sctp=error,webrtc_dtls=error"),
    )
    .format(move |buf, record| {
        use std::io::Write;
        writeln!(
            buf,
            "{} pid={pid} [{:<5}] {}",
            wacore::time::now_utc().display_hms_millis(),
            record.level(),
            record.args()
        )
    })
    .init();
    info!("🦀 voip run pid={pid}");

    // Defensive Windows audio-timing hygiene: ask for a 1 ms system timer so the mic drain's sleep poll
    // is fine-grained rather than the default ~15.6 ms quantum (some environments still hand out the
    // coarse timer). Standard practice for low-latency audio on Windows (Chrome/Firefox/Skype); a no-op
    // everywhere else.
    #[cfg(target_os = "windows")]
    {
        #[link(name = "winmm")]
        unsafe extern "system" {
            fn timeBeginPeriod(period: u32) -> u32;
        }
        unsafe {
            timeBeginPeriod(1);
        }
    }

    // Codec work in a debug build can overrun the 60 ms frame budget on slower machines.
    #[cfg(debug_assertions)]
    warn!(
        "⚠ debug build: audio encoding may not keep up with realtime. Run VoIP with \
         `cargo run --release` for clean audio."
    );

    let args: Vec<String> = std::env::args().collect();
    let command = parse_cli(&args);
    if video_source_is_ignored(&command, std::env::var_os("WA_VIDEO_INPUT").is_some()) {
        warn!(
            "WA_VIDEO_INPUT is set, but --video is missing; outbound video is disabled. Keep \
             --video on the same shell command line."
        );
    }
    match command {
        CliCommand::Loopback { video: true } => {
            video::run_video_loopback(&VideoOpts::from_env().await?).await
        }
        CliCommand::Loopback { video: false } => run_loopback().await,
        CliCommand::Listen { accept, video } => run_bot(Mode::Listen { accept, video }).await,
        CliCommand::Call { jid, video } => {
            let jid = jid.parse::<Jid>().map_err(|e| anyhow!("bad jid: {e}"))?;
            run_bot(Mode::Call { jid, video }).await
        }
        CliCommand::Usage => {
            eprintln!("usage: voip <loopback | listen [accept] | call <jid>> [--video]");
            Ok(())
        }
    }
}

/// A parsed CLI invocation. Kept separate from `Mode` (and pure) so the argument classification —
/// including the `--video`-implies-accept rule that bit a real test run — is unit-testable.
#[derive(Debug, PartialEq, Eq)]
enum CliCommand {
    Loopback { video: bool },
    Listen { accept: bool, video: bool },
    Call { jid: String, video: bool },
    Usage,
}

/// Classify `argv` (including `argv[0]`). `--video` may appear anywhere. On `listen`, `--video`
/// IMPLIES `accept`: there is no reason to request video while rejecting every call, so
/// `listen --video` means "accept video calls" rather than silently rejecting them (the footgun a
/// user hit: the phone showed "no answer" because the reject went out).
fn parse_cli(argv: &[String]) -> CliCommand {
    let video = argv.iter().any(|a| a == "--video");
    let pos: Vec<&str> = argv
        .iter()
        .skip(1)
        .map(String::as_str)
        .filter(|a| *a != "--video")
        .collect();
    match pos.first().copied() {
        Some("loopback") => CliCommand::Loopback { video },
        Some("listen") => CliCommand::Listen {
            accept: pos.get(1).copied() == Some("accept") || video,
            video,
        },
        Some("call") => match pos.get(1) {
            Some(jid) => CliCommand::Call {
                jid: (*jid).to_string(),
                video,
            },
            None => CliCommand::Usage,
        },
        _ => CliCommand::Usage,
    }
}

fn video_source_is_ignored(command: &CliCommand, video_input_is_set: bool) -> bool {
    video_input_is_set
        && matches!(
            command,
            CliCommand::Loopback { video: false }
                | CliCommand::Listen {
                    accept: false,
                    video: false,
                }
        )
}

// ===================== cpal audio bridge =====================
//
// The engine speaks 16 kHz mono i16 in 960-sample (60 ms) frames; the OS audio device speaks its own
// native rate/channels/format. Two cpal streams bridge the two:
//
//   mic  : device input  -> downmix to mono -> decimate native_rate -> 16 kHz -> chunk to 960 frames
//   spkr : 16 kHz frames -> ring -> interpolate 16 kHz -> native_rate -> device format -> device out
//
// cpal's data callbacks run on a realtime audio thread and must not allocate. They use pre-sized
// reusable buffers (the mic accumulator, the speaker ring). The only per-call alloc is the 960-sample
// Vec handed to async_channel (one per 60 ms), which the trait API requires. cpal's `Stream` is
// `!Send` on some hosts, so each stream is owned by a dedicated std thread that parks until the call's
// channel is dropped (teardown), then drops the stream to stop the device.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{I24, Sample, SampleFormat, U24};
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer as _, Producer as _, Split as _};

/// Linear resample `src` (at `src_rate`) into the 16 kHz `out`, carrying a fractional read cursor
/// across calls so block boundaries don't click. Allocation-free: writes into the caller's `out`.
fn resample_into(src: &[i16], src_rate: u32, dst_rate: u32, pos: &mut f64, out: &mut Vec<i16>) {
    if src.is_empty() {
        return;
    }
    let step = src_rate as f64 / dst_rate as f64;
    // `pos` is the fractional index into a virtual stream; it started somewhere in the previous
    // block's tail, so rebase it into this block.
    let mut p = *pos;
    while p < src.len() as f64 {
        let i = p as usize;
        let frac = p - i as f64;
        let a = src[i] as f64;
        let b = if i + 1 < src.len() {
            src[i + 1] as f64
        } else {
            a
        };
        out.push((a + (b - a) * frac).round() as i16);
        p += step;
    }
    // Carry the leftover fraction (relative to the next block's start) so the next call continues
    // smoothly instead of restarting at 0.
    *pos = p - src.len() as f64;
}

/// Pick the device's default config and an i16-friendly stream config.
fn default_config(
    device: &cpal::Device,
    input: bool,
) -> Result<(cpal::StreamConfig, SampleFormat)> {
    let supported = if input {
        device.default_input_config()
    } else {
        device.default_output_config()
    }
    .map_err(|e| anyhow!("default config: {e}"))?;
    let format = supported.sample_format();
    Ok((supported.into(), format))
}

/// Open the default input device and stream 960-sample 16 kHz mono i16 frames over a channel.
///
/// Mirrors the speaker path: the realtime cpal callback only downmixes to mono and PUSHES into a
/// lock-free SPSC ring -- it never touches the async runtime, because a cross-thread send inside a
/// WASAPI input callback can silently wedge capture (cpal #970). An async drain task pops the ring,
/// decimates the native rate to 16 kHz, chunks into 960-sample frames, and feeds the channel. The
/// stream lives on a parked std thread that exits when the receiver is dropped (call ended).
fn spawn_mic() -> Result<async_channel::Receiver<Vec<i16>>> {
    let host = cpal::default_host();
    // Honor `WA_INPUT_DEVICE` (a name substring) to override a wrong/silent default endpoint, else use
    // the OS default. We only enumerate `input_devices()` when a name is requested: enumerating on
    // Linux/ALSA probes the legacy OSS plugin and prints harmless "Cannot open /dev/dsp" noise to
    // stderr (from libasound, not our logger), so the default path -- `default_input_device()`, which
    // does not enumerate -- avoids it entirely. When a name IS requested, a no-match error lists the
    // available inputs so the right substring can be found.
    let want = std::env::var("WA_INPUT_DEVICE")
        .ok()
        .filter(|s| !s.is_empty());
    let device = match &want {
        Some(want) => {
            let devices: Vec<cpal::Device> = host
                .input_devices()
                .map(|i| i.collect())
                .unwrap_or_default();
            let names: Vec<String> = devices
                .iter()
                .filter_map(|d| d.description().ok().map(|x| x.name().to_string()))
                .collect();
            devices
                .into_iter()
                .find(|d| d.description().is_ok_and(|x| x.name().contains(want.as_str())))
                .ok_or_else(|| {
                    anyhow!(
                        "no input device name contains WA_INPUT_DEVICE={want:?}; available inputs: {names:?}"
                    )
                })?
        }
        None => host
            .default_input_device()
            .ok_or_else(|| anyhow!("no default input device"))?,
    };
    let (config, format) = default_config(&device, true)?;
    let src_rate = config.sample_rate;
    let channels = config.channels as usize;
    info!(
        "🎤 cpal input: {} @ {src_rate} Hz, {channels} ch, {format:?}",
        device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "?".into())
    );

    let (tx, rx) = async_channel::bounded::<Vec<i16>>(3);

    // ~1 s of native-rate mono headroom: absorbs the callback's bursty deliveries so the drain (and
    // the channel) see a steady 60 ms cadence.
    let ring = HeapRb::<i16>::new(src_rate as usize);
    let (prod, mut cons) = ring.split();

    // Peak amplitude of the captured audio, for the one-shot silence check below.
    let peak = Arc::new(AtomicI32::new(0));
    // Cleared by the stream thread on ANY exit (build/play failure or teardown), so the drain stops
    // and the channel closes -- a stream that never starts must not leave the consumer waiting for
    // frames that will never come.
    let alive = Arc::new(AtomicBool::new(true));
    // Frames produced vs dropped because the downstream channel was full -- i.e. the engine (and behind
    // it the relay send) couldn't keep up, so captured audio was lost before transmit. `WA_AUDIO_DIAG=1`
    // logs the rate, surfacing send-side backpressure (the SEND counterpart to the playout underruns).
    let made = Arc::new(AtomicU64::new(0));
    let dropped = Arc::new(AtomicU64::new(0));
    let tx_drain = tx.clone();

    if std::env::var_os("WA_AUDIO_DIAG").is_some() {
        let (made, dropped, alive) = (made.clone(), dropped.clone(), alive.clone());
        tokio::spawn(async move {
            let (mut lm, mut ld) = (0u64, 0u64);
            while alive.load(Ordering::Relaxed) {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                let (m, d) = (
                    made.load(Ordering::Relaxed),
                    dropped.load(Ordering::Relaxed),
                );
                let (dm, dd) = (m - lm, d - ld);
                lm = m;
                ld = d;
                // Only surface real send backpressure; steady state (0 dropped) is silent.
                if dd > 0 {
                    warn!(
                        "🎤 mic->engine: {dd}/{dm} frames dropped (send backpressure) in the last 3s"
                    );
                }
            }
        });
    }

    // Async drain: ring -> resample(native -> 16 kHz) -> 960-frame chunks -> channel.
    {
        let (peak, alive, made, dropped) =
            (peak.clone(), alive.clone(), made.clone(), dropped.clone());
        tokio::spawn(async move {
            let mut pop_buf = vec![0i16; (src_rate as usize / 4).max(FRAME_SAMPLES)];
            let mut acc: Vec<i16> = Vec::with_capacity(FRAME_SAMPLES * 2);
            let mut pos = 0.0f64;
            loop {
                if !alive.load(Ordering::Relaxed) || tx_drain.is_closed() {
                    break;
                }
                let n = cons.pop_slice(&mut pop_buf);
                if n == 0 {
                    // Ring momentarily empty: yield briefly. The poll interval bounds the mic->engine
                    // forwarding latency/jitter, so keep it short (with the 1ms Windows timer above this
                    // sleep is accurate; on Linux it always was). 5ms keeps frame delivery near the
                    // audio clock without busy-spinning.
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    continue;
                }
                resample_into(&pop_buf[..n], src_rate, WA_RATE, &mut pos, &mut acc);
                while acc.len() >= FRAME_SAMPLES {
                    let rest = acc.split_off(FRAME_SAMPLES);
                    let frame = std::mem::replace(&mut acc, rest);
                    let p = frame.iter().map(|s| (*s as i32).abs()).max().unwrap_or(0);
                    peak.fetch_max(p, Ordering::Relaxed);
                    made.fetch_add(1, Ordering::Relaxed);
                    // Drop on full: loss tolerant. Steady state keeps the channel near-empty.
                    if tx_drain.try_send(frame).is_err() {
                        dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        });
    }

    // One-shot silence check: if a few seconds in the callback is firing but every captured sample is
    // zero, the OS is handing us silence -- typically a Windows mic-privacy block on a desktop app, or
    // the wrong input endpoint. Warn ONCE (not a recurring diagnostic) with what to try.
    {
        let (peak, alive) = (peak.clone(), alive.clone());
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            if alive.load(Ordering::Relaxed) && peak.load(Ordering::Relaxed) == 0 {
                warn!(
                    "🎤 microphone is capturing only silence. On Windows, allow desktop apps to use \
                     the mic (Settings > Privacy & security > Microphone), or select another device \
                     with WA_INPUT_DEVICE=<name substring>."
                );
            }
        });
    }

    // Teardown probe: once the call drops the receiver the channel closes, so the stream thread can
    // wake and free the input device instead of holding it until process exit.
    let teardown = tx.clone();
    let alive_thread = alive;
    // Build on a dedicated thread: the !Send stream must be created, played, and dropped there.
    std::thread::spawn(move || {
        match build_input_stream(&device, &config, format, channels, prod) {
            Ok(stream) => {
                if let Err(e) = stream.play() {
                    error!("mic stream play failed: {e}");
                } else {
                    // Hold the stream until the call drops its receiver (or the call ends), polling in
                    // short intervals (park alone never wakes on a channel close), then fall out of
                    // scope so the stream drops and frees the device.
                    while !teardown.is_closed() && alive_thread.load(Ordering::Relaxed) {
                        std::thread::park_timeout(std::time::Duration::from_millis(250));
                    }
                }
            }
            Err(e) => error!("mic stream build failed: {e}"),
        }
        // Signal the drain to stop (single exit, any reason) so the channel closes and the
        // consumer observes the mic ending instead of blocking forever on frames that never arrive.
        alive_thread.store(false, Ordering::Relaxed);
    });
    Ok(rx)
}

fn build_input_stream<P>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    channels: usize,
    mut prod: P,
) -> Result<cpal::Stream>
where
    P: ringbuf::traits::Producer<Item = i16> + Send + 'static,
{
    macro_rules! build {
        ($t:ty) => {{
            // Reusable mono scratch; reallocates only past the warmup size. The realtime callback does
            // NO async work and NO logging -- only a downmix and a lock-free push into the ring.
            let mut mono: Vec<i16> = Vec::with_capacity(2048);
            let err = |e| error!("mic stream error: {e}");
            device
                .build_input_stream(
                    config.clone(),
                    move |data: &[$t], _| {
                        mono.clear();
                        for frame in data.chunks(channels) {
                            // Downmix: average the channels into one i16.
                            let mut sum = 0i32;
                            for &s in frame {
                                sum += i16::from_sample(s) as i32;
                            }
                            mono.push((sum / channels as i32) as i16);
                        }
                        // Drop overflow: loss tolerant; the ring is full only if the drain fell behind.
                        let _ = prod.push_slice(&mono);
                    },
                    err,
                    None,
                )
                .map_err(|e| anyhow!("build input stream: {e}"))
        }};
    }
    match format {
        SampleFormat::I8 => build!(i8),
        SampleFormat::I16 => build!(i16),
        SampleFormat::I32 => build!(i32),
        SampleFormat::U8 => build!(u8),
        SampleFormat::U16 => build!(u16),
        SampleFormat::U32 => build!(u32),
        SampleFormat::I24 => build!(I24),
        SampleFormat::U24 => build!(U24),
        SampleFormat::F32 => build!(f32),
        SampleFormat::F64 => build!(f64),
        other => Err(anyhow!("unsupported input sample format {other:?}")),
    }
}

/// Open the default output device and play 16 kHz mono i16 frames pushed onto the returned channel.
///
/// An async drain task moves frames from the channel into a lock-free SPSC ring (resampling 16 kHz ->
/// native rate as it goes, allocation-free). cpal's realtime output callback pops mono i16 from the
/// ring and writes the device format, duplicating mono across channels. Underrun = silence. The
/// stream lives on a parked std thread that exits when the sender is dropped (call ended).
fn spawn_speaker() -> Result<async_channel::Sender<Vec<i16>>> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("no default output device"))?;
    let (config, format) = default_config(&device, false)?;
    let dst_rate = config.sample_rate;
    let channels = config.channels as usize;
    info!(
        "🔈 cpal output: {} @ {dst_rate} Hz, {channels} ch, {format:?}",
        device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "?".into())
    );

    // ~1 s of native-rate mono headroom: rides out DTX gaps and scheduling jitter.
    let ring = HeapRb::<i16>::new(dst_rate as usize);
    let (mut prod, cons) = ring.split();

    // Windows/WASAPI only: pre-roll ~100 ms of silence so the ring is never empty at the strict ~10 ms
    // WASAPI pull period. cpal opens the WASAPI shared-mode output with the minimal buffer
    // (hnsBufferDuration=0), and our drain refills in 60 ms bursts, so without headroom any Windows
    // scheduler jitter (default timer ~15.6 ms) drains the ring and the callback emits silence ->
    // choppy. ALSA/PipeWire already buffer ~100 ms, so this is gated to Windows to add ZERO latency on
    // Linux (where playout is already smooth). The cost is a one-time ~100 ms of output latency.
    #[cfg(target_os = "windows")]
    {
        let _ = prod.push_slice(&vec![0i16; dst_rate as usize / 10]);
    }

    let (tx, rx) = async_channel::bounded::<Vec<i16>>(64);
    // Set once the call drops the playout sender (the drain loop below ends), so the output thread
    // frees the device instead of holding it until process exit.
    let teardown = Arc::new(AtomicBool::new(false));
    let teardown_drain = teardown.clone();

    // Playout health counters: samples the WASAPI/ALSA output callback pulled, and how many of those
    // were underruns (ring empty -> silence -> choppy). `WA_AUDIO_DIAG=1` logs the rate periodically so
    // a choppy run shows whether the OUTPUT path is starving (the classic Windows/WASAPI failure) vs a
    // clean playout (then the gap is upstream: network/decode).
    let pops = Arc::new(AtomicU64::new(0));
    let underruns = Arc::new(AtomicU64::new(0));
    if std::env::var_os("WA_AUDIO_DIAG").is_some() {
        let (pops, underruns, teardown) = (pops.clone(), underruns.clone(), teardown.clone());
        tokio::spawn(async move {
            let (mut last_pops, mut last_under) = (0u64, 0u64);
            while !teardown.load(Ordering::Relaxed) {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                let (p, u) = (
                    pops.load(Ordering::Relaxed),
                    underruns.load(Ordering::Relaxed),
                );
                let (dp, du) = (p - last_pops, u - last_under);
                last_pops = p;
                last_under = u;
                let pct = if dp > 0 {
                    du as f64 * 100.0 / dp as f64
                } else {
                    0.0
                };
                // Only surface a genuinely choppy interval; a clean playout (~0% underruns) is silent.
                if pct >= 2.0 {
                    info!(
                        "🔈 playout: {du}/{dp} samples were underruns ({pct:.1}%) in the last 3s (high % = choppy output)"
                    );
                }
            }
        });
    }

    // Async drain: channel -> resample -> ring. Owns the ring producer.
    tokio::spawn(async move {
        let mut resampled: Vec<i16> = Vec::with_capacity(4096);
        let mut pos = 0.0f64;
        while let Ok(frame) = rx.recv().await {
            resampled.clear();
            resample_into(&frame, WA_RATE, dst_rate, &mut pos, &mut resampled);
            // Drop overflow: the ring is full only if playout fell badly behind (loss tolerant).
            let _ = prod.push_slice(&resampled);
        }
        teardown_drain.store(true, Ordering::Relaxed);
    });

    // Build/play the !Send output stream on a dedicated parked thread.
    std::thread::spawn(move || {
        let stream =
            match build_output_stream(&device, &config, format, channels, cons, pops, underruns) {
                Ok(s) => s,
                Err(e) => {
                    error!("speaker stream build failed: {e}");
                    return;
                }
            };
        if let Err(e) = stream.play() {
            error!("speaker stream play failed: {e}");
            return;
        }
        // Hold the stream until the drain signals teardown, then fall out of scope so the stream
        // drops and frees the output device.
        while !teardown.load(Ordering::Relaxed) {
            std::thread::park_timeout(std::time::Duration::from_millis(250));
        }
    });
    Ok(tx)
}

fn build_output_stream<C>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    channels: usize,
    mut cons: C,
    pops: Arc<AtomicU64>,
    underruns: Arc<AtomicU64>,
) -> Result<cpal::Stream>
where
    C: ringbuf::traits::Consumer<Item = i16> + Send + 'static,
{
    macro_rules! build {
        ($t:ty) => {{
            let err = |e| error!("speaker stream error: {e}");
            device
                .build_output_stream(
                    config.clone(),
                    move |data: &mut [$t], _| {
                        // Accumulate the underrun count locally (single-threaded RT callback) and
                        // publish once per callback, not per sample, to keep the hot path lock-free.
                        let mut under = 0u64;
                        for frame in data.chunks_mut(channels) {
                            // Pop one mono sample (silence on underrun) and fan it across channels.
                            let s: i16 = match cons.try_pop() {
                                Some(s) => s,
                                None => {
                                    under += 1;
                                    0
                                }
                            };
                            let v = <$t>::from_sample(s);
                            for out in frame.iter_mut() {
                                *out = v;
                            }
                        }
                        pops.fetch_add((data.len() / channels) as u64, Ordering::Relaxed);
                        if under > 0 {
                            underruns.fetch_add(under, Ordering::Relaxed);
                        }
                    },
                    err,
                    None,
                )
                .map_err(|e| anyhow!("build output stream: {e}"))
        }};
    }
    match format {
        SampleFormat::I8 => build!(i8),
        SampleFormat::I16 => build!(i16),
        SampleFormat::I32 => build!(i32),
        SampleFormat::U8 => build!(u8),
        SampleFormat::U16 => build!(u16),
        SampleFormat::U32 => build!(u32),
        SampleFormat::I24 => build!(I24),
        SampleFormat::U24 => build!(U24),
        SampleFormat::F32 => build!(f32),
        SampleFormat::F64 => build!(f64),
        other => Err(anyhow!("unsupported output sample format {other:?}")),
    }
}

// ===================== loopback (no WhatsApp) =====================

#[cfg(feature = "voip-opus")]
async fn run_loopback() -> Result<()> {
    info!(
        "voip loopback: mic → Opus → E2E-SRTP protect/unprotect → Opus → speaker. Ctrl+C to stop."
    );
    let mic = spawn_mic()?;
    let speaker = spawn_speaker()?;
    let mut enc = WaOpusEncoder::new()?;
    let mut dec = WaOpusDecoder::new()?;

    // A throwaway callKey; same LID both ways so the loopback round-trips.
    let call_key =
        wacore::types::byte_roles::CallKey::from_vec(rand::random::<[u8; 32]>().to_vec());
    let lid = "10000000000000:0@lid";
    let params = MediaPipelineParams {
        key_material: wacore::voip::e2e_srtp::SrtpKeyMaterial::Call(&call_key),
        self_lid: lid,
        peer_lid: lid,
        ssrc: SSRC,
        samples_per_packet: FRAME_SAMPLES as u32,
        warp_mi_tag_len: 4,
    };
    let mut send =
        MediaPipeline::new(&params).ok_or_else(|| anyhow!("callKey too short for E2E keys"))?;
    let mut recv =
        MediaPipeline::new(&params).ok_or_else(|| anyhow!("callKey too short for E2E keys"))?;

    let mut frames = 0u64;
    while let Ok(pcm) = mic.recv().await {
        let opus = enc.encode(&pcm)?;
        let packet = send.protect_audio(&opus);
        // The recv tracker derives the ROC per packet, so this stays correct past a 16-bit wrap.
        if let Some((_, opus_out)) = recv.unprotect_audio(&packet) {
            let out = dec.decode(&opus_out)?;
            let _ = speaker.send(out.to_vec()).await;
        }
        frames += 1;
        if frames.is_multiple_of(100) {
            info!(
                "{frames} frames piped through the voip stack ({}s)",
                frames * 60 / 1000
            );
        }
    }
    Ok(())
}

#[cfg(not(feature = "voip-opus"))]
async fn run_loopback() -> Result<()> {
    bail!("loopback requires the voip-opus feature")
}

// ===================== live call / listen =====================

#[cfg(feature = "voip-opus")]
fn spawn_opus_bridge(
    mic: async_channel::Receiver<Vec<i16>>,
    speaker: async_channel::Sender<Vec<i16>>,
    audio: AudioMode,
) -> Result<(
    async_channel::Receiver<Bytes>,
    async_channel::Sender<EncodedAudioFrame>,
)> {
    let mlow_escape = audio == AudioMode::OpusMlow;
    let mut encoder = if mlow_escape {
        WaOpusEncoder::new_mlow_escape()?
    } else {
        WaOpusEncoder::new()?
    };
    let mut decoder = WaOpusDecoder::new()?;
    let (encoded_tx, encoded_rx) = async_channel::bounded::<Bytes>(3);
    let (playout_tx, playout_rx) = async_channel::bounded::<EncodedAudioFrame>(3);

    tokio::task::spawn_blocking(move || {
        while let Ok(pcm) = mic.recv_blocking() {
            match encoder.encode(&pcm).map(Bytes::from) {
                Ok(payload) => {
                    if encoded_tx.send_blocking(payload).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    warn!("Opus encode failed: {error}");
                }
            }
        }
    });
    tokio::task::spawn_blocking(move || {
        #[cfg(feature = "voip-mlow")]
        let mut mlow_decoder = MlowDecoder::new();
        #[cfg(not(feature = "voip-mlow"))]
        let mut mlow_warning_logged = false;
        while let Ok(frame) = playout_rx.recv_blocking() {
            match frame.codec {
                AudioCodec::Opus => match if mlow_escape {
                    decoder.decode_mlow_escape(&frame.data)
                } else {
                    decoder.decode(&frame.data)
                } {
                    Ok(pcm) => {
                        let _ = speaker.try_send(pcm.to_vec());
                    }
                    Err(error) => warn!("Opus decode failed: {error}"),
                },
                AudioCodec::Mlow => {
                    #[cfg(feature = "voip-mlow")]
                    {
                        mlow_decoder.set_redundancy(i32::from(
                            frame.payload_type == RTP_PAYLOAD_TYPE_MLOW_RED,
                        ));
                        let pcm = mlow_decoder
                            .decode(&frame.data)
                            .into_iter()
                            .map(|sample| (sample * 32767.0).clamp(-32768.0, 32767.0) as i16)
                            .collect();
                        let _ = speaker.try_send(pcm);
                    }
                    #[cfg(not(feature = "voip-mlow"))]
                    if !mlow_warning_logged {
                        warn!(
                            "peer selected MLOW inbound audio; this Opus-only binary will keep the call but cannot play it"
                        );
                        mlow_warning_logged = true;
                    }
                }
                _ => {}
            }
        }
    });

    Ok((encoded_rx, playout_tx))
}

#[cfg(feature = "voip-opus")]
fn spawn_fallback_opus_decoder(
    speaker: async_channel::Sender<Vec<i16>>,
) -> Option<async_channel::Sender<Bytes>> {
    let mut decoder = match WaOpusDecoder::new() {
        Ok(decoder) => decoder,
        Err(error) => {
            error!("failed to initialize fallback Opus decoder: {error}");
            return None;
        }
    };
    let (payload_tx, payload_rx) = async_channel::bounded::<Bytes>(3);
    tokio::task::spawn_blocking(move || {
        while let Ok(payload) = payload_rx.recv_blocking() {
            match decoder.decode_mlow_escape(&payload) {
                Ok(pcm) => {
                    let _ = speaker.try_send(pcm.to_vec());
                }
                Err(error) => debug!("failed to decode MLOW escape payload: {error}"),
            }
        }
    });
    Some(payload_tx)
}

enum Mode {
    Listen { accept: bool, video: bool },
    Call { jid: Jid, video: bool },
}

/// Drives calls off the typed `Event::IncomingCall` (no raw-node forwarding needed): on an offer it
/// answers signaling then hands the MEDIA plane to the library facade
/// (`client.voip().accept(..).audio(..).start()`). The facade owns the relay socket, callKey decrypt,
/// engine, and termination; this example supplies the mic/speaker and keeps handles for its UI.
struct CallObserver {
    client: Arc<Client>,
    accept: bool,
    audio: AudioMode,
    /// `--video`: start/answer calls with video media and auto-accept peer upgrade requests.
    video: bool,
    /// Per-call UI bookkeeping. The client's `CallRegistry` owns media termination.
    state: Arc<Mutex<CallState>>,
}

#[derive(Default)]
struct CallState {
    /// Live calls' handles by call-id.
    handles: HashMap<String, Arc<CallHandle>>,
    /// Registration order; the last live entry is the stdin UI target.
    call_order: Vec<String>,
    /// The stdin `v` toggle's view of each call's video: pending peer request vs our video live.
    video_ui: HashMap<String, VideoUi>,
    starting: HashSet<String>,
    /// Prevents a late startup from resurrecting media after the peer ended the call.
    terminated_during_startup: HashSet<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum VideoUi {
    /// The peer asked for video (`UpgradeRequestV2`); `v` accepts it.
    PendingPeerRequest(VideoUpgradeToken),
    /// Our video plane is up; `v` downgrades.
    Active,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InboundMediaFailureStage {
    /// Microphone, speaker, codec bridge, or video endpoints failed before the facade took ownership.
    LocalPreparation,
    /// `accept().start()` ran, so its generation-aware guard owns peer teardown.
    Facade,
}

fn should_reject_failed_media_start(
    stage: InboundMediaFailureStage,
    peer_already_ended: bool,
) -> bool {
    stage == InboundMediaFailureStage::LocalPreparation && !peer_already_ended
}

impl CallObserver {
    fn new(client: Arc<Client>, accept: bool, video: bool, audio: AudioMode) -> Self {
        Self {
            client,
            accept,
            audio,
            video,
            state: Arc::new(Mutex::new(CallState::default())),
        }
    }
}

fn lock_call_state(state: &Mutex<CallState>) -> std::sync::MutexGuard<'_, CallState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn begin_call_startup(state: &Arc<Mutex<CallState>>, call_id: &str) {
    let mut st = lock_call_state(state);
    st.starting.insert(call_id.to_string());
    st.terminated_during_startup.remove(call_id);
}

fn complete_call_startup(state: &Arc<Mutex<CallState>>, call_id: &str) -> bool {
    let mut st = lock_call_state(state);
    st.starting.remove(call_id);
    st.terminated_during_startup.remove(call_id)
}

fn record_peer_terminate(state: &Arc<Mutex<CallState>>, call_id: &str) {
    let mut st = lock_call_state(state);
    if st.starting.contains(call_id) {
        st.terminated_during_startup.insert(call_id.to_string());
    }
    st.handles.remove(call_id);
    st.video_ui.remove(call_id);
    st.call_order.retain(|id| id != call_id);
}

fn peer_terminated_during_startup(state: &Arc<Mutex<CallState>>, call_id: &str) -> bool {
    lock_call_state(state)
        .terminated_during_startup
        .contains(call_id)
}

fn mark_call_most_recent(order: &mut Vec<String>, call_id: &str) {
    order.retain(|id| id != call_id);
    order.push(call_id.to_string());
}

/// Register a handle for UI control and remove it when the library-owned call ends.
async fn register_handle(state: &Arc<Mutex<CallState>>, cid: String, handle: Arc<CallHandle>) {
    if complete_call_startup(state, &cid) {
        // The library also sees the terminate, but this closes a handle created after that teardown.
        handle.hangup_local().await;
        info!("◾ discarded media startup for already-ended call {cid}");
        return;
    }
    {
        let mut st = lock_call_state(state);
        st.handles.insert(cid.clone(), handle.clone());
        mark_call_most_recent(&mut st.call_order, &cid);
    }
    let state = state.clone();
    tokio::spawn(async move {
        handle.wait_ended().await;
        {
            let mut st = lock_call_state(&state);
            // Remove only if it is still OUR handle: a same-call-id replacement may now own this slot
            // (its own cleanup will remove it), so we must not delete the live call.
            if st
                .handles
                .get(&cid)
                .is_some_and(|h| Arc::ptr_eq(h, &handle))
            {
                st.handles.remove(&cid);
                st.video_ui.remove(&cid);
                st.call_order.retain(|id| id != &cid);
            }
        }
        info!("◾ call {cid} media ended");
    });
}

impl EventHandler for CallObserver {
    fn handle_event(&self, event: Arc<Event>) {
        if let Event::IncomingCall(call) = &*event {
            match &call.action {
                CallAction::Offer {
                    call_id, is_video, ..
                } => {
                    let client = self.client.clone();
                    let call = call.clone();
                    let accept = self.accept;
                    let audio = self.audio;
                    // Only answer with video when we're allowed to AND the offer is actually a video
                    // call; advertising `<video>` on an audio offer would be wrong.
                    let initial_video = self.video && *is_video;
                    let auto_video = self.video;
                    let state = self.state.clone();
                    let cid = call_id.clone();
                    begin_call_startup(&state, &cid);
                    tokio::spawn(async move {
                        if let Err(e) = respond_to_offer(&client, &call, accept, audio).await {
                            error!("call signaling failed: {e}");
                            complete_call_startup(&state, &cid);
                            return;
                        }
                        if !accept {
                            complete_call_startup(&state, &cid);
                            return;
                        }
                        match start_media(&client, &call, initial_video, auto_video, audio, &state)
                            .await
                        {
                            Ok(handle) => register_handle(&state, cid.clone(), handle).await,
                            Err((stage, e)) => {
                                let peer_already_ended = complete_call_startup(&state, &cid);
                                if should_reject_failed_media_start(stage, peer_already_ended)
                                    && let Err(reject_error) = client.voip().reject(&call).await
                                {
                                    warn!(
                                        "failed to reject call after local media setup failed: \
                                         {reject_error}"
                                    );
                                }
                                warn!("inbound media failed: {e}");
                            }
                        }
                    });
                }
                CallAction::Terminate { call_id, .. } => {
                    info!("◀ peer ended call {call_id}");
                    record_peer_terminate(&self.state, call_id);
                }
                _ => {}
            }
        } else if let Event::MissedCall(mc) = &*event {
            // An offer replayed from the offline queue on reconnect: a dead call, never ring/accept.
            info!(
                "☎ missed call {} from {} (offline-delivered)",
                mc.call_id, mc.from
            );
        }
    }
}

/// Drive the inbound MEDIA plane through the library facade: cpal mic in, cpal speaker out,
/// the engine/relay/decrypt all internal. With `video`, ffmpeg/ffplay ride along as the codec.
async fn start_media(
    client: &Arc<Client>,
    call: &IncomingCall,
    initial_video: bool,
    auto_video: bool,
    audio: AudioMode,
    state: &Arc<Mutex<CallState>>,
) -> std::result::Result<Arc<CallHandle>, (InboundMediaFailureStage, anyhow::Error)> {
    let voip = client.voip();
    let (builder, event_speaker, video_recovery) = async {
        let mic = spawn_mic()?;
        let speaker = spawn_speaker()?;
        let event_speaker = speaker.clone();
        info!("🔌 connecting media via client.voip().accept(..)…");
        let (video_endpoints, video_recovery) = if initial_video {
            let opts = VideoOpts::from_env().await?;
            let cid = call.action.call_id();
            let (on_loss, slot) = deferred_keyframe_recovery();
            (
                Some((
                    video::spawn_video_source(&opts).await?,
                    video::spawn_video_sink(&opts, cid, Some(on_loss)).await?,
                )),
                Some(slot),
            )
        } else {
            (None, None)
        };
        if peer_terminated_during_startup(state, call.action.call_id()) {
            bail!("peer ended the call during media preparation");
        }
        let mut builder = match audio {
            #[cfg(feature = "voip-mlow")]
            AudioMode::Mlow => voip.accept(call).audio(mic, speaker),
            #[cfg(feature = "voip-opus")]
            AudioMode::OpusMlow | AudioMode::OpusNative | AudioMode::OpusRfc7587 => {
                let (source, sink) = spawn_opus_bridge(mic, speaker, audio)?;
                voip.accept(call)
                    .encoded_audio(audio.format(), source, sink)
            }
        };
        if let Some((source, sink)) = video_endpoints {
            builder = builder.video(source, sink);
        }
        Ok::<_, anyhow::Error>((builder, event_speaker, video_recovery))
    }
    .await
    .map_err(|error| (InboundMediaFailureStage::LocalPreparation, error))?;

    let handle = builder.start().await.map_err(|error| {
        (
            InboundMediaFailureStage::Facade,
            anyhow!("accept media: {error}"),
        )
    })?;
    if let Some(slot) = video_recovery {
        let _ = slot.set(handle.clone());
    }
    info!(
        "🎙  {} media flow live for call {} — speak into the mic.{}",
        audio.name(),
        handle.call_id(),
        if initial_video { " 🎥 video on." } else { "" }
    );
    let handle = Arc::new(handle);
    if initial_video {
        mark_video(state, handle.call_id(), Some(VideoUi::Active));
    }
    spawn_call_event_listener(handle.clone(), event_speaker, auto_video, state.clone());
    Ok(handle)
}

/// Place an outgoing 1:1 call through the library facade: cpal mic/speaker, the device discovery,
/// callKey encrypt, offer send, ack-driven relay connect, engine, and task lifetime all internal. The
/// returned handle is dormant until the server hands back the relay (live); the facade attaches the
/// engine then. Mirrors `start_media` for the outbound direction.
async fn place_outgoing_call(
    client: &Arc<Client>,
    peer: &Jid,
    video: bool,
    audio: AudioMode,
    state: &Arc<Mutex<CallState>>,
) -> Result<Arc<CallHandle>> {
    let mic = spawn_mic()?;
    let speaker = spawn_speaker()?;
    let event_speaker = speaker.clone();
    info!("📞 placing call to {peer} via client.voip().call(..)…");
    let voip = client.voip();
    let mut builder = match audio {
        #[cfg(feature = "voip-mlow")]
        AudioMode::Mlow => voip.call(peer).audio(mic, speaker),
        #[cfg(feature = "voip-opus")]
        AudioMode::OpusMlow | AudioMode::OpusNative | AudioMode::OpusRfc7587 => {
            let (source, sink) = spawn_opus_bridge(mic, speaker, audio)?;
            voip.call(peer).encoded_audio(audio.format(), source, sink)
        }
    };
    let mut video_recovery = None;
    if video {
        let opts = VideoOpts::from_env().await?;
        let (on_loss, slot) = deferred_keyframe_recovery();
        video_recovery = Some(slot);
        builder = builder.video(
            video::spawn_video_source(&opts).await?,
            video::spawn_video_sink(&opts, "outgoing", Some(on_loss)).await?,
        );
    }
    let handle = builder
        .start()
        .await
        .map_err(|e| anyhow!("place call: {e}"))?;
    if let Some(slot) = video_recovery {
        let _ = slot.set(handle.clone());
    }
    info!(
        "☎  {} offer sent for call {} — waiting for the peer's relay to connect media.{}",
        audio.name(),
        handle.call_id(),
        if video { " 🎥 video call." } else { "" }
    );
    let handle = Arc::new(handle);
    if video {
        mark_video(state, handle.call_id(), Some(VideoUi::Active));
    }
    spawn_call_event_listener(handle.clone(), event_speaker, video, state.clone());
    Ok(handle)
}

/// Update (or clear) the stdin toggle's view of a call's video state.
fn mark_video(state: &Arc<Mutex<CallState>>, call_id: &str, ui: Option<VideoUi>) {
    let mut st = lock_call_state(state);
    match ui {
        Some(ui) => {
            st.video_ui.insert(call_id.to_string(), ui);
        }
        None => {
            st.video_ui.remove(call_id);
        }
    }
}

fn clear_pending_peer_video(state: &Arc<Mutex<CallState>>, call_id: &str) {
    let mut st = lock_call_state(state);
    if matches!(
        st.video_ui.get(call_id),
        Some(VideoUi::PendingPeerRequest(_))
    ) {
        st.video_ui.remove(call_id);
    }
}

fn activate_peer_video_request(
    state: &Arc<Mutex<CallState>>,
    call_id: &str,
    request: VideoUpgradeToken,
) {
    let mut st = lock_call_state(state);
    if let Some(ui) = st.video_ui.get_mut(call_id)
        && *ui == VideoUi::PendingPeerRequest(request)
    {
        *ui = VideoUi::Active;
    }
}

/// Surface call diagnostics and drive the video upgrade handshake.
fn spawn_call_event_listener(
    handle: Arc<CallHandle>,
    speaker: async_channel::Sender<Vec<i16>>,
    auto_video: bool,
    state: Arc<Mutex<CallState>>,
) {
    let Some(mut events) = handle.take_events() else {
        warn!("call event receiver already owned by another consumer");
        return;
    };
    #[cfg(feature = "voip-opus")]
    let fallback_opus_tx = spawn_fallback_opus_decoder(speaker.clone());
    tokio::spawn(async move {
        #[cfg(not(feature = "voip-opus"))]
        let mut fallback_warning_logged = false;
        let mut peer_video_receiver_confirmed = false;
        let mut peer_keyframe_request_logged = false;
        while let Ok(ev) = events.recv().await {
            match ev {
                CallEvent::RelayAllocated => {
                    info!("🛰  relay allocate acknowledged — media path live")
                }
                CallEvent::RelayAllocateFailed(code) => {
                    warn!("relay rejected the allocate (STUN error {code}) — media never came up")
                }
                CallEvent::RelayAllocateTimedOut => {
                    warn!("relay never acked the allocate (wedged relay) — media never came up")
                }
                CallEvent::ForeignAudio(payload) => {
                    #[cfg(feature = "voip-opus")]
                    if let Some(fallback_opus_tx) = &fallback_opus_tx {
                        let _ = fallback_opus_tx.try_send(payload);
                    }
                    #[cfg(not(feature = "voip-opus"))]
                    if !fallback_warning_logged {
                        warn!(
                            "peer sent a {}-byte MLOW embedded Opus fallback, but this binary has \
                             no Opus decoder",
                            payload.len()
                        );
                        let _ = &speaker;
                        fallback_warning_logged = true;
                    }
                }
                CallEvent::AudioFormatMismatch {
                    expected_rate,
                    received_rates,
                } => {
                    error!(
                        "peer selected incompatible audio rates {received_rates:?}; expected \
                         {expected_rate}"
                    );
                }
                CallEvent::RtcpReceived {
                    packet_types,
                    sender_ssrc,
                    referenced_ssrcs,
                    reports_audio,
                    reports_video,
                    report_blocks,
                    feedback,
                } => {
                    let requests_keyframe = feedback
                        .iter()
                        .any(|item| item.packet_type == 206 && matches!(item.fmt, 1 | 4));
                    let blocks = report_blocks
                        .iter()
                        .map(|report| {
                            format!(
                                "{:#010x}:loss={}/{} highest={} jitter={} lsr={:#010x} dlsr={} ext={}B",
                                report.ssrc,
                                report.fraction_lost,
                                report.cumulative_lost,
                                report.extended_highest_sequence,
                                report.jitter,
                                report.last_sender_report,
                                report.delay_since_last_sender_report,
                                report.profile_extension.len(),
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    let feedback = feedback
                        .iter()
                        .map(|item| {
                            let kind = match (item.packet_type, item.fmt) {
                                (205, 1) => "NACK",
                                (206, 1) => "PLI",
                                (206, 4) => "FIR",
                                (206, 15) => "AFB",
                                _ => "unknown",
                            };
                            format!(
                                "{kind}:sender={:#010x}/media={:#010x}/fci={}B:{}",
                                item.sender_ssrc,
                                item.media_ssrc,
                                item.fci.len(),
                                hex::encode(&item.fci),
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    if reports_video && !peer_video_receiver_confirmed {
                        info!(
                            "🎥 peer RTCP confirms receipt of our outbound video stream: blocks=[{blocks}] feedback=[{feedback}]"
                        );
                        peer_video_receiver_confirmed = true;
                    }
                    if requests_keyframe && !peer_keyframe_request_logged {
                        info!("🎥 peer requests an outbound keyframe: [{feedback}]");
                        peer_keyframe_request_logged = true;
                    }
                    debug!(
                        "📊 peer RTCP PT={packet_types:?} sender={sender_ssrc:#010x} refs={referenced_ssrcs:x?} reports_audio={reports_audio} reports_video={reports_video} blocks=[{blocks}] feedback=[{feedback}]"
                    );
                }
                CallEvent::OutboundMediaDropped {
                    video_access_units,
                    packets,
                } => {
                    warn!(
                        "🎥 relay-send backpressure: dropped {video_access_units} complete video AUs / {packets} packets"
                    );
                }
                CallEvent::PeerVideoStateChanged { .. } if handle.video_states().is_none() => {
                    debug!("ignoring queued video state for an ended or replaced call");
                }
                CallEvent::PeerVideoStateChanged { source, state, .. }
                    if handle.group_state().is_some() =>
                {
                    // A participant's stop/disable does not change our call-wide video toggle.
                    info!("🎥 participant {source} video {state:?}");
                }
                CallEvent::PeerVideoStateChanged {
                    state: vs,
                    upgrade_token,
                    ..
                } => match vs {
                    VideoState::UpgradeRequest | VideoState::UpgradeRequestV2 => {
                        let Some(request) = upgrade_token else {
                            info!("🎥 concurrent video upgrade resolved automatically");
                            continue;
                        };
                        mark_video(
                            &state,
                            handle.call_id(),
                            Some(VideoUi::PendingPeerRequest(request)),
                        );
                        if auto_video {
                            info!("🎥 peer asked for video — auto-accepting (--video)");
                            let handle = handle.clone();
                            let state = state.clone();
                            tokio::spawn(async move {
                                if let Err(e) = accept_peer_video(&handle, request).await {
                                    warn!("accepting peer video failed: {e}");
                                } else {
                                    activate_peer_video_request(&state, handle.call_id(), request);
                                }
                            });
                        } else {
                            info!("🎥 peer asked for video — press `v` + Enter to accept");
                        }
                    }
                    VideoState::UpgradeAccept | VideoState::Enabled => {
                        info!("🎥 peer video {vs:?} — inbound video should start flowing");
                    }
                    VideoState::Stopped => {
                        info!("🎥 peer stopped its video");
                        clear_pending_peer_video(&state, handle.call_id());
                    }
                    VideoState::Disabled
                    | VideoState::UpgradeReject
                    | VideoState::UpgradeRejectByTimeout
                    | VideoState::UpgradeCancel
                    | VideoState::UpgradeCancelByTimeout
                    | VideoState::Error => {
                        info!("🎥 video upgrade ended ({vs:?})");
                        mark_video(&state, handle.call_id(), None);
                    }
                    other => info!("🎥 peer video state: {other:?}"),
                },
                // Outbound video is dropping every frame until an IDR reaches
                // the wire, and only the encoder can make one. This example
                // cannot: its source is a spawned ffmpeg whose GOP is fixed at
                // launch, with no runtime input that forces a keyframe. Saying
                // so beats leaving someone to wonder why their picture froze
                // for up to `GOP_SECONDS`; a real client wires this to its
                // encoder's force-IDR control.
                CallEvent::VideoKeyframeNeeded => info!(
                    "🎥 engine wants a keyframe; this encoder makes one every {}s and cannot be asked",
                    video::GOP_SECONDS
                ),
                // CallEvent is #[non_exhaustive]: ignore variants newer core versions may add.
                _ => {}
            }
        }
    });
}

/// Let a sink ask the peer for the keyframe that ends a shed: an access unit
/// ffplay refused is a loss nothing inside the library can see. Available to the
/// mid-call flows only -- the from-start ones build their sink to hand to the
/// builder that produces the handle, so there is nothing to close over yet.
fn keyframe_recovery(handle: &CallHandle) -> video::OnVideoLoss {
    let handle = handle.clone();
    Arc::new(move || handle.request_peer_keyframe(KeyframeUrgency::Coalesced))
}

/// The same recovery for a flow that builds its sink *before* the handle exists.
///
/// A video-from-start call hands its endpoints to the builder that produces the
/// handle, so there is nothing to close over yet -- but the sink outlives that,
/// and a shed frame after the call is up deserves the same request an upgrade
/// gets. Returns the hook and the slot to fill once the handle is in hand; until
/// it is filled the hook is a no-op, which is the honest answer for a loss that
/// happened before there was a call to ask on.
fn deferred_keyframe_recovery() -> (video::OnVideoLoss, Arc<OnceLock<CallHandle>>) {
    let slot: Arc<OnceLock<CallHandle>> = Arc::new(OnceLock::new());
    let hook = {
        let slot = slot.clone();
        Arc::new(move || {
            if let Some(handle) = slot.get() {
                handle.request_peer_keyframe(KeyframeUrgency::Coalesced);
            }
        }) as video::OnVideoLoss
    };
    (hook, slot)
}

/// Fresh ffmpeg/ffplay endpoints for a mid-call upgrade/accept on `handle`.
async fn accept_peer_video(handle: &CallHandle, request: VideoUpgradeToken) -> Result<()> {
    let opts = VideoOpts::from_env().await?;
    let src = video::spawn_video_source(&opts).await?;
    let sink =
        video::spawn_video_sink(&opts, handle.call_id(), Some(keyframe_recovery(handle))).await?;
    handle
        .accept_video(request, src, sink)
        .await
        .map_err(|e| anyhow!("accept_video: {e}"))
}
async fn respond_to_offer(
    client: &Arc<Client>,
    call: &IncomingCall,
    accept: bool,
    audio: AudioMode,
) -> Result<()> {
    let CallAction::Offer {
        call_id,
        audio: offered_audio,
        ..
    } = &call.action
    else {
        return Ok(());
    };
    info!(
        "📞 incoming call {call_id} from {} ({})",
        call.from,
        if accept { "accepting" } else { "rejecting" }
    );
    if !accept {
        client
            .voip()
            .reject(call)
            .await
            .map_err(|e| anyhow!("send reject: {e}"))?;
        return Ok(());
    }
    if !offered_audio.is_empty()
        && !offered_audio.iter().any(|codec| {
            codec.enc.eq_ignore_ascii_case("opus") && codec.rate == audio.signaling_rate()
        })
    {
        client
            .voip()
            .reject(call)
            .await
            .map_err(|e| anyhow!("reject incompatible audio offer: {e}"))?;
        bail!(
            "peer did not offer {} signaling rate {}",
            audio.name(),
            audio.signaling_rate()
        );
    }
    Ok(())
}

/// Single-key commands on stdin during a live call: `v` toggles video (start an upgrade / accept a
/// pending peer request / downgrade), `q` hangs up. Skipped when stdin is not a terminal (CI /
/// piped input would EOF-spin).
fn spawn_stdin_ui(state: Arc<Mutex<CallState>>) {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return;
    }
    info!("⌨  during a call: `v` + Enter toggles video, `q` + Enter hangs up");
    // Read stdin on a DETACHED std thread, not `tokio::io::stdin()`: the latter reads via a runtime
    // blocking thread parked in `read()`, and the runtime drop on Ctrl+C waits for it forever — the
    // process would never exit. A plain std thread is killed when the process exits, so shutdown
    // stays clean; lines are forwarded over an async channel the cancellable UI task consumes.
    let (line_tx, line_rx) = async_channel::unbounded::<String>();
    std::thread::spawn(move || {
        use std::io::BufRead;
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if line_tx.send_blocking(line).is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Ok(line) = line_rx.recv().await {
            // The most recent live call is the toggle's target (this demo runs one call at a time).
            let picked = {
                let st = lock_call_state(&state);
                st.call_order.iter().rev().find_map(|cid| {
                    st.handles
                        .get(cid)
                        .map(|h| (cid.clone(), h.clone(), st.video_ui.get(cid).copied()))
                })
            };
            let Some((cid, handle, ui)) = picked else {
                info!("⌨  no live call");
                continue;
            };
            match line.trim() {
                "v" => match ui {
                    Some(VideoUi::Active) => {
                        info!("🎥 stopping video (downgrade to audio)");
                        if let Err(e) = handle.stop_video().await {
                            warn!("stop_video failed: {e}");
                        } else {
                            mark_video(&state, &cid, None);
                        }
                    }
                    Some(VideoUi::PendingPeerRequest(request)) => {
                        info!("🎥 accepting the peer's video request");
                        if let Err(e) = accept_peer_video(&handle, request).await {
                            warn!("accept_video failed: {e}");
                        } else {
                            activate_peer_video_request(&state, &cid, request);
                        }
                    }
                    None => {
                        info!("🎥 requesting video upgrade");
                        let started = async {
                            let opts = VideoOpts::from_env().await?;
                            let src = video::spawn_video_source(&opts).await?;
                            let sink = video::spawn_video_sink(
                                &opts,
                                &cid,
                                Some(keyframe_recovery(&handle)),
                            )
                            .await?;
                            handle
                                .start_video(src, sink)
                                .await
                                .map_err(|e| anyhow!("start_video: {e}"))
                        }
                        .await;
                        match started {
                            Ok(()) => mark_video(&state, &cid, Some(VideoUi::Active)),
                            Err(e) => warn!("video upgrade failed: {e}"),
                        }
                    }
                },
                "q" => {
                    info!("⌨  hanging up {cid}");
                    match handle.terminate().await {
                        CallTermination::LocalOnly(e) => {
                            warn!("⌨  terminate to the peer is unconfirmed ({e}); ended locally")
                        }
                        CallTermination::PartlyNotified {
                            notified,
                            unconfirmed,
                        } => warn!(
                            "⌨  terminate reached {notified} device(s), {unconfirmed} unconfirmed"
                        ),
                        _ => {}
                    }
                }
                "" => {}
                other => info!("⌨  unknown command {other:?} — `v` toggles video, `q` hangs up"),
            }
        }
    });
}

async fn run_bot(mode: Mode) -> Result<()> {
    let audio = AudioMode::from_env()?;
    info!(
        "🔊 selected {} audio (signaling rate {})",
        audio.name(),
        audio.signaling_rate()
    );
    let store = SqliteStore::open("whatsapp.db")
        .await
        .map_err(|e| anyhow!("sqlite: {e}"))?;
    let (accept, target, video) = match mode {
        Mode::Listen { accept, video } => (accept, None, video),
        Mode::Call { jid, video } => (false, Some(jid), video),
    };

    let builder = Bot::builder()
        .with_backend(store)
        .on_qr_code(|code, timeout| async move {
            info!("Scan this QR (valid {}s):\n{code}", timeout.as_secs());
        })
        .on_connected(|_client| async {
            info!("✅ connected");
        });

    let bot = builder
        .build()
        .await
        .map_err(|e| anyhow!("build bot: {e}"))?;
    let client = bot.client();
    // The structured `Event::IncomingCall` (which now carries the offer's <enc>/<relay>) drives the
    // accept flow, so the raw-node-forwarding crutch the old hand-rolled inbound path needed is gone.
    let manages_media = accept || target.is_some();
    let observer = Arc::new(CallObserver::new(client.clone(), accept, video, audio));
    let _observer_subscription = client.subscribe_handler(observer.clone());

    if let Some(peer) = target {
        let client2 = client.clone();
        // Share UI state with the inbound path.
        let state = observer.state.clone();
        tokio::spawn(async move {
            // Wait until the socket is up before placing the call; if it never connects, don't dial.
            if let Err(e) = client2
                .wait_for_session_ready(std::time::Duration::from_secs(60))
                .await
            {
                warn!("not connected within 60s, skipping outgoing call: {e}");
                return;
            }
            match place_outgoing_call(&client2, &peer, video, audio, &state).await {
                Ok(handle) => {
                    let cid = handle.call_id().to_string();
                    register_handle(&state, cid, handle).await;
                }
                Err(e) => error!("call failed: {e}"),
            }
        });
    } else {
        warn!(
            "listening for calls ({}, {}{}). Ctrl+C to exit.",
            if accept { "auto-accept" } else { "auto-reject" },
            audio.name(),
            if video { ", video" } else { "" }
        );
    }

    if manages_media {
        spawn_stdin_ui(observer.state.clone());
    }

    tokio::select! {
        _ = bot.run() => {}
        // SIGINT or SIGTERM: react to `docker stop`/k8s, not just Ctrl+C.
        _ = shutdown_signal() => { info!("shutting down"); }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    #[cfg(feature = "voip-opus")]
    use super::{
        AudioMode, FRAME_SAMPLES, WaOpusEncoder, spawn_fallback_opus_decoder, spawn_opus_bridge,
    };
    use super::{
        CallState, CliCommand, begin_call_startup, complete_call_startup, mark_call_most_recent,
        parse_cli, peer_terminated_during_startup, record_peer_terminate, video_source_is_ignored,
    };
    use super::{InboundMediaFailureStage, should_reject_failed_media_start};

    fn argv(parts: &[&str]) -> Vec<String> {
        std::iter::once("voip")
            .chain(parts.iter().copied())
            .map(String::from)
            .collect()
    }

    #[test]
    fn listen_video_implies_accept() {
        // The footgun that showed "no answer" on the phone: `listen --video` must ACCEPT (video is
        // meaningless while rejecting), not silently reject.
        assert_eq!(
            parse_cli(&argv(&["listen", "--video"])),
            CliCommand::Listen {
                accept: true,
                video: true
            }
        );
    }

    #[test]
    fn listen_modes() {
        assert_eq!(
            parse_cli(&argv(&["listen"])),
            CliCommand::Listen {
                accept: false,
                video: false
            }
        );
        assert_eq!(
            parse_cli(&argv(&["listen", "accept"])),
            CliCommand::Listen {
                accept: true,
                video: false
            }
        );
        assert_eq!(
            parse_cli(&argv(&["listen", "accept", "--video"])),
            CliCommand::Listen {
                accept: true,
                video: true
            }
        );
        // `--video` may appear before the subcommand.
        assert_eq!(
            parse_cli(&argv(&["--video", "listen", "accept"])),
            CliCommand::Listen {
                accept: true,
                video: true
            }
        );
    }

    #[test]
    fn loopback_and_call_and_usage() {
        assert_eq!(
            parse_cli(&argv(&["loopback"])),
            CliCommand::Loopback { video: false }
        );
        assert_eq!(
            parse_cli(&argv(&["loopback", "--video"])),
            CliCommand::Loopback { video: true }
        );
        assert_eq!(
            parse_cli(&argv(&["call", "123@lid", "--video"])),
            CliCommand::Call {
                jid: "123@lid".into(),
                video: true
            }
        );
        // `call` with no jid, and unknown/empty commands, are usage errors.
        assert_eq!(parse_cli(&argv(&["call"])), CliCommand::Usage);
        assert_eq!(parse_cli(&argv(&["bogus"])), CliCommand::Usage);
        assert_eq!(parse_cli(&argv(&[])), CliCommand::Usage);
    }

    #[test]
    fn warns_when_video_input_cannot_be_used() {
        let loopback = parse_cli(&argv(&["loopback"]));
        let rejecting = parse_cli(&argv(&["listen"]));
        let accepting = parse_cli(&argv(&["listen", "accept"]));
        let calling = parse_cli(&argv(&["call", "15550001111@lid"]));
        let video = parse_cli(&argv(&["listen", "accept", "--video"]));

        assert!(video_source_is_ignored(&loopback, true));
        assert!(video_source_is_ignored(&rejecting, true));
        assert!(!video_source_is_ignored(&accepting, true));
        assert!(!video_source_is_ignored(&calling, true));
        assert!(!video_source_is_ignored(&loopback, false));
        assert!(!video_source_is_ignored(&video, true));
        assert!(!video_source_is_ignored(&CliCommand::Usage, true));
    }

    #[test]
    fn peer_terminate_tombstones_in_progress_media_startup() {
        let state = Arc::new(Mutex::new(CallState::default()));
        begin_call_startup(&state, "CALL-ID-STARTING");
        record_peer_terminate(&state, "CALL-ID-STARTING");
        assert!(peer_terminated_during_startup(&state, "CALL-ID-STARTING"));
        assert!(complete_call_startup(&state, "CALL-ID-STARTING"));

        let st = state.lock().unwrap();
        assert!(st.starting.is_empty());
        assert!(st.terminated_during_startup.is_empty());
    }

    #[test]
    fn only_local_pre_facade_failures_need_reject_cleanup() {
        assert!(should_reject_failed_media_start(
            InboundMediaFailureStage::LocalPreparation,
            false
        ));
        assert!(!should_reject_failed_media_start(
            InboundMediaFailureStage::LocalPreparation,
            true
        ));
        assert!(!should_reject_failed_media_start(
            InboundMediaFailureStage::Facade,
            false
        ));
    }

    #[test]
    fn stdin_ui_order_tracks_the_most_recent_call() {
        let mut order = Vec::new();
        mark_call_most_recent(&mut order, "CALL-A");
        mark_call_most_recent(&mut order, "CALL-B");
        mark_call_most_recent(&mut order, "CALL-A");
        assert_eq!(order, ["CALL-B", "CALL-A"]);
    }

    #[cfg(feature = "voip-opus")]
    #[test]
    fn native_opus_mode_keeps_codec_and_clock_negotiation_aligned() {
        use wacore::voip::rtp::{RTP_PAYLOAD_TYPE_OPUS, RTP_PAYLOAD_TYPE_WHATSAPP_AUDIO};

        let native = AudioMode::OpusNative;
        assert_eq!(
            native.format().rtp_payload_type,
            RTP_PAYLOAD_TYPE_WHATSAPP_AUDIO
        );
        assert_eq!(native.format().rtp_clock_rate, 16_000);

        let rfc7587 = AudioMode::OpusRfc7587;
        assert_eq!(rfc7587.format().rtp_payload_type, RTP_PAYLOAD_TYPE_OPUS);
        assert_eq!(rfc7587.format().rtp_clock_rate, 48_000);
    }

    #[cfg(feature = "voip-opus")]
    #[tokio::test]
    async fn opus_bridge_recovers_after_bad_input_frame() {
        let (mic_tx, mic_rx) = async_channel::bounded(2);
        let (speaker_tx, _speaker_rx) = async_channel::bounded(2);
        let (encoded_rx, _playout_tx) =
            spawn_opus_bridge(mic_rx, speaker_tx, AudioMode::OpusNative).unwrap();

        mic_tx.send(vec![0; FRAME_SAMPLES - 1]).await.unwrap();
        mic_tx.send(vec![0; FRAME_SAMPLES]).await.unwrap();

        let payload = tokio::time::timeout(std::time::Duration::from_secs(2), encoded_rx.recv())
            .await
            .expect("encoder worker must continue")
            .unwrap();
        assert!(!payload.is_empty());
    }

    #[cfg(feature = "voip-opus")]
    #[tokio::test]
    async fn fallback_opus_decoder_delivers_pcm() {
        let mut encoder = WaOpusEncoder::new_mlow_escape().unwrap();
        let voice = (0..FRAME_SAMPLES)
            .map(|i| {
                let t = i as f32 / 16_000.0;
                (16_000.0 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()) as i16
            })
            .collect::<Vec<_>>();
        let payload = bytes::Bytes::from(encoder.encode(&voice).unwrap());
        let (speaker_tx, speaker_rx) = async_channel::bounded(2);
        let fallback_tx = spawn_fallback_opus_decoder(speaker_tx).unwrap();

        fallback_tx.send(payload).await.unwrap();

        let pcm = tokio::time::timeout(std::time::Duration::from_secs(2), speaker_rx.recv())
            .await
            .expect("decoder worker must respond")
            .unwrap();
        assert_eq!(pcm.len(), FRAME_SAMPLES);
    }
}
