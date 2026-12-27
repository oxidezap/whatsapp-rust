//! The resident media backend: builds the `wacore` engine from the neutral seam spec.
//!
//! This is the other half of the seam. `wacore::voip_control` declares
//! [`VoipMediaBackend`]/[`VoipMediaSession`] with no engine type in the API; this module implements
//! them on top of [`wacore::voip::CallEngine`], translating the flat [`MediaSessionSpec`] into the
//! engine's `CallConfig`. Events need no translation: [`MediaEvent`] is the engine's
//! `CallEvent` under its seam name, so the drive loop publishes it directly.
//!
//! The executor and the relay transport are constructor state here, never fields of the spec:
//! they are trait objects that cannot cross a process boundary, which is why the neutral contract
//! cannot carry them. The command mailboxes into a running drive task live on the resident session
//! ([`ResidentMediaSession`]), which the call registry stores.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use wacore_binary::Jid;

use wacore::voip::engine::{CallEngine, CodecDecisionSource};
use wacore::voip::media_session::ResidentMediaSession;
use wacore::voip::transport::RelayEndpointParams;
use wacore::voip::{ForeignAudioCodec, ForeignAudioCodecFactory};
use wacore::voip_control::{
    CallDirection, MediaCommand, MediaEvent, MediaSessionSpec, MediaSetupError, VideoTeardownHook,
    VoipMediaBackend, VoipMediaSession,
};

/// Three 60 ms frames absorb scheduling jitter without building a long capture delay.
const MIC_CHANNEL_CAPACITY: usize = 3;
/// Mono 16 kHz 60 ms frame length the engine expects; a muted frame is zeroed only at this length.
const WA_FRAME_SAMPLES: usize = 960;

/// How long *any* relay factory has to hand back a connected transport.
///
/// Above the native dialer's own `RELAY_CONNECT_TIMEOUT`, deliberately: that one is more specific
/// and names the endpoints it tried, so it should be the error a native call gets. This is the
/// backstop for a factory an installed provider returned, which carries whatever bound its author
/// gave it and, in a browser whose ICE never settles, may carry none.
pub(crate) const RELAY_DIAL_CEILING: Duration = Duration::from_secs(20);

/// How long any host has to hand back a relay transport factory.
///
/// Above [`Client`](crate::client::Client)'s own `RELAY_PROVIDER_TIMEOUT` (15 s) deliberately,
/// so `Client` surfaces its endpoint-specific error first; this is the backstop for a foreign
/// [`MediaBackendHost`] whose factory creation never resolves.
const RELAY_FACTORY_CEILING: Duration = Duration::from_secs(20);

/// Give the engine the platform's standard-Opus codec, when this build has one.
///
/// A no-op without `voip-libopus`, and that is the honest outcome: the call still runs, and if the
/// peer turns out to speak Opus the engine reports `AudioSilence` with `NoDecoderForNegotiatedCodec`.
fn with_platform_audio_codec(engine: CallEngine) -> CallEngine {
    #[cfg(feature = "voip-libopus")]
    {
        let engine = engine
            .with_foreign_audio_codec_factory(Box::new(crate::voip::audio::LibopusCodecFactory));
        match crate::voip::audio::LibopusAudioCodec::new() {
            Ok(codec) => engine.with_foreign_audio_codec(Box::new(codec)),
            Err(e) => {
                log::warn!("voip: libopus unavailable for this call, Opus will not decode: {e}");
                engine
            }
        }
    }
    #[cfg(not(feature = "voip-libopus"))]
    engine
}

/// A standard-Opus codec factory shared by every engine one backend builds. `Send + Sync` where the
/// backend is shared across threads; wasm32 is single-threaded and its codecs may hold JS handles.
#[cfg(not(target_arch = "wasm32"))]
type SharedAudioCodecFactory = Arc<dyn ForeignAudioCodecFactory + Send + Sync>;
#[cfg(target_arch = "wasm32")]
type SharedAudioCodecFactory = Arc<dyn ForeignAudioCodecFactory>;

/// One engine's handle on the backend's shared factory: the engine owns its factory as a box.
struct EngineCodecFactory(SharedAudioCodecFactory);

impl ForeignAudioCodecFactory for EngineCodecFactory {
    fn create(&self) -> Option<Box<dyn ForeignAudioCodec>> {
        self.0.create()
    }
}

/// Give the engine standard-Opus codecs: the factory the host installed, else the platform's.
///
/// An installed factory serves both halves the platform codec does: one instance for the direct
/// path (decode and encode) and fresh decoders for each group participant.
fn with_audio_codec(engine: CallEngine, installed: Option<&SharedAudioCodecFactory>) -> CallEngine {
    let Some(factory) = installed else {
        return with_platform_audio_codec(engine);
    };
    let engine =
        engine.with_foreign_audio_codec_factory(Box::new(EngineCodecFactory(factory.clone())));
    match factory.create() {
        Some(codec) => engine.with_foreign_audio_codec(codec),
        None => {
            log::warn!("voip: the installed audio codec factory gave no codec for this call");
            engine
        }
    }
}

/// Build the engine from the neutral spec, applying the group media the spec carries.
fn build_engine(
    spec: MediaSessionSpec,
    tx_ids: wacore::voip::engine::TxIdSource,
    codecs: Option<&SharedAudioCodecFactory>,
) -> Result<CallEngine, MediaSetupError> {
    // The non-lossy split: the group and the key come back beside the config, because `CallConfig`
    // cannot hold them.
    let parts = wacore::voip_control::engine_bridge::into_engine_parts(spec)?;
    let engine = CallEngine::new(parts.config, tx_ids)
        .map(|engine| with_audio_codec(engine, codecs))
        .map_err(|error| MediaSetupError::Backend(error.to_string()))?;
    let Some(group) = parts.group else {
        return Ok(engine);
    };
    let mut engine = engine;
    engine
        .configure_group(wacore::voip::engine::GroupEngineConfig {
            call_creator: group.call_creator,
            self_jid: group.self_jid,
            initial_update: group.initial_update,
            direct_peer: group
                .direct_peer
                .map(|peer| wacore::voip::engine::DirectPeer {
                    user_jid: peer.user_jid,
                    device_jid: peer.device_jid,
                    call_key: peer.call_key,
                }),
        })
        .map_err(|error| MediaSetupError::Backend(error.to_string()))?;
    Ok(engine)
}

/// What [`WacoreVoipMediaBackend`] needs from the side that owns the chat connection.
///
/// [`Client`](crate::client::Client) implements it. A host that owns its own socket and Signal
/// sessions (see [`crate::voip::direct::DirectCallHost`]) implements it too and builds the backend
/// with [`WacoreVoipMediaBackend::with_host`].
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
pub trait MediaBackendHost: wacore::sync_marker::MaybeSendSync + 'static {
    /// Whether the chat connection is up; media does not start over a dropped one.
    fn is_connected(&self) -> bool;
    /// The registry the backend's sessions are reaped from.
    fn call_registry(&self) -> Arc<wacore::voip_control::registry::CallRegistry>;
    /// The factory that dials `relay`.
    async fn relay_transport_factory(
        &self,
        relay: &RelayEndpointParams,
    ) -> Result<
        Arc<dyn wacore::voip_control::transport::RelayTransportFactory>,
        crate::client::CallError,
    >;

    /// Tell the other side a call is over because its media died (the relay dropped, a send
    /// failed), not because anyone hung up. Without it the peer waits on a call that is gone.
    /// The default sends nothing.
    async fn terminate_after_media_loss(&self, _call_id: &str, _peer: &Jid, _call_creator: &Jid) {}
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl MediaBackendHost for crate::client::Client {
    fn is_connected(&self) -> bool {
        self.is_socket_connected()
    }

    fn call_registry(&self) -> Arc<wacore::voip_control::registry::CallRegistry> {
        crate::client::Client::call_registry(self)
    }

    async fn relay_transport_factory(
        &self,
        relay: &RelayEndpointParams,
    ) -> Result<
        Arc<dyn wacore::voip_control::transport::RelayTransportFactory>,
        crate::client::CallError,
    > {
        crate::client::Client::relay_transport_factory(self, relay).await
    }

    async fn terminate_after_media_loss(&self, call_id: &str, peer: &Jid, call_creator: &Jid) {
        crate::voip::facade::send_answer_terminate(self, call_id, peer, call_creator).await;
    }
}

/// How long the media task waits for the media-loss `<terminate>` write before it removes the
/// call anyway.
const MEDIA_LOSS_TERMINATE_DEADLINE: Duration = Duration::from_secs(5);

/// The resident backend.
///
/// It owns the executor and, through a weak host, the relay-transport path, and reserves one
/// [`ResidentMediaSession`] per call. Its `open` builds the engine from the neutral spec and the
/// platform ports, wires the session's own mailboxes, and starts the drive loop on this backend's
/// runtime, owning that task internally. The control plane never names an engine type and never
/// holds the drive task.
pub struct WacoreVoipMediaBackend {
    runtime: Arc<dyn wacore::runtime::Runtime>,
    /// Weak so the backend does not keep its host alive; upgraded for `is_connected`, the call
    /// registry and the relay-transport factory on the live path.
    host: std::sync::Weak<dyn MediaBackendHost>,
    /// Weak so a closed or dropped call's session frees once its last handle does: the registry
    /// entry owns the session, never this map. Dead entries are pruned on lookup.
    sessions: std::sync::Mutex<
        std::collections::HashMap<
            wacore::voip_control::MediaSessionKey,
            std::sync::Weak<ResidentMediaSession>,
        >,
    >,
    /// Standard-Opus codecs the host supplied, used instead of the built-in libopus.
    audio_codecs: Option<SharedAudioCodecFactory>,
}

impl WacoreVoipMediaBackend {
    #[must_use]
    pub fn new(
        runtime: Arc<dyn wacore::runtime::Runtime>,
        client: std::sync::Weak<crate::client::Client>,
    ) -> Self {
        Self::with_host(runtime, client)
    }

    /// A backend driven by a host other than [`Client`](crate::client::Client), such as an
    /// application that owns the chat socket and Signal itself and places calls through
    /// [`crate::voip::direct`].
    #[must_use]
    pub fn with_host(
        runtime: Arc<dyn wacore::runtime::Runtime>,
        host: std::sync::Weak<dyn MediaBackendHost>,
    ) -> Self {
        Self {
            runtime,
            host,
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            audio_codecs: None,
        }
    }

    /// Decode and encode standard Opus with `factory` in every call this backend runs, in place
    /// of the built-in libopus (`voip-libopus`).
    ///
    /// For platforms where libopus does not build, such as wasm32: without a codec, a group
    /// participant or 1:1 peer that sends standard Opus is silent and the engine reports
    /// `AudioSilent` with `NoDecoderForNegotiatedCodec`. Each call takes one codec from the factory
    /// for the direct path, which must also encode, and one more per group participant as they are
    /// first heard, since these codecs carry per-stream state.
    #[must_use]
    pub fn with_audio_codec_factory<F>(mut self, factory: F) -> Self
    where
        F: ForeignAudioCodecFactory + wacore::sync_marker::MaybeSendSync + 'static,
    {
        self.audio_codecs = Some(Arc::new(factory));
        self
    }

    /// The concrete resident session reserved under `key`, for this backend's own wiring.
    #[must_use]
    fn resident_session(
        &self,
        key: &wacore::voip_control::MediaSessionKey,
    ) -> Option<Arc<ResidentMediaSession>> {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        // Prune entries whose session dropped: a long-lived client must not accumulate a dead key
        // per call it ever placed.
        sessions.retain(|_, weak| weak.strong_count() > 0);
        sessions.get(key).and_then(|weak| weak.upgrade())
    }

    /// Live map size, so tests can pin the anti-accumulation invariant. Production never
    /// needs it: pruning happens on reserve and lookup.
    #[cfg(test)]
    fn session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl VoipMediaBackend for WacoreVoipMediaBackend {
    fn reserve(
        &self,
        key: &wacore::voip_control::MediaSessionKey,
        _direction: CallDirection,
    ) -> Arc<dyn VoipMediaSession> {
        let session = ResidentMediaSession::new();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        // Same prune as the lookup path: calls reserved and ended before `open` must not
        // accumulate a dead key per reservation on a long-lived client.
        sessions.retain(|_, weak| weak.strong_count() > 0);
        sessions.insert(key.clone(), Arc::downgrade(&session));
        session
    }

    /// Bring the reserved session operational.
    ///
    /// This is the sole media startup path: it builds the engine from the neutral spec, dials the
    /// relay through the client's transport factory, wires the session's own command mailboxes and
    /// the platform ports into a [`CallChannels`](wacore::voip::CallChannels), and runs the drive
    /// loop on this backend's runtime. The drive task's abort handle is owned by the session, so
    /// `close` ends it; the control plane never sees it. On return the terminal reason is recorded
    /// and the registry entry reaped.
    async fn open(
        &self,
        spec: MediaSessionSpec,
        mut ctx: wacore::voip_control::MediaOpenContext,
    ) -> Result<(), MediaSetupError> {
        let client = self.host.upgrade().ok_or(MediaSetupError::NoBackend)?;
        // A call cannot start media over a dropped session. The facade checked this before the
        // dial; `open` is the sole startup path now, so the check lives here.
        if !client.is_connected() {
            // Transport failure, not a setup bug: the socket dropped mid-setup, so the facade
            // maps this to `CallError::Connect`, as the old pre-connect recheck did.
            return Err(MediaSetupError::Connect(
                "connection dropped during call setup".into(),
            ));
        }
        let resident = self
            .resident_session(&spec.key)
            .ok_or(MediaSetupError::NoBackend)?;
        let key = spec.key.clone();
        let registry = client.call_registry();

        let endpoint = RelayEndpointParams::from_spec(&spec).ok_or(MediaSetupError::BadEndpoint)?;
        let mut engine = build_engine(
            spec,
            wacore::voip::engine::TxIdSource::random(crate::voip::driver::RandTxIds::next_tx_id),
            self.audio_codecs.as_ref(),
        )?;
        // An epoch the caller already authenticated and fanned out is installed before media
        // starts, so the first packet the engine emits is keyed under it.
        if let Some((transaction_id, epoch)) = ctx.group_epoch.as_ref() {
            engine
                .apply_group_raw_epoch(*transaction_id, epoch.as_bytes())
                .map_err(|e| MediaSetupError::Backend(e.to_string()))?;
        }
        // A codec the caller selected from the peer's capability, adopted before the first packet.
        // The source keeps its own grammar; only the wire grammar moves.
        if let Some(codec) = ctx.initial_codec {
            engine
                .switch_audio_codec(codec, CodecDecisionSource::Negotiated)
                .map_err(|e| MediaSetupError::Backend(e.to_string()))?;
        }
        let warp_mi_tag_len = engine.media_warp_mi_tag_len();

        // Bounded so a foreign `MediaBackendHost` whose factory creation stalls fails call setup
        // within `RELAY_FACTORY_CEILING` instead of parking before `connect()`'s own ceiling runs.
        let factory = match wacore::runtime::timeout(
            &*self.runtime,
            RELAY_FACTORY_CEILING,
            client.relay_transport_factory(&endpoint),
        )
        .await
        {
            Ok(Ok(factory)) => factory,
            Ok(Err(error)) => {
                return Err(match error {
                    // Preserve the variant across the seam: the facade maps it back on return, so a
                    // provider refusal arrives as the same `Setup` it left as instead of a doubly
                    // wrapped "call setup failed: media session setup failed: ...".
                    crate::client::CallError::Connect(reason) => MediaSetupError::Connect(reason),
                    crate::client::CallError::Setup(reason) => MediaSetupError::Backend(reason),
                    other => MediaSetupError::Backend(other.to_string()),
                });
            }
            Err(_) => {
                return Err(MediaSetupError::Backend(format!(
                    "the host did not provide a relay transport factory within \
                     {RELAY_FACTORY_CEILING:?}"
                )));
            }
        };
        // The dial runs under a ceiling: a provider factory that never resolves must fail the
        // call, not park it. Dropping this future (the control plane's ended race) drops the
        // in-flight connect with it.
        let dialed =
            wacore::runtime::timeout(&*self.runtime, RELAY_DIAL_CEILING, factory.connect()).await;
        let (transport, relay_events) = match dialed {
            Ok(Ok(pair)) => pair,
            Ok(Err(error)) => return Err(MediaSetupError::Connect(error.to_string())),
            Err(_) => {
                return Err(MediaSetupError::Connect(format!(
                    "the relay transport did not connect within {RELAY_DIAL_CEILING:?}"
                )));
            }
        };

        let stats = resident.install_fresh_stats_cell();
        if let Some(hook) = ctx.on_media_connected.take() {
            stats.on_media_connected(hook);
        }
        // The session has owned the public event stream since reservation, and the `CallHandle`
        // already reads it through `subscribe`: signaling events published before media attaches
        // and the drive loop's media events share that one ordered stream with no install here.
        // The caller always pre-creates the video plumbing, so adopt its control sender and the
        // loop's halves below unconditionally: `submit(MediaCommand::EnableVideo …)` reaches the
        // loop's receiver while the handle steers the same channel.
        resident.install_video_sender(ctx.video_channels.control_sender.clone());
        // Adopt the caller-held video state: replay the peer rotations the registry retained
        // before media attached, and install the teardown hook on the entry. Both must happen
        // before the drive loop starts, so the first frames are stamped and the call's drop
        // releases the local source exactly once.
        adopt_video_state(
            &registry,
            &key,
            &resident,
            ctx.video_teardown.take(),
            std::mem::take(&mut ctx.peer_video_orientations),
        );
        // Replay the committed roster and reject a changed WARP tag width, exactly as the registry's
        // attach-time group wiring did; a refusal is the typed setup failure the facade reported.
        let (committed, established) = client
            .call_registry()
            .group_attach_replay(&key.call_id, key.generation)
            .unwrap_or((None, None));
        let group_ctl = resident.install_group_channel(warp_mi_tag_len, committed, established);
        let group_ctl = Some(group_ctl.ok_or_else(|| {
            MediaSetupError::Backend(
                "group relay WARP tag length changed during media attachment".into(),
            )
        })?);
        // The outbound recv-rekey receiver is the session's own: it owns one from reservation
        // and the drive loop takes it.
        let rekey = resident.take_rekey_receiver();
        // The drive loop publishes into the session's own stream, which the handle subscribed at
        // registration: installing the context sender here would swap the stream out from under it.
        let events = resident.event_sender();
        let channels = build_channels(&self.runtime, ctx, stats, group_ctl, rekey, events)?;

        let runtime = Arc::clone(&self.runtime);
        let cleanup_runtime = Arc::clone(&self.runtime);
        let registry_for_task = Arc::clone(&registry);
        let cid = key.call_id.clone();
        let generation = key.generation;
        let host = self.host.clone();
        let task = self.runtime.spawn(Box::pin(async move {
            let reason =
                wacore::voip::run_call(runtime, transport, relay_events, channels, engine).await;
            // A local end (hangup, peer terminate) has already been signalled. Anything else is the
            // media dying under a live call: say so to the peer while the entry still names it.
            // Best effort and bounded: a stalled chat write must not keep the dead call registered.
            if reason != wacore::voip_control::MediaCloseReason::Local {
                log::warn!("voip: media for {cid} ended: {reason:?}");
                // One deadline covers every target, written concurrently so one stalled write
                // cannot keep the rest from going out.
                if let Some(host) = host.upgrade()
                    && host.is_connected()
                    && let Some((targets, creator)) =
                        registry_for_task.terminate_targets_if_current(&cid, generation)
                    && wacore::runtime::timeout(
                        &*cleanup_runtime,
                        MEDIA_LOSS_TERMINATE_DEADLINE,
                        futures::future::join_all(
                            targets
                                .iter()
                                .map(|peer| host.terminate_after_media_loss(&cid, peer, &creator)),
                        ),
                    )
                    .await
                    .is_err()
                {
                    log::warn!("voip: terminate after media loss for {cid} timed out");
                }
            }
            // Record why the drive ended before the entry drops, so the session's `close` receives
            // the real reason rather than the `Local` default.
            registry_for_task.set_close_reason(&cid, generation, reason);
            registry_for_task.remove_if_current(&cid, generation);
        }));
        // The session owns the task; `close` aborts it (F6/F14).
        resident.install_drive_task(task);
        Ok(())
    }
}

/// Adopt the caller-held video state at open time, before the drive loop starts.
///
/// The retained peer rotations replay through the session's video sender, so the peer's first
/// frames are stamped with the announced rotation; without pre-created plumbing there is no
/// control sender and the replay is dropped with the video-less setup. The teardown hook is
/// installed on the registry entry (generation-guarded) so the call's drop runs it exactly
/// once; if the entry is already gone the call is dead and the hook is dropped with it.
fn adopt_video_state(
    registry: &wacore::voip_control::registry::CallRegistry,
    key: &wacore::voip_control::MediaSessionKey,
    session: &ResidentMediaSession,
    teardown: Option<VideoTeardownHook>,
    orientations: Vec<(Option<Jid>, u8)>,
) {
    for (participant, orientation) in orientations {
        session.submit(MediaCommand::SetVideoOrientation {
            participant,
            orientation,
        });
    }
    if let Some(teardown) = teardown {
        registry.set_video_teardown(&key.call_id, key.generation, teardown);
    }
}

/// Wire the platform ports and the session's command mailboxes into the driver's channels.
///
/// Only the selected audio I/O pair stays open; the inactive pair is a bounded(1) channel with the
/// far half dropped, so its select arm retires immediately without per-frame branching.
fn build_channels(
    runtime: &Arc<dyn wacore::runtime::Runtime>,
    ctx: wacore::voip_control::MediaOpenContext,
    media_stats: Arc<wacore::voip_control::media_stats::MediaStatsCell>,
    group_ctl: Option<async_channel::Receiver<wacore::voip::GroupControl>>,
    rekey: Option<async_channel::Receiver<wacore::voip_control::control::PeerAnswer>>,
    events: async_channel::Sender<MediaEvent>,
) -> Result<wacore::voip::CallChannels, MediaSetupError> {
    use wacore::voip::CallChannels;

    // Audio: the selected pair stays open; the other is a closed bounded(1) stub. The mute feed and
    // the video feeds are detached: each ends when the drive loop drops the receiver it writes to,
    // which happens when the drive task ends.
    let (mic, speaker, encoded_audio_in, encoded_audio_out) = match ctx.audio {
        wacore::voip_control::MediaAudioPorts::Pcm { source, sink } => {
            let (mic_tx, mic_rx) = async_channel::bounded::<Vec<i16>>(MIC_CHANNEL_CAPACITY);
            runtime.spawn_detached(Box::pin(
                MuteFeed {
                    src: source.frames(),
                    out: mic_tx,
                    muted: ctx.muted.clone(),
                }
                .run(),
            ));
            let (_enc_tx, enc_in) = async_channel::bounded::<Bytes>(1);
            let (enc_out, _enc_rx) = async_channel::bounded::<wacore::voip::EncodedAudioFrame>(1);
            (mic_rx, sink.playout(), enc_in, enc_out)
        }
        wacore::voip_control::MediaAudioPorts::Encoded { source, sink } => {
            let (_mic_tx, mic_rx) = async_channel::bounded::<Vec<i16>>(1);
            let (speaker, _speaker_rx) = async_channel::bounded::<Vec<i16>>(1);
            (mic_rx, speaker, source.frames(), sink.frames())
        }
        // The ports enum is non-exhaustive: a future I/O mode refuses with a typed setup error
        // instead of silently running with dead audio.
        _ => {
            return Err(MediaSetupError::Backend("unsupported audio ports".into()));
        }
    };

    // Video: the drive loop needs the loop halves. The caller always pre-created the plumbing
    // (so a dormant handle can steer video): those halves arrive in `ctx.video_channels` and the
    // caller's own feed/sink machinery owns the other ends; the backend must not create its own,
    // or the handle's sender would reach a different channel.
    let wacore::voip_control::MediaVideoChannels {
        control: video_ctl,
        video_in,
        timed_video_in,
        video_out,
        ..
    } = ctx.video_channels;

    Ok(CallChannels {
        mic,
        speaker,
        encoded_audio_in,
        encoded_audio_out,
        events,
        rekey,
        video_in,
        timed_video_in,
        video_out,
        video_ctl,
        group_ctl,
        media_stats,
    })
}

/// Configures and runs the mic mute feed.
struct MuteFeed {
    src: async_channel::Receiver<Vec<i16>>,
    out: async_channel::Sender<Vec<i16>>,
    muted: Arc<std::sync::atomic::AtomicBool>,
}

impl MuteFeed {
    async fn run(self) {
        use std::sync::atomic::Ordering;
        while let Ok(mut frame) = self.src.recv().await {
            if self.muted.load(Ordering::Relaxed) && frame.len() == WA_FRAME_SAMPLES {
                frame.fill(0);
            }
            if self.out.send(frame).await.is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore::voip_control::{
        MediaAudioFormat, MediaAudioIo, MediaAudioSpec, MediaGroupSpec, MediaSessionKey,
    };

    fn spec() -> MediaSessionSpec {
        MediaSessionSpec::builder()
            .key(
                MediaSessionKey::builder()
                    .call_id("SEAM-1".into())
                    .generation(1)
                    .build(),
            )
            .direction(CallDirection::Incoming)
            .self_lid("1:0@lid".into())
            .peer_lid("2:0@lid".into())
            .call_key(crate::CallKey::from_vec(vec![0u8; 32]))
            .ssrc(7)
            .audio(
                MediaAudioSpec::builder()
                    .format(MediaAudioFormat::MLOW_16KHZ_60MS)
                    .io(MediaAudioIo::Pcm)
                    .build(),
            )
            .relay_token(crate::RelayToken::from_vec(vec![1, 2, 3]))
            .auth_token(crate::VoipAuthToken::from_vec(vec![]))
            .relay_ip("127.0.0.1".into())
            .relay_port(3478)
            .integrity_key(crate::VoipIntegrityKey::from_vec(b"key".to_vec()))
            .warp_mi_tag_len(4)
            .enable_media(false)
            .enable_video(false)
            .enable_sframe(false)
            .build()
    }

    fn tx_ids() -> wacore::voip::engine::TxIdSource {
        wacore::voip::engine::TxIdSource::sequential()
    }

    /// A runtime that is never asked to run anything: these tests reserve and open sessions, they do
    /// not drive a call.
    struct IdleRuntime;

    use std::future::Future;

    impl wacore::runtime::Runtime for IdleRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(
            &self,
            _future: std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> wacore::runtime::AbortHandle {
            wacore::runtime::AbortHandle::noop()
        }

        fn sleep(&self, _duration: Duration) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(std::future::pending())
        }

        fn spawn_blocking(
            &self,
            _f: Box<dyn FnOnce() + Send + 'static>,
        ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(std::future::pending())
        }

        fn yield_now(
            &self,
        ) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>> {
            None
        }
    }

    fn backend() -> WacoreVoipMediaBackend {
        WacoreVoipMediaBackend::new(
            Arc::new(IdleRuntime) as Arc<dyn wacore::runtime::Runtime>,
            std::sync::Weak::new(),
        )
    }

    /// A host that is not a `Client`: what an application that owns its own socket and Signal
    /// sessions hands the backend through `with_host`.
    struct ForeignHost {
        connected: bool,
        registry: Arc<wacore::voip_control::registry::CallRegistry>,
        dialed: std::sync::Mutex<Vec<RelayEndpointParams>>,
    }

    #[async_trait::async_trait]
    impl MediaBackendHost for ForeignHost {
        fn is_connected(&self) -> bool {
            self.connected
        }

        fn call_registry(&self) -> Arc<wacore::voip_control::registry::CallRegistry> {
            self.registry.clone()
        }

        async fn relay_transport_factory(
            &self,
            relay: &RelayEndpointParams,
        ) -> Result<
            Arc<dyn wacore::voip_control::transport::RelayTransportFactory>,
            crate::client::CallError,
        > {
            self.dialed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(relay.clone());
            Err(crate::client::CallError::Setup(
                "no relay in this test".into(),
            ))
        }
    }

    fn foreign(connected: bool) -> (Arc<ForeignHost>, WacoreVoipMediaBackend) {
        let host = Arc::new(ForeignHost {
            connected,
            registry: Arc::new(wacore::voip_control::registry::CallRegistry::new()),
            dialed: std::sync::Mutex::new(Vec::new()),
        });
        let weak: std::sync::Weak<dyn MediaBackendHost> = Arc::downgrade(&host) as _;
        let backend = WacoreVoipMediaBackend::with_host(
            Arc::new(IdleRuntime) as Arc<dyn wacore::runtime::Runtime>,
            weak,
        );
        (host, backend)
    }

    #[tokio::test]
    async fn a_foreign_host_dials_the_relay_through_its_own_factory() {
        let (host, backend) = foreign(true);
        let spec = spec();
        // The registry entry owns the session in production; hold it the same way here.
        let _session = backend.reserve(&spec.key, CallDirection::Incoming);
        let opened = backend
            .open(spec, wacore::voip_control::MediaOpenContext::for_test())
            .await;
        assert_eq!(
            opened,
            Err(MediaSetupError::Backend("no relay in this test".into()))
        );
        let dialed = host.dialed.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(dialed.len(), 1);
        assert_eq!(
            dialed[0].addr,
            "127.0.0.1:3478".parse::<std::net::SocketAddr>().unwrap()
        );
    }

    /// Counts the codecs it hands out; the codecs decode to silence and encode to one byte.
    #[derive(Clone, Default)]
    struct CountingCodecs(Arc<std::sync::atomic::AtomicUsize>);

    struct SilentCodec;

    impl ForeignAudioCodec for SilentCodec {
        fn decode(
            &mut self,
            _payload: &[u8],
            out: &mut Vec<i16>,
        ) -> Result<(), wacore::voip::ForeignCodecError> {
            out.resize(WA_FRAME_SAMPLES, 0);
            Ok(())
        }

        fn conceal(&mut self, samples: usize, out: &mut Vec<i16>) {
            out.resize(samples, 0);
        }

        fn encode(
            &mut self,
            _pcm: &[i16],
            out: &mut Vec<u8>,
        ) -> Result<(), wacore::voip::ForeignCodecError> {
            out.push(0);
            Ok(())
        }
    }

    impl ForeignAudioCodecFactory for CountingCodecs {
        fn create(&self) -> Option<Box<dyn ForeignAudioCodec>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(Box::new(SilentCodec))
        }
    }

    impl CountingCodecs {
        fn created(&self) -> usize {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[tokio::test]
    async fn a_foreign_host_codec_factory_supplies_every_engine_the_backend_opens() {
        let (_host, backend) = foreign(true);
        let codecs = CountingCodecs::default();
        let backend = backend.with_audio_codec_factory(codecs.clone());
        let spec = spec();
        let _session = backend.reserve(&spec.key, CallDirection::Incoming);
        let opened = backend
            .open(spec, wacore::voip_control::MediaOpenContext::for_test())
            .await;
        // The engine is built before the relay is dialed, so the dial failure comes after it.
        assert_eq!(
            opened,
            Err(MediaSetupError::Backend("no relay in this test".into()))
        );
        assert_eq!(codecs.created(), 1, "one codec for the direct path");
    }

    #[test]
    fn an_installed_codec_factory_replaces_the_platform_codec() {
        let codecs = CountingCodecs::default();
        let shared: SharedAudioCodecFactory = Arc::new(codecs.clone());
        build_engine(spec(), tx_ids(), Some(&shared)).expect("the spec builds an engine");
        assert_eq!(codecs.created(), 1);
        build_engine(spec(), tx_ids(), None).expect("the spec builds an engine");
        assert_eq!(
            codecs.created(),
            1,
            "without one the factory is never asked"
        );
    }

    /// The media pipeline a remote participant on `device` sends with, under the group epoch.
    fn participant_audio(
        device: &str,
        epoch: &crate::GroupEpochKey,
    ) -> wacore::voip::session::MediaPipeline {
        use wacore::voip::ssrc;
        let id = ssrc::format_e2e_srtp_participant_id(device);
        wacore::voip::session::MediaPipeline::new(&wacore::voip::session::MediaPipelineParams {
            key_material: wacore::voip::e2e_srtp::SrtpKeyMaterial::GroupEpoch(epoch),
            self_lid: device,
            peer_lid: "1:0@lid",
            ssrc: ssrc::derive_wasm_participant_ssrc("SEAM-1", &id, 0),
            samples_per_packet: MediaAudioFormat::OPUS_16KHZ_60MS.rtp_timestamp_step,
            warp_mi_tag_len: 4,
        })
        .expect("participant audio pipeline")
    }

    #[test]
    fn a_group_engine_mints_each_participant_a_decoder_from_the_installed_factory() {
        use wacore::types::group_call::{GroupCallDevice, GroupCallParticipant};
        use wacore::voip::engine::Input;

        let codecs = CountingCodecs::default();
        let shared: SharedAudioCodecFactory = Arc::new(codecs.clone());
        let mut update = group_update();
        for (user, pid) in [("2", 2), ("3", 3)] {
            let jid = Jid::new(user, wacore_binary::Server::Lid);
            let mut device = GroupCallDevice::new(jid.clone());
            device.pid = Some(pid);
            let mut participant = GroupCallParticipant::new(jid, vec![device]);
            participant.state = Some("connected".to_string());
            update.participants.push(participant);
        }
        let mut spec = spec();
        spec.enable_media = true;
        spec.audio.format = MediaAudioFormat::OPUS_16KHZ_60MS;
        spec.audio.io = MediaAudioIo::Pcm;
        spec.group = Some(
            MediaGroupSpec::builder()
                .call_creator(Jid::new("1", wacore_binary::Server::Lid))
                .self_jid(Jid::new("1", wacore_binary::Server::Lid))
                .initial_update(update)
                .build(),
        );
        let mut engine =
            build_engine(spec, tx_ids(), Some(&shared)).expect("a group spec builds an engine");
        let epoch = crate::GroupEpochKey::from_vec(vec![0x42u8; 32]);
        engine
            .apply_group_raw_epoch(1, epoch.as_slice())
            .expect("install the epoch");
        assert_eq!(codecs.created(), 1, "only the direct path's codec at build");

        let mut speakers = [
            participant_audio("2:0@lid", &epoch),
            participant_audio("3:0@lid", &epoch),
        ];
        for frame in 0..2u64 {
            for speaker in &mut speakers {
                let packet = speaker.protect_audio(&[0xE8, 0x11, 0x22, 0x33]);
                engine.handle_input(100 + frame * 60, Input::RelayPacket(&packet));
            }
        }

        let stats = engine.media_stats();
        assert_eq!(stats.audio_frames_without_decoder, 0);
        assert_eq!(stats.foreign_frames_decoded, 4);
        assert_eq!(
            codecs.created(),
            3,
            "one decoder per participant on first hearing, kept for their later frames"
        );
    }

    #[tokio::test]
    async fn a_disconnected_foreign_host_starts_no_media() {
        let (host, backend) = foreign(false);
        let spec = spec();
        backend.reserve(&spec.key, CallDirection::Incoming);
        let opened = backend
            .open(spec, wacore::voip_control::MediaOpenContext::for_test())
            .await;
        assert!(matches!(opened, Err(MediaSetupError::Connect(_))));
        assert!(
            host.dialed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_dropped_foreign_host_is_no_backend() {
        let (host, backend) = foreign(true);
        drop(host);
        let spec = spec();
        backend.reserve(&spec.key, CallDirection::Incoming);
        let opened = backend
            .open(spec, wacore::voip_control::MediaOpenContext::for_test())
            .await;
        assert_eq!(opened, Err(MediaSetupError::NoBackend));
    }

    struct RecordingRuntime {
        spawns: std::sync::atomic::AtomicUsize,
        detached_spawns: std::sync::atomic::AtomicUsize,
        expire_sleeps: bool,
    }

    impl RecordingRuntime {
        fn new(expire_sleeps: bool) -> Self {
            Self {
                spawns: std::sync::atomic::AtomicUsize::new(0),
                detached_spawns: std::sync::atomic::AtomicUsize::new(0),
                expire_sleeps,
            }
        }
    }

    impl wacore::runtime::Runtime for RecordingRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(
            &self,
            _future: std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> wacore::runtime::AbortHandle {
            self.spawns
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            wacore::runtime::AbortHandle::noop()
        }

        fn spawn_detached(
            &self,
            _future: std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) {
            self.detached_spawns
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }

        fn sleep(&self, _duration: Duration) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
            if self.expire_sleeps {
                Box::pin(std::future::ready(()))
            } else {
                Box::pin(std::future::pending())
            }
        }

        fn spawn_blocking(
            &self,
            _f: Box<dyn FnOnce() + Send + 'static>,
        ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(std::future::pending())
        }

        fn yield_now(
            &self,
        ) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>> {
            None
        }
    }

    struct FakeTransport;

    #[async_trait::async_trait]
    impl wacore::voip_control::transport::RelayTransport for FakeTransport {
        async fn send(&self, _data: Bytes) -> wacore::voip_control::transport::RelayResult<()> {
            Ok(())
        }

        async fn disconnect(&self) {}
    }

    struct FakeFactory {
        connects: std::sync::atomic::AtomicUsize,
        relay_rx: std::sync::Mutex<
            Option<async_channel::Receiver<wacore::voip_control::transport::RelayTransportEvent>>,
        >,
    }

    #[async_trait::async_trait]
    impl wacore::voip_control::transport::RelayTransportFactory for FakeFactory {
        async fn connect(
            &self,
        ) -> wacore::voip_control::transport::RelayResult<(
            Arc<dyn wacore::voip_control::transport::RelayTransport>,
            async_channel::Receiver<wacore::voip_control::transport::RelayTransportEvent>,
        )> {
            self.connects
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let rx = self
                .relay_rx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .expect("connect once");
            Ok((Arc::new(FakeTransport), rx))
        }
    }

    struct ConfigurableForeignHost {
        registry: Arc<wacore::voip_control::registry::CallRegistry>,
        factory: Option<Arc<FakeFactory>>,
    }

    #[async_trait::async_trait]
    impl MediaBackendHost for ConfigurableForeignHost {
        fn is_connected(&self) -> bool {
            true
        }

        fn call_registry(&self) -> Arc<wacore::voip_control::registry::CallRegistry> {
            self.registry.clone()
        }

        async fn relay_transport_factory(
            &self,
            _relay: &RelayEndpointParams,
        ) -> Result<
            Arc<dyn wacore::voip_control::transport::RelayTransportFactory>,
            crate::client::CallError,
        > {
            match &self.factory {
                Some(factory) => Ok(factory.clone()),
                None => std::future::pending().await,
            }
        }
    }

    #[tokio::test]
    async fn a_foreign_host_starts_media_on_the_supplied_runtime() {
        let (_tx, rx) = async_channel::unbounded();
        let factory = Arc::new(FakeFactory {
            connects: std::sync::atomic::AtomicUsize::new(0),
            relay_rx: std::sync::Mutex::new(Some(rx)),
        });
        let host = Arc::new(ConfigurableForeignHost {
            registry: Arc::new(wacore::voip_control::registry::CallRegistry::new()),
            factory: Some(Arc::clone(&factory)),
        });
        let runtime = Arc::new(RecordingRuntime::new(false));
        let backend = WacoreVoipMediaBackend::with_host(
            runtime.clone() as Arc<dyn wacore::runtime::Runtime>,
            Arc::downgrade(&host) as std::sync::Weak<dyn MediaBackendHost>,
        );
        let spec = spec();
        let _session = backend.reserve(&spec.key, CallDirection::Incoming);
        let opened = backend
            .open(spec, wacore::voip_control::MediaOpenContext::for_test())
            .await;
        assert_eq!(opened, Ok(()));
        assert_eq!(
            factory.connects.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(runtime.spawns.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            runtime
                .detached_spawns
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn a_stalled_foreign_host_factory_times_out() {
        let host = Arc::new(ConfigurableForeignHost {
            registry: Arc::new(wacore::voip_control::registry::CallRegistry::new()),
            factory: None,
        });
        let runtime = Arc::new(RecordingRuntime::new(true));
        let backend = WacoreVoipMediaBackend::with_host(
            runtime as Arc<dyn wacore::runtime::Runtime>,
            Arc::downgrade(&host) as std::sync::Weak<dyn MediaBackendHost>,
        );
        let spec = spec();
        let _session = backend.reserve(&spec.key, CallDirection::Incoming);
        let opened = backend
            .open(spec, wacore::voip_control::MediaOpenContext::for_test())
            .await;
        assert!(matches!(opened, Err(MediaSetupError::Backend(_))));
    }

    #[test]
    fn reserve_takes_the_generational_key() {
        // Item 1: the session's first step must carry the anti-ABA identity, not a bare call-id, so
        // a pre-attach command from a superseded generation can be told apart at reservation time.
        let backend = backend();
        let key = MediaSessionKey::builder()
            .call_id("SEAM-1".into())
            .generation(2)
            .build();
        let session = backend.reserve(&key, CallDirection::Outgoing);
        assert_eq!(session.stats(), wacore::voip_control::MediaStats::default());
    }

    #[test]
    fn open_adopts_the_caller_held_video_state() {
        // Item 4: the retained peer rotations replay through the session's video sender, and
        // the teardown hook lands on the entry so the call's drop runs it exactly once.
        use wacore::voip_control::control::VideoControl;
        use wacore::voip_control::registry::CallRegistry;
        use wacore::voip_control::resident_session::NoMediaBackend;

        let registry = CallRegistry::with_backend(Arc::new(NoMediaBackend));
        let generation = registry.insert(wacore::voip_control::CallSession::new_outgoing(
            "SEAM-VIDEO",
            Jid::new("2", wacore_binary::Server::Lid),
            Jid::new("1", wacore_binary::Server::Lid),
        ));
        let key = MediaSessionKey::builder()
            .call_id("SEAM-VIDEO".into())
            .generation(generation)
            .build();
        let session = ResidentMediaSession::new();
        let video_rx = session.install_video_channel();
        let torn_down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&torn_down);
        adopt_video_state(
            &registry,
            &key,
            &session,
            Some(Box::new(move || {
                flag.store(true, std::sync::atomic::Ordering::Release)
            })),
            vec![
                (None, 1),
                (Some(Jid::new("2", wacore_binary::Server::Lid)), 2),
            ],
        );
        // Self and participant rotations travel separate sub-channels, so their relative
        // order is not significant; both must arrive.
        let mut saw_self = false;
        let mut saw_peer = false;
        for _ in 0..2 {
            match video_rx.try_recv() {
                Ok(VideoControl::SetOrientation(1)) => saw_self = true,
                Ok(VideoControl::SetParticipantOrientation { orientation: 2, .. }) => {
                    saw_peer = true
                }
                other => panic!("unexpected video control: {other:?}"),
            }
        }
        assert!(saw_self && saw_peer);
        assert!(registry.run_video_teardown("SEAM-VIDEO", generation));
        assert!(torn_down.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn a_dropped_session_leaves_no_entry_behind() {
        // Item 3: the map holds only a weak handle, so a closed call's session frees once its
        // last handle does, and the dead key is pruned on lookup.
        let backend = backend();
        let key = MediaSessionKey::builder()
            .call_id("SEAM-WEAK".into())
            .generation(1)
            .build();
        let session = backend.reserve(&key, CallDirection::Outgoing);
        assert!(backend.resident_session(&key).is_some());
        drop(session);
        assert!(backend.resident_session(&key).is_none());
    }

    #[test]
    fn reserve_prunes_sessions_dropped_before_open() {
        // Item 3: calls reserved and ended before `open` must not accumulate a dead key per
        // reservation; the next reserve prunes them.
        let backend = backend();
        let first = MediaSessionKey::builder()
            .call_id("SEAM-DEAD".into())
            .generation(1)
            .build();
        let session = backend.reserve(&first, CallDirection::Outgoing);
        assert_eq!(backend.session_count(), 1);
        drop(session);
        let second = MediaSessionKey::builder()
            .call_id("SEAM-LIVE".into())
            .generation(1)
            .build();
        let _live = backend.reserve(&second, CallDirection::Outgoing);
        assert_eq!(backend.session_count(), 1);
        assert!(backend.resident_session(&first).is_none());
        assert!(backend.resident_session(&second).is_some());
    }

    #[test]
    fn the_engine_builds_from_the_neutral_spec() {
        let engine =
            build_engine(spec(), tx_ids(), None).expect("the neutral spec builds an engine");
        assert_eq!(engine.call_id(), "SEAM-1");
    }

    #[test]
    fn the_spec_carries_the_generational_identity() {
        // The registry distinguishes `call ABC gen 12` from `gen 13`; the neutral spec must too, or
        // a foreign backend keyed on the call-id alone could route a stale generation into the new
        // session. The key survives the config projection.
        let spec = spec();
        let key = spec.key.clone();
        assert_eq!(key.call_id, "SEAM-1");
        assert_eq!(key.generation, 1);
        let parts = wacore::voip_control::engine_bridge::into_engine_parts(spec)
            .expect("the spec splits into engine parts");
        assert_eq!(parts.key, key);
        assert_eq!(parts.config.call_id, "SEAM-1");
    }

    #[test]
    fn a_group_spec_rides_the_session_spec_and_configures_the_engine() {
        // Item 3: a foreign backend cannot open a group call without the group inputs, so they ride
        // the spec rather than a separate `open` parameter. The roster carries a relay and the local
        // participant is connected, so `configure_group` accepts it and the engine reports a group.
        for io in [MediaAudioIo::Encoded]
            .into_iter()
            .chain(cfg!(feature = "voip-mlow").then_some(MediaAudioIo::Pcm))
        {
            let group = MediaGroupSpec::builder()
                .call_creator(Jid::new("1", wacore_binary::Server::Lid))
                .self_jid(Jid::new("1", wacore_binary::Server::Lid))
                .initial_update(group_update())
                .build();
            let mut spec = spec();
            spec.enable_media = true;
            spec.audio.io = io;
            spec.group = Some(group);
            let engine =
                build_engine(spec, tx_ids(), None).expect("a group spec builds a group engine");
            assert!(engine.is_group());
        }
    }

    fn group_update() -> wacore::types::group_call::GroupCallUpdate {
        use wacore::types::group_call::{
            GroupCallDevice, GroupCallParticipant, GroupCallRelay, GroupCallRelayEndpoint,
            GroupCallUpdate,
        };
        let jid = Jid::new("1", wacore_binary::Server::Lid);
        let mut local =
            GroupCallParticipant::new(jid.clone(), vec![GroupCallDevice::new(jid.clone())]);
        local.state = Some("connected".to_string());
        let relay = GroupCallRelay::builder()
            .transaction_id(1)
            .self_pid(1)
            .uuid("relay".to_string())
            .participant_uuid("participant".to_string())
            .attribute_padding(false)
            .warp_mi_tag_len(4)
            .key(crate::VoipIntegrityKey::from_vec(b"relay-key".to_vec()))
            .tokens(vec![crate::RelayToken::from_vec(vec![0x47])])
            .auth_tokens(vec![crate::VoipAuthToken::from_vec(vec![0x57])])
            .endpoints(vec![
                GroupCallRelayEndpoint::builder()
                    .relay_id(1)
                    .token_id(0)
                    .auth_token_id(0)
                    .relay_name("relay-1".to_string())
                    .is_fna(false)
                    .ipv4("203.0.113.7".to_string())
                    .port(3480)
                    .build(),
            ])
            .build();
        GroupCallUpdate::builder()
            .call_id("SEAM-1".to_string())
            .call_creator(jid)
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(vec![local])
            .relay(relay)
            .build()
    }

    #[test]
    fn a_short_call_key_is_refused_without_building() {
        let mut bad = spec();
        bad.call_key = crate::CallKey::from_vec(vec![0u8; 8]);
        assert_eq!(
            build_engine(bad, tx_ids(), None).err(),
            Some(MediaSetupError::BadCallKey)
        );
    }

    #[test]
    fn a_zero_timing_format_is_refused() {
        let mut bad = spec();
        bad.audio.format.sample_rate = 0;
        assert_eq!(
            build_engine(bad, tx_ids(), None).err(),
            Some(MediaSetupError::BadAudioFormat)
        );
    }
}
