//! Native call builders and the shared lifecycle used by injected hosts. Signal sessions stay
//! host-owned; media runs through the registry's selected backend. Native group extensions
//! retain their Client access, while direct audio and video calls use the same host-neutral startup and handle.
use wacore::types::byte_roles::CallKey;

use std::future::Future;
#[cfg(all(test, feature = "voip-engine-wacore", not(target_arch = "wasm32")))]
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use log::warn;
use portable_atomic::{AtomicU64, Ordering as PortableOrdering};
use wacore::message_processing::EncType;
use wacore::messages::MessageUtils;
#[cfg(all(test, feature = "voip-engine-wacore", not(target_arch = "wasm32")))]
use wacore::stanza::call::{
    CAPABILITY_OFFER, CAPABILITY_PREACCEPT, CAPABILITY_STANDARD_OPUS_OFFER,
    CAPABILITY_STANDARD_OPUS_VIDEO_OFFER, CAPABILITY_VIDEO_OFFER, standard_opus_voip_settings,
};
use wacore::stanza::call::{
    OfferParams, TerminateParams, VideoStateParams, build_offer, build_terminate, build_video_state,
};
use wacore::stanza::group_call::{
    GroupInviteOfferParams, InitialGroupOfferParams, VoiceChatOffer, build_group_invite_offer,
    build_initial_group_offer, build_lobby, build_voice_chat_offer, build_voice_chat_wave,
    compute_voice_chat_phash, parse_initial_group_call_ack, parse_lobby_ack,
};
use wacore::types::call::{CallAction, IncomingCall, VideoState};
use wacore::types::group_call::{
    CallLinkMedia, GROUP_CALL_MAX_PARTICIPANTS, GROUP_CALL_MAX_REMOTE_PARTICIPANTS,
    GroupCallDevice, GroupCallParticipant, GroupCallUpdate, ScreenShareState,
    group_call_min_remote_participants,
};
#[cfg(all(test, feature = "voip-engine-wacore"))]
use wacore::voip::transport::RelayTransportFactory;
#[cfg(all(test, feature = "voip-engine-wacore"))]
use wacore::voip::{CallConfig, EncodedAudioFrame};
use wacore::voip_control::control::{
    VideoControl, VideoControlReceiver, VideoControlSender, video_control_channel,
};
use wacore::voip_control::relay_parse::RelayData;
use wacore::voip_control::{
    CallDirection, CallEvent, CallPhase, MediaAudioCodec as AudioCodec,
    MediaAudioFormat as AudioFormat, MediaKeyframeUrgency as KeyframeUrgency,
    MediaVideoUpgradeToken as VideoUpgradeToken, VideoFecConfig, VideoFrame, VideoInput,
    VideoTeardownHook, VoipMediaSession,
};
use wacore_binary::{Jid, JidExt as _, Server};
use waproto::whatsapp as wa;
use zeroize::{Zeroize, Zeroizing};

use super::direct::{CallAckFuture, DeviceKeyPolicy, DirectCallHost, DirectCallKeys};
use crate::client::{CallError, Client};
#[cfg(all(test, feature = "voip-engine-wacore"))]
use crate::voip::audio::WA_FRAME_SAMPLES;
use crate::voip::audio::{AudioSink, AudioSource, EncodedAudioSink, EncodedAudioSource};
use crate::voip::video::{TimedVideoFrame, VideoOrientation, VideoSink, VideoSource};

#[derive(Clone)]
enum AudioEndpoints {
    Pcm {
        source: Arc<dyn AudioSource>,
        sink: Arc<dyn AudioSink>,
    },
    /// PCM I/O on standard Opus instead of MLOW (decoded by the native libopus codec).
    PcmOpus {
        source: Arc<dyn AudioSource>,
        sink: Arc<dyn AudioSink>,
    },
    Encoded {
        format: AudioFormat,
        source: Arc<dyn EncodedAudioSource>,
        sink: Arc<dyn EncodedAudioSink>,
    },
}

impl AudioEndpoints {
    fn config(&self) -> wacore::voip_control::MediaAudioSpec {
        match self {
            Self::Pcm { .. } => wacore::voip_control::MediaAudioSpec::builder()
                .format(wacore::voip_control::MediaAudioFormat::MLOW_16KHZ_60MS)
                .io(wacore::voip_control::MediaAudioIo::Pcm)
                .build(),
            Self::PcmOpus { .. } => wacore::voip_control::MediaAudioSpec::builder()
                .format(wacore::voip_control::MediaAudioFormat::OPUS_16KHZ_60MS)
                .io(wacore::voip_control::MediaAudioIo::Pcm)
                .build(),
            Self::Encoded { format, .. } => wacore::voip_control::MediaAudioSpec::builder()
                .format(*format)
                .io(wacore::voip_control::MediaAudioIo::Encoded)
                .build(),
        }
    }

    fn signaling_rate(&self) -> u32 {
        self.config().format.signaling_rate
    }

    /// The neutral opening ports this endpoint pair maps to, moving the trait objects across.
    fn into_ports(self) -> wacore::voip_control::MediaAudioPorts {
        match self {
            Self::Pcm { source, sink } | Self::PcmOpus { source, sink } => {
                wacore::voip_control::MediaAudioPorts::Pcm { source, sink }
            }
            Self::Encoded { source, sink, .. } => {
                wacore::voip_control::MediaAudioPorts::Encoded { source, sink }
            }
        }
    }
}

macro_rules! impl_video_method {
    () => {
        /// Enable video media with an encoded H.264 source and sink.
        pub fn video<S, K>(mut self, source: S, sink: K) -> Self
        where
            S: VideoSource,
            K: VideoSink,
        {
            self.video = Some(VideoEndpoints::new(source, sink));
            self
        }
    };
}

macro_rules! impl_audio_transition_methods {
    ($ready:ty) => {
        /// Provide the microphone source and speaker sink for the call. Channel senders and
        /// receivers implementing the corresponding endpoint traits can be passed directly.
        ///
        /// Consuming: returns the ready builder, the only phase that can `start`. There is no
        /// ready-phase audio setter, so a second call does not silently replace the endpoints.
        pub fn audio<S, K>(self, source: S, sink: K) -> $ready
        where
            S: AudioSource,
            K: AudioSink,
        {
            self.into_ready(AudioEndpoints::Pcm {
                source: Arc::new(source),
                sink: Arc::new(sink),
            })
        }

        /// Like [`audio`](Self::audio), but negotiate standard Opus instead of MLOW.
        ///
        /// MLOW's decoder drops the peer's 10 ms frames at talkspurt starts, so the first second of
        /// what the callee says can go missing (#1098). Opus does not, and the native build decodes
        /// it with libopus.
        pub fn audio_opus<S, K>(self, source: S, sink: K) -> $ready
        where
            S: AudioSource,
            K: AudioSink,
        {
            self.into_ready(AudioEndpoints::PcmOpus {
                source: Arc::new(source),
                sink: Arc::new(sink),
            })
        }

        /// Send and receive complete codec payloads instead of using the built-in PCM adapter.
        ///
        /// `format` is a promise about the bytes the source will emit, and the negotiation can
        /// disagree with it: MLow needs both sides to have asked for it. Answering a call whose
        /// peer selects the other codec fails with
        /// [`CallError::EncodedAudioCodecNotNegotiated`](crate::CallError::EncodedAudioCodecNotNegotiated),
        /// naming both codecs so the call can be retried on the right one.
        ///
        /// On an outgoing call the peer's answer arrives after media is up, so there is nothing to
        /// refuse: the receive side switches -- inbound frames carry their own codec -- and the
        /// send side stops, because this source emits the codec it was built with and the engine
        /// cannot re-point it. The frames it keeps producing are dropped and counted in
        /// `outbound_frames_without_encoder` rather than sent under a profile that would accept
        /// them and leave the peer hearing noise. Both events fire, in this order:
        /// [`AudioCodecSwitched`](wacore::voip_control::CallEvent::AudioCodecSwitched) and
        /// [`AudioCodecSourceIsFixed`](wacore::voip_control::CallEvent::AudioCodecSourceIsFixed). Recovery
        /// is to end this call and place a new one on the codec the peer named -- re-encoding in
        /// place does not resume the outbound audio, since the format this call was built with is
        /// what the engine compares against for its lifetime.
        pub fn encoded_audio<S, K>(self, format: AudioFormat, source: S, sink: K) -> $ready
        where
            S: EncodedAudioSource,
            K: EncodedAudioSink,
        {
            self.into_ready(AudioEndpoints::Encoded {
                format,
                source: Arc::new(source),
                sink: Arc::new(sink),
            })
        }
    };
}

async fn build_direct_spec(
    client: &dyn DirectCallHost,
    incoming: &IncomingCall,
    enable_video: bool,
    audio: wacore::voip_control::MediaAudioSpec,
    generation: u64,
) -> Result<(wacore::voip_control::MediaSessionSpec, String), CallError> {
    let CallAction::Offer {
        call_id,
        call_creator,
        ..
    } = &incoming.action
    else {
        return Err(CallError::NotAnOffer);
    };
    let own_lid = client.own_lid().ok_or(CallError::Media("no own LID"))?;
    let key = wacore::voip_control::MediaSessionKey::builder()
        .call_id(call_id.clone())
        .generation(generation)
        .build();
    let media = incoming
        .media()
        .ok_or(CallError::Media("offer carried no media block"))?;
    let enc = media
        .enc_for(Some(&own_lid))
        .ok_or(CallError::Media("offer carried no callKey for this device"))?;

    let enc_type = EncType::from_wire(&enc.enc_type).ok_or(CallError::Media("unknown enc type"))?;
    let plaintext = client
        .decrypt(call_creator, enc_type, &enc.ciphertext)
        .await
        .map_err(|e| CallError::Decrypt(e.to_string()))?;
    let unpadded = MessageUtils::unpad_message_ref(&plaintext, enc.version)
        .map_err(|e| CallError::Decrypt(e.to_string()))?;
    let msg = waproto::codec::message_decode(unpadded)
        .map_err(|e| CallError::Decrypt(format!("decode call message: {e}")))?;
    let call_key = msg
        .call
        .into_option()
        .and_then(|c| c.call_key)
        .ok_or(CallError::Media("offer carried no callKey"))?;

    // E2E SRTP keys derive from the participant LIDs: ours for send, the peer's for recv. Each
    // crypto layer normalizes the JID with its own rule, so pass the raw JIDs through.
    let self_lid = own_lid.to_string();
    let peer_lid = call_creator.to_string();
    let relay = media
        .relay
        .as_ref()
        .ok_or(CallError::Media("offer carried no <relay>"))?;

    let mut spec = wacore::voip_control::MediaSessionSpec::from_relay(
        CallDirection::Incoming,
        key,
        &self_lid,
        &peer_lid,
        CallKey::from_vec(call_key),
        relay,
    )
    .map_err(|e| CallError::Setup(e.to_string()))?;
    spec.audio = audio;
    spec.enable_video = enable_video;
    Ok((spec, call_id.clone()))
}

impl From<super::direct::DirectAudio> for AudioEndpoints {
    fn from(audio: super::direct::DirectAudio) -> Self {
        use super::direct::DirectAudio;
        match audio {
            DirectAudio::Pcm { source, sink } => Self::Pcm { source, sink },
            DirectAudio::PcmOpus { source, sink } => Self::PcmOpus { source, sink },
            DirectAudio::Encoded {
                format,
                source,
                sink,
            } => Self::Encoded {
                format,
                source,
                sink,
            },
        }
    }
}

impl From<super::direct::DirectVideo> for VideoEndpoints {
    fn from(video: super::direct::DirectVideo) -> Self {
        Self {
            source: video.source,
            sink: video.sink,
        }
    }
}

pub(super) async fn call_direct(
    host: Arc<dyn DirectCallHost>,
    peer: &Jid,
    audio: super::direct::DirectAudio,
    video: Option<super::direct::DirectVideo>,
) -> Result<CallHandle, CallError> {
    start_direct_outgoing(host, peer, audio.into(), video.map(Into::into)).await
}

pub(super) async fn accept_direct(
    host: Arc<dyn DirectCallHost>,
    incoming: &IncomingCall,
    audio: super::direct::DirectAudio,
    video: Option<super::direct::DirectVideo>,
    local_only_on_cancel: bool,
) -> Result<CallHandle, CallError> {
    if incoming.group.is_some() {
        return start_group_accept(
            host,
            incoming,
            audio.into(),
            video.map(Into::into),
            local_only_on_cancel,
            #[cfg(test)]
            None,
        )
        .await;
    }
    start_direct_accept(
        host,
        incoming,
        audio.into(),
        video.map(Into::into),
        local_only_on_cancel,
        #[cfg(test)]
        None,
    )
    .await
}

async fn start_direct_accept(
    client: Arc<dyn DirectCallHost>,
    incoming: &IncomingCall,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
    local_only_on_cancel: bool,
    #[cfg(test)] cleanup_completed: Option<async_channel::Sender<()>>,
) -> Result<CallHandle, CallError> {
    let epoch = client.call_state().epoch();
    let CallAction::Offer {
        call_id,
        call_creator,
        is_video: offered_video,
        audio: offered_audio,
        ..
    } = &incoming.action
    else {
        return Err(CallError::NotAnOffer);
    };
    if incoming.group.is_none() && client.call_registry().is_group_call(call_id) {
        // A retained direct offer cannot borrow a newer group generation with the same ID.
        return Err(CallError::CallEndedDuringSetup);
    }
    if incoming.group.is_some() {
        return Err(CallError::Media(
            "direct call control does not accept group offers",
        ));
    }
    if call_id.is_empty() {
        return Err(CallError::EmptyCallId);
    }
    if video
        .as_ref()
        .is_some_and(|video| !video.has_valid_timing())
    {
        return Err(CallError::Media(
            "video RTP timestamp stride must be non-zero",
        ));
    }
    if video.is_some() && !offered_video {
        return Err(CallError::VideoNotOffered);
    }
    let mut audio_config = audio.config();
    let selected = peer_selected_codec_from_offer(incoming, audio_config.format);
    let plan = negotiated_audio_plan(
        audio_config.format,
        matches!(&audio, AudioEndpoints::Encoded { .. }),
        selected,
    )?;
    audio_config.format = plan.engine_format;
    if !offered_audio.is_empty()
        && !offered_audio.iter().any(|codec| {
            codec.enc.eq_ignore_ascii_case("opus") && codec.rate == plan.wire_format.signaling_rate
        })
    {
        return Err(CallError::AudioFormatNotOffered(
            plan.wire_format.signaling_rate,
        ));
    }
    if incoming.media().is_none() {
        return Err(CallError::Media("offer carried no media block"));
    }
    let mut session = wacore::voip_control::CallSession::new_incoming(
        call_id,
        incoming.from.clone(),
        call_creator.clone(),
    );
    session.audio_format = Some(plan.wire_format);
    session.media = wacore::types::call::CallMedia::from_is_video(video.is_some());
    session.peer_video_orientation = incoming
        .video_orientation
        .map(|orientation| (incoming.from.clone(), orientation));
    let has_video = video.is_some();
    let mut registration =
        RegisteredCall::new_direct(&*client, session, incoming.ringing_generation()).await?;
    client.call_state().ensure_epoch(epoch)?;
    let mut teardown = AnswerTeardown::for_host(&client, &registration);
    teardown.local_only_on_cancel = local_only_on_cancel;
    #[cfg(test)]
    {
        teardown.cleanup_completed = cleanup_completed;
    }
    let (preaccept, accept) = build_answer_signaling(
        incoming,
        plan.wire_format,
        wacore::types::call::CallMedia::from_is_video(video.is_some()),
        wacore::types::call::AnswerScope::Direct,
        &client.generate_request_id(),
        &client.generate_request_id(),
    )?;
    teardown.arm();
    registration.disarm();
    let result = async {
        let (spec, _) = send_preaccept_then_prepare(
            &*client,
            &registration,
            &mut teardown,
            Some(preaccept),
            build_direct_spec(
                &*client,
                incoming,
                video.is_some(),
                audio_config,
                registration.generation,
            ),
        )
        .await?;
        if !client.is_connected() {
            return Err(CallError::Connect(ERR_DISCONNECTED_DURING_SETUP.into()));
        }
        registration.ensure_current()?;
        send_answer_node(&*client, &registration, &mut teardown, accept).await?;
        open_registered_media_host(
            client.clone(),
            &registration,
            spec,
            audio,
            video,
            None,
            plan.engine_switch,
        )
        .await
    }
    .await;
    match result {
        Ok(handle) => {
            teardown.disarm();
            if let Some(own_lid) = client.own_lid() {
                registration.registry.set_group_invite_self_device(
                    &handle.call_id,
                    handle.generation,
                    GroupCallDevice::new(own_lid).with_capability(
                        1,
                        offer_capability(
                            wacore::types::call::CallMedia::from_is_video(has_video),
                            plan.wire_format,
                        ),
                    ),
                );
                if let Some(peer) = incoming.media().and_then(|media| media.peer_device.clone()) {
                    registration.registry.set_group_invite_peer_device(
                        &handle.call_id,
                        handle.generation,
                        peer,
                    );
                }
            }
            Ok(handle)
        }
        Err(error) => {
            teardown.terminate(&*client).await;
            Err(error)
        }
    }
}

/// Builder returned by [`Voip::accept`](crate::Voip::accept). Holds the offer until
/// [`audio`](Self::audio) consumes it into a [`ReadyAcceptCall`]; only the ready builder can
/// [`start`](ReadyAcceptCall::start), which prepares the engine, sends the callee's
/// `<preaccept>` then `<accept>`, and starts the media plane. Borrows the client so it can't
/// outlive it.
///
/// ```compile_fail,E0599
/// # fn no_audio<'a>(builder: whatsapp_rust::voip::AcceptCall<'a>) {
/// let _future = builder.start();
/// # }
/// ```
pub struct AcceptCall<'a> {
    pub(crate) client: &'a Client,
    pub(crate) incoming: &'a IncomingCall,
    video: Option<VideoEndpoints>,
    local_only_on_cancel: bool,
    #[cfg(test)]
    cleanup_completed: Option<async_channel::Sender<()>>,
}

/// [`AcceptCall`] after [`audio`](AcceptCall::audio) supplied the endpoints. The audio pair is a
/// plain field here, not an `Option`, so `start` needs no runtime presence check and a second
/// audio call cannot replace the endpoints.
///
/// ```compile_fail,E0599
/// # fn twice<'a>(builder: whatsapp_rust::voip::ReadyAcceptCall<'a>) {
/// let (_keep_tx, source) = whatsapp_rust::async_channel::unbounded::<Vec<i16>>();
/// let (sink, _keep_rx) = whatsapp_rust::async_channel::unbounded::<Vec<i16>>();
/// let _ready = builder.audio(source, sink);
/// # }
/// ```
pub struct ReadyAcceptCall<'a> {
    pub(crate) client: &'a Client,
    pub(crate) incoming: &'a IncomingCall,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
    local_only_on_cancel: bool,
    #[cfg(test)]
    cleanup_completed: Option<async_channel::Sender<()>>,
}

async fn wait_for_group_relay(
    registry: &wacore::voip_control::registry::CallRegistry,
    call_id: &str,
    generation: u64,
) -> Result<GroupCallUpdate, CallError> {
    loop {
        let listener = registry
            .listen_group_update(call_id, generation)
            .ok_or(CallError::CallEndedDuringSetup)?;
        if let Some(update) = registry
            .group_state_if_current(call_id, generation)
            .and_then(|state| state.snapshot().cloned())
            && update.relay.is_some()
        {
            return Ok(update);
        }
        listener.await;
    }
}

impl<'a> AcceptCall<'a> {
    pub(crate) fn new(client: &'a Client, incoming: &'a IncomingCall) -> Self {
        Self {
            client,
            incoming,
            video: None,
            local_only_on_cancel: false,
            #[cfg(test)]
            cleanup_completed: None,
        }
    }

    #[cfg(test)]
    fn observe_cleanup(mut self, completed: async_channel::Sender<()>) -> Self {
        self.cleanup_completed = Some(completed);
        self
    }

    fn into_ready(self, audio: AudioEndpoints) -> ReadyAcceptCall<'a> {
        ReadyAcceptCall {
            client: self.client,
            incoming: self.incoming,
            audio,
            video: self.video,
            local_only_on_cancel: self.local_only_on_cancel,
            #[cfg(test)]
            cleanup_completed: self.cleanup_completed,
        }
    }

    impl_audio_transition_methods!(ReadyAcceptCall<'a>);
    impl_video_method!();

    /// End only local resources if this startup future is dropped.
    ///
    /// By default cancellation schedules a best-effort peer termination. A host whose authority
    /// can expire while setup is pending can opt out of that detached signaling. Local teardown
    /// then completes synchronously on drop; an in-flight answer may still have reached the peer,
    /// so remote termination is unconfirmed. Explicit setup errors retain normal peer cleanup
    /// while the future is alive. This does not change the returned handle's lifetime policy.
    #[must_use]
    pub fn local_only_on_cancel(mut self) -> Self {
        self.local_only_on_cancel = true;
        self
    }
}

impl<'a> ReadyAcceptCall<'a> {
    impl_video_method!();

    /// End only local resources if this startup future is dropped. See
    /// [`AcceptCall::local_only_on_cancel`] for the full policy.
    #[must_use]
    pub fn local_only_on_cancel(mut self) -> Self {
        self.local_only_on_cancel = true;
        self
    }

    /// Send `<preaccept>`, decrypt the callKey, send `<accept>`, then connect the relay and spawn and
    /// register the call driver. The returned [`CallHandle`] controls the live call. The
    /// relay path needs a live DTLS/SCTP endpoint; engine and stanza construction remain offline
    /// testable.
    // Lifecycle span over accept/start. PII-safe: the caller JID goes through `observe()`.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.voip.accept_start",
            level = "debug",
            skip_all,
            fields(peer = %self.incoming.from.observe()),
            err(Debug)
        )
    )]
    pub async fn start(mut self) -> Result<CallHandle, CallError> {
        let audio = self.audio;
        if self.incoming.group.is_none() {
            let mut handle = start_direct_accept(
                self.client.direct_host()?,
                self.incoming,
                audio,
                self.video.take(),
                self.local_only_on_cancel,
                #[cfg(test)]
                self.cleanup_completed.take(),
            )
            .await?;
            handle.client = client_weak(self.client);
            return Ok(handle);
        }

        let mut handle = start_group_accept(
            self.client.direct_host()?,
            self.incoming,
            audio,
            self.video.take(),
            self.local_only_on_cancel,
            #[cfg(test)]
            self.cleanup_completed.take(),
        )
        .await?;
        handle.client = client_weak(self.client);
        Ok(handle)
    }
}

/// Answer a group offer (an invitation to an ad-hoc, group-bound or promoted call) over any host.
async fn start_group_accept(
    host: Arc<dyn DirectCallHost>,
    incoming: &IncomingCall,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
    local_only_on_cancel: bool,
    #[cfg(test)] cleanup_completed: Option<async_channel::Sender<()>>,
) -> Result<CallHandle, CallError> {
    let mut audio_config = audio.config();
    // The callee learns the peer's capability in the `<offer>`, before anything is fixed, so it
    // simply starts on the right codec: no mutable format, no mid-call switch, no first packet
    // decoded under the wrong grammar. MLow survives only if we asked for it and the peer
    // announced index 31; a peer outside that rollout emits standard Opus on the same payload
    // type, and decoding it as MLow is what makes the call silent (issue #1105).
    let selected = peer_selected_codec_from_offer(incoming, audio_config.format);
    let plan = negotiated_audio_plan(
        audio_config.format,
        matches!(&audio, AudioEndpoints::Encoded { .. }),
        selected,
    )?;
    audio_config.format = plan.engine_format;
    let wire_format = plan.wire_format;
    let engine_switch = plan.engine_switch;
    let audio_config = audio_config;
    if let CallAction::Offer { audio, .. } = &incoming.action
        && !audio.is_empty()
        && !audio.iter().any(|codec| {
            codec.enc.eq_ignore_ascii_case("opus") && codec.rate == wire_format.signaling_rate
        })
    {
        return Err(CallError::AudioFormatNotOffered(wire_format.signaling_rate));
    }
    let CallAction::Offer {
        call_id,
        call_creator,
        is_video: offered_video,
        ..
    } = &incoming.action
    else {
        return Err(CallError::NotAnOffer);
    };
    if call_id.is_empty() {
        return Err(CallError::EmptyCallId);
    }
    let has_video = video.is_some();
    if video.as_ref().is_some_and(|v| !v.has_valid_timing()) {
        return Err(CallError::Media(
            "video RTP timestamp stride must be non-zero",
        ));
    }
    if video.is_some() && !offered_video {
        return Err(CallError::VideoNotOffered);
    }
    let registry = host.call_registry();
    let group_generation = if incoming.group.is_some() {
        let generation = incoming
            .ringing_generation()
            .ok_or(CallError::CallEndedDuringSetup)?;
        if registry.ringing_group_generation(call_id, call_creator) != Some(generation) {
            return Err(CallError::CallEndedDuringSetup);
        }
        Some(generation)
    } else {
        if registry.is_group_call(call_id) {
            // The application retained a direct offer past a same-id group replacement. It
            // must not borrow that newer roster or replace its eagerly registered generation.
            return Err(CallError::CallEndedDuringSetup);
        }
        None
    };
    let mut group = match group_generation {
        Some(generation) => Some(
            registry
                .group_state_if_current(call_id, generation)
                .and_then(|state| state.snapshot().cloned())
                .ok_or(CallError::CallEndedDuringSetup)?,
        ),
        None => None,
    };
    if group
        .as_ref()
        .is_some_and(|group| (group.media == "video") != *offered_video)
    {
        return Err(CallError::Response(
            "group offer signaling and roster media modes differ".to_string(),
        ));
    }
    let is_group = group.is_some();
    let mut needs_group_relay = is_group
        && incoming.media().is_none()
        && group
            .as_ref()
            .and_then(|group| group.relay.as_ref())
            .is_none();
    if !needs_group_relay
        && incoming.media().is_none()
        && group
            .as_ref()
            .and_then(|group| group.relay.as_ref())
            .is_none()
    {
        return Err(CallError::Media("offer carried no media block"));
    }
    let peer_jid = if is_group {
        Jid::new(call_id, Server::Call)
    } else {
        incoming.from.clone()
    };
    let mut session =
        wacore::voip_control::CallSession::new_incoming(call_id, peer_jid, call_creator.clone());
    session.audio_format = Some(wire_format);
    session.media = wacore::types::call::CallMedia::from_is_video(has_video);
    // Why this has to survive registration: `CallEntry::peer_video_orientations`.
    // Keyed by the offering device, which for a group offer rides the outer
    // `<call participant>` rather than its group-wrapper `from`.
    session.peer_video_orientation = incoming.video_orientation.map(|orientation| {
        let announcer = incoming
            .participant
            .clone()
            .unwrap_or_else(|| incoming.from.clone());
        (announcer, orientation)
    });
    session.group = group.clone();
    if is_group {
        session.transition_to(CallPhase::Connecting);
    }
    // Register BEFORE any invitation response or the decrypt await. A peer <terminate> can now reap this generation during
    // setup, instead of falling through terminate_call as an unknown call and letting us accept
    // a call that has already ended.
    let mut registration = if let Some(generation) = group_generation {
        let _answer_transition = host.lock_answer_transition(call_id).await;
        // Claim once under the same lane as teardown/replacement, before any response is sent.
        if registry.ringing_group_generation(call_id, call_creator) != Some(generation) {
            return Err(CallError::CallEndedDuringSetup);
        }
        group = registry
            .group_state_if_current(call_id, generation)
            .and_then(|state| state.snapshot().cloned());
        if group
            .as_ref()
            .is_some_and(|group| (group.media == "video") != *offered_video)
        {
            return Err(CallError::Response(
                "group offer signaling and roster media modes differ".to_string(),
            ));
        }
        // The transition lane may have waited while a relay arrived. A now-known context
        // follows normal prepare-before-accept ordering instead of the relay-trigger path.
        needs_group_relay = incoming.media().is_none()
            && group
                .as_ref()
                .and_then(|group| group.relay.as_ref())
                .is_none();
        if !registry.promote_ringing_group_if_current(session, generation) {
            return Err(CallError::CallEndedDuringSetup);
        }
        RegisteredCall::from_existing_host(&*host, call_id, generation)?
    } else {
        RegisteredCall::new_inner(&*host, session, false).await
    };
    let mut teardown = AnswerTeardown::for_host(&host, &registration);
    teardown.local_only_on_cancel = local_only_on_cancel;
    #[cfg(test)]
    {
        teardown.cleanup_completed = cleanup_completed;
    }
    let preaccept_id = host.generate_request_id();
    let accept_id = host.generate_request_id();
    let (preaccept, accept) = build_answer_signaling(
        incoming,
        wire_format,
        wacore::types::call::CallMedia::from_is_video(has_video),
        if is_group {
            wacore::types::call::AnswerScope::Group
        } else {
            wacore::types::call::AnswerScope::Direct
        },
        &preaccept_id,
        &accept_id,
    )?;
    // Transfer removal ownership to the generation-aware teardown before the first ambiguous
    // write. RegisteredCall::drop must not reap the generation before teardown can claim it.
    teardown.arm();
    registration.disarm();
    // Keep every post-answer error on the awaited cleanup path. Only dropping this future
    // may select local-only cancellation; a timeout or invalid relay is still a setup failure.
    let result = async {
        let (preaccept, accept) = if needs_group_relay {
            // An invitation with no relay must answer first to trigger the relay allocation. Use
            // the selected media answer once, rather than sending a second pair after the wait.
            send_answer_node(&*host, &registration, &mut teardown, preaccept).await?;
            send_answer_node(&*host, &registration, &mut teardown, accept).await?;
            group = Some(
                match wacore::runtime::timeout(
                    &*host.runtime(),
                    OFFER_ACK_RELAY_TIMEOUT,
                    wait_for_group_relay(&registry, call_id, registration.generation),
                )
                .await
                {
                    Ok(result) => result?,
                    Err(_) => return Err(CallError::ResponseTimeout),
                },
            );
            if group
                .as_ref()
                .is_some_and(|group| (group.media == "video") != *offered_video)
            {
                return Err(CallError::Response(
                    "group offer signaling and roster media modes differ".to_string(),
                ));
            }
            (None, None)
        } else {
            (Some(preaccept), Some(accept))
        };
        let (spec, built_call_id) = send_preaccept_then_prepare(
            &*host,
            &registration,
            &mut teardown,
            preaccept,
            build_accept_spec(
                &*host,
                incoming,
                has_video,
                audio_config,
                group,
                registration.generation,
            ),
        )
        .await?;
        debug_assert_eq!(built_call_id, registration.call_id);
        // The decrypt above may await on the network (prekey fetch). If the connection dropped
        // meanwhile, cleanup_connection_state reaped the pending registration. Preserve the
        // connection-specific error before checking the generation.
        if !host.is_connected() {
            return Err(CallError::Connect(ERR_DISCONNECTED_DURING_SETUP.into()));
        }
        registration.ensure_current()?;
        // Final acceptance waits until media setup succeeded and the registered generation is still
        // current; only then may the caller apply the participant keys and enter the call.
        if let Some(accept) = accept {
            send_answer_node(&*host, &registration, &mut teardown, accept).await?;
        }
        open_registered_media_host(
            host.clone(),
            &registration,
            spec,
            audio,
            video,
            // Incoming group epoch is applied through the roster replay, not here.
            None,
            engine_switch,
        )
        .await
    }
    .await;
    let mut handle = match result {
        Ok(handle) => {
            teardown.disarm();
            registration.disarm();
            handle
        }
        Err(error) => {
            teardown.terminate(&*host).await;
            return Err(error);
        }
    };
    handle.voice_chat = incoming.is_lightweight;
    Ok(handle)
}

/// Build the neutral [`MediaSessionSpec`] from the offer: decrypt the callKey over the Signal
/// session, then assemble the incoming-call spec from the parsed relay. No network I/O beyond
/// the Signal session the decrypt needs. `self_lid` comes back so the caller can mark the
/// session's participant identity without an engine.
async fn build_accept_spec(
    client: &dyn DirectCallHost,
    incoming: &IncomingCall,
    enable_video: bool,
    audio: wacore::voip_control::MediaAudioSpec,
    group: Option<GroupCallUpdate>,
    generation: u64,
) -> Result<(wacore::voip_control::MediaSessionSpec, String), CallError> {
    let CallAction::Offer {
        call_id,
        call_creator,
        ..
    } = &incoming.action
    else {
        return Err(CallError::NotAnOffer);
    };
    if call_id.is_empty() {
        return Err(CallError::EmptyCallId);
    }

    // Our own device LID: used both to pick the callKey enc for THIS device (a multi-device
    // offer lists one per `<destination><to jid>`) and as the send-side SRTP participant id.
    let own_lid = client.own_lid().ok_or(CallError::Media("no own LID"))?;
    let key = wacore::voip_control::MediaSessionKey::builder()
        .call_id(call_id.clone())
        .generation(generation)
        .build();
    if let Some(group) = group.as_ref()
        && let Some(relay) = group.relay.as_ref()
    {
        let self_lid = own_lid.to_string();
        let mut spec = wacore::voip_control::MediaSessionSpec::for_group(
            CallDirection::Incoming,
            key,
            &self_lid,
            &call_creator.to_string(),
            relay,
        )
        .map_err(|error| CallError::Setup(error.to_string()))?;
        spec.audio = audio;
        spec.enable_video = enable_video;
        spec.group = Some(
            crate::voip_control::MediaGroupSpec::builder()
                .call_creator(call_creator.clone())
                .self_jid(own_lid)
                .initial_update(group.clone())
                .build(),
        );
        return Ok((spec, call_id.clone()));
    }

    build_direct_spec(client, incoming, enable_video, audio, generation).await
}

/// Builder returned by [`Voip::call`](crate::Voip::call). Mirrors [`AcceptCall`]:
/// holds the peer until [`audio`](Self::audio) consumes it into a [`ReadyOutgoingCall`]; only the
/// ready builder can [`start`](ReadyOutgoingCall::start), which generates the callKey, encrypts it
/// per peer device, sends the `<offer>`, and registers the call. Borrows the client so it can't
/// outlive it.
///
/// ```compile_fail,E0599
/// # fn no_audio<'a>(builder: whatsapp_rust::voip::OutgoingCall<'a>) {
/// let _future = builder.start();
/// # }
/// ```
pub struct OutgoingCall<'a> {
    pub(crate) client: &'a Client,
    pub(crate) peer: &'a Jid,
    video: Option<VideoEndpoints>,
}

/// [`OutgoingCall`] after [`audio`](OutgoingCall::audio) supplied the endpoints.
pub struct ReadyOutgoingCall<'a> {
    pub(crate) client: &'a Client,
    pub(crate) peer: &'a Jid,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
}

impl<'a> OutgoingCall<'a> {
    pub(crate) fn new(client: &'a Client, peer: &'a Jid) -> Self {
        Self {
            client,
            peer,
            video: None,
        }
    }

    fn into_ready(self, audio: AudioEndpoints) -> ReadyOutgoingCall<'a> {
        ReadyOutgoingCall {
            client: self.client,
            peer: self.peer,
            audio,
            video: self.video,
        }
    }

    impl_audio_transition_methods!(ReadyOutgoingCall<'a>);
    impl_video_method!();
}

impl<'a> ReadyOutgoingCall<'a> {
    impl_video_method!();

    /// Generate the callKey, encrypt it per peer device, send the `<offer>`, register the outgoing
    /// call, and return a dormant [`CallHandle`]. The initiator's relay is NOT in the offer; it
    /// arrives in the server's `<ack type=offer>` reply, so the media engine attaches later via
    /// `attach_outgoing_relay`. Everything here (device resolution, encrypt, offer build + send) is
    /// offline testable; the relay attach + media connect need a real server.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.voip.call_start",
            level = "debug",
            skip_all,
            fields(peer = %self.peer.observe()),
            err(Debug)
        )
    )]
    pub async fn start(mut self) -> Result<CallHandle, CallError> {
        let audio = self.audio;
        let host = self.client.direct_host()?;
        let mut handle = start_direct_outgoing(host, self.peer, audio, self.video.take()).await?;
        handle.client = client_weak(self.client);
        Ok(handle)
    }
}

/// Builder for a native ad-hoc call with at least two remote users, or a group-bound call with at
/// least one. [`audio`](Self::audio) consumes it into a [`ReadyOutgoingGroupCall`]; only the ready
/// builder can [`start`](ReadyOutgoingGroupCall::start).
///
/// ```compile_fail,E0599
/// # fn no_audio<'a>(builder: whatsapp_rust::voip::OutgoingGroupCall<'a>) {
/// let _future = builder.start();
/// # }
/// ```
pub struct OutgoingGroupCall<'a> {
    client: &'a Client,
    targets: &'a [Jid],
    group_jid: Option<Jid>,
    exclude_local_user: bool,
    video: Option<VideoEndpoints>,
}

/// [`OutgoingGroupCall`] after [`audio`](OutgoingGroupCall::audio) supplied the endpoints.
pub struct ReadyOutgoingGroupCall<'a> {
    client: &'a Client,
    targets: &'a [Jid],
    group_jid: Option<Jid>,
    exclude_local_user: bool,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
}

impl<'a> OutgoingGroupCall<'a> {
    pub(crate) fn new(client: &'a Client, targets: &'a [Jid]) -> Self {
        Self {
            client,
            targets,
            group_jid: None,
            exclude_local_user: false,
            video: None,
        }
    }

    /// Bind the call to an existing WhatsApp group.
    pub fn group(mut self, group_jid: Jid) -> Self {
        self.group_jid = Some(group_jid);
        self
    }

    fn into_ready(self, audio: AudioEndpoints) -> ReadyOutgoingGroupCall<'a> {
        ReadyOutgoingGroupCall {
            client: self.client,
            targets: self.targets,
            group_jid: self.group_jid,
            exclude_local_user: self.exclude_local_user,
            audio,
            video: self.video,
        }
    }

    impl_audio_transition_methods!(ReadyOutgoingGroupCall<'a>);
    impl_video_method!();
}

impl<'a> ReadyOutgoingGroupCall<'a> {
    /// Bind the call to an existing WhatsApp group.
    pub fn group(mut self, group_jid: Jid) -> Self {
        self.group_jid = Some(group_jid);
        self
    }

    impl_video_method!();

    /// Resolve all selected users/devices, send one call-scoped offer, wait for the authoritative
    /// relay snapshot, install a requested shared epoch, and start the group media driver.
    pub async fn start(mut self) -> Result<CallHandle, CallError> {
        let audio = self.audio;
        let mut handle = start_group_call(
            self.client.direct_host()?,
            self.targets,
            self.group_jid.take(),
            self.exclude_local_user,
            None,
            audio,
            self.video.take(),
        )
        .await?;
        handle.client = client_weak(self.client);
        Ok(handle)
    }
}

/// Place an ad-hoc call over a group-capable host (`group_jid: None`), or a group-bound one.
pub(super) async fn call_group_direct(
    host: Arc<dyn DirectCallHost>,
    targets: &[Jid],
    group_jid: Option<Jid>,
    audio: super::direct::DirectAudio,
    video: Option<super::direct::DirectVideo>,
) -> Result<CallHandle, CallError> {
    start_group_call(
        host,
        targets,
        group_jid,
        false,
        None,
        audio.into(),
        video.map(Into::into),
    )
    .await
}

/// Ring the current remote roster of a WhatsApp group over a group-capable host.
pub(super) async fn call_group_by_id_direct(
    host: Arc<dyn DirectCallHost>,
    group_jid: &Jid,
    audio: super::direct::DirectAudio,
    video: Option<super::direct::DirectVideo>,
) -> Result<CallHandle, CallError> {
    start_group_bound_call(host, group_jid, audio.into(), video.map(Into::into)).await
}

pub(super) async fn call_voice_chat_direct(
    host: Arc<dyn DirectCallHost>,
    group_jid: &Jid,
    targets: Option<&[Jid]>,
    audio: super::direct::DirectAudio,
) -> Result<CallHandle, CallError> {
    let epoch = host.call_state().epoch();
    let group = group_jid.to_non_ad();
    let hash = if targets.is_none() {
        Some(voice_chat_phash(&*host, &group).await?)
    } else {
        None
    };
    host.call_state().ensure_epoch(epoch)?;
    let mode = hash
        .as_deref()
        .map_or(VoiceChatOffer::Targets, VoiceChatOffer::Group);
    start_group_call(
        host,
        targets.unwrap_or_default(),
        Some(group),
        false,
        Some(mode),
        audio.into(),
        None,
    )
    .await
}

// WAWebVoipVoiceChatUtils includes self and refuses to hash a partial roster.
async fn voice_chat_phash(host: &dyn DirectCallHost, group: &Jid) -> Result<String, CallError> {
    if group.server != Server::Group || group.user.is_empty() {
        return Err(CallError::Setup("invalid voice chat group".into()));
    }
    let own = host
        .own_lid()
        .ok_or(CallError::Media("no own LID"))?
        .to_non_ad();
    let members = host
        .as_group_host()
        .ok_or(CallError::Media("group host required"))?
        .group_participants(group)
        .await?;
    if members.is_empty() || own.server != Server::Lid || own.user.is_empty() {
        return Err(CallError::NoDevices);
    }
    let own_pn = host.own_pn().map(|jid| jid.to_non_ad());
    let mut lids = vec![own];
    for member in members {
        let bare = member.to_non_ad();
        let lid = match bare.server {
            Server::Lid => bare,
            Server::Pn if Some(&bare) == own_pn.as_ref() => {
                continue;
            }
            Server::Pn => host.resolve_peer(&bare).await?.to_non_ad(),
            _ => return Err(CallError::NoDevices),
        };
        if lid.server != Server::Lid || lid.user.is_empty() {
            return Err(CallError::NoDevices);
        }
        lids.push(lid);
    }
    if lids.iter().all(|lid| *lid == lids[0]) {
        return Err(CallError::NoDevices);
    }
    Ok(compute_voice_chat_phash(&lids))
}

pub(super) async fn send_lobby_request(
    host: &dyn DirectCallHost,
    call_id: &str,
    call_creator: &Jid,
    query: bool,
) -> Result<Option<GroupCallUpdate>, CallError> {
    if !is_group_call_user(call_creator) || call_id.contains(['@', ':']) {
        return Err(CallError::Setup("invalid lobby identity".into()));
    }
    let epoch = host.call_state().epoch();
    let request_id = host.generate_request_id();
    let request = build_lobby(call_id, call_creator, query, &request_id)
        .map_err(|error| CallError::Response(error.to_string()))?;
    let response = host.watch_ack(&request_id)?;
    host.call_state().ensure_epoch(epoch)?;
    host.send_node(request).await?;
    let response =
        match wacore::runtime::timeout(&*host.runtime(), OFFER_ACK_RELAY_TIMEOUT, response).await {
            Ok(response) => response?,
            Err(_) => return Err(CallError::ResponseTimeout),
        };
    host.call_state().ensure_epoch(epoch)?;
    parse_lobby_ack(&response.as_node_ref(), &request_id, call_id, call_creator)
        .map_err(|error| CallError::Response(error.to_string()))
}

pub(super) async fn join_voice_chat_direct(
    host: Arc<dyn DirectCallHost>,
    call_id: &str,
    call_creator: &Jid,
    group: Option<&Jid>,
    audio: super::direct::DirectAudio,
) -> Result<CallHandle, CallError> {
    let snapshot = send_lobby_request(&*host, call_id, call_creator, false)
        .await?
        .ok_or_else(|| CallError::Response("lobby ack has no group snapshot".to_string()))?;
    if snapshot.media != "audio"
        || snapshot.group_jid.is_none()
        || group.is_some_and(|expected| snapshot.group_jid.as_ref() != Some(expected))
        || snapshot.participants.is_empty()
    {
        return Err(CallError::Response("expected a group audio lobby".into()));
    }
    let call_target = Jid::new(call_id, Server::Call);
    let mut session = wacore::voip_control::CallSession::new_incoming(
        call_id,
        call_target.clone(),
        call_creator.clone(),
    );
    session.group = Some(snapshot.clone());
    let admission = host
        .call_registry()
        .admit_lobby_join(session)
        .map_err(|_| CallError::CallEndedDuringSetup)?
        .ok_or(CallError::CallEndedDuringSetup)?;
    let mut incoming = IncomingCall::builder()
        .from(call_target)
        .stanza_id(host.generate_request_id())
        .offline(false)
        .is_lightweight(true)
        .action(CallAction::Offer {
            call_id: call_id.to_string(),
            call_creator: call_creator.clone(),
            caller_pn: None,
            caller_country_code: None,
            device_class: None,
            joinable: true,
            is_video: false,
            audio: Vec::new(),
            group_jid: snapshot.group_jid.clone(),
        })
        .group(Box::new(snapshot))
        .build();
    incoming.set_ringing_generation(admission.generation);
    // Balance admission even when negotiation fails or the join future is cancelled.
    let _attempt =
        super::call_ingress::GroupOfferAttempt::new(&host, &incoming, admission.generation);
    start_group_accept(
        host,
        &incoming,
        audio.into(),
        None,
        false,
        #[cfg(test)]
        None,
    )
    .await
}

async fn start_group_bound_call(
    host: Arc<dyn DirectCallHost>,
    group_jid: &Jid,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
) -> Result<CallHandle, CallError> {
    if group_jid.server != Server::Group || group_jid.user.is_empty() {
        return Err(CallError::Setup(
            "group-bound call requires a valid group JID".to_string(),
        ));
    }
    let participants = host
        .as_group_host()
        .ok_or(CallError::Media(
            "group calls need a host implementing GroupCallHost",
        ))?
        .group_participants(group_jid)
        .await?;
    start_group_call(
        host,
        &participants,
        Some(group_jid.to_non_ad()),
        true,
        None,
        audio,
        video,
    )
    .await
}

async fn start_group_call(
    host: Arc<dyn DirectCallHost>,
    targets: &[Jid],
    group_jid: Option<Jid>,
    exclude_local_user: bool,
    voice_chat: Option<VoiceChatOffer<'_>>,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
) -> Result<CallHandle, CallError> {
    if group_jid
        .as_ref()
        .is_some_and(|jid| jid.server != Server::Group || jid.user.is_empty())
    {
        return Err(CallError::Setup(
            "group-bound call requires a valid group JID".to_string(),
        ));
    }
    // The connection this call starts on: roster lookup and device discovery can span a
    // reconnect, and the offer must not reach the wire of a connection it was not built for.
    let epoch = host.call_state().epoch();
    let group = host.as_group_host().ok_or(CallError::Media(
        "group calls need a host implementing GroupCallHost",
    ))?;
    if video
        .as_ref()
        .is_some_and(|video| !video.has_valid_timing())
    {
        return Err(CallError::Media(
            "video RTP timestamp stride must be non-zero",
        ));
    }
    let min_remote = group_call_min_remote_participants(group_jid.is_some());
    let roster_error = || {
        let kind = if group_jid.is_some() {
            "group-bound"
        } else {
            "group"
        };
        CallError::Setup(format!(
            "{kind} call requires {min_remote}..={GROUP_CALL_MAX_REMOTE_PARTICIPANTS} remote users"
        ))
    };
    let own_lid = host.own_lid().ok_or(CallError::Media("no own LID"))?;
    let own_user = own_lid.to_non_ad();
    let own_pn = host.own_pn().map(|jid| jid.to_non_ad());
    let mut candidates = Vec::with_capacity(targets.len());
    for target in targets {
        let target = target.to_non_ad();
        if target == own_user || own_pn.as_ref() == Some(&target) {
            if exclude_local_user {
                continue;
            }
            return Err(CallError::Setup(
                "group call target cannot be the local user".to_string(),
            ));
        }
        candidates.push(target);
    }
    if candidates.len() > GROUP_CALL_MAX_REMOTE_PARTICIPANTS {
        return Err(roster_error());
    }
    let host_ref = &*host;
    let resolved = futures::future::join_all(candidates.into_iter().map(|target| async move {
        match target.server {
            Server::Lid => Some(target),
            _ if is_group_call_user(&target) => host_ref
                .resolve_peer(&target)
                .await
                .ok()
                .map(|jid| jid.to_non_ad()),
            _ => None,
        }
    }))
    .await;
    let mut seen = std::collections::HashSet::new();
    let mut targets = Vec::with_capacity(resolved.len());
    for resolved in resolved {
        let resolved = resolved.ok_or(CallError::NoDevices)?;
        if resolved == own_user {
            if exclude_local_user {
                continue;
            }
            return Err(CallError::Setup(
                "group call target cannot be the local user".to_string(),
            ));
        }
        if !seen.insert(resolved.clone()) {
            return Err(CallError::Setup(
                "group call targets must be unique".to_string(),
            ));
        }
        targets.push(resolved);
        if targets.len() > GROUP_CALL_MAX_REMOTE_PARTICIPANTS {
            return Err(roster_error());
        }
    }
    let whole_group = matches!(voice_chat, Some(VoiceChatOffer::Group(_)));
    if !whole_group && !(min_remote..=GROUP_CALL_MAX_REMOTE_PARTICIPANTS).contains(&targets.len()) {
        return Err(roster_error());
    }

    let devices = if whole_group {
        Vec::new()
    } else {
        group.user_devices(&targets).await?
    };
    let mut participants = Vec::with_capacity(targets.len() + 1);
    let self_device = GroupCallDevice::new(own_lid.clone()).with_capability(
        1,
        offer_capability(
            wacore::types::call::CallMedia::from_is_video(video.is_some()),
            audio.config().format,
        ),
    );
    participants.push(GroupCallParticipant::new(own_user, vec![self_device]));
    for target in &targets {
        let target_devices = devices
            .iter()
            .filter(|device| device.to_non_ad() == *target)
            .cloned()
            .collect::<Vec<_>>();
        if target_devices.is_empty() {
            return Err(CallError::NoDevices);
        }
        participants.push(GroupCallParticipant::new(
            target.clone(),
            target_devices
                .into_iter()
                .map(GroupCallDevice::new)
                .collect(),
        ));
    }

    let call_id = gen_call_id();
    let request_id = host.generate_request_id();
    let params = InitialGroupOfferParams {
        call_id: &call_id,
        id: &request_id,
        call_creator: &own_lid,
        group_jid: group_jid.as_ref(),
        participants: &participants,
        audio_rate: audio.config().format.signaling_rate,
        video: video.is_some(),
    };
    let is_voice_chat = voice_chat.is_some();
    let offer = match voice_chat {
        Some(mode) => build_voice_chat_offer(&params, mode),
        None => build_initial_group_offer(&params),
    }
    .map_err(|error| CallError::Response(error.to_string()))?;
    // Registered before the send so a fast server reply cannot land unobserved; dropping the
    // future unregisters it.
    let response = host.watch_ack(&request_id)?;
    let mut session = wacore::voip_control::CallSession::new_outgoing(
        &call_id,
        Jid::new(&call_id, Server::Call),
        own_lid.clone(),
    );
    session.audio_format = Some(audio.config().format);
    session.media = wacore::types::call::CallMedia::from_is_video(video.is_some());
    let _ = session.transition_to(CallPhase::Calling);
    // Register before the offer reaches the wire. A creator-authenticated group update can
    // overtake the ACK on the independent call-stanza path, and must have a generation where
    // its roster and first epoch can be retained.
    let mut registration = RegisteredCall::new_inner(&*host, session, true).await;
    // A reconnect since startup began: dropping `registration` removes the local entry and the
    // ack waiter, and nothing (offer or terminate) goes on the new connection's wire.
    host.call_state().ensure_epoch(epoch)?;
    // Sending is delivery-ambiguous: cancellation can drop this future after the server has
    // accepted the bytes but before send_node returns. Arm cleanup before crossing that await.
    let mut teardown = GroupOfferTeardown::new(&host, &mut registration);
    host.send_node(offer).await?;
    let response =
        match wacore::runtime::timeout(&*host.runtime(), OFFER_ACK_RELAY_TIMEOUT, response).await {
            Ok(response) => response?,
            Err(_) => return Err(CallError::ResponseTimeout),
        };
    let mut ack_update = parse_initial_group_call_ack(&response.as_node_ref())
        .map_err(|error| CallError::Response(error.to_string()))?
        .ok_or_else(|| CallError::Response("group offer ack has no group snapshot".to_string()))?;
    if ack_update.call_id != call_id || ack_update.call_creator != own_lid {
        return Err(CallError::Response(
            "group offer ack identity mismatch".to_string(),
        ));
    }
    if is_voice_chat {
        if ack_update.group_jid.is_some() && ack_update.group_jid != group_jid {
            return Err(CallError::Response("voice chat group mismatch".into()));
        }
        ack_update.group_jid = group_jid;
    }
    ensure_group_offer_media(&ack_update, video.is_some())?;
    let registry = host.call_registry();
    let transition_lock = registry
        .group_transition_lock(&call_id, registration.generation)
        .ok_or(CallError::CallEndedDuringSetup)?;
    let transition_guard = transition_lock.lock().await;
    registration.ensure_current()?;
    // The ack carries the roster the service accepted and not yet the update-plane integers,
    // so it is admitted as the initial partial snapshot a call may hold. Waiting for the first
    // `group_update` instead would stall an accepted call before its relay is set up.
    let applied =
        registry.apply_initial_offer_ack_if_current(ack_update.clone(), registration.generation);
    if !matches!(
        applied,
        wacore::voip_control::group::GroupStateApply::Applied
            | wacore::voip_control::group::GroupStateApply::Stale
    ) {
        return Err(CallError::Response(
            "group offer ack snapshot was rejected".to_string(),
        ));
    }
    let update = registry
        .group_state_if_current(&call_id, registration.generation)
        .and_then(|state| state.snapshot().cloned())
        .ok_or(CallError::CallEndedDuringSetup)?;
    ensure_group_offer_media(&update, video.is_some())?;
    if !registry.transition_if_current(&call_id, registration.generation, CallPhase::Connecting) {
        return Err(CallError::CallEndedDuringSetup);
    }
    let relay = update
        .relay
        .as_ref()
        .or(ack_update.relay.as_ref())
        .ok_or(CallError::Media("group offer ack has no relay"))?;
    let key = wacore::voip_control::MediaSessionKey::builder()
        .call_id(call_id.clone())
        .generation(registration.generation)
        .build();
    let mut spec = wacore::voip_control::MediaSessionSpec::for_group(
        CallDirection::Outgoing,
        key,
        &own_lid.to_string(),
        &own_lid.to_string(),
        relay,
    )
    .map_err(|error| CallError::Setup(error.to_string()))?;
    spec.group = Some(
        crate::voip_control::MediaGroupSpec::builder()
            .call_creator(own_lid.clone())
            .self_jid(own_lid.clone())
            .initial_update(update.clone())
            .build(),
    );
    // A newer pre-ACK update may have overtaken this ACK without requesting its own rekey.
    // Honor the ACK request unless the serialized signaling handler retained an equal/newer
    // epoch; fan out against the current roster so newly arrived participants receive it too.
    let retained_epoch =
        registry.pending_group_epoch_transaction_if_current(&call_id, registration.generation);
    // Claimed like the update path's fan-out: a same-transaction `group_update` that repeats the
    // request must not publish a second key for a transaction this startup already keyed.
    let group_epoch = if let Some(rekey_update) = claim_group_offer_rekey(
        &registry,
        &call_id,
        registration.generation,
        &ack_update,
        &update,
        retained_epoch,
    ) {
        // Keyed to the generation this startup owns, so a removed or replaced call fails before
        // anything is sent.
        let fanout = fanout_group_epoch_for_generation_host(
            host.clone(),
            rekey_update,
            Some(registration.generation),
        )
        .await?;
        Some(
            fanout
                .commit(|epoch| Ok(epoch.to_vec()))
                .map(|epoch| (rekey_update.transaction_id, epoch))?,
        )
    } else {
        None
    };
    drop(transition_guard);

    if !host.is_connected() {
        return Err(CallError::Connect(ERR_DISCONNECTED_DURING_SETUP.into()));
    }
    let mut handle = open_registered_media_host(
        host.clone(),
        &registration,
        spec,
        audio,
        video,
        group_epoch,
        None,
    )
    .await?;
    registration.disarm();
    teardown.disarm();
    handle.voice_chat = is_voice_chat;
    Ok(handle)
}

/// Builder for a call to the current remote roster of an existing WhatsApp group.
/// [`audio`](Self::audio) consumes it into a [`ReadyGroupBoundCall`]; only the ready builder can
/// [`start`](ReadyGroupBoundCall::start).
///
/// ```compile_fail,E0599
/// # fn no_audio<'a>(builder: whatsapp_rust::voip::GroupBoundCall<'a>) {
/// let _future = builder.start();
/// # }
/// ```
pub struct GroupBoundCall<'a> {
    client: &'a Client,
    group_jid: &'a Jid,
    video: Option<VideoEndpoints>,
}

/// [`GroupBoundCall`] after [`audio`](GroupBoundCall::audio) supplied the endpoints.
pub struct ReadyGroupBoundCall<'a> {
    client: &'a Client,
    group_jid: &'a Jid,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
}

impl<'a> GroupBoundCall<'a> {
    pub(crate) fn new(client: &'a Client, group_jid: &'a Jid) -> Self {
        Self {
            client,
            group_jid,
            video: None,
        }
    }

    fn into_ready(self, audio: AudioEndpoints) -> ReadyGroupBoundCall<'a> {
        ReadyGroupBoundCall {
            client: self.client,
            group_jid: self.group_jid,
            audio,
            video: self.video,
        }
    }

    impl_audio_transition_methods!(ReadyGroupBoundCall<'a>);
    impl_video_method!();
}

impl<'a> ReadyGroupBoundCall<'a> {
    impl_video_method!();

    /// Resolve the current group roster, exclude this account, and place one group-bound call.
    pub async fn start(mut self) -> Result<CallHandle, CallError> {
        let audio = self.audio;
        let mut handle = start_group_bound_call(
            self.client.direct_host()?,
            self.group_jid,
            audio,
            self.video.take(),
        )
        .await?;
        handle.client = client_weak(self.client);
        Ok(handle)
    }
}

/// Builder for joining reusable call-link group media.
///
/// A pending admission keeps its captured heartbeat alive while `start()` waits. Once an
/// authoritative group snapshot with relay material arrives, the same registered generation is
/// promoted into the media driver without losing roster or key updates received in the meantime.
/// [`audio`](Self::audio) consumes it into a [`ReadyCallLinkCall`]; only the ready builder can
/// [`start`](ReadyCallLinkCall::start).
///
/// ```compile_fail,E0599
/// # fn no_audio<'a>(builder: whatsapp_rust::voip::CallLinkCall<'a>) {
/// let _future = builder.start();
/// # }
/// ```
pub struct CallLinkCall<'a> {
    client: &'a Client,
    token_or_url: &'a str,
    media: CallLinkMedia,
    video: Option<VideoEndpoints>,
}

/// [`CallLinkCall`] after [`audio`](CallLinkCall::audio) supplied the endpoints.
pub struct ReadyCallLinkCall<'a> {
    client: &'a Client,
    token_or_url: &'a str,
    media: CallLinkMedia,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
}

impl<'a> CallLinkCall<'a> {
    pub(crate) fn new(client: &'a Client, token_or_url: &'a str, media: CallLinkMedia) -> Self {
        Self {
            client,
            token_or_url,
            media,
            video: None,
        }
    }

    fn into_ready(self, audio: AudioEndpoints) -> ReadyCallLinkCall<'a> {
        ReadyCallLinkCall {
            client: self.client,
            token_or_url: self.token_or_url,
            media: self.media,
            audio,
            video: self.video,
        }
    }

    impl_audio_transition_methods!(ReadyCallLinkCall<'a>);
    impl_video_method!();
}

impl<'a> ReadyCallLinkCall<'a> {
    impl_video_method!();

    /// Join, wait for admission when required, and attach the shared relay media engine.
    pub async fn start(mut self) -> Result<CallHandle, CallError> {
        let audio = self.audio;
        let mut handle = start_call_link(
            self.client.direct_host()?,
            self.token_or_url,
            self.media,
            audio,
            self.video.take(),
        )
        .await?;
        handle.client = client_weak(self.client);
        Ok(handle)
    }
}

pub(super) async fn call_link_direct(
    host: Arc<dyn DirectCallHost>,
    token_or_url: &str,
    media: CallLinkMedia,
    audio: super::direct::DirectAudio,
    video: Option<super::direct::DirectVideo>,
) -> Result<CallHandle, CallError> {
    start_call_link(
        host,
        token_or_url,
        media,
        audio.into(),
        video.map(Into::into),
    )
    .await
}

async fn start_call_link(
    host: Arc<dyn DirectCallHost>,
    token_or_url: &str,
    media: CallLinkMedia,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
) -> Result<CallHandle, CallError> {
    if audio.signaling_rate() != 16_000 {
        return Err(CallError::AudioFormatNotOffered(audio.signaling_rate()));
    }
    if video
        .as_ref()
        .is_some_and(|video| !video.has_valid_timing())
    {
        return Err(CallError::Media(
            "video RTP timestamp stride must be non-zero",
        ));
    }
    match (media, video.is_some()) {
        (CallLinkMedia::Video, false) => {
            return Err(CallError::Media(
                "video call link requires video source and sink",
            ));
        }
        (CallLinkMedia::Audio, true) => {
            return Err(CallError::Media(
                "audio call link cannot attach video endpoints",
            ));
        }
        _ => {}
    }

    let join_registration =
        super::call_link::join_registration(&host, token_or_url, media, audio.config().format)
            .await?;
    let join = join_registration.join;
    let generation = join_registration.generation;
    let registry = host.call_registry();
    let mut registration = RegisteredCall::from_existing_host(&*host, &join.call_id, generation)?;
    // Transfer cleanup ownership before admission can race with cancellation. The teardown
    // atomically inspects the claimed generation's phase: a waiting-room cancellation is local,
    // while an already admitted endpoint must also receive a terminal stanza.
    let mut teardown = GroupOfferTeardown::new_call_link(&host, &mut registration);
    let own_lid = host.own_lid().ok_or(CallError::Media("no own LID"))?;

    let update = loop {
        let listener = registry
            .listen_group_update(&join.call_id, generation)
            .ok_or(CallError::Media("call-link ended before admission"))?;
        // Phase first: an admission that commits between the two reads then shows up in the
        // snapshot as well, so a `Connecting` phase never pairs with the waiting-room roster.
        let phase = registry.phase_if_current(&join.call_id, generation);
        if let Some(update) = registry
            .group_state_if_current(&join.call_id, generation)
            .and_then(|state| state.snapshot().cloned())
        {
            ensure_call_link_admitted_snapshot(&update, &join.call_creator, media)?;
            // A relay-bearing update can reach a join still in the waiting room; media opens only
            // once admission moves it on (which notifies this listener again).
            if update.relay.is_some() && phase != Some(CallPhase::WaitingRoom) {
                break update;
            }
            // Alone in the call (we opened the link first): the service allocates the relay only
            // once someone else connects, so wait for them like WA Web's "Waiting for others"
            // instead of timing the relay out. The listener wakes on that roster or on the end.
            // Self is matched by user and namespace, under either of our identities: a PN user
            // part equal to some LID user part is someone else.
            let own_pn = host.own_pn().map(|pn| pn.to_non_ad());
            let own_lid_user = own_lid.to_non_ad();
            let alone = !update.participants.iter().any(|participant| {
                let user = participant.jid.to_non_ad();
                participant.is_connected()
                    && user != own_lid_user
                    && own_pn.as_ref().is_none_or(|own_pn| user != *own_pn)
            });
            if phase == Some(CallPhase::Connecting) && !alone {
                let update = match wacore::runtime::timeout(
                    &*host.runtime(),
                    OFFER_ACK_RELAY_TIMEOUT,
                    wait_for_group_relay(&registry, &join.call_id, generation),
                )
                .await
                {
                    Ok(result) => result?,
                    Err(_) => return Err(CallError::ResponseTimeout),
                };
                ensure_call_link_admitted_snapshot(&update, &join.call_creator, media)?;
                break update;
            }
        }
        listener.await;
    };
    let relay = update
        .relay
        .as_ref()
        .ok_or(CallError::Media("call-link group snapshot has no relay"))?;
    let key = wacore::voip_control::MediaSessionKey::builder()
        .call_id(join.call_id.clone())
        .generation(generation)
        .build();
    let mut spec = wacore::voip_control::MediaSessionSpec::for_group(
        CallDirection::Outgoing,
        key,
        &own_lid.to_string(),
        &join.call_creator.to_string(),
        relay,
    )
    .map_err(|error| CallError::Setup(error.to_string()))?;
    spec.group = Some(
        crate::voip_control::MediaGroupSpec::builder()
            .call_creator(join.call_creator.clone())
            .self_jid(own_lid)
            .initial_update(update.clone())
            .build(),
    );

    if !host.is_connected() {
        return Err(CallError::Connect(ERR_DISCONNECTED_DURING_SETUP.into()));
    }
    let handle =
        open_registered_media_host(host.clone(), &registration, spec, audio, video, None, None)
            .await?;
    registration.disarm();
    teardown.disarm();
    Ok(handle)
}

/// The video source/sink pair a builder's `.video()` provided.
#[derive(Clone)]
struct VideoEndpoints {
    source: Arc<dyn VideoSource>,
    sink: Arc<dyn VideoSink>,
}

impl VideoEndpoints {
    fn new<S: VideoSource, K: VideoSink>(source: S, sink: K) -> Self {
        Self {
            source: Arc::new(source),
            sink: Arc::new(sink),
        }
    }

    fn has_valid_timing(&self) -> bool {
        self.source.rtp_timestamp_stride() != 0
    }
}

/// Drop hosted (Cloud-API) companions from the offer's device set: the client never establishes
/// Signal sessions for them, so a callKey `<enc>` to one would fail or emit an unusable `<to>`.
pub(super) fn drop_hosted_devices(mut devices: Vec<Jid>) -> Vec<Jid> {
    devices.retain(|d| !d.is_hosted());
    devices
}

/// Keep only the devices whose encrypt stays a plain `msg` (not pkmsg), given `would_pkmsg` flags
/// parallel to `devices`. Used for a companion with no ADV account, whose pkmsg
/// `<enc>` requires an attached `<device-identity>`. Explicit primary policies may omit it. Errors `MissingDeviceIdentity` when every device would be pkmsg (nothing
/// left to offer), rather than letting an unvalidatable pkmsg out or failing the whole call silently.
pub(super) fn keep_non_pkmsg_devices(
    devices: Vec<Jid>,
    would_pkmsg: &[bool],
) -> Result<Vec<Jid>, CallError> {
    debug_assert_eq!(devices.len(), would_pkmsg.len());
    let kept: Vec<Jid> = devices
        .into_iter()
        .zip(would_pkmsg)
        .filter_map(|(d, &pkmsg)| (!pkmsg).then_some(d))
        .collect();
    if kept.is_empty() {
        return Err(CallError::MissingDeviceIdentity);
    }
    Ok(kept)
}

pub(crate) use wacore::voip_control::signaling_plan::offer_capability;
use wacore::voip_control::signaling_plan::{NegotiatedAudioPlan, peer_selected_codec_from_offer};

fn negotiated_audio_plan(
    configured: AudioFormat,
    encoded_endpoint: bool,
    selected: Option<AudioCodec>,
) -> Result<NegotiatedAudioPlan, CallError> {
    wacore::voip_control::signaling_plan::negotiated_audio_plan(
        configured,
        encoded_endpoint,
        selected,
    )
    .map_err(|error| match error {
        wacore::voip_control::signaling_plan::AudioPlanError::EncodedAudioCodecNotNegotiated {
            configured,
            selected,
        } => CallError::EncodedAudioCodecNotNegotiated {
            configured,
            selected,
        },
        _ => CallError::Media("unsupported audio negotiation plan"),
    })
}

fn ensure_group_offer_media(
    update: &GroupCallUpdate,
    requested_video: bool,
) -> Result<(), CallError> {
    let requested = if requested_video { "video" } else { "audio" };
    if update.media == requested {
        Ok(())
    } else {
        Err(CallError::Response(
            "group offer ack changed the requested media mode".to_string(),
        ))
    }
}

/// The roster a group call's startup keys for its offer ack's rekey request, claimed for this
/// generation. A roster with a connected device still missing its PID is not keyed here: the
/// fan-out would skip that device and the claim would retire the request. It is parked instead,
/// and the update that completes the PIDs answers it.
fn claim_group_offer_rekey<'a>(
    registry: &wacore::voip_control::registry::CallRegistry,
    call_id: &str,
    generation: u64,
    ack_update: &GroupCallUpdate,
    current_update: &'a GroupCallUpdate,
    retained_epoch: Option<u32>,
) -> Option<&'a GroupCallUpdate> {
    let rekey_update = group_offer_epoch_update(ack_update, current_update, retained_epoch)?;
    if !rekey_update.connected_pids_complete() {
        registry.defer_group_rekey_if_current(call_id, generation, rekey_update.transaction_id);
        return None;
    }
    registry
        .claim_group_rekey_if_current(call_id, generation, rekey_update.transaction_id)
        .then_some(rekey_update)
}

fn group_offer_epoch_update<'a>(
    ack_update: &GroupCallUpdate,
    current_update: &'a GroupCallUpdate,
    retained_epoch: Option<u32>,
) -> Option<&'a GroupCallUpdate> {
    if !ack_update.rekey_requested {
        return None;
    }
    // A transaction-zero roster is the ack's partial one: no roster transaction has been
    // ordered, so there is no valid key transaction to fan out under — `build_group_enc_rekey`
    // refuses zero and an accepted ack would abort its own call setup. The request is parked
    // on the call at admission instead and taken from there by the first fresh ordered roster
    // on the update path (`take_group_rekey_request_if_current`), whether or not that update
    // repeats the flag.
    if current_update.transaction_id == 0 {
        return None;
    }
    // The retained-equal/newer suppression answers the ordering question against the
    // transaction that carries the request: the ack's own when it states one, and the overtaking
    // roster's when the ack's transaction is zero — an ordered roster that arrived first makes
    // the ack stale, so nothing parks its request and this comparison is all that answers it;
    // comparing against zero would suppress every fan-out while a retained older epoch sits
    // beside the newer roster.
    let requested = if ack_update.transaction_id == 0 {
        current_update.transaction_id
    } else {
        ack_update.transaction_id
    };
    retained_epoch
        .is_none_or(|transaction| transaction < requested)
        .then_some(current_update)
}

fn ensure_call_link_admitted_media(
    update: &GroupCallUpdate,
    requested: CallLinkMedia,
) -> Result<(), CallError> {
    if update.media == requested.as_str() {
        Ok(())
    } else {
        Err(CallError::Response(
            "call-link admitted snapshot changed the requested media mode".to_string(),
        ))
    }
}

fn ensure_call_link_admitted_snapshot(
    update: &GroupCallUpdate,
    expected_creator: &Jid,
    requested: CallLinkMedia,
) -> Result<(), CallError> {
    if update.call_creator != *expected_creator {
        return Err(CallError::Response(
            "call-link admitted snapshot changed call identity".to_string(),
        ));
    }
    ensure_call_link_admitted_media(update, requested)
}

fn build_answer_signaling(
    incoming: &IncomingCall,
    audio: AudioFormat,
    media: wacore::types::call::CallMedia,
    scope: wacore::types::call::AnswerScope,
    preaccept_id: &str,
    accept_id: &str,
) -> Result<(wacore_binary::Node, wacore_binary::Node), CallError> {
    wacore::voip_control::signaling_plan::build_answer_signaling(
        incoming,
        audio,
        media,
        scope,
        preaccept_id,
        accept_id,
    )
    .ok_or(CallError::NotAnOffer)
}

#[cfg(test)]
#[cfg(all(feature = "voip-engine-wacore", not(target_arch = "wasm32")))]
async fn send_answer_signaling_with_ids(
    client: &Client,
    incoming: &IncomingCall,
    audio: AudioFormat,
    media: wacore::types::call::CallMedia,
    registration: &RegisteredCall,
    teardown: &mut AnswerTeardown,
    ids: (&str, &str),
) -> Result<(), CallError> {
    let (preaccept, accept) = build_answer_signaling(
        incoming,
        audio,
        media,
        if incoming.group.is_some() {
            wacore::types::call::AnswerScope::Group
        } else {
            wacore::types::call::AnswerScope::Direct
        },
        ids.0,
        ids.1,
    )?;
    send_answer_node(client, registration, teardown, preaccept).await?;
    send_answer_node(client, registration, teardown, accept).await
}

async fn send_answer_node(
    client: &dyn DirectCallHost,
    registration: &RegisteredCall,
    teardown: &mut AnswerTeardown,
    node: wacore_binary::Node,
) -> Result<(), CallError> {
    registration.ensure_current()?;
    let accepted = node
        .get_optional_child(wacore::types::call::CallActionTag::Accept.as_str())
        .is_some();
    // A failed transport write is delivery-ambiguous. Arm before the await so both an error and
    // cancellation explicitly end this generation; a peer-ended generation fails the guarded claim.
    teardown.arm();
    if let Err(error) = client.send_node(node).await {
        teardown.terminate(client).await;
        return Err(error);
    }
    registration.ensure_current()?;
    if accepted
        && !registration
            .registry
            .is_group_call_if_current(&registration.call_id, registration.generation)
    {
        // Signaling acceptance precedes media readiness, which advances the call to Active.
        let _ = registration.registry.transition_if_current(
            &registration.call_id,
            registration.generation,
            CallPhase::Connecting,
        );
    }
    Ok(())
}

async fn send_preaccept_then_prepare<T>(
    client: &dyn DirectCallHost,
    registration: &RegisteredCall,
    teardown: &mut AnswerTeardown,
    preaccept: Option<wacore_binary::Node>,
    prepare: impl Future<Output = Result<T, CallError>>,
) -> Result<T, CallError> {
    // Preaccept precedes Signal decrypt/prekey I/O unless the relay-less group path sent it already.
    if let Some(preaccept) = preaccept {
        send_answer_node(client, registration, teardown, preaccept).await?;
    }
    match prepare.await {
        Ok(prepared) => Ok(prepared),
        Err(error) => {
            teardown.terminate(client).await;
            Err(error)
        }
    }
}

/// Generate one shared group epoch, Signal-encrypt it independently to every connected remote
/// PID-bearing device, and send every direct `enc_rekey`. The caller installs the returned root
/// locally only after the complete fan-out succeeds.
pub(crate) struct GroupEpochFanout {
    raw_epoch: Zeroizing<Vec<u8>>,
    teardown: GroupRekeyTeardown,
}

impl GroupEpochFanout {
    pub(crate) fn generation(&self) -> Option<u64> {
        self.teardown.generation
    }

    /// Commit the local epoch before disarming partial-fanout teardown. If `apply` fails or this
    /// future's caller is cancelled before calling `commit`, dropping the guard terminates the call.
    pub(crate) fn commit<T>(
        mut self,
        apply: impl FnOnce(&[u8]) -> Result<T, CallError>,
    ) -> Result<T, CallError> {
        let result = apply(&self.raw_epoch)?;
        self.teardown.disarm();
        Ok(result)
    }
}

#[cfg(test)]
pub(crate) async fn fanout_group_epoch(
    client: &Client,
    update: &GroupCallUpdate,
) -> Result<GroupEpochFanout, CallError> {
    fanout_group_epoch_host(client.direct_host()?, update).await
}

/// Host-generic group epoch fan-out against whichever generation is current. Production paths
/// name the generation they own through [`fanout_group_epoch_for_generation_host`].
#[cfg(test)]
pub(crate) async fn fanout_group_epoch_host(
    host: Arc<dyn DirectCallHost>,
    update: &GroupCallUpdate,
) -> Result<GroupEpochFanout, CallError> {
    let generation = host.call_registry().generation_of(&update.call_id);
    fanout_group_epoch_for_generation_host(host, update, generation).await
}

fn ensure_group_rekey_generation(
    client: &dyn DirectCallHost,
    call_id: &str,
    generation: Option<u64>,
) -> Result<(), CallError> {
    if generation
        .is_some_and(|generation| client.call_registry().generation_of(call_id) != Some(generation))
    {
        Err(CallError::CallEndedDuringSetup)
    } else {
        Ok(())
    }
}

#[cfg(test)]
async fn fanout_group_epoch_for_generation(
    client: &Client,
    update: &GroupCallUpdate,
    generation: Option<u64>,
) -> Result<GroupEpochFanout, CallError> {
    fanout_group_epoch_for_generation_host(client.direct_host()?, update, generation).await
}

pub(crate) async fn fanout_group_epoch_for_generation_host(
    host: Arc<dyn DirectCallHost>,
    update: &GroupCallUpdate,
    generation: Option<u64>,
) -> Result<GroupEpochFanout, CallError> {
    let client = &*host;
    ensure_group_rekey_generation(client, &update.call_id, generation)?;
    // The authoritative roster transaction is already committed before this fan-out starts. Any
    // preparation failure would make an identical redelivery stale, so own teardown from the first
    // fallible step instead of leaving the generation alive without its requested epoch.
    let teardown = GroupRekeyTeardown::new(Arc::downgrade(&host), update, generation, true);
    let group = client.as_group_host().ok_or(CallError::Media(
        "group calls need a host implementing GroupCallHost",
    ))?;
    let sender_role = group.sender_identity_role();
    sender_role
        .validate()
        .map_err(|_| CallError::MissingDeviceIdentity)?;
    let own_lid = client.own_lid().ok_or(CallError::Media("no own LID"))?;
    let own_pn = client.own_pn();
    let mut seen = std::collections::HashSet::new();
    let recipients = update
        .participants
        .iter()
        .filter(|participant| participant.state.as_deref() == Some("connected"))
        .flat_map(|participant| participant.devices.iter())
        .filter(|device| {
            device.pid.is_some()
                && !same_device_identity(&device.jid, &own_lid)
                && !own_pn
                    .as_ref()
                    .is_some_and(|own_pn| same_device_identity(&device.jid, own_pn))
                && seen.insert(device.jid.clone())
        })
        .map(|device| device.jid.clone())
        .collect::<Vec<_>>();

    let raw_epoch = Zeroizing::new(rand::random::<[u8; 32]>().to_vec());
    let mut message = {
        let mut proto = wa::Message::default();
        proto.call = waproto::protobuf::MessageField::some({
            let mut proto = wa::message::Call::default();
            proto.call_key = Some(raw_epoch.to_vec());
            proto
        });
        proto
    };
    let padded = Zeroizing::new(MessageUtils::encode_and_pad(&message));
    if let Some(call) = message.call.as_option_mut()
        && let Some(call_key) = call.call_key.as_mut()
    {
        call_key.zeroize();
    }
    if recipients.is_empty() {
        return Ok(GroupEpochFanout {
            raw_epoch,
            teardown,
        });
    }
    // Every connected device must receive the epoch, so a device that would need a pre-key
    // message we cannot validate fails the fan-out instead of being dropped from it.
    // Sessions first, then this generation again: a call that ended while sessions were asserted
    // must not advance any recipient's ratchet for an epoch that will never be sent.
    group.prepare_device_sessions(&recipients).await?;
    ensure_group_rekey_generation(client, &update.call_id, generation)?;
    let encrypted = group
        .encrypt_for_devices(&recipients, &padded, DeviceKeyPolicy::RequireAll)
        .await?;
    ensure_group_rekey_generation(client, &update.call_id, generation)?;
    publish_group_epoch_ciphertexts(
        client,
        update,
        generation,
        &recipients,
        &encrypted,
        sender_role,
    )
    .await?;
    Ok(GroupEpochFanout {
        raw_epoch,
        teardown,
    })
}

/// Group call rosters name users by PN or LID. A resolver keyed by the user part alone would
/// otherwise map a group or other namespace that happens to share it onto that contact.
fn is_group_call_user(target: &Jid) -> bool {
    matches!(target.server, Server::Pn | Server::Lid)
}

fn same_device_identity(left: &Jid, right: &Jid) -> bool {
    left.user == right.user && left.server == right.server && left.device == right.device
}

async fn publish_group_epoch_ciphertexts(
    client: &dyn DirectCallHost,
    update: &GroupCallUpdate,
    generation: Option<u64>,
    recipients: &[Jid],
    encrypted: &DirectCallKeys,
    sender_role: wacore::send::SenderIdentityRole,
) -> Result<(), CallError> {
    let complete = encrypted.device_keys.len() == recipients.len()
        && recipients.iter().all(|recipient| {
            encrypted
                .device_keys
                .iter()
                .any(|encrypted| encrypted.device_jid == *recipient)
        });
    let mut nodes = Vec::with_capacity(recipients.len());
    for recipient in recipients {
        let Some(device_key) = encrypted
            .device_keys
            .iter()
            .find(|encrypted| encrypted.device_jid == *recipient)
        else {
            continue;
        };
        nodes.push(
            wacore::stanza::group_call::build_group_enc_rekey_for_role(
                &wacore::stanza::group_call::GroupEncRekeyParams {
                    call_id: &update.call_id,
                    id: &client.generate_request_id(),
                    to: recipient,
                    call_creator: &update.call_creator,
                    transaction_id: update.transaction_id,
                    device_key,
                    device_identity: encrypted.device_identity.as_ref(),
                },
                sender_role,
            )
            .map_err(|error| CallError::Response(error.to_string()))?,
        );
    }
    for node in nodes {
        ensure_group_rekey_generation(client, &update.call_id, generation)?;
        client.send_node(node).await?;
        ensure_group_rekey_generation(client, &update.call_id, generation)?;
    }
    if !complete {
        return Err(CallError::Media(
            "group epoch encryption did not cover every recipient",
        ));
    }
    Ok(())
}

/// Drain every dormant outgoing call (relay never arrived) and notify each one's `ended` so any
/// parked `wait_ended()` resolves. The relay socket and signaling are connection-scoped, so a dormant
/// outgoing call can't survive a disconnect; the registry's `abort_all` already covers attached calls,
/// but those have no media-task drop-guard yet, so this is their only end-notify path. Called from the
/// client's connection teardown.
pub(super) fn drain_direct_pending(client: &dyn DirectCallHost) {
    let drained: Vec<PendingOutgoing> = {
        let mut map = client
            .call_state()
            .pending_outgoing_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.drain().map(|(_, p)| p).collect()
    };
    for pending in drained {
        pending.ended.notify();
    }
}

/// Generate the callKey, encrypt it per device, send the `<offer>`, register the outgoing call, and
/// park the relay-attach material. Split from device resolution (usync) so it is offline testable
/// with a seeded device list. The relay attach is the only live-only piece.
#[cfg(test)]
#[cfg(all(feature = "voip-engine-wacore", not(target_arch = "wasm32")))]
#[allow(clippy::too_many_arguments)]
async fn place_call(
    client: &Client,
    call_id: String,
    peer: &Jid,
    call_creator: &Jid,
    own_lid: &Jid,
    devices: &[Jid],
    ring_devices: &[Jid],
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
) -> Result<CallHandle, CallError> {
    let epoch = client.call_state().epoch();
    let call_key = CallKey::from_vec(rand::random::<[u8; 32]>().to_vec());
    let plaintext = encode_call_key(&call_key);
    let keys =
        super::direct_client::encrypt_known_call_keys(client, devices, ring_devices, &plaintext)
            .await?;
    let mut handle = place_call_prepared(
        client.direct_host()?,
        call_id,
        peer,
        call_creator,
        own_lid,
        audio,
        video,
        call_key,
        keys,
        epoch,
    )
    .await?;
    handle.client = client_weak(client);
    Ok(handle)
}

fn encode_call_key(call_key: &CallKey) -> Vec<u8> {
    let mut message = wa::Message::default();
    let mut call = wa::message::Call::default();
    call.call_key = Some(call_key.as_slice().to_vec());
    message.call = waproto::protobuf::MessageField::some(call);
    MessageUtils::encode_and_pad(&message)
}

async fn start_direct_outgoing(
    client: Arc<dyn DirectCallHost>,
    peer: &Jid,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
) -> Result<CallHandle, CallError> {
    if !matches!(peer.server, Server::Pn | Server::Lid) || peer.user.is_empty() {
        return Err(CallError::Media(
            "direct calls require a PN or LID user JID",
        ));
    }
    let epoch = client.call_state().epoch();
    if video.as_ref().is_some_and(|v| !v.has_valid_timing()) {
        return Err(CallError::Media(
            "video RTP timestamp stride must be non-zero",
        ));
    }
    let own_lid = client.own_lid().ok_or(CallError::Media("no own LID"))?;
    if own_lid.server != Server::Lid || own_lid.user.is_empty() {
        return Err(CallError::Media("direct calls require an own LID user JID"));
    }
    let peer = client.resolve_peer(peer).await?;
    client.call_state().ensure_epoch(epoch)?;
    if peer.server != Server::Lid || peer.user.is_empty() {
        return Err(CallError::Media(
            "resolved call peer must be a LID user JID",
        ));
    }
    let call_key = CallKey::from_vec(rand::random::<[u8; 32]>().to_vec());
    let keys = client
        .prepare_keys(&peer, &encode_call_key(&call_key))
        .await?;
    client.call_state().ensure_epoch(epoch)?;
    place_call_prepared(
        client,
        gen_call_id(),
        &peer,
        &own_lid,
        &own_lid,
        audio,
        video,
        call_key,
        keys,
        epoch,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn place_call_prepared(
    client: Arc<dyn DirectCallHost>,
    call_id: String,
    peer: &Jid,
    call_creator: &Jid,
    own_lid: &Jid,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
    call_key: CallKey,
    keys: DirectCallKeys,
    epoch: u64,
) -> Result<CallHandle, CallError> {
    let DirectCallKeys {
        device_keys,
        ring_devices,
        device_identity,
    } = keys;
    if device_keys.is_empty() {
        return Err(CallError::NoDevices);
    }
    let multi_device = ring_devices.len() > 1;
    let privacy_token = client.read_token(peer).await?;
    client.call_state().ensure_epoch(epoch)?;
    if !client.is_connected() {
        return Err(CallError::Connect(ERR_DISCONNECTED_DURING_SETUP.into()));
    }

    // The offer needs a stanza id so the server can ack-correlate it: the initiator's relay rides
    // back on the `<ack type=offer>` reply to THIS id, not on a later <call>.
    let offer_stanza_id = client.generate_request_id();
    let audio_rate = audio.signaling_rate().to_string();
    let audio_rates = [audio_rate.as_str()];
    let offer = build_offer(&OfferParams {
        call_id: &call_id,
        to: peer,
        call_creator,
        device_keys: &device_keys,
        privacy_token: privacy_token.as_ref(),
        capability: Some(offer_capability(
            wacore::types::call::CallMedia::from_is_video(video.is_some()),
            audio.config().format,
        )),
        device_identity: device_identity.as_ref(),
        id: Some(&offer_stanza_id),
        // Keep the addressed `<destination>` shape for a multi-device callee even if encryption
        // failures left a single surviving key, so that key stays tied to its device.
        addressing: if multi_device {
            wacore::stanza::call::OfferAddressing::MultiDevice
        } else {
            wacore::stanza::call::OfferAddressing::SingleDevice
        },
        media: wacore::types::call::CallMedia::from_is_video(video.is_some()),
        audio_rates: &audio_rates,
    });

    // Register the ack-waiter for the offer's stanza id BEFORE send_node so a fast server reply can't
    // arrive before we are listening. The ack carries the relay; the spawned task below attaches the
    // engine when it resolves.
    let ack = client.watch_ack(&offer_stanza_id)?;

    // Register the outgoing call AND park the relay-attach material BEFORE send_node, mirroring the
    // incoming register-before-connect ordering. The handle starts dormant; the ack-waiter task
    // attaches the media engine once the relay arrives.
    let registry = client.call_registry();
    let mut session = wacore::voip_control::CallSession::new_outgoing(
        &call_id,
        peer.clone(),
        call_creator.clone(),
    );
    session.audio_format = Some(audio.config().format);
    session.media = wacore::types::call::CallMedia::from_is_video(video.is_some());
    // The rung device set lives on the session so an inbound <accept>/<reject> from one callee device
    // can dismiss the rest (caller-driven accepted_elsewhere); it is dropped automatically whenever the
    // call deregisters (every end path removes the registry entry). Use the FULL server-rung set, NOT
    // the encrypted `device_keys` subset: a device we couldn't encrypt for (e.g. the primary phone,
    // dropped as pkmsg without an ADV account) still rings and must be dismissed, or it times the call
    // out. Retained for a single-device callee too: it has no sibling to dismiss, but it is still the
    // device a `<terminate>` has to reach if the call is cancelled before anyone answers.
    session.ring_devices = ring_devices;
    let _ = session.transition_to(CallPhase::Calling);
    let generation = registry.insert(session);
    let mut startup = OutgoingStartTeardown {
        registry: registry.clone(),
        pending: client.call_state().pending_outgoing_calls.clone(),
        call_id: call_id.clone(),
        generation,
        armed: true,
    };
    registry.set_group_invite_self_device(
        &call_id,
        generation,
        GroupCallDevice::new(own_lid.clone()).with_capability(
            1,
            offer_capability(
                wacore::types::call::CallMedia::from_is_video(video.is_some()),
                audio.config().format,
            ),
        ),
    );

    let muted = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(EndedFlag::default());
    // Wake wait_ended() whenever this registry entry is removed -- including a terminal stanza or a
    // disconnect that lands while we're still dialing the relay (no media task yet to carry the notify).
    registry.set_ended_notify(&call_id, generation, {
        let ended = ended.clone();
        move || ended.notify()
    });
    // The handle reads the session's own public stream from birth, so a signaling event that lands
    // while the call is still dormant (no relay yet, `open` never ran) reaches the same queue the
    // drive loop publishes into later. No await separates this from the insert above, so the
    // freshly registered generation is still current.
    let media = registry
        .media_session(&call_id, generation)
        .ok_or(CallError::CallEndedDuringSetup)?;
    let ev_rx = media.subscribe();

    // The recv-rekey channel is session-owned (created at reservation), so an `<accept>` that
    // races ahead of the relay is buffered there. The drive loop takes its receiver when the relay
    // arrives; the control plane only delivers `RekeyRecv` commands.

    // Video plumbing exists for EVERY call (idle channels cost nothing): the signaling handler and
    // CallHandle::start_video need the senders even when the call starts audio-only. The teardown
    // hook and any retained rotation travel through the open context now, not a registry setter.
    let video_shared = Arc::new(VideoShared::new());
    let video_teardown = video_teardown_hook(&video_shared);

    // Park the material needed to spawn the engine once the relay arrives. Keyed by call-id.
    client
        .call_state()
        .pending_outgoing_calls
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            call_id.clone(),
            PendingOutgoing {
                generation,
                self_lid: own_lid.to_string(),
                peer_lid: peer.to_string(),
                call_key,
                audio,
                video,
                video_shared: video_shared.clone(),
                video_teardown,
                muted: muted.clone(),
                host: Arc::downgrade(&client),
                ended: ended.clone(),
                media: media.clone(),
            },
        );

    // Cleanup may have run during the host's synchronous ACK registration or backend reservation.
    // Both entries are now published, so check before the first write can suspend.
    client.call_state().ensure_epoch(epoch)?;
    if !registry.is_current(&call_id, generation) {
        return Err(CallError::CallEndedDuringSetup);
    }

    // If the send fails, undo the registration: drop the (generation-guarded) pending entry, reap our
    // registry generation, drop the dangling ack-waiter, and wake any wait_ended() waiter, then
    // propagate. Guarded so a same-call-id replacement that already superseded us isn't evicted.
    if let Err(e) = client.send_node(offer).await {
        let removed = take_pending_if_current(
            &client.call_state().pending_outgoing_calls,
            &call_id,
            generation,
        );
        registry.remove_if_current(&call_id, generation);
        // No ack will ever arrive for the failed offer; drop the waiter so it can't leak.
        drop(ack);
        if removed.is_some() {
            ended.notify();
        }
        return Err(e);
    }

    client.call_state().ensure_epoch(epoch)?;
    if !registry.is_current(&call_id, generation) {
        return Err(CallError::CallEndedDuringSetup);
    }
    // Prevents 463 nacks on later offers to this contact (WA Web's post-offer sendTcToken).
    let token_host = client.clone();
    let token_peer = peer.clone();
    client.runtime().spawn_detached(Box::pin(async move {
        token_host.issue_token(&token_peer).await;
    }));

    // The relay arrives in the `<ack type=offer>` reply to the offer's stanza id (live-only, needs a
    // real server). Wait on the ack-waiter with a bounded timeout; attach the engine when the relay
    // lands, else fail the call so a parked wait_ended() resolves.
    spawn_direct_relay_waiter(
        client.clone(),
        call_id.clone(),
        generation,
        ack,
        Some((peer.clone(), call_creator.clone())),
    );

    // No await between transferring ownership and returning the handle: cancellation before this
    // point owns local cleanup, including an offer write whose delivery is ambiguous.
    startup.armed = false;

    Ok(CallHandle {
        voice_chat: false,
        call_id: call_id.clone(),
        generation,
        peer_jid: peer.clone(),
        call_creator: call_creator.clone(),
        client_registry: registry.clone(),
        pending_outgoing_calls: client.call_state().pending_outgoing_calls.clone(),
        client: std::sync::Weak::new(),
        host: Some(Arc::downgrade(&client)),
        muted,
        video: video_shared,
        events: Arc::new(std::sync::Mutex::new(Some(ev_rx))),
        ended,
        media: Some(media),
    })
}

/// The client's own `Weak`, for handles that need to reach back (send a `<video>` stanza) without
/// keeping the client alive.
fn client_weak(client: &Client) -> std::sync::Weak<Client> {
    client
        .self_weak
        .get()
        .cloned()
        .unwrap_or_else(std::sync::Weak::new)
}

/// Time to wait for the server's `<ack type=offer>` carrying the relay before giving up.
const OFFER_ACK_RELAY_TIMEOUT: Duration = Duration::from_secs(10);

/// Returned by `CallError::Connect` when the socket drops mid-setup, before the engine is attached.
const ERR_DISCONNECTED_DURING_SETUP: &str = "connection dropped during call setup";

/// Spawn the task that turns the offer's `<ack>` into a connected media engine: await the ack-waiter
/// (bounded), and on a node carrying a `<relay>` attach the engine via [`attach_outgoing_relay_host`]
/// (reusing its for_outgoing + generation handling). On timeout / no relay / closed channel the call
/// failed to connect, so drain its pending entry and notify `ended` to resolve wait_ended().
#[cfg(test)]
#[cfg(all(feature = "voip-engine-wacore", not(target_arch = "wasm32")))]
fn spawn_outgoing_relay_waiter(
    client: &Client,
    call_id: String,
    generation: u64,
    ack_guard: crate::request::ResponseWaiterGuard,
    ack_rx: futures::channel::oneshot::Receiver<Arc<wacore_binary::OwnedNodeRef>>,
    caller: Option<(Jid, Jid)>,
) {
    let Ok(host) = client.direct_host() else {
        return;
    };
    let ack = Box::pin(async move {
        let _guard = ack_guard;
        ack_rx
            .await
            .map(|node| node.to_owned_node())
            .map_err(|_| CallError::Response("connection dropped before offer ACK".into()))
    });
    spawn_direct_relay_waiter(host, call_id, generation, ack, caller);
}

fn spawn_direct_relay_waiter(
    client: Arc<dyn DirectCallHost>,
    call_id: String,
    generation: u64,
    ack: CallAckFuture,
    caller: Option<(Jid, Jid)>,
) {
    let ended = client
        .call_state()
        .pending_outgoing_calls
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&call_id)
        .filter(|pending| pending.generation == generation)
        .map(|pending| pending.ended.clone());
    let Some(ended) = ended else {
        return;
    };
    let runtime = client.runtime();
    runtime
        .clone()
        .spawn(Box::pin(async move {
            // Three outcomes and not two. They used to collapse into one `None`, which was fine
            // while the only consumer was a log line saying "(timeout or absent)" -- and is not,
            // now that the reason reaches the caller: an ack that arrived carrying no relay and an
            // ack that never arrived are different faults, and telling somebody the server's reply
            // lacked something when there was no reply sends them looking in the wrong place.
            let waiting = wacore::runtime::timeout(&*runtime, OFFER_ACK_RELAY_TIMEOUT, ack);
            let ending = ended.wait();
            futures::pin_mut!(waiting, ending);
            let response = match futures::future::select(waiting, ending).await {
                futures::future::Either::Left((response, _)) => response,
                futures::future::Either::Right(((), _)) => return,
            };
            let relay = match response {
                // The ack node re-encoded as OwnedNodeRef; find its <relay> child and parse it (same
                // path the incoming offer uses). handle_ack_response already removed our waiter entry.
                Ok(Ok(ack)) => {
                    if !client.call_registry().is_current(&call_id, generation) {
                        return;
                    }
                    let relay = if let Some(error) = ack
                        .attrs
                        .get("error")
                        .map(|value| value.as_str())
                        .filter(|error| !error.is_empty() && *error != "0")
                    {
                        Err(format!("the server rejected the offer: {error}"))
                    } else {
                        wacore::stanza::call::find_relay(&ack.as_node_ref())
                            .and_then(wacore::voip_control::relay_parse::parse_relay_data)
                            .ok_or_else(|| {
                                "the server acked the offer but carried no relay".to_string()
                            })
                    };
                    if let (Ok(relay), Some((peer, call_creator))) = (&relay, &caller) {
                        let devices = offer_ack_devices(&ack.as_node_ref());
                        send_caller_relay_latency(
                            &client,
                            &call_id,
                            peer,
                            call_creator,
                            relay,
                            &devices,
                        )
                        .await;
                    }
                    relay
                }
                // Sender dropped (disconnect cleared the waiter map) or the timeout elapsed:
                // handle_ack_response never ran, so our still-registered waiter entry must be dropped
                // here or send_keepalive suppresses pings for the life of the connection.
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("the server did not ack the offer in time".to_string()),
            };

            match relay {
                Ok(relay) => {
                    if let Err(e) = attach_outgoing_relay_host(&*client, &call_id, &relay).await {
                        warn!("voip: failed to attach outgoing relay for {call_id}: {e}");
                        fail_pending_outgoing_host(
                            &*client,
                            &call_id,
                            generation,
                            Some(e.to_string()),
                        );
                    }
                }
                Err(reason) => {
                    warn!("voip: {reason} for {call_id}; call failed");
                    fail_pending_outgoing_host(
                        &*client,
                        &call_id,
                        generation,
                        Some(reason.to_string()),
                    );
                }
            }
        }))
        .detach();
}

/// The callee devices the server lists in its `<ack type=offer>` (`<user><device jid>`).
fn offer_ack_devices(ack: &wacore_binary::NodeRef<'_>) -> Vec<Jid> {
    fn walk(node: &wacore_binary::NodeRef<'_>, out: &mut Vec<Jid>) {
        let Some(children) = node.children() else {
            return;
        };
        for child in children.iter() {
            match child.tag.as_ref() {
                // Relay blocks carry keys/tokens and never devices; skip them.
                "relay" => {}
                "device" => {
                    if let Some(jid) = child.attrs().optional_jid("jid")
                        && !out.contains(&jid)
                    {
                        out.push(jid);
                    }
                }
                _ => walk(child, out),
            }
        }
    }
    let mut out = Vec::new();
    walk(ack, &mut out);
    out
}

/// How long to watch for the server's ack of a caller-side `<relaylatency>`/`<transport>`.
/// Diagnostic only: nothing waits on it.
const CALLER_SIGNAL_ACK_WATCH: Duration = Duration::from_secs(5);

/// Send a caller-side call stanza with a fresh `<call id>` and log whether the server acks it.
///
/// #1098: as the caller the library sent neither `<relaylatency>` nor `<transport>`, and the relay
/// then never routed the callee's RTP to us. Both need an `id` on the `<call>` wrapper, or the
/// server ignores them (reported on the issue by a second implementation).
pub(crate) async fn send_caller_call_signal_host(
    client: &Arc<dyn DirectCallHost>,
    mut node: wacore_binary::Node,
    what: &'static str,
    call_id: &str,
) {
    let id = client.generate_request_id();
    node.attrs.insert("id", id.clone());
    let ack = client.watch_ack(&id);
    if let Err(error) = client.send_node(node).await {
        warn!("voip: failed to send caller {what} for {call_id}: {error}");
        return;
    }
    let Ok(ack) = ack else {
        return;
    };
    let runtime = client.runtime();
    let call_id = call_id.to_string();
    runtime.clone().spawn_detached(Box::pin(async move {
        match wacore::runtime::timeout(&*runtime, CALLER_SIGNAL_ACK_WATCH, ack).await {
            Ok(Ok(_)) => log::info!("voip: server acked caller {what} for {call_id}"),
            _ => log::warn!("voip: no server ack for caller {what} for {call_id}"),
        }
    }));
}

/// #1098: announce, as the caller, the relay we dial, the way the phone does for its own calls.
async fn send_caller_relay_latency(
    client: &Arc<dyn DirectCallHost>,
    call_id: &str,
    peer: &Jid,
    call_creator: &Jid,
    relay: &RelayData,
    devices: &[Jid],
) {
    let Some(endpoint) = wacore::voip_control::relay_parse::get_media_relay_endpoint(relay) else {
        return;
    };
    let Some(address) = endpoint.ipv4_te2_bytes else {
        warn!(
            "voip: caller relaylatency for {call_id} skipped: {} has no te2",
            endpoint.relay_name
        );
        return;
    };
    let node =
        wacore::stanza::call::build_relay_latency(&wacore::stanza::call::RelayLatencyParams {
            call_id,
            to: peer,
            call_creator,
            latency_ms: endpoint.c2r_rtt_ms.unwrap_or(40),
            relay_name: &endpoint.relay_name,
            address_bytes: &address,
            devices,
        });
    log::info!(
        "voip: caller relaylatency for {call_id}: relay {} to {} device(s)",
        endpoint.relay_name,
        devices.len()
    );
    send_caller_call_signal_host(client, node, "relaylatency", call_id).await;
}

/// Tear down a still-dormant outgoing call that never got its relay: drop the (generation-guarded)
/// pending entry, reap the registry generation, and notify its `ended` so wait_ended() resolves. A
/// no-op if the call was already hung up or superseded.
/// Remove the pending-outgoing entry for `call_id` only if it is still on `generation`. A same-call-id
/// replacement that already superseded it keeps its entry. The generation guard must stay in lockstep
/// across every removal site, so it lives here rather than being re-inlined.
fn take_pending_if_current(
    pending: &std::sync::Mutex<std::collections::HashMap<String, PendingOutgoing>>,
    call_id: &str,
    generation: u64,
) -> Option<PendingOutgoing> {
    let mut map = pending.lock().unwrap_or_else(|e| e.into_inner());
    if map.get(call_id).is_some_and(|p| p.generation == generation) {
        map.remove(call_id)
    } else {
        None
    }
}

/// Put the reason a call never started onto its handle's stream.
///
/// Through the session's public stream (the dormant handle reads it): the entry may already be
/// removed, but the held session still publishes. `VoipMediaSession::publish` force-sends, which
/// is what this event needs -- a full queue must drop the oldest diagnostic, never the reason
/// the call failed. Never blocks; a teardown cannot wait on a consumer.
fn publish_setup_failure(media: &Arc<dyn VoipMediaSession>, reason: String) {
    let _ = media.publish(CallEvent::MediaSetupFailed(reason));
}

/// Why a setup path stopped, which is not the same question as what went wrong.
///
/// [`CallEvent::MediaSetupFailed`] means the media never came up *and nobody asked for that*, so
/// it may not be published for a call that was hung up while its media was still being built:
/// there the person who pressed the button would be told the setup they cancelled had failed, and
/// a front end drawing the event has nothing to tell the two apart with. The distinction is only
/// in what is published -- every stop here is still an `Err` to whoever is awaiting it, because a
/// cancelled setup did not produce a call either.
enum SetupStop {
    /// Nothing came up: no relay in the ack, an engine that would not build, a provider that
    /// refused or never answered. Published, because this is the whole reason the event exists.
    Failed(CallError),
    /// The call ended underneath the setup -- a local hangup, a peer `<terminate>`, a disconnect.
    /// Not published: whoever ended it already knows, and the ordinary end is not a failure.
    Cancelled(CallError),
}

impl SetupStop {
    /// The error to propagate, having published the reason if there was one to publish.
    ///
    /// Takes the session rather than being called beside `publish_setup_failure` so the choice is
    /// made once, at the one exit both kinds leave through.
    fn into_error(self, media: &Arc<dyn VoipMediaSession>) -> CallError {
        match self {
            Self::Failed(e) => {
                publish_setup_failure(media, e.to_string());
                e
            }
            Self::Cancelled(e) => e,
        }
    }
}

/// Tear down a pending or attached generation, with the reason the media path never came up.
///
/// `wait_ended()` resolving is all a caller used to get from this, which says a call is over and
/// not that it never started -- so a setup failure was indistinguishable from an ordinary remote
/// hangup, and the reason lived only in a log line. That was survivable while the failures here
/// were a missing `<relay>` or an engine that would not build, both rare; it is not once a
/// platform's transport provider is one of them, because a browser with no WebRTC fails *every*
/// outgoing call this way and the person placing it deserves to be told which.
///
/// [`CallEvent::MediaSetupFailed`] and not `RelayAllocateFailed`, which carries a STUN error code:
/// there is no relay answering here, and dressing "the browser has no WebRTC" as a STUN class
/// would be a worse lie than saying nothing. Sent before `ended` is notified, because a caller
/// racing the two would otherwise see the call end and then the explanation -- the same ordering
/// rule the terminal events in the drive loop follow.
///
/// A terminal stanza (`<reject>`, `<terminate>`) passes `None`: that is a call the peer ended, not
/// a relay that failed, and dressing it as one would be a worse lie than saying nothing.
fn fail_pending_outgoing_host(
    client: &dyn DirectCallHost,
    call_id: &str,
    generation: u64,
    reason: Option<String>,
) {
    let pending = take_pending_if_current(
        &client.call_state().pending_outgoing_calls,
        call_id,
        generation,
    );
    // Queue the reason before the removal below closes the session stream.
    if let Some(reason) = reason
        && let Some(pending) = pending.as_ref()
    {
        publish_setup_failure(&pending.media, reason);
    }
    client
        .call_registry()
        .remove_if_current(call_id, generation);
    if let Some(pending) = pending {
        pending.ended.notify();
    }
}

/// Tear a call down on a peer terminal stanza (`<reject>` / `<terminate>`): aborts the active media
/// task, drains a still-dormant pending-outgoing entry, and notifies `ended` so
/// `CallHandle::wait_ended()` resolves instead of hanging until an unrelated relay timeout. A no-op
/// for a call_id we don't track.
#[cfg(test)]
pub(crate) fn terminate_call(client: &Client, call_id: &str) {
    if let Some(generation) = client.call_registry().generation_of(call_id) {
        terminate_direct_local(client, call_id, generation);
    }
}

/// Tear down only the generation whose terminal stanza was authorized.
#[cfg(test)]
pub(crate) fn terminate_call_if_current(client: &Client, call_id: &str, generation: u64) {
    terminate_direct_local(client, call_id, generation);
}

pub(crate) fn terminate_direct_local(client: &dyn DirectCallHost, call_id: &str, generation: u64) {
    fail_pending_outgoing_host(client, call_id, generation, None);
}

/// "00" + 15 random bytes as lowercase hex (WA Web `_e()`): 32 hex chars total.
fn gen_call_id() -> String {
    format!("00{}", hex::encode(rand::random::<[u8; 15]>()))
}

/// Everything `voip().call()` parks until the initiator's relay arrives from the server. Holds the
/// already-registered generation and the already-handed-out handle's shared state so the engine
/// drives the SAME [`CallHandle`].
pub(crate) struct PendingOutgoing {
    generation: u64,
    self_lid: String,
    peer_lid: String,
    call_key: CallKey,
    audio: AudioEndpoints,
    /// `.video()` endpoints for a video-from-the-start call; `None` for audio-only.
    video: Option<VideoEndpoints>,
    /// The handle's video plumbing, created at place time so `start_video` works while the call is
    /// still dormant. Its loop halves are handed to `open` when the relay arrives.
    video_shared: Arc<VideoShared>,
    /// Releases the local video endpoints on a terminal teardown or refused upgrade.
    video_teardown: VideoTeardownHook,
    muted: Arc<AtomicBool>,
    /// The host that placed the call, so the media-connected hook can announce the initial mute
    /// state from a task of its own.
    host: std::sync::Weak<dyn DirectCallHost>,
    ended: Arc<EndedFlag>,
    /// The reserved media session. Setup failures publish through it (it owns the public stream
    /// the dormant handle reads), so the reason survives even when the registry entry is already
    /// gone -- the same reason the old facade-owned sender was held here rather than re-read.
    media: Arc<dyn VoipMediaSession>,
}

/// Take the video plumbing's loop halves and wire the out-drain, yielding the neutral channels the
/// backend's `open` consumes. Shared by the outgoing relay-attach path and the other three.
fn take_video_channels(
    client: &dyn DirectCallHost,
    video_shared: &Arc<VideoShared>,
    ended: Arc<EndedFlag>,
    generation: u64,
) -> wacore::voip_control::MediaVideoChannels {
    let (video_in, timed_video_in, control) = video_shared.take_receivers();
    let control_sender = video_shared.ctl_tx.clone();
    let (video_out, video_out_rx) = async_channel::bounded::<VideoFrame>(VIDEO_OUT_CHANNEL_CAP);
    let sink_slot = video_shared.sink_slot.clone();
    client.runtime().spawn_detached(Box::pin(async move {
        while let Ok(mut frame) = video_out_rx.recv().await {
            frame.generation = generation;
            let tx = sink_slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(tx) = tx {
                let _ = tx.try_send(frame);
            }
        }
    }));
    let _ = ended;
    wacore::voip_control::MediaVideoChannels::builder()
        .control(control)
        .control_sender(control_sender)
        .video_in(video_in)
        .timed_video_in(timed_video_in)
        .video_out(video_out)
        .build()
}

/// The relay socket address to dial, read off a built config's already-parsed endpoint (avoids
/// re-walking the relay block, which `CallConfig::for_*` already did into `relay_ip`/`relay_port`).
#[cfg(all(test, feature = "voip-engine-wacore"))]
fn socket_addr_from_config(config: &CallConfig) -> Result<SocketAddr, CallError> {
    format!("{}:{}", config.relay_ip, config.relay_port)
        .parse()
        .map_err(|_| CallError::Media("relay address is not a valid socket addr"))
}

/// Everything the platform's transport needs to reach this call's relay.
///
/// The two ICE fields are read off the config rather than looked up again, because the config is
/// what the relay walk already resolved: `auth_token` is the selected endpoint's `<auth_token>`,
/// and `integrity_key` is the relay `<key>` in the ASCII base64 form it arrived in, which is both
/// the STUN MESSAGE-INTEGRITY key and the `a=ice-pwd` a synthetic SDP answer carries. A native
/// dialer ignores both; a browser cannot build an `RTCPeerConnection` without them, and looking
/// them up from the transport would mean handing every transport the call's whole `RelayData`.
///
/// Which token becomes the ufrag is decided in
/// [`endpoint_ice_ufrag`](wacore::voip_control::relay_parse::endpoint_ice_ufrag).
#[cfg(all(test, feature = "voip-engine-wacore"))]
fn relay_endpoint_from_config(
    config: &CallConfig,
) -> Result<wacore::voip_control::transport::RelayEndpointParams, CallError> {
    Ok(wacore::voip_control::transport::RelayEndpointParams {
        addr: socket_addr_from_config(config)?,
        ice_ufrag: wacore::voip_control::relay_parse::endpoint_ice_ufrag(
            &config.auth_token,
            &config.relay_token,
        ),
        // Lossy rather than fallible: the relay key is base64 text in every offer that has one, and
        // a call is not worth failing over a byte that is not. A relay that then refuses the
        // credential says so in the ICE check, which is a far more legible failure than "the
        // integrity key was not UTF-8".
        ice_pwd: String::from_utf8_lossy(config.integrity_key.as_slice()).into_owned(),
    })
}

/// The media-connected hook of an outgoing direct call: the registry's readiness transition, then,
/// once the answered call's media is up, the announcement of our mute state to the device that
/// answered (see `direct_control::announce_initial_mute`). The callee does not wait for it before
/// accepting; it only learns our microphone state from it.
fn outgoing_media_connected_hook(
    connected: wacore::voip_control::MediaConnectedHook,
    host: std::sync::Weak<dyn DirectCallHost>,
    call_id: &str,
    generation: u64,
    muted: Arc<AtomicBool>,
) -> wacore::voip_control::MediaConnectedHook {
    let call_id = call_id.to_owned();
    Box::new(move || {
        let up = connected();
        if up && let Some(host) = host.upgrade() {
            let runtime = host.runtime();
            runtime.spawn_detached(Box::pin(super::direct_control::announce_initial_mute(
                host, call_id, generation, muted,
            )));
        }
        up
    })
}

/// Build the engine from a relay that arrived for a pending OUTGOING call and start the driver,
/// reusing the dormant handle's shared state. Returns `Ok(false)` when no pending outgoing call
/// matches `call_id` (so the caller can fall through to normal handling).
///
/// The relay rides back in the server's `<ack type=offer>` reply to the offer's stanza id; the
/// ack-waiter task captures it and calls this with the `<relay>` parsed by the same
/// `find_relay`/`parse_relay_data` the incoming offer uses.
#[cfg(test)]
pub(crate) async fn attach_outgoing_relay(
    client: &Client,
    call_id: &str,
    relay: &RelayData,
) -> Result<bool, CallError> {
    attach_outgoing_relay_host(client, call_id, relay).await
}

async fn attach_outgoing_relay_host(
    client: &dyn DirectCallHost,
    call_id: &str,
    relay: &RelayData,
) -> Result<bool, CallError> {
    // Remove-on-match: a second relay for the same call-id is ignored (the engine is already up).
    let pending = {
        let mut map = client
            .call_state()
            .pending_outgoing_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.remove(call_id)
    };
    let Some(pending) = pending else {
        return Ok(false);
    };

    // Hung up / superseded during the ack race: the registry entry is gone, so don't resurrect the
    // call. No engine will attach, and hangup raced us for the pending entry so it couldn't notify;
    // wake any wait_ended() here.
    if client.call_registry().generation_of(call_id) != Some(pending.generation) {
        pending.ended.notify();
        return Ok(true);
    }

    // The pending entry is already removed above. The backend's `open` owns the whole startup now
    // (engine build, relay dial, drive loop), so this function only supplies the relay context and
    // races the setup against the call's own ending. `open` returning `Err` is a real setup failure
    // and is published; the race's losing arm is an ordinary ending and is not.
    let build = async {
        let key = wacore::voip_control::MediaSessionKey::builder()
            .call_id(call_id.to_string())
            .generation(pending.generation)
            .build();
        let mut spec = wacore::voip_control::MediaSessionSpec::from_relay(
            CallDirection::Outgoing,
            key,
            &pending.self_lid,
            &pending.peer_lid,
            pending.call_key.clone(),
            relay,
        )
        .map_err(|e| SetupStop::Failed(CallError::Setup(e.to_string())))?;
        spec.audio = pending.audio.config();
        spec.enable_video = pending.video.is_some();

        let session = client
            .call_registry()
            .media_session(call_id, pending.generation)
            .ok_or_else(|| {
                SetupStop::Cancelled(CallError::Connect("call ended during relay connect".into()))
            })?;
        if let Some(v) = &pending.video {
            // `.video()` from the start: attach the endpoints before the loop reads the channels.
            pending.video_shared.attach_endpoints(
                client,
                &v.source,
                &v.sink,
                pending.ended.clone(),
            );
            pending.video_shared.send_control(VideoControl::Enable);
        }
        let video_channels = take_video_channels(
            client,
            &pending.video_shared,
            pending.ended.clone(),
            pending.generation,
        );
        let ctx = wacore::voip_control::MediaOpenContext::builder()
            .audio(pending.audio.clone().into_ports())
            .on_media_connected(outgoing_media_connected_hook(
                client
                    .call_registry()
                    .direct_media_connected_hook(spec.key.clone()),
                pending.host.clone(),
                call_id,
                pending.generation,
                pending.muted.clone(),
            ))
            .video_channels(video_channels)
            .video_teardown(pending.video_teardown)
            // Re-read at open time, not parked at registration: a rotation the peer announced
            // between the offer and the relay ack must still stamp the first frames.
            .peer_video_orientations(
                client
                    .call_registry()
                    .peer_video_orientations(call_id, pending.generation)
                    .unwrap_or_default(),
            )
            // The recv-rekey receiver is session-owned; `open` takes it for the drive loop.
            .muted(pending.muted.clone())
            .build();
        Ok::<_, SetupStop>((session, spec, ctx))
    }
    .await;
    let (session, spec, ctx) = match build {
        Ok(triple) => triple,
        Err(stop) => {
            // Queue the reason before the removal below closes the session stream.
            let e = stop.into_error(&pending.media);
            client
                .call_registry()
                .remove_if_current(call_id, pending.generation);
            pending.ended.notify();
            return Err(e);
        }
    };

    // Race the backend's setup against the call ending: a hangup arriving now must cancel an
    // in-flight provider without leaving a parked `wait_ended()`.
    let backend = client.call_registry().backend();
    let open = backend.open(spec, ctx);
    let ending = pending.ended.wait();
    futures::pin_mut!(open, ending);
    let result = match futures::future::select(open, ending).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(((), _)) => {
            client
                .call_registry()
                .remove_if_current(call_id, pending.generation);
            pending.ended.notify();
            return Err(CallError::Connect("call ended during relay connect".into()));
        }
    };
    if let Err(error) = result {
        client.call_registry().set_close_reason(
            call_id,
            pending.generation,
            wacore::voip_control::MediaCloseReason::SetupFailed(error.to_string()),
        );
        // Queue the reason before the removal below closes the session stream.
        publish_setup_failure(&pending.media, error.to_string());
        client
            .call_registry()
            .remove_if_current(call_id, pending.generation);
        pending.ended.notify();
        return Err(map_setup_error(error));
    }
    // The open awaited the relay dial, so the call may have ended or been superseded while it
    // waited: returning `Ok(true)` now would leave a live drive task behind a stale handle.
    // Close what open started and report the end instead, mirroring `open_registered_media`.
    // No removal: a superseding generation owns the entry now, and reaping it would end the
    // wrong call.
    if !client
        .call_registry()
        .is_current(call_id, pending.generation)
    {
        session.close(wacore::voip_control::MediaCloseReason::Local);
        pending.ended.notify();
        return Err(CallError::CallEndedDuringSetup);
    }
    Ok(true)
}

const CANCELLED_START_REASON: &str = "call_start_cancelled_remote_unconfirmed";

/// A cancelled write has an unknown remote outcome. Close local media before returning control to
/// a host that may have lost its authority; never schedule wire cleanup on its behalf.
fn cancel_start_registration(
    registry: &wacore::voip_control::registry::CallRegistry,
    call_id: &str,
    generation: u64,
) {
    registry.send_call_event_if_current(
        call_id,
        generation,
        CallEvent::MediaSetupFailed(CANCELLED_START_REASON.into()),
    );
    registry.set_close_reason(
        call_id,
        generation,
        wacore::voip_control::MediaCloseReason::SetupFailed(CANCELLED_START_REASON.into()),
    );
    registry.remove_if_current(call_id, generation);
}

struct OutgoingStartTeardown {
    registry: Arc<wacore::voip_control::registry::CallRegistry>,
    pending: Arc<std::sync::Mutex<std::collections::HashMap<String, PendingOutgoing>>>,
    call_id: String,
    generation: u64,
    armed: bool,
}

impl Drop for OutgoingStartTeardown {
    fn drop(&mut self) {
        if self.armed {
            cancel_start_registration(&self.registry, &self.call_id, self.generation);
            take_pending_if_current(&self.pending, &self.call_id, self.generation);
        }
    }
}

/// A call generation registered before any fallible answer-side work. Until disarmed, dropping this
/// guard removes only its own generation, so setup/signaling errors cannot leak a task-less registry
/// entry or reap a same-call-id replacement.
struct RegisteredCall {
    registry: Arc<wacore::voip_control::registry::CallRegistry>,
    call_id: String,
    peer_jid: Jid,
    call_creator: Jid,
    generation: u64,
    ended: Arc<EndedFlag>,
    armed: bool,
}

impl RegisteredCall {
    #[cfg(test)]
    async fn new(client: &Client, session: wacore::voip_control::CallSession) -> Self {
        Self::new_inner(client, session, false).await
    }

    async fn new_inner(
        client: &dyn DirectCallHost,
        session: wacore::voip_control::CallSession,
        force_group: bool,
    ) -> Self {
        let registry = client.call_registry();
        let call_id = session.call_id.clone();
        let peer_jid = session.peer_jid.clone();
        let call_creator = session.call_creator.clone();
        // Serialize this insertion with a teardown for the same call-id. In particular, a failed
        // generation keeps the lane across its terminal send, closing the remove-before-send window
        // in which a re-offer could otherwise become current and then be killed by the stale stanza.
        let _transition = client.lock_answer_transition(&call_id).await;
        let generation = if session.group.is_some() {
            registry
                .promote_ringing_group(session.clone())
                .unwrap_or_else(|| registry.insert_group(session))
        } else if force_group {
            registry.insert_group(session)
        } else {
            registry.insert(session)
        };
        Self::with_generation(registry, call_id, peer_jid, call_creator, generation)
    }

    async fn new_direct(
        client: &dyn DirectCallHost,
        session: wacore::voip_control::CallSession,
        offer: Option<u64>,
    ) -> Result<Self, CallError> {
        let Some(token) = offer else {
            return Ok(Self::new_inner(client, session, false).await);
        };
        let registry = client.call_registry();
        let call_id = session.call_id.clone();
        let peer_jid = session.peer_jid.clone();
        let call_creator = session.call_creator.clone();
        let _transition = client.lock_answer_transition(&call_id).await;
        let generation = registry
            .insert_direct_for_offer(session, token)
            .ok_or(CallError::CallEndedDuringSetup)?;
        Ok(Self::with_generation(
            registry,
            call_id,
            peer_jid,
            call_creator,
            generation,
        ))
    }

    fn with_generation(
        registry: Arc<wacore::voip_control::registry::CallRegistry>,
        call_id: String,
        peer_jid: Jid,
        call_creator: Jid,
        generation: u64,
    ) -> Self {
        let ended = Arc::new(EndedFlag::default());
        // Wake setup/connect and any eventual CallHandle whenever this generation is removed,
        // including before a media task exists.
        registry.set_ended_notify(&call_id, generation, {
            let ended = ended.clone();
            move || ended.notify()
        });
        Self {
            registry,
            call_id,
            peer_jid,
            call_creator,
            generation,
            ended,
            armed: true,
        }
    }

    #[cfg(test)]
    fn from_existing(client: &Client, call_id: &str, generation: u64) -> Result<Self, CallError> {
        Self::from_existing_host(client, call_id, generation)
    }

    fn from_existing_host(
        client: &dyn DirectCallHost,
        call_id: &str,
        generation: u64,
    ) -> Result<Self, CallError> {
        let registry = client.call_registry();
        let session = registry
            .snapshot_if_current(call_id, generation)
            .ok_or(CallError::CallEndedDuringSetup)?;
        Ok(Self::with_generation(
            registry,
            call_id.to_string(),
            session.peer_jid,
            session.call_creator,
            generation,
        ))
    }

    fn ensure_current(&self) -> Result<(), CallError> {
        if self.registry.generation_of(&self.call_id) == Some(self.generation) {
            Ok(())
        } else {
            Err(CallError::CallEndedDuringSetup)
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RegisteredCall {
    fn drop(&mut self) {
        if self.armed {
            self.registry
                .remove_if_current(&self.call_id, self.generation);
        }
    }
}

/// Owns peer cleanup once answer signaling begins. Claiming removes only this registration
/// generation while holding the call-id transition lane through the async terminal send, so a
/// superseding same-call-id offer cannot be installed in the removal-before-send window.
struct AnswerTeardown {
    client: std::sync::Weak<Client>,
    host: Option<std::sync::Weak<dyn DirectCallHost>>,
    epoch: u64,
    registry: Arc<wacore::voip_control::registry::CallRegistry>,
    call_id: String,
    peer_jid: Jid,
    call_creator: Jid,
    generation: u64,
    armed: bool,
    claimed: bool,
    transition: Option<async_lock::MutexGuardArc<()>>,
    local_only_on_cancel: bool,
    #[cfg(test)]
    cleanup_completed: Option<async_channel::Sender<()>>,
}

struct GroupOfferTeardown {
    client: std::sync::Weak<dyn DirectCallHost>,
    registry: Arc<wacore::voip_control::registry::CallRegistry>,
    call_id: String,
    call_creator: Jid,
    generation: u64,
    terminate_only_if_admitted: bool,
    armed: bool,
    /// The connection the offer was sent on. A terminate for it never goes on a later one.
    epoch: u64,
}

struct GroupRekeyTeardown {
    client: std::sync::Weak<dyn DirectCallHost>,
    call_id: String,
    call_creator: Jid,
    generation: Option<u64>,
    armed: bool,
}

impl GroupRekeyTeardown {
    fn new(
        client: std::sync::Weak<dyn DirectCallHost>,
        update: &GroupCallUpdate,
        generation: Option<u64>,
        armed: bool,
    ) -> Self {
        Self {
            client,
            call_id: update.call_id.clone(),
            call_creator: update.call_creator.clone(),
            generation,
            armed,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

/// Send the call-scoped terminate that abandons a group setup. Callers hold the call-id lane
/// across it so a replacement cannot register in between; the deadline keeps a stalled write from
/// holding that lane.
async fn leave_group_call_bounded(client: &dyn DirectCallHost, call_id: &str, call_creator: &Jid) {
    let target = Jid::new(call_id, Server::Call);
    if wacore::runtime::timeout(
        &*client.runtime(),
        super::group_control::CALL_SERVICE_REQUEST_TIMEOUT,
        send_answer_terminate(client, call_id, &target, call_creator),
    )
    .await
    .is_err()
    {
        warn!("voip: terminate for abandoned group setup {call_id} did not complete");
    }
}

fn claim_group_rekey_generation(
    client: &dyn DirectCallHost,
    call_id: &str,
    generation: Option<u64>,
) -> bool {
    generation.is_none_or(|generation| {
        let pending = take_pending_if_current(
            &client.call_state().pending_outgoing_calls,
            call_id,
            generation,
        );
        let removed = client
            .call_registry()
            .remove_if_current(call_id, generation);
        if let Some(pending) = pending {
            pending.ended.notify();
        }
        removed
    })
}

impl Drop for GroupRekeyTeardown {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let call_id = self.call_id.clone();
        let call_creator = self.call_creator.clone();
        let generation = self.generation;
        let transition = client.call_state().transition(&call_id);
        let runtime = client.runtime();
        if let Some(transition) = transition.try_lock_arc() {
            if !claim_group_rekey_generation(&*client, &call_id, generation) {
                return;
            }
            runtime
                .spawn(Box::pin(async move {
                    let _transition = transition;
                    leave_group_call_bounded(&*client, &call_id, &call_creator).await;
                }))
                .detach();
            return;
        }
        runtime
            .spawn(Box::pin(async move {
                let _transition = transition.lock_arc().await;
                if !claim_group_rekey_generation(&*client, &call_id, generation) {
                    return;
                }
                leave_group_call_bounded(&*client, &call_id, &call_creator).await;
            }))
            .detach();
    }
}

impl GroupOfferTeardown {
    fn new(client: &Arc<dyn DirectCallHost>, registration: &mut RegisteredCall) -> Self {
        let teardown = Self {
            client: Arc::downgrade(client),
            registry: registration.registry.clone(),
            call_id: registration.call_id.clone(),
            call_creator: registration.call_creator.clone(),
            generation: registration.generation,
            terminate_only_if_admitted: false,
            armed: true,
            epoch: client.call_state().epoch(),
        };
        // Transfer setup cleanup ownership before this guard can be dropped. Its async teardown
        // must remain able to claim the generation after the surrounding future is cancelled.
        registration.disarm();
        teardown
    }

    fn new_call_link(client: &Arc<dyn DirectCallHost>, registration: &mut RegisteredCall) -> Self {
        let mut teardown = Self::new(client, registration);
        teardown.terminate_only_if_admitted = true;
        teardown
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for GroupOfferTeardown {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let registry = self.registry.clone();
        let call_id = self.call_id.clone();
        let call_creator = self.call_creator.clone();
        let generation = self.generation;
        let terminate_only_if_admitted = self.terminate_only_if_admitted;
        let epoch = self.epoch;
        let runtime = client.runtime();
        runtime
            .spawn(Box::pin(async move {
                // Claim this exact setup while holding the call-id transition lane through the
                // terminal send. A replacement either wins first (and suppresses this stale
                // terminate) or waits until the old call-scoped terminate is on the wire.
                let _transition = client.lock_answer_transition(&call_id).await;
                let Some(phase) = registry.remove_if_current_with_phase(&call_id, generation)
                else {
                    return;
                };
                if (terminate_only_if_admitted && phase == CallPhase::WaitingRoom)
                    || client.call_state().ensure_epoch(epoch).is_err()
                {
                    return;
                }
                leave_group_call_bounded(&*client, &call_id, &call_creator).await;
            }))
            .detach();
    }
}

impl AnswerTeardown {
    #[cfg(test)]
    fn new(client: &Client, registration: &RegisteredCall) -> Self {
        Self {
            epoch: client.call_state().epoch(),
            client: client_weak(client),
            host: None,
            registry: registration.registry.clone(),
            call_id: registration.call_id.clone(),
            peer_jid: registration.peer_jid.clone(),
            call_creator: registration.call_creator.clone(),
            generation: registration.generation,
            armed: false,
            claimed: false,
            transition: None,
            local_only_on_cancel: false,
            #[cfg(test)]
            cleanup_completed: None,
        }
    }

    fn for_host(host: &Arc<dyn DirectCallHost>, registration: &RegisteredCall) -> Self {
        Self {
            epoch: host.call_state().epoch(),
            client: std::sync::Weak::new(),
            host: Some(Arc::downgrade(host)),
            registry: registration.registry.clone(),
            call_id: registration.call_id.clone(),
            peer_jid: registration.peer_jid.clone(),
            call_creator: registration.call_creator.clone(),
            generation: registration.generation,
            armed: false,
            claimed: false,
            transition: None,
            local_only_on_cancel: false,
            #[cfg(test)]
            cleanup_completed: None,
        }
    }

    fn arm(&mut self) {
        self.armed = true;
    }

    fn disarm(&mut self) {
        self.armed = false;
        self.claimed = false;
        self.transition = None;
        #[cfg(test)]
        if let Some(completed) = self.cleanup_completed.take() {
            let _ = completed.try_send(());
        }
    }

    async fn terminate(&mut self, client: &dyn DirectCallHost) {
        if !self.armed {
            return;
        }
        // Store the owned guard in `self`: if this future is cancelled during the terminal write,
        // Drop can move the still-held lane into its detached retry without reopening the race.
        self.transition = Some(client.lock_answer_transition(&self.call_id).await);
        if client.call_state().epoch() != self.epoch {
            self.disarm();
            return;
        }
        if self
            .registry
            .remove_if_current(&self.call_id, self.generation)
        {
            self.claimed = true;
            send_answer_terminate(client, &self.call_id, &self.peer_jid, &self.call_creator).await;
        }
        self.disarm();
    }
}

impl Drop for AnswerTeardown {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.local_only_on_cancel {
            cancel_start_registration(&self.registry, &self.call_id, self.generation);
            self.disarm();
            return;
        }
        let client: Option<Arc<dyn DirectCallHost>> = self
            .host
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .or_else(|| {
                self.client
                    .upgrade()
                    .map(|client| client as Arc<dyn DirectCallHost>)
            });
        let Some(client) = client else {
            return;
        };
        if client.call_state().epoch() != self.epoch {
            return;
        }
        let epoch = self.epoch;
        let call_id = self.call_id.clone();
        let peer_jid = self.peer_jid.clone();
        let call_creator = self.call_creator.clone();
        let registry = self.registry.clone();
        let generation = self.generation;
        let claimed = self.claimed;
        let transition = self.transition.take();
        #[cfg(test)]
        let completed = self.cleanup_completed.take();
        let runtime = client.runtime();
        runtime
            .spawn(Box::pin(async move {
                let _transition = match transition {
                    Some(transition) => transition,
                    None => client.lock_answer_transition(&call_id).await,
                };
                if client.call_state().epoch() != epoch {
                    return;
                }
                if claimed || registry.remove_if_current(&call_id, generation) {
                    send_answer_terminate(&*client, &call_id, &peer_jid, &call_creator).await;
                }
                #[cfg(test)]
                if let Some(completed) = completed {
                    let _ = completed.try_send(());
                }
            }))
            .detach();
    }
}

/// Send `peer_jid` a bare `<terminate>` for `call_id`, logging (not returning) a send failure.
pub async fn send_answer_terminate(
    client: &dyn DirectCallHost,
    call_id: &str,
    peer_jid: &Jid,
    call_creator: &Jid,
) {
    let id = client.generate_request_id();
    let stanza = build_terminate(&TerminateParams {
        call_id,
        to: peer_jid,
        id: Some(&id),
        call_creator,
        reason: None,
    });
    if let Err(error) = client.send_node(stanza).await {
        warn!("voip: failed to terminate peer after answer failed call_id={call_id}: {error}");
    }
}

/// Attach media to an already-registered generation by driving the backend's `open`.
///
/// This is the sole media startup path: the facade builds the neutral spec and opening context,
/// hands its own video plumbing and event stream to the backend, and lets `open` own the engine
/// and the drive loop. The `CallHandle` reads the session's stream and holds the session.
/// Map a backend setup failure onto the call error surface: transport failures stay
/// `CallError::Connect` (the relay never came up), everything else is `CallError::Setup`.
fn map_setup_error(error: wacore::voip_control::MediaSetupError) -> CallError {
    match error {
        wacore::voip_control::MediaSetupError::Connect(reason) => CallError::Connect(reason),
        // Unwrap one layer, never serialize the type into itself: `Backend` already carries the
        // reason string, so formatting the whole error would stack "call setup failed: media
        // session setup failed: ..." on every provider refusal crossing the seam twice.
        wacore::voip_control::MediaSetupError::Backend(reason) => CallError::Setup(reason),
        other => CallError::Setup(other.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
async fn open_registered_media(
    client: &Client,
    registration: &RegisteredCall,
    spec: wacore::voip_control::MediaSessionSpec,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
    group_epoch: Option<(u32, Vec<u8>)>,
    initial_codec: Option<AudioCodec>,
) -> Result<CallHandle, CallError> {
    let mut handle = open_registered_media_host(
        client.direct_host()?,
        registration,
        spec,
        audio,
        video,
        group_epoch,
        initial_codec,
    )
    .await?;
    handle.client = client_weak(client);
    Ok(handle)
}

#[allow(clippy::too_many_arguments)]
async fn open_registered_media_host(
    client: Arc<dyn DirectCallHost>,
    registration: &RegisteredCall,
    mut spec: wacore::voip_control::MediaSessionSpec,
    audio: AudioEndpoints,
    video: Option<VideoEndpoints>,
    group_epoch: Option<(u32, Vec<u8>)>,
    initial_codec: Option<AudioCodec>,
) -> Result<CallHandle, CallError> {
    registration.ensure_current()?;
    let registry = registration.registry.clone();
    let muted = Arc::new(AtomicBool::new(false));
    // The handle reads the session's own public stream: the callee's accept-time signaling (peer
    // video states racing the answer) lands in the same queue as the drive loop's media events.
    let session = registry
        .media_session(&registration.call_id, registration.generation)
        .ok_or(CallError::CallEndedDuringSetup)?;
    let ev_rx = session.subscribe();
    let video_shared = Arc::new(VideoShared::new());
    // The handle's video plumbing is created before media exists (so a dormant handle can steer),
    // so its loop halves are taken here and handed to `open`, which must use them.
    let (video_in, timed_video_in, video_ctl) = video_shared.take_receivers();
    let video_ctl_sender = video_shared.ctl_tx.clone();
    let (video_out, video_out_rx) = async_channel::bounded::<VideoFrame>(VIDEO_OUT_CHANNEL_CAP);
    // Drain the loop's output into whatever sink is currently attached (swappable mid-call).
    let sink_slot = video_shared.sink_slot.clone();
    let generation = registration.generation;
    client.runtime().spawn_detached(Box::pin(async move {
        while let Ok(mut frame) = video_out_rx.recv().await {
            frame.generation = generation;
            let tx = sink_slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(tx) = tx {
                let _ = tx.try_send(frame);
            }
        }
    }));
    if let Some(v) = &video {
        // `.video()` from the start: attach the endpoints now.
        video_shared.attach_endpoints(&*client, &v.source, &v.sink, registration.ended.clone());
        video_shared.send_control(VideoControl::Enable);
    }

    spec.audio = audio.config();
    spec.enable_video = video.is_some();

    let ctx = wacore::voip_control::MediaOpenContext::builder()
        .audio(audio.into_ports())
        .on_media_connected(registry.direct_media_connected_hook(spec.key.clone()))
        .video_channels(
            wacore::voip_control::MediaVideoChannels::builder()
                .control(video_ctl)
                .control_sender(video_ctl_sender)
                .video_in(video_in)
                .timed_video_in(timed_video_in)
                .video_out(video_out)
                .build(),
        )
        // Incoming, group, and call-link paths retain the offer's rotation the same way the
        // outgoing path does; replay it at open so the first frames are stamped.
        .peer_video_orientations(
            registry
                .peer_video_orientations(&registration.call_id, registration.generation)
                .unwrap_or_default(),
        )
        // The handle steers this channel from dormancy, so its teardown travels with the open
        // like the outgoing hook does. Upgrade paths replace it via `set_video_teardown`.
        .maybe_video_teardown(video.is_some().then(|| video_teardown_hook(&video_shared)))
        .muted(muted.clone())
        .maybe_group_epoch(group_epoch.map(|(transaction_id, epoch)| {
            (
                transaction_id,
                wacore::voip_control::MediaGroupEpoch::new(epoch),
            )
        }))
        .maybe_initial_codec(initial_codec)
        .build();
    // Race the backend's setup against the call ending, mirroring the outgoing path: a hangup,
    // peer terminate, or disconnect landing mid-dial drops the in-flight `open` future with it
    // instead of holding callKey, credentials, and engine until the dial ceiling. The open future
    // is cancellation-safe, so nothing detached survives the drop.
    let backend = registry.backend();
    let open = backend.open(spec, ctx);
    let ending = registration.ended.wait();
    futures::pin_mut!(open, ending);
    let result = match futures::future::select(open, ending).await {
        futures::future::Either::Left((result, _)) => result,
        // Ended mid-setup: the loser `open` future drops here, aborting the in-flight dial.
        // `Connect`, mirroring the outgoing race arm: the relay never came up because the call
        // went away first, which is transport failure, not a setup bug.
        futures::future::Either::Right(((), _)) => {
            registry.remove_if_current(&registration.call_id, registration.generation);
            registration.ended.notify();
            return Err(CallError::Connect("call ended during relay connect".into()));
        }
    };
    // A failed open is a setup failure, not a local hangup: record it now, or the caller's
    // registration guard drops the entry with the `Local` default when `close` runs.
    // The ended-race arm above is external cancellation, not a failure, so it records nothing.
    if let Err(error) = result {
        registry.set_close_reason(
            &registration.call_id,
            registration.generation,
            wacore::voip_control::MediaCloseReason::SetupFailed(error.to_string()),
        );
        return Err(map_setup_error(error));
    }
    // The open awaited the relay dial, so the call may have ended or been superseded while it
    // waited: returning the handle now would hand out a stale generation, and the backend would
    // have installed its drive task after the teardown. Close what open started and report the
    // end instead.
    if !registry.is_current(&registration.call_id, registration.generation) {
        session.close(wacore::voip_control::MediaCloseReason::Local);
        return Err(CallError::CallEndedDuringSetup);
    }

    Ok(CallHandle {
        voice_chat: false,
        call_id: registration.call_id.clone(),
        generation: registration.generation,
        peer_jid: registration.peer_jid.clone(),
        call_creator: registration.call_creator.clone(),
        client_registry: client.call_registry(),
        pending_outgoing_calls: client.call_state().pending_outgoing_calls.clone(),
        client: std::sync::Weak::new(),
        host: Some(Arc::downgrade(&client)),
        muted,
        video: video_shared,
        events: Arc::new(std::sync::Mutex::new(Some(ev_rx))),
        ended: registration.ended.clone(),
        media: Some(session),
    })
}

/// Outbound video AU backlog before the source feed back-pressures (AUs are large; keep it short).
const VIDEO_IN_CHANNEL_CAP: usize = 4;
/// Inbound video AU backlog between the drive loop and the sink forwarder.
const VIDEO_OUT_CHANNEL_CAP: usize = 8;
/// `dec` we advertise on an upgrade request (what we can decode).
const VIDEO_DEC_REQUEST: &str = "H264";
/// `dec` WA Web advertises on an UpgradeAccept.
const VIDEO_DEC_ACCEPT: &str = "H264,AV1";
/// WA's native upgrade timer downgrades an unanswered request after five seconds.
///
/// Published because it is a cross-crate contract: clients arm their own
/// answer-wait against it (a full second under, so device-close latency
/// cannot lose the race), and a value they cannot see is one they hardcode
/// around instead of coordinate with.
pub const VIDEO_UPGRADE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum VideoUpgradeRole {
    Initiate,
    Accept(VideoUpgradeToken),
}

/// Per-call video plumbing shared between the [`CallHandle`], the registry (signaling handler),
/// and the drive loop. Created for EVERY call at registration time — idle channels cost nothing,
/// and a mid-call upgrade must not have to rebuild the media task.
pub(crate) struct VideoShared {
    /// Mid-call video-plane control into the drive loop (Enable/Disable/SetOrientation).
    ctl_tx: VideoControlSender,
    /// Outbound AUs into the drive loop; a `VideoFeed` pumps the attached source into it.
    in_tx: async_channel::Sender<Vec<u8>>,
    /// Optional capture-timestamped AUs, kept separate so the legacy source channel remains ABI
    /// compatible for callers that only provide a fixed cadence.
    timed_in_tx: async_channel::Sender<VideoInput>,
    /// The CURRENTLY attached sink (swappable: upgrade attaches, downgrade clears). The
    /// out-forwarder task reads it per frame.
    sink_slot: Arc<std::sync::Mutex<Option<async_channel::Sender<VideoFrame>>>>,
    /// The live source feed, aborted on downgrade/replacement.
    feed: std::sync::Mutex<Option<wacore::runtime::AbortHandle>>,
    generation: AtomicU64,
    /// Receiver halves parked until `backend.open` takes them into the drive loop.
    receivers: std::sync::Mutex<Option<VideoReceivers>>,
}

/// The drive-loop halves of the video channels: (outbound AUs, plane control).
type VideoReceivers = (
    async_channel::Receiver<Vec<u8>>,
    async_channel::Receiver<VideoInput>,
    VideoControlReceiver,
);

impl VideoShared {
    fn new() -> Self {
        let (ctl_tx, ctl_rx) = video_control_channel();
        let (in_tx, in_rx) = async_channel::bounded::<Vec<u8>>(VIDEO_IN_CHANNEL_CAP);
        let (timed_in_tx, timed_in_rx) = async_channel::bounded::<VideoInput>(VIDEO_IN_CHANNEL_CAP);
        Self {
            ctl_tx,
            in_tx,
            timed_in_tx,
            sink_slot: Arc::new(std::sync::Mutex::new(None)),
            feed: std::sync::Mutex::new(None),
            generation: AtomicU64::new(0),
            receivers: std::sync::Mutex::new(Some((in_rx, timed_in_rx, ctl_rx))),
        }
    }

    /// The drive-loop halves. After the one real take (the backend's open), fresh closed
    /// channels are returned defensively — their arms disable themselves in the driver.
    fn take_receivers(&self) -> VideoReceivers {
        self.receivers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_else(|| {
                let (_ctl_tx, ctl_rx) = video_control_channel();
                (
                    async_channel::bounded(1).1,
                    async_channel::bounded(1).1,
                    ctl_rx,
                )
            })
    }

    fn send_control(&self, control: VideoControl) {
        let _ = self.ctl_tx.send(control);
    }

    /// Attach (or replace) the consumer's endpoints: the sink becomes the forwarder's target and a
    /// fresh `VideoFeed` pumps the source; a previous feed is aborted (its source is released).
    fn attach_endpoints(
        &self,
        client: &dyn DirectCallHost,
        source: &Arc<dyn VideoSource>,
        sink: &Arc<dyn VideoSink>,
        ended: Arc<EndedFlag>,
    ) {
        // Retire queued AUs before replacing the source. The driver drains legacy input and
        // generation filtering retires timestamped frames that race with the control.
        let timed_source = source.timed_frames();
        let old = self.feed.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(old) = old {
            old.abort();
            self.send_control(if timed_source.is_some() {
                VideoControl::Disable
            } else {
                VideoControl::DisableKeepLegacy
            });
        }
        let generation = self
            .generation
            .fetch_add(1, PortableOrdering::Relaxed)
            .wrapping_add(1);
        self.send_control(VideoControl::SetInputGeneration(generation));
        // Queue timing before the feed can make an AU ready. The driver's control arm is biased
        // ahead of media, so the first RTP timestamp already uses the source's cadence.
        self.send_control(VideoControl::SetTimestampStride(
            source.rtp_timestamp_stride(),
        ));
        *self.sink_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink.playout());
        let handle = if let Some(src) = timed_source {
            let feed = TimedVideoFeed {
                source: source.clone(),
                src,
                out: self.timed_in_tx.clone(),
                ended,
                generation,
            };
            client.runtime().spawn(Box::pin(feed.run()))
        } else {
            let feed = VideoFeed {
                source: source.clone(),
                src: source.frames(),
                out: self.in_tx.clone(),
                ended,
            };
            client.runtime().spawn(Box::pin(feed.run()))
        };
        *self.feed.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }

    /// Release the endpoints (downgrade / refused upgrade): the source feed is aborted, the sink is
    /// dropped, and the drive loop's video plane is disabled so it stops emitting/decoding video.
    fn detach_endpoints(&self) {
        self.detach_source();
        self.detach_sink();
    }

    /// Drop the local capture feed and gate outbound video off the wire. Inbound keeps decoding,
    /// so stopping our camera does not lose the picture we are watching.
    fn detach_source(&self) {
        let feed = self.feed.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(feed) = feed {
            feed.abort();
        }
        self.send_control(VideoControl::DisableOutbound);
    }

    /// Drop the attached sink and disable the whole video plane.
    fn detach_sink(&self) {
        *self.sink_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.send_control(VideoControl::Disable);
    }
}

/// A registry teardown hook that releases codec endpoints on refusal or call termination.
fn video_teardown_hook(video: &Arc<VideoShared>) -> VideoTeardownHook {
    let video = video.clone();
    Box::new(move || video.detach_endpoints())
}

/// Drop a stale pending upgrade's endpoints and gate local capture off the
/// wire, keeping the inbound sink: the direction-local abort runs while the
/// peer is still video, so the remote picture must keep flowing. The terminal
/// teardown hook stays armed for hangup, which still takes the whole plane.
fn release_local_video_source(
    pending_outgoing_calls: &std::sync::Mutex<std::collections::HashMap<String, PendingOutgoing>>,
    video: &VideoShared,
    call_id: &str,
    generation: u64,
) {
    let pending_video = {
        // This synchronous map is shared with non-async setup paths; its lock covers only one
        // lookup/take and is never held across an await.
        let mut pending = pending_outgoing_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.video.take())
    };
    drop(pending_video);
    video.detach_source();
}

fn release_video_endpoints(
    registry: &wacore::voip_control::registry::CallRegistry,
    pending_outgoing_calls: &std::sync::Mutex<std::collections::HashMap<String, PendingOutgoing>>,
    video: &VideoShared,
    call_id: &str,
    generation: u64,
) {
    let pending_video = {
        // This synchronous map is shared with non-async setup paths; its lock covers only one
        // lookup/take and is never held across an await.
        let mut pending = pending_outgoing_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.video.take())
    };
    drop(pending_video);
    if !registry.run_video_teardown(call_id, generation) {
        video.detach_endpoints();
    }
}

/// Forwards encoded AUs from the consumer's source into the drive loop. Bounded on the call's
/// `ended` flag as well as the channels, so a source that stops producing after the call ends
/// can't park this task on `recv()` forever.
struct VideoFeed {
    source: Arc<dyn VideoSource>,
    src: async_channel::Receiver<Vec<u8>>,
    out: async_channel::Sender<Vec<u8>>,
    ended: Arc<EndedFlag>,
}

struct TimedVideoFeed {
    source: Arc<dyn VideoSource>,
    src: async_channel::Receiver<TimedVideoFrame>,
    out: async_channel::Sender<VideoInput>,
    ended: Arc<EndedFlag>,
    generation: u64,
}

impl TimedVideoFeed {
    async fn run(self) {
        use futures::FutureExt;
        let _source = self.source;
        loop {
            let ended = self.ended.wait().fuse();
            let recv = self.src.recv().fuse();
            futures::pin_mut!(ended, recv);
            let frame = futures::select_biased! {
                _ = ended => break,
                frame = recv => match frame {
                    Ok(frame) => frame,
                    Err(_) => break,
                },
            };
            let ended = self.ended.wait().fuse();
            let send = self
                .out
                .send(
                    VideoInput::builder()
                        .data(frame.data)
                        .timestamp(frame.timestamp)
                        .generation(self.generation)
                        .orientation(frame.orientation)
                        .maybe_captured_at(frame.captured_at)
                        .build(),
                )
                .fuse();
            futures::pin_mut!(ended, send);
            futures::select_biased! {
                _ = ended => break,
                res = send => {
                    if res.is_err() {
                        break;
                    }
                }
            }
        }
    }
}

impl VideoFeed {
    async fn run(self) {
        use futures::FutureExt;
        let _source = self.source;
        loop {
            let ended = self.ended.wait().fuse();
            let recv = self.src.recv().fuse();
            futures::pin_mut!(ended, recv);
            let au = futures::select_biased! {
                _ = ended => break,
                au = recv => match au {
                    Ok(au) => au,
                    Err(_) => break,
                },
            };
            // Await the send (the bounded channel back-pressures a source that outruns the wire),
            // but race it against `ended` too: a dormant call whose 4-AU queue filled before
            // the backend's open drained it would otherwise park here forever past teardown.
            let ended = self.ended.wait().fuse();
            let send = self.out.send(au).fuse();
            futures::pin_mut!(ended, send);
            futures::select_biased! {
                _ = ended => break,
                res = send => {
                    if res.is_err() {
                        break;
                    }
                }
            }
        }
    }
}

/// Forwards mic frames to the engine, zeroing them while muted. Zeroing (vs. dropping) keeps the
/// media stream fed: the engine turns an exact-zero frame into a one-byte DTX comfort-noise packet,
/// so the relay's consent-freshness timer never sees a gap (a gap makes the peer re-negotiate).
#[cfg(all(test, feature = "voip-engine-wacore"))]
struct MuteFeed {
    src: async_channel::Receiver<Vec<i16>>,
    out: async_channel::Sender<Vec<i16>>,
    muted: Arc<AtomicBool>,
}

#[cfg(all(test, feature = "voip-engine-wacore"))]
impl MuteFeed {
    async fn run(self) {
        while let Ok(mut frame) = self.src.recv().await {
            if self.muted.load(Ordering::Relaxed) && frame.len() == WA_FRAME_SAMPLES {
                // Exact-zero in place: the engine's mute fast-path keys on an all-zero 960 frame.
                frame.fill(0);
            }
            // A dropped receiver (call torn down) stops the feed.
            if self.out.send(frame).await.is_err() {
                break;
            }
        }
    }
}

/// A sticky one-shot "call ended" signal. Unlike a bare edge-triggered `Event`, a `wait()` that
/// arrives AFTER the notification still returns at once (the flag stays set), so a stale handle whose
/// task already ended -- e.g. one superseded by a same-call-id replacement -- never parks forever.
#[derive(Default)]
struct EndedFlag {
    done: AtomicBool,
    event: event_listener::Event,
}

impl EndedFlag {
    fn notify(&self) {
        self.done.store(true, Ordering::SeqCst);
        self.event.notify(usize::MAX);
    }

    async fn wait(&self) {
        // Listen BEFORE the flag check so a notify in the gap still wakes us.
        let listener = self.event.listen();
        if self.done.load(Ordering::SeqCst) {
            return;
        }
        listener.await;
    }
}

/// What [`CallHandle::terminate`] achieved. The local side is down in every case; the variants only
/// say how much the peer learned, so a consumer can log a silent hangup without having to handle an
/// error in order to end a call.
#[derive(Debug)]
#[non_exhaustive]
pub enum CallTermination {
    /// `<terminate>` went out to every address this call had to reach.
    PeerNotified,
    /// Some of a still-ringing call's devices were told and the rest could not be confirmed, so those
    /// may keep ringing until their own transport gives up. The local side is down either way.
    /// `unconfirmed` is not the same as undelivered: a send can fail after bytes reach the wire.
    PartlyNotified { notified: usize, unconfirmed: usize },
    /// No send was confirmed, so the peer may keep ringing or talking until its own transport gives
    /// up. Carries why the send failed; it may still have reached the wire.
    LocalOnly(CallError),
    /// The call was already over (peer terminate, superseded handle, earlier local teardown): nothing
    /// was sent and nothing was torn down.
    AlreadyEnded,
}

impl CallTermination {
    /// Whether every address this call had to reach was confirmed sent. `false` for a partial fan-out
    /// too, so match on [`CallTermination::PartlyNotified`] to tell that apart from a silent hangup.
    pub fn peer_notified(&self) -> bool {
        matches!(self, Self::PeerNotified)
    }
}

struct DirectHandleTeardown<'a> {
    host: &'a dyn DirectCallHost,
    call_id: &'a str,
    generation: u64,
}
impl Drop for DirectHandleTeardown<'_> {
    fn drop(&mut self) {
        super::direct::terminate_local_if_current(self.host, self.call_id, self.generation);
    }
}

/// Opaque handle to a live call. Drop does NOT end the call (the driver task owns its own lifetime);
/// call [`terminate`](Self::terminate) to end it. No public fields, so the surface can grow without
/// breaking callers. `Clone` is cheap (shared `Arc` state); every clone controls the SAME live call.
#[derive(Clone)]
pub struct CallHandle {
    voice_chat: bool,
    call_id: String,
    /// The registry generation this handle owns, so hangup only tears down THIS call and not a
    /// same-call-id replacement (glare/retry) that superseded it.
    generation: u64,
    /// The call's peer and creator, kept so a consumer can drive `voip().terminate(..)` straight off
    /// the handle without separately tracking the signaling metadata. `peer_jid` is the bare LID the
    /// offer rang; `peer_jid()` upgrades it to the answering device once an `<accept>` arrives.
    peer_jid: Jid,
    call_creator: Jid,
    client_registry: Arc<wacore::voip_control::registry::CallRegistry>,
    /// The same map `voip().call()` parked this call's relay-attach material in. A dormant outgoing
    /// hangup (engine not yet attached) must drop its entry here AND notify `ended` itself, since no
    /// engine task exists yet to fire the drop-guard.
    pending_outgoing_calls:
        Arc<std::sync::Mutex<std::collections::HashMap<String, PendingOutgoing>>>,
    /// Weak so a lingering handle can't keep the client alive; upgraded to send `<video>` stanzas.
    client: std::sync::Weak<Client>,
    host: Option<std::sync::Weak<dyn DirectCallHost>>,
    muted: Arc<AtomicBool>,
    video: Arc<VideoShared>,
    // Acquisition belongs to the call, not to any one handle clone.
    events: Arc<std::sync::Mutex<Option<async_channel::Receiver<CallEvent>>>>,
    ended: Arc<EndedFlag>,
    /// The media session this call reserved. Held so counters are read through the seam
    /// (`VoipMediaSession::stats`) rather than a parallel cell, and so the handle can steer video
    /// without reaching into a backend.
    media: Option<Arc<dyn VoipMediaSession>>,
}

fn ensure_group_invite_capacity(
    snapshot: &GroupCallUpdate,
    existing_only: bool,
) -> Result<(), CallError> {
    if !existing_only && snapshot.participants.len() >= GROUP_CALL_MAX_PARTICIPANTS {
        return Err(CallError::Media("group participant limit reached"));
    }
    let connected = snapshot
        .participants
        .iter()
        .filter(|participant| participant.state.as_deref() == Some("connected"))
        .count();
    if snapshot.connected_limit != 0 && connected >= snapshot.connected_limit as usize {
        return Err(CallError::Media(
            "group connected-participant limit reached",
        ));
    }
    Ok(())
}

fn group_invite_target_matches(
    participant: &GroupCallParticipant,
    target: &Jid,
    requested_target: &Jid,
) -> bool {
    let matches = |candidate: &Jid| {
        [target, requested_target]
            .iter()
            .any(|identity| candidate.user == identity.user && candidate.server == identity.server)
    };
    matches(&participant.jid)
        || participant.pn.as_ref().is_some_and(matches)
        || participant
            .devices
            .iter()
            .any(|device| matches(&device.jid))
}

fn current_group_invite_offer_context(
    registry: &wacore::voip_control::registry::CallRegistry,
    call_id: &str,
    generation: u64,
    target: &Jid,
    requested_target: &Jid,
    existing_only: bool,
) -> Result<(Vec<GroupCallParticipant>, bool), CallError> {
    if let Some(state) = registry.group_state_if_current(call_id, generation)
        && let Some(snapshot) = state.snapshot()
    {
        let member = snapshot
            .participants
            .iter()
            .find(|participant| group_invite_target_matches(participant, target, requested_target));
        ensure_group_invite_capacity(snapshot, existing_only)?;
        let participants = if existing_only {
            let member =
                member.ok_or(CallError::Media("ring target does not belong to the call"))?;
            if member.state.as_deref() == Some("connected") {
                return Err(CallError::Media("ring target is already connected"));
            }
            snapshot
                .participants
                .iter()
                .filter(|participant| {
                    participant.state.as_deref() == Some("connected")
                        && !group_invite_target_matches(participant, target, requested_target)
                })
                .cloned()
                .collect::<Vec<_>>()
        } else {
            if member.is_some() {
                return Err(CallError::Media(
                    "invite target already belongs to the call",
                ));
            }
            snapshot
                .participants
                .iter()
                .filter(|participant| participant.state.as_deref() == Some("connected"))
                .cloned()
                .collect()
        };
        return Ok((participants, snapshot.media == "video"));
    }
    if existing_only {
        return Err(CallError::Media(
            "ring target does not belong to an authoritative group roster",
        ));
    }
    let session = registry
        .snapshot_if_current(call_id, generation)
        .ok_or(CallError::Media("call is no longer active"))?;
    let participants = registry
        .group_invite_fallback_roster(call_id, generation)
        .ok_or(CallError::Media(
            "active device capabilities are not ready for group promotion",
        ))?;
    Ok((participants, session.is_video()))
}

fn group_video_upgrade_allowed(group: &wacore::voip_control::group::GroupCallState) -> bool {
    !group
        .waiting_room()
        .is_some_and(|room| room.media == CallLinkMedia::Audio)
        && group
            .snapshot()
            .is_some_and(|snapshot| snapshot.media == "video")
}

impl CallHandle {
    /// The call-id this handle controls.
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// The signaling phase owned by this handle's registry generation.
    ///
    /// `None` means this generation was removed or superseded. A same-call-id
    /// replacement never supplies this handle's phase. This is a signaling
    /// snapshot, not proof that media is flowing; use [`Self::media_stats`] for
    /// media diagnostics.
    pub fn phase(&self) -> Option<CallPhase> {
        self.client_registry
            .phase_if_current(&self.call_id, self.generation)
    }

    /// Whether this direct call has reached accepted media readiness.
    ///
    /// Readiness means a constructed media plane and an allocated relay, plus validated acceptance
    /// and installed receive keys for an outgoing call (or sent acceptance for an incoming call).
    /// It does not prove that RTP arrived or audio was heard. The snapshot survives event queue
    /// backpressure and stays true across relay reconnects until this generation ends, is replaced,
    /// or becomes a group call. An external backend must invoke `MediaOpenContext::on_media_connected`
    /// to publish readiness. False before readiness and for group calls.
    pub fn media_connected(&self) -> bool {
        self.client_registry
            .media_connected_if_current(&self.call_id, self.generation)
    }

    /// Media counters for this call: what arrived, what was discarded, and where.
    ///
    /// All-zero until the media plane attaches, and additive after that; sample twice and subtract
    /// for a rate. Pair it with [`wacore::voip_control::CallEvent::AudioSilent`], which fires on its own
    /// when packets keep arriving and none of them becomes sound: the event says a call is silent
    /// and these counters say why.
    ///
    /// **Readable after the call ends**, which is the point: the drive loop publishes once more on
    /// its way out, and this handle holds the cell itself, so the natural moment to inspect a call
    /// that carried nothing -- right after [`wait_ended`](Self::wait_ended) -- returns the final
    /// counters rather than zeroes.
    pub fn media_stats(&self) -> wacore::voip_control::media_stats::CallMediaStats {
        self.media
            .as_ref()
            .map(|media| media.stats())
            .unwrap_or_default()
    }

    /// The peer captured when this handle was created.
    ///
    /// For a direct outgoing call, this is the builder's resolved offer target, not the device
    /// selected by an inbound accept. It does not change after acceptance, group promotion or
    /// teardown, and does not consult the identity cache. Use [`Self::peer_jid`] for signaling.
    pub fn initial_peer_jid(&self) -> &Jid {
        &self.peer_jid
    }

    /// The peer this call is with, as the `<terminate>` target. For an outgoing call this is the
    /// call-scoped JID after an ad-hoc group promotion, otherwise the callee device that answered
    /// (learned from the inbound `<accept>`) once one has, since direct-call signaling is addressed
    /// per device. Before either transition it is the bare peer the offer rang.
    pub fn peer_jid(&self) -> Jid {
        if self
            .client_registry
            .group_state_if_current(&self.call_id, self.generation)
            .is_some()
        {
            return Jid::new(&self.call_id, Server::Call);
        }
        self.client_registry
            .answering_device_if_current(&self.call_id, self.generation)
            .unwrap_or_else(|| self.peer_jid.clone())
    }

    /// Every address a `<terminate>` for this call must reach. One, except while an outgoing call is
    /// still ringing: call signaling is routed per device and the server does not fan a terminate
    /// out, so until one device answers, every device the offer rang has to be told.
    fn terminate_targets(&self) -> Vec<Jid> {
        if self
            .client_registry
            .group_state_if_current(&self.call_id, self.generation)
            .is_some()
        {
            return vec![Jid::new(&self.call_id, Server::Call)];
        }
        // One snapshot for both: read separately, an `<accept>` landing between them sets the
        // answerer and drains the rung set, leaving neither read holding a target.
        let Some(session) = self
            .client_registry
            .snapshot_if_current(&self.call_id, self.generation)
        else {
            return vec![self.peer_jid.clone()];
        };
        if let Some(device) = session.answering_device {
            return vec![device];
        }
        if !session.ring_devices.is_empty() {
            return session.ring_devices;
        }
        vec![self.peer_jid.clone()]
    }

    /// The call's creator JID, as carried in the signaling (needed by `voip().terminate(..)`).
    pub fn call_creator(&self) -> &Jid {
        &self.call_creator
    }

    /// Latest transaction-ordered group state, including waiting-room and participant controls.
    pub fn group_state(&self) -> Option<wacore::voip_control::group::GroupCallState> {
        self.client_registry
            .group_state_if_current(&self.call_id, self.generation)
    }

    /// Invite a user who does not yet belong to the current authoritative roster.
    pub async fn invite_participant(&self, target: &Jid) -> Result<(), CallError> {
        self.send_participant_invite(target, false, false).await
    }

    /// Ring a disconnected user already present in the current authoritative roster.
    pub async fn ring_participant(&self, target: &Jid) -> Result<(), CallError> {
        self.send_participant_invite(target, true, false).await
    }

    /// Notify one member without ringing.
    pub async fn wave_participant(&self, target: &Jid) -> Result<(), CallError> {
        if !self.voice_chat {
            return Err(CallError::Media("wave requires a voice chat"));
        }
        self.send_participant_invite(target, false, true).await
    }

    /// Notify the whole group using the current membership.
    pub async fn wave_all(&self) -> Result<(), CallError> {
        if !self.voice_chat {
            return Err(CallError::Media("wave requires a voice chat"));
        }
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        let group = self
            .group_state()
            .and_then(|state| state.snapshot()?.group_jid.clone())
            .ok_or(CallError::Media("no voice chat group"))?;
        let phash = voice_chat_phash(&*client, &group).await?;
        let own = client.own_lid().ok_or(CallError::Media("no own LID"))?;
        let participant =
            GroupCallParticipant::new(own.to_non_ad(), vec![GroupCallDevice::new(own)]);
        let node = build_voice_chat_offer(
            &InitialGroupOfferParams {
                call_id: &self.call_id,
                id: &client.generate_request_id(),
                call_creator: &self.call_creator,
                group_jid: Some(&group),
                participants: &[participant],
                audio_rate: 16_000,
                video: false,
            },
            VoiceChatOffer::WaveAll(&phash),
        )
        .map_err(|e| CallError::Response(e.to_string()))?;
        self.ensure_current()?;
        client.send_node(node).await
    }

    async fn send_participant_invite(
        &self,
        target: &Jid,
        existing_only: bool,
        wave: bool,
    ) -> Result<(), CallError> {
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        let group = client.as_group_host().ok_or(CallError::Media(
            "inviting needs a host implementing GroupCallHost",
        ))?;
        let requested_target = target.to_non_ad();
        if !is_group_call_user(&requested_target) {
            return Err(CallError::NoDevices);
        }
        // An explicit LID is the member's address already, as in group startup; only a PN needs
        // resolving, and the resolver must never swap one LID for another.
        let target = if requested_target.server == Server::Lid {
            requested_target.clone()
        } else {
            client
                .resolve_peer(&requested_target)
                .await
                .map_err(|_| CallError::NoDevices)?
                .to_non_ad()
        };
        let (initial_participants, _) = current_group_invite_offer_context(
            &self.client_registry,
            &self.call_id,
            self.generation,
            &target,
            &requested_target,
            existing_only,
        )?;
        if initial_participants.is_empty() {
            return Err(CallError::Media("call has no connected invite roster"));
        }
        let devices = group.user_devices(std::slice::from_ref(&target)).await?;
        if devices.is_empty() {
            return Err(CallError::NoDevices);
        }
        let transition_lock = self
            .client_registry
            .group_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call is no longer active"))?;
        let _transition_guard = transition_lock.lock().await;
        self.ensure_current()?;
        let (participants, video) = current_group_invite_offer_context(
            &self.client_registry,
            &self.call_id,
            self.generation,
            &target,
            &requested_target,
            existing_only,
        )?;
        if participants.is_empty() {
            return Err(CallError::Media("call has no connected invite roster"));
        }
        let request_id = client.generate_request_id();
        let params = GroupInviteOfferParams {
            call_id: &self.call_id,
            id: &request_id,
            to: &target,
            call_creator: &self.call_creator,
            target_devices: &devices,
            participants: &participants,
            video,
            device_orientation: self.local_video_orientation(),
        };
        let node = if wave {
            build_voice_chat_wave(&params)
        } else {
            build_group_invite_offer(&params)
        }
        .map_err(|error| CallError::Response(error.to_string()))?;
        self.ensure_current()?;
        client.send_node(node).await?;
        Ok(())
    }

    /// Publish the local persistent raise/lower-hand state.
    pub async fn set_hand_raised(&self, raised: bool) -> Result<(), CallError> {
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        super::group_control::GroupControl::new(&client)
            .set_hand_raised_for_generation(
                &self.call_id,
                &self.call_creator,
                self.generation,
                raised,
            )
            .await
    }

    /// Send an RTC reaction; an empty string removes the local participant's previous reaction.
    pub fn send_reaction(&self, emoji: impl Into<String>) -> Result<(), CallError> {
        self.ensure_current()?;
        if self.client_registry.send_reaction_if_current(
            &self.call_id,
            self.generation,
            emoji.into(),
        ) {
            Ok(())
        } else {
            Err(CallError::Media("app-data stream is unavailable"))
        }
    }

    /// Switch the local video source role to screen sharing.
    pub async fn start_screen_share(&self, screen_share_id: Option<u32>) -> Result<(), CallError> {
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        super::group_control::GroupControl::new(&client)
            .set_screen_share_for_generation(
                &self.call_id,
                &self.call_creator,
                self.generation,
                ScreenShareState::Started,
                screen_share_id,
            )
            .await
    }

    /// Return the local video source role to the camera.
    pub async fn stop_screen_share(&self) -> Result<(), CallError> {
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        super::group_control::GroupControl::new(&client)
            .set_screen_share_for_generation(
                &self.call_id,
                &self.call_creator,
                self.generation,
                ScreenShareState::Stopped,
                None,
            )
            .await
    }

    /// Enable or disable approval for this call-link call.
    pub async fn set_approval_required(&self, enabled: bool) -> Result<(), CallError> {
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        super::group_control::GroupControl::new(&client)
            .set_approval_required_for_generation(
                &self.call_id,
                &self.call_creator,
                self.generation,
                enabled,
            )
            .await
    }

    /// Admit one waiting-room user.
    pub async fn admit_waiting_user(&self, user: &Jid) -> Result<(), CallError> {
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        super::group_control::GroupControl::new(&client)
            .admit_waiting_user_for_generation(
                &self.call_id,
                &self.call_creator,
                self.generation,
                user,
            )
            .await
    }

    /// Deny one waiting-room user.
    pub async fn deny_waiting_user(&self, user: &Jid) -> Result<(), CallError> {
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        super::group_control::GroupControl::new(&client)
            .deny_waiting_user_for_generation(
                &self.call_id,
                &self.call_creator,
                self.generation,
                user,
            )
            .await
    }

    /// Mute or unmute the local microphone and tell the other side.
    ///
    /// While muted the engine sends DTX comfort-noise (the stream stays fed) instead of gapping, so the
    /// peer doesn't re-negotiate the transport. This affects PCM audio only; encoded-audio callers must
    /// mute their external source.
    ///
    /// The state is announced as `<mute_v2>`, addressed like the rest of this call's signaling: the
    /// call scope for a group or call-link call, whose roster shows who is muted, and the device that
    /// answered for a direct call. Muting takes effect locally whatever becomes of the stanza, so an
    /// `Err` there means the peer still shows this side open while it is really muted. Unmuting waits
    /// for the announcement, so an `Err` there means the microphone is still muted. Dropping this
    /// future resolves the same way: the microphone is never left live while the peer shows it muted.
    ///
    /// An outgoing call nobody has answered yet is muted locally only: the state belongs to a call
    /// that does not exist on any of the devices still ringing. Once a device answers and the
    /// call's media is up, the current state is announced to that device on its own.
    pub async fn set_muted(&self, muted: bool) -> Result<(), CallError> {
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        // One ordered transition per call: two cloned handles muting at once would otherwise race,
        // and the older value could land on the wire after the newer one.
        let _transition = client.lock_answer_transition(&self.call_id).await;
        // Re-checked under the lane: a call that ended while we waited must report that, not the
        // `Ok(())` a live call still ringing gets.
        self.ensure_current()?;
        let Some(target) = self.mute_target() else {
            // Nobody to mislead: a call still ringing has no answered call anywhere to carry the
            // state. The media-connected hook announces it once a device has answered.
            self.muted.store(muted, Ordering::Relaxed);
            return Ok(());
        };
        // The two directions commit around the announcement rather than at one point, because either
        // half can be lost: the stanza to a failed send, the local half to a caller that drops this
        // future (a timeout, a `select!`) while the send is in flight. Muting applies first and
        // unmuting only once the announcement is out, so whatever is lost, the microphone is never
        // live while the peer is still showing this side muted.
        if muted {
            self.muted.store(true, Ordering::Relaxed);
        }
        super::direct::announce_muted_locked(
            &*client,
            &self.call_id,
            &target,
            &self.call_creator,
            self.generation,
            muted,
        )
        .await
        .inspect(|()| self.muted.store(muted, Ordering::Relaxed))
    }

    /// Where this call's mute state can land: the call scope once it is a group call, the peer device
    /// otherwise. An outgoing call has one only after an `<accept>` names the device that answered;
    /// an incoming call we answered has had the caller's device since the offer.
    fn mute_target(&self) -> Option<Jid> {
        if self
            .client_registry
            .group_state_if_current(&self.call_id, self.generation)
            .is_some()
        {
            return Some(Jid::new(&self.call_id, Server::Call));
        }
        let session = self
            .client_registry
            .snapshot_if_current(&self.call_id, self.generation)?;
        match session.direction {
            CallDirection::Incoming => Some(session.peer_jid),
            _ => session.answering_device,
        }
    }

    /// Whether the microphone is currently muted.
    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// The rotation to stamp on a `<video>` we are about to send. `0` for a call
    /// that has already gone: the stanza is on its way out either way, and an
    /// upright default is the one that cannot describe a rotation that never
    /// happened.
    fn local_video_orientation(&self) -> u8 {
        self.client_registry
            .local_video_orientation(&self.call_id, self.generation)
            .unwrap_or(0)
    }

    fn video_state_stanza(
        &self,
        client: &dyn DirectCallHost,
        peer: &Jid,
        state: VideoState,
    ) -> wacore_binary::Node {
        let dec = match state {
            VideoState::UpgradeAccept => Some(VIDEO_DEC_ACCEPT),
            VideoState::UpgradeRequestV2 | VideoState::Enabled => Some(VIDEO_DEC_REQUEST),
            _ => None,
        };
        // Each stanza needs its own ACK id and the current orientation.
        // Stopping has no direction to describe, even at rotation zero.
        build_video_state(&VideoStateParams {
            call_id: &self.call_id,
            to: peer,
            id: &client.generate_request_id(),
            call_creator: &self.call_creator,
            state,
            dec,
            device_orientation: dec.map(|_| self.local_video_orientation()),
        })
    }

    /// Read back this call's video negotiation state as `(self, peer)`, or `None`
    /// when the call is gone. Diagnostics for clients driving upgrades from
    /// outside: confirm what the negotiation holds rather than guessing it.
    pub fn video_states(&self) -> Option<(VideoState, VideoState)> {
        self.client_registry
            .video_states(&self.call_id, self.generation)
    }

    /// Announce this side's camera rotation to the peer, as quarter turns in
    /// `0..=3`. Build the value with [`VideoOrientation::from_signaling`],
    /// which rejects anything outside that range, and pass
    /// [`VideoOrientation::signaling`] here.
    ///
    /// This sets signaling only, on purpose. It never rewrites the rotation on
    /// a picture: a frame already captured and a relayed frame whose rotation
    /// arrived in frame spelling each keep the orientation they were built
    /// with. A frame from a superseded source generation is a different case:
    /// the generation guard discards it before it can be sent, whatever
    /// rotation it carries. To rotate
    /// encoded pictures from now on, set [`TimedVideoFrame::orientation`] to
    /// [`VideoOrientation::frame_rotation`] of the same validated value on
    /// each new frame. The conversion lives in [`VideoOrientation`], so the
    /// producer copies no negation or bit mask.
    ///
    /// Every `<video>` this call sends from now on carries it. While video is
    /// running the change is announced at once, as a `<video state=1>` that
    /// re-states the current state: that is the shape the peer's own rotations
    /// arrive in, and a no-op there beyond the new orientation. A call still
    /// ringing has nobody to tell — the peer has no call entry to apply it
    /// against — so the value waits and is announced when they answer.
    ///
    /// `Err` when the call is over, when the value is out of range, or when the
    /// stanza could not be sent. A value rejected for range is not stored.
    pub async fn set_video_orientation(&self, orientation: u8) -> Result<(), CallError> {
        self.ensure_current()?;
        // Range first: rejecting it costs nothing and does not need the lock.
        if orientation > 3 {
            return Err(CallError::Media(
                "video orientation must be quarter turns in 0..=3",
            ));
        }

        // Store and announce under the same lock the state transitions take. Two
        // handles rotating at once would otherwise interleave — one storing `1`
        // and pausing while the other stores and sends `2` — and the first would
        // then send its stale `1`, leaving the peer at a rotation the registry
        // does not record. The lock also keeps a rotation from putting a
        // `state=1` on the wire after `stop_video`'s `state=6`.
        let transition_lock = self
            .client_registry
            .video_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call no longer active"))?;
        let _transition_guard = transition_lock.lock().await;
        self.ensure_current()?;

        if !self.client_registry.set_local_video_orientation(
            &self.call_id,
            self.generation,
            orientation,
        ) {
            return Err(CallError::Media("call no longer active"));
        }

        // Nothing to announce until there is a direction to announce it for, and
        // nobody to announce it to until the call is answered: a video-from-start
        // offer sets `self_state` to Enabled while the peer is still ringing, and
        // it has no call entry to apply a `<video>` against, so one sent now is
        // dropped. The value is kept either way — `announce_orientation_on_accept`
        // sends it when the peer answers, and the stanza that enables video
        // carries it for every other path.
        let announceable = self
            .client_registry
            .video_states(&self.call_id, self.generation)
            .is_some_and(|(self_state, _)| self_state == VideoState::Enabled)
            && self
                .client_registry
                .phase_if_current(&self.call_id, self.generation)
                .is_some_and(|phase| phase != CallPhase::Ringing);
        if !announceable {
            return Ok(());
        }

        let client = self.upgrade_host()?;
        let stanza = self.video_state_stanza(&*client, &self.peer_jid(), VideoState::Enabled);
        client.send_node(stanza).await?;
        Ok(())
    }

    /// [`set_video_orientation`](Self::set_video_orientation) for a validated
    /// [`VideoOrientation`].
    ///
    /// The range check already happened at construction, so this cannot be
    /// refused for an out-of-range value. Stamp outgoing pictures with
    /// [`VideoOrientation::frame_rotation`] of the same value. Like the `u8`
    /// entry point, this sets signaling only and rewrites no picture.
    pub async fn set_video_orientation_value(
        &self,
        orientation: VideoOrientation,
    ) -> Result<(), CallError> {
        self.set_video_orientation(orientation.signaling()).await
    }

    /// UPGRADE the call to video (we initiate): attaches the endpoints, enables the media plane,
    /// and sends `<video state=11 dec="H264" device_orientation="0" voip_settings="video">`.
    /// The peer answers with
    /// `UpgradeAccept`/`Enabled` (surfaced as [`CallEvent::PeerVideoStateChanged`]); media flows as
    /// soon as both planes are up. Also the way to start media on a `.video()` call whose builder
    /// endpoints you skipped.
    ///
    /// In a group call there is no upgrade to request: the roster owns the media mode, and a
    /// participant's `<video>` never drives this side's negotiation, so no accept could answer a
    /// handshake. This does what [`resume_video`](Self::resume_video) does instead: media starts
    /// ungated, `<video state=1>` is announced and no timeout is armed. The roster must already
    /// say video.
    pub async fn start_video<S, K>(&self, source: S, sink: K) -> Result<(), CallError>
    where
        S: VideoSource,
        K: VideoSink,
    {
        self.begin_video(Arc::new(source), Arc::new(sink), VideoUpgradeRole::Initiate)
            .await
    }

    /// ACCEPT the peer's video upgrade request (a `PeerVideoStateChanged { state: UpgradeRequestV2, .. }`
    /// event): the token binds this action to that exact request, then the method attaches the
    /// endpoints, enables the media plane, and answers
    /// `<video state=4 dec="H264,AV1" device_orientation="0">` followed by
    /// `<video state=1 dec="H264" device_orientation="0">` (Enabled).
    pub async fn accept_video<S, K>(
        &self,
        request: VideoUpgradeToken,
        source: S,
        sink: K,
    ) -> Result<(), CallError>
    where
        S: VideoSource,
        K: VideoSink,
    {
        self.begin_video(
            Arc::new(source),
            Arc::new(sink),
            VideoUpgradeRole::Accept(request),
        )
        .await
    }

    /// Ask the peer to send a video keyframe, by RTCP PLI.
    ///
    /// For the consumer of [`VideoSink`]: call it whenever your decoder loses or
    /// discards an access unit, which is a loss nothing else here can see.
    /// Throttled in the engine, so calling on every dropped unit is the intended
    /// usage rather than an abuse -- including with
    /// [`KeyframeUrgency::Immediate`], which shortens the interval rather than
    /// removing it.
    ///
    /// Fire-and-forget: the engine decides whether a request goes out, and the
    /// outcome is not reported back. In a group call each participant whose
    /// video authenticated in the current session is asked. See
    /// [`wacore::voip::CallEngine::request_peer_keyframe`].
    pub fn request_peer_keyframe(&self, urgency: KeyframeUrgency) {
        self.video
            .send_control(VideoControl::RequestPeerKeyframe(urgency));
    }

    /// Set how much forward error correction our video carries, from the next access unit on.
    ///
    /// On by default in a 1:1 call, as WhatsApp's own clients send it: a peer that does not ask
    /// for retransmissions (an iPhone) otherwise freezes on any lost packet until the next
    /// keyframe. [`CallMediaStats::video_fec_bytes_sent`] counts what it adds on top of the
    /// encoder's bitrate. **Does nothing in a group call**, which sends no FEC.
    ///
    /// [`CallMediaStats::video_fec_bytes_sent`]:
    ///     wacore::voip_control::media_stats::CallMediaStats::video_fec_bytes_sent
    pub fn set_video_fec(&self, config: VideoFecConfig) {
        self.video.send_control(VideoControl::SetFec(config));
    }

    /// Send the standalone `<video state=1 dec="H264" device_orientation="0">` used after a
    /// mid-call video upgrade. Captured video-from-start callees do not need this extra stanza.
    pub async fn announce_video_enabled(&self) -> Result<(), CallError> {
        self.ensure_current()?;
        let transition_lock = self
            .client_registry
            .video_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call no longer active"))?;
        let _transition_guard = transition_lock.lock().await;
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        let stanza = self.video_state_stanza(&*client, &self.peer_jid(), VideoState::Enabled);
        client.send_node(stanza).await?;
        Ok(())
    }

    /// Re-ask for video while a local upgrade is outstanding: re-emit
    /// `<video state=11 dec="H264">` without touching endpoints.
    ///
    /// `begin_video(Initiate)` refuses once local video is requested, so an
    /// upgrade request the peer never answered cannot be asked again through
    /// it. This mints a fresh epoch under the reached state and sends the
    /// identical stanza shape; media and teardown hooks stay with the original
    /// initiation, and a new timeout is armed for the fresh epoch (the old one
    /// goes inert on the epoch mismatch). A failed send rolls the pending
    /// epoch back so the previous timeout stays valid instead of stranding the
    /// upgrade. Refuses without an outstanding local upgrade.
    pub async fn re_request_video_upgrade(&self) -> Result<(), CallError> {
        self.ensure_current()?;
        // Group downgrades also reset video negotiation: take their lane first
        // like `begin_video` does, so a racing downgrade cannot leave a stale
        // state=11 in flight for a now-audio group.
        let group_transition_lock = self
            .client_registry
            .group_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call no longer active"))?;
        let _group_transition_guard = group_transition_lock.lock().await;
        self.ensure_current()?;
        if let Some(group) = self
            .client_registry
            .group_state_if_current(&self.call_id, self.generation)
            && !group_video_upgrade_allowed(&group)
        {
            return Err(CallError::Media(
                "group media mode does not allow a video upgrade",
            ));
        }
        let transition_lock = self
            .client_registry
            .video_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call no longer active"))?;
        let _transition_guard = transition_lock.lock().await;
        self.ensure_current()?;
        let client = self.upgrade_host()?;
        let (previous, epoch) = self
            .client_registry
            .re_request_local_video(&self.call_id, self.generation)
            .ok_or_else(|| {
                self.unanswerable_upgrade_refusal("no outstanding video upgrade to re-request")
            })?;
        let stanza =
            self.video_state_stanza(&*client, &self.peer_jid(), VideoState::UpgradeRequestV2);
        // Arm the timeout before the send: `send_node` awaits, so a caller
        // cancelling there would otherwise leave the fresh epoch with no live
        // timeout. On send failure the rollback below restores the previous
        // epoch, and this timeout then mismatches and no-ops.
        self.spawn_video_upgrade_timeout(epoch, client.clone());
        if let Err(e) = client.send_node(stanza).await {
            self.client_registry.rollback_re_request(
                &self.call_id,
                self.generation,
                previous,
                epoch,
            );
            return Err(e);
        }
        Ok(())
    }

    /// Stop our video direction: sends `<video state=6>` (Stopped, no marker) and releases only
    /// the local capture feed. The sink stays attached and inbound keeps decoding, so the peer's
    /// picture keeps flowing; audio is untouched. Idempotent.
    pub async fn stop_video(&self) -> Result<(), CallError> {
        self.ensure_current()?;
        let transition_lock = self
            .client_registry
            .video_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call no longer active"))?;
        let _transition_guard = transition_lock.lock().await;
        self.ensure_current()?;
        // Tear local media down FIRST, matching `Voip::terminate`: the app asked to stop video, so
        // a failed signaling send must NOT leave the camera streaming.
        self.stop_local_source();
        self.client_registry
            .stop_local_video(&self.call_id, self.generation);
        let client = self.upgrade_host()?;
        let stanza = self.video_state_stanza(&*client, &self.peer_jid(), VideoState::Stopped);
        client.send_node(stanza).await?;
        Ok(())
    }

    /// Re-add our video direction inside an already-video call: re-attaches
    /// the endpoints, enables the plane ungated, and announces
    /// `<video state=1 dec="H264" device_orientation="0">`. Unlike
    /// [`start_video`](Self::start_video) it opens no upgrade handshake and
    /// arms no timeout, because the call is already video and the peer
    /// applies a bare `Enabled` unconditionally -- this is the mute-path
    /// re-add official clients use instead of a second `11`.
    ///
    /// Refuses unless our direction is stopped (or never enabled while the
    /// peer's is) with no upgrade outstanding in either direction: a fresh
    /// upgrade belongs on `start_video`, and a pending peer request belongs
    /// on [`accept_video`](Self::accept_video), which answers it explicitly.
    /// A group call has no peer direction to require, so any inactive
    /// direction of ours is enough once the roster says video.
    pub async fn resume_video<S, K>(&self, source: S, sink: K) -> Result<(), CallError>
    where
        S: VideoSource,
        K: VideoSink,
    {
        self.ensure_current()?;
        if source.rtp_timestamp_stride() == 0 {
            return Err(CallError::Media(
                "video RTP timestamp stride must be non-zero",
            ));
        }
        let client = self.upgrade_host()?;
        // Same lanes as `begin_video`: a group downgrade resets video
        // negotiation, so eligibility, attachment, and the announce are one
        // transition relative to it, and one video transition at a time.
        let group_transition_lock = self
            .client_registry
            .group_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call no longer active"))?;
        let _group_transition_guard = group_transition_lock.lock().await;
        let transition_lock = self
            .client_registry
            .video_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call no longer active"))?;
        let _transition_guard = transition_lock.lock().await;
        self.ensure_current()?;
        self.resume_video_under_transition_locks(&*client, Arc::new(source), Arc::new(sink))
            .await
    }

    async fn resume_video_under_transition_locks(
        &self,
        client: &dyn DirectCallHost,
        source: Arc<dyn VideoSource>,
        sink: Arc<dyn VideoSink>,
    ) -> Result<(), CallError> {
        self.ensure_current()?;
        if let Some(group) = self
            .client_registry
            .group_state_if_current(&self.call_id, self.generation)
            && !group_video_upgrade_allowed(&group)
        {
            return Err(CallError::Media(
                "group media mode does not allow a video upgrade",
            ));
        }
        let previous = match self
            .client_registry
            .resume_local_video(&self.call_id, self.generation)
        {
            Some(previous) => previous,
            None => return Err(self.unresumable_video_refusal()),
        };
        self.video
            .attach_endpoints(client, &source, &sink, self.ended.clone());
        if !self.client_registry.set_video_teardown(
            &self.call_id,
            self.generation,
            video_teardown_hook(&self.video),
        ) {
            self.video.detach_endpoints();
            self.client_registry
                .restore_self_video_state(&self.call_id, self.generation, previous);
            return Err(CallError::Media("call no longer active"));
        }
        // The peer is already video, so no accept to wait for.
        self.video.send_control(VideoControl::Enable);
        let stanza = self.video_state_stanza(client, &self.peer_jid(), VideoState::Enabled);
        if let Err(e) = client.send_node(stanza).await {
            self.release_local_video();
            self.client_registry
                .restore_self_video_state(&self.call_id, self.generation, previous);
            return Err(e);
        }
        Ok(())
    }

    /// Why a resume just refused: point at the path that owns the current
    /// state instead of hanging one generic message on every misuse.
    /// Message-only (the registry owns the rule); a state that raced past
    /// the refusal keeps the audio-call text.
    fn unresumable_video_refusal(&self) -> CallError {
        match self
            .client_registry
            .video_states(&self.call_id, self.generation)
        {
            Some((VideoState::Enabled, _)) => {
                CallError::Media("own video direction is already sending")
            }
            Some((self_state, _)) if self_state.is_upgrade_request() => {
                CallError::Media("video upgrade already in progress")
            }
            Some((_, peer_state)) if peer_state.is_upgrade_request() => {
                CallError::Media("answer the peer's upgrade request with accept_video() instead")
            }
            Some(_) => CallError::Media(
                "call has no stopped video direction to resume; use start_video() to upgrade",
            ),
            None => CallError::Media("call no longer active"),
        }
    }

    fn stop_local_source(&self) {
        let pending_video = {
            // This synchronous map is shared with non-async setup paths; its lock covers only one
            // lookup/take and is never held across an await.
            let mut pending = self
                .pending_outgoing_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            pending
                .get_mut(&self.call_id)
                .filter(|entry| entry.generation == self.generation)
                .and_then(|entry| entry.video.take())
        };
        drop(pending_video);
        self.video.detach_source();
    }

    /// Release local codec endpoints without changing the directional signaling state.
    fn release_local_video(&self) {
        release_video_endpoints(
            &self.client_registry,
            &self.pending_outgoing_calls,
            &self.video,
            &self.call_id,
            self.generation,
        );
    }

    /// Shared upgrade/accept body: attach endpoints, enable the plane, send the handshake stanzas.
    async fn begin_video(
        &self,
        source: Arc<dyn VideoSource>,
        sink: Arc<dyn VideoSink>,
        role: VideoUpgradeRole,
    ) -> Result<(), CallError> {
        if self.voice_chat {
            return Err(CallError::Media("voice chats are audio-only"));
        }
        // A stale handle (superseded by a same-call-id glare/retry) must not attach endpoints or
        // send `<video>` for a call it no longer owns — that would mutate the replacement's state.
        self.ensure_current()?;
        if source.rtp_timestamp_stride() == 0 {
            return Err(CallError::Media(
                "video RTP timestamp stride must be non-zero",
            ));
        }
        let client = self.upgrade_host()?;
        // Group downgrades also reset video negotiation and release its endpoints. Take their lane
        // first so eligibility, request publication, endpoint attachment, and teardown-hook
        // replacement are one transition relative to an authoritative audio-only snapshot.
        let group_transition_lock = self
            .client_registry
            .group_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call no longer active"))?;
        let _group_transition_guard = group_transition_lock.lock().await;
        self.ensure_current()?;
        let transition_lock = self
            .client_registry
            .video_transition_lock(&self.call_id, self.generation)
            .ok_or(CallError::Media("call no longer active"))?;
        let transition_guard = transition_lock.lock().await;
        self.ensure_current()?;
        if self
            .client_registry
            .group_state_if_current(&self.call_id, self.generation)
            .is_some()
        {
            return match role {
                VideoUpgradeRole::Initiate => {
                    self.resume_video_under_transition_locks(&*client, source, sink)
                        .await
                }
                VideoUpgradeRole::Accept(_) => Err(CallError::VideoUpgradeExpired),
            };
        }
        let request_epoch = match role {
            VideoUpgradeRole::Initiate => Some(
                self.client_registry
                    .begin_local_video_request(&self.call_id, self.generation)
                    .ok_or_else(|| {
                        self.unanswerable_upgrade_refusal("video transition already in progress")
                    })?,
            ),
            VideoUpgradeRole::Accept(request) => {
                if request.generation() != self.generation
                    || !self
                        .client_registry
                        .peer_video_request_is_current(&self.call_id, request)
                {
                    return Err(CallError::VideoUpgradeExpired);
                }
                None
            }
        };
        self.video
            .attach_endpoints(&*client, &source, &sink, self.ended.clone());
        if !self.client_registry.set_video_teardown(
            &self.call_id,
            self.generation,
            video_teardown_hook(&self.video),
        ) {
            self.video.detach_endpoints();
            if let Some(epoch) = request_epoch {
                self.client_registry
                    .end_local_video_request(&self.call_id, self.generation, epoch);
            }
            return Err(CallError::Media("call no longer active"));
        }
        // The upgrade INITIATOR holds outbound video until the peer accepts (the handler ungates on
        // the peer's UpgradeAccept/Enabled). The acceptor's peer already requested, so it may send
        // immediately.
        let ctl = match role {
            VideoUpgradeRole::Initiate => VideoControl::EnableAwaitingAccept,
            VideoUpgradeRole::Accept(_) => VideoControl::Enable,
        };
        self.video.send_control(ctl);

        let peer = self.peer_jid();
        let send_state = |state| client.send_node(self.video_state_stanza(&*client, &peer, state));
        let send_result = match role {
            VideoUpgradeRole::Initiate => send_state(VideoState::UpgradeRequestV2).await,
            VideoUpgradeRole::Accept(_) => match send_state(VideoState::UpgradeAccept).await {
                Err(e) => Err(e),
                Ok(()) => send_state(VideoState::Enabled).await.inspect_err(|e| {
                    warn!(
                        "voip: video upgrade handshake failed call_id={} phase=enabled_after_accept error={e}",
                        self.call_id
                    );
                }),
            },
        };
        if let Err(e) = send_result {
            self.release_local_video();
            if let Some(epoch) = request_epoch {
                self.client_registry
                    .end_local_video_request(&self.call_id, self.generation, epoch);
            } else {
                self.client_registry
                    .reset_video(&self.call_id, self.generation);
            }
            return Err(e);
        }

        match role {
            VideoUpgradeRole::Initiate => {
                drop(transition_guard);
                if let Some(epoch) = request_epoch {
                    self.spawn_video_upgrade_timeout(epoch, client);
                }
            }
            VideoUpgradeRole::Accept(request) => {
                if !self
                    .client_registry
                    .complete_peer_video_request(&self.call_id, request)
                {
                    self.release_local_video();
                    self.client_registry
                        .reset_video(&self.call_id, self.generation);
                    return Err(CallError::VideoUpgradeExpired);
                }
            }
        }
        Ok(())
    }

    /// Why a local upgrade open just refused: an upgrade asked of an
    /// already-video peer is unanswerable, so say to re-add instead of hanging
    /// the generic message on it. Message-only (the registry owns the rule);
    /// a state that raced past the refusal keeps `otherwise`.
    fn unanswerable_upgrade_refusal(&self, otherwise: &'static str) -> CallError {
        let peer_active = self
            .client_registry
            .video_states(&self.call_id, self.generation)
            .is_some_and(|(_, peer)| !peer.is_inactive_for_call_mode());
        CallError::Media(if peer_active {
            "call already has video; use resume_video() to re-add a stopped direction"
        } else {
            otherwise
        })
    }

    fn spawn_video_upgrade_timeout(&self, epoch: u64, client: Arc<dyn DirectCallHost>) {
        let runtime = client.runtime();
        let sleeper = runtime.clone();
        let registry = self.client_registry.clone();
        let pending = self.pending_outgoing_calls.clone();
        let video = self.video.clone();
        // Weak so a pending timer never keeps a dropped host (or its socket) alive.
        let weak_client = Arc::downgrade(&client);
        let call_id = self.call_id.clone();
        let generation = self.generation;
        let peer = self.peer_jid();
        let call_creator = self.call_creator.clone();
        runtime
            .spawn(Box::pin(async move {
                sleeper.sleep(VIDEO_UPGRADE_TIMEOUT).await;
                let Some(transition_lock) = registry.video_transition_lock(&call_id, generation)
                else {
                    return;
                };
                let _transition_guard = transition_lock.lock().await;
                // The peer stayed video while our request went unanswered: it
                // ignored the request against its active direction, so there
                // is no parked peer request to withdraw. Stand only our
                // direction down with `Stopped`, which the peer applies
                // without touching its own. The mutual kill below stays for
                // the initial upgrade, where both directions are down and the
                // peer may still hold our request.
                if registry.abort_local_video_request(&call_id, generation, epoch) {
                    release_local_video_source(&pending, &video, &call_id, generation);
                    let Some(client) = weak_client.upgrade() else {
                        return;
                    };
                    let stanza = build_video_state(&VideoStateParams {
                        call_id: &call_id,
                        to: &peer,
                        id: &client.generate_request_id(),
                        call_creator: &call_creator,
                        state: VideoState::Stopped,
                        dec: None,
                        device_orientation: None,
                    });
                    if let Err(e) = client.send_node(stanza).await {
                        warn!(
                            "voip: failed to announce video upgrade abort call_id={call_id}: {e}"
                        );
                    }
                    return;
                }
                if !registry.end_local_video_request(&call_id, generation, epoch) {
                    return;
                }
                release_video_endpoints(&registry, &pending, &video, &call_id, generation);
                let Some(client) = weak_client.upgrade() else {
                    return;
                };
                let stanza = build_video_state(&VideoStateParams {
                    call_id: &call_id,
                    to: &peer,
                    id: &client.generate_request_id(),
                    call_creator: &call_creator,
                    state: VideoState::UpgradeCancelByTimeout,
                    dec: None,
                    device_orientation: None,
                });
                if let Err(e) = client.send_node(stanza).await {
                    warn!("voip: failed to announce video upgrade timeout call_id={call_id}: {e}");
                }
            }))
            .detach();
    }

    fn upgrade_host(&self) -> Result<Arc<dyn DirectCallHost>, CallError> {
        if let Some(host) = self.host.as_ref() {
            return host.upgrade().ok_or(CallError::Media("call host dropped"));
        }
        let client = self
            .client
            .upgrade()
            .ok_or(CallError::Media("client dropped"))?;
        Ok(client)
    }

    /// Reject a video op from a handle that no longer owns its call-id (superseded by a same-call-id
    /// replacement), so it can't drive the replacement's video state.
    fn ensure_current(&self) -> Result<(), CallError> {
        if self.client_registry.generation_of(&self.call_id) == Some(self.generation) {
            Ok(())
        } else {
            Err(CallError::Media("call no longer active"))
        }
    }

    /// Drop this side of the call without telling the peer: aborts the media task (which closes the
    /// relay and the audio channels). Idempotent, infallible, and silent on the wire, so the peer
    /// keeps its own call up until its transport times out. That is what you want only when the call
    /// is already over for the peer (it sent `<terminate>`/`<reject>`, or this handle was superseded);
    /// to end a live call use [`terminate`](Self::terminate).
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.voip.hangup_local",
            level = "debug",
            skip_all,
            fields(call_id = %self.call_id)
        )
    )]
    pub async fn hangup_local(&self) {
        // Generation-guarded: if a same-call-id glare/retry replaced this call under a newer
        // generation, this no-ops instead of aborting the replacement. For an ATTACHED call this
        // aborts the media task, whose drop-guard notifies `ended`. The bool reports whether we
        // owned and removed the current registration.
        let removed_registry = self
            .client_registry
            .remove_if_current(&self.call_id, self.generation);

        // A DORMANT outgoing call (relay not yet arrived, no engine task) still has its relay-attach
        // material parked here. Drop it so it can't leak or later resurrect, guarded by generation so
        // a superseded handle doesn't evict a live replacement's pending entry.
        let removed_pending =
            take_pending_if_current(&self.pending_outgoing_calls, &self.call_id, self.generation);

        // The call's `ring_devices` (sibling-dismiss tracking) live on the registry session, so the
        // `remove_if_current` above already dropped them -- no separate map to clear.
        //
        // Notify `ended` whenever we actually removed our own registration. For an attached call this
        // is redundant with the task drop-guard; it's load-bearing in the window where the relay dial
        // (the backend open's connect) is still in flight -- no media task exists yet to fire a
        // drop-guard and the PendingOutgoing was already consumed, so nothing else would wake
        // wait_ended() or stop the dial. A superseded/already-gone handle removed nothing and stays
        // quiet.
        if removed_registry || removed_pending.is_some() {
            self.ended.notify();
        }
    }

    /// End the call: send `<terminate>` to the peer, then tear the local side down.
    ///
    /// A group or call-link call is addressed at the call scope. A direct call is addressed at the
    /// device that answered, or, while it is still ringing, at every device the offer rang, since the
    /// server does not fan a terminate out. The local teardown runs whether or not the stanzas went
    /// out, which is why this reports its outcome instead of returning an error the caller must
    /// handle to hang up.
    pub async fn terminate(&self) -> CallTermination {
        let client = match self.upgrade_host() {
            Ok(client) => client,
            Err(error) => {
                self.hangup_local().await;
                return CallTermination::LocalOnly(error);
            }
        };
        // Armed before the first await: waiting for the lane is cancellable too, and a caller that
        // drops this future must not be left with a live call. Generation-scoped, so a superseded
        // handle tears down nothing.
        let _teardown = DirectHandleTeardown {
            host: &*client,
            call_id: &self.call_id,
            generation: self.generation,
        };
        // The answer-transition lane, held across the check AND the send: a replacement installed in
        // that window would be ended by a `<terminate>` the peer cannot tell apart from ours, since
        // both carry the same call-id.
        let _transition = client.lock_answer_transition(&self.call_id).await;
        // Nothing of ours is live: a superseded handle must not signal, or the peer would drop the
        // replacement that now owns this call-id.
        if self.client_registry.generation_of(&self.call_id) != Some(self.generation) {
            return CallTermination::AlreadyEnded;
        }
        let targets = self.terminate_targets();
        let delivery = super::direct::terminate_for_generation(
            &*client,
            &self.call_id,
            &targets,
            &self.call_creator,
            self.generation,
        )
        .await;
        match delivery.failure {
            None => CallTermination::PeerNotified,
            Some(error) if delivery.notified == 0 => CallTermination::LocalOnly(error),
            Some(_) => CallTermination::PartlyNotified {
                notified: delivery.notified,
                unconfirmed: targets.len() - delivery.notified,
            },
        }
    }

    /// Take ownership of the call's lifecycle and media diagnostic receiver.
    ///
    /// Only the first acquisition returns `Some`, across **all** clones of this handle. Later
    /// attempts return `None`, including after the acquired receiver is dropped or the call ends.
    /// Dropping it does not end the call or restore acquisition; retain it for the consumer loop.
    /// Acquisition is synchronous, so cancelling a subsequent `recv()` does not restore it either.
    /// Queued events remain available if the receiver is first taken after the call ends.
    ///
    /// The owned [`super::CallEvents`] cannot be cloned and receives with exclusive access.
    /// This is not broadcast or a durable subscription. Backend capacity and overflow policies
    /// are unchanged; there is no exactly-once processing or redelivery guarantee. Use
    /// [`wait_ended`](Self::wait_ended) for sticky completion independent of event consumption.
    ///
    /// ```no_run
    /// # fn consume(call: &whatsapp_rust::voip::CallHandle) {
    /// let Some(events) = call.take_events() else {
    ///     return; // another owner already acquired this call's receiver
    /// };
    /// // Move `events` into one consumer task; keep `call` for control operations.
    /// # }
    /// ```
    ///
    /// The former cloning accessor is intentionally unavailable:
    /// ```compile_fail,E0599
    /// # fn legacy(call: &whatsapp_rust::voip::CallHandle) {
    /// let independent_observer = call.events();
    /// # }
    /// ```
    pub fn take_events(&self) -> Option<super::CallEvents> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .map(super::CallEvents::new)
    }

    /// Resolve once the call's media task has finished (relay disconnect, send failure, or hangup).
    pub async fn wait_ended(&self) {
        // Sticky: returns at once if the call already ended, so a stale handle (superseded by a
        // same-call-id replacement, whose task already ended and set the flag) never parks on a
        // one-shot notification that already fired.
        self.ended.wait().await;
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod event_ownership_tests {
    use super::*;

    fn handle() -> (CallHandle, async_channel::Sender<CallEvent>) {
        let (sender, receiver) = async_channel::bounded(8);
        (
            CallHandle {
                voice_chat: false,
                call_id: "CALL-EVENT-OWNERSHIP".into(),
                generation: 1,
                peer_jid: Jid::lid("123456"),
                call_creator: Jid::lid("654321"),
                client_registry: Arc::new(wacore::voip_control::registry::CallRegistry::new()),
                pending_outgoing_calls: Arc::new(std::sync::Mutex::new(Default::default())),
                client: std::sync::Weak::new(),
                host: None,
                muted: Arc::new(AtomicBool::new(false)),
                video: Arc::new(VideoShared::new()),
                events: Arc::new(std::sync::Mutex::new(Some(receiver))),
                ended: Arc::new(EndedFlag::default()),
                media: None,
            },
            sender,
        )
    }

    #[test]
    fn concurrent_handle_clones_acquire_only_one_receiver() {
        let (handle, sender) = handle();
        sender.try_send(CallEvent::RelayAllocated).unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let clone = handle.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    clone.take_events()
                })
            })
            .collect();
        let mut receivers: Vec<_> = workers
            .into_iter()
            .filter_map(|worker| worker.join().unwrap())
            .collect();
        assert_eq!(receivers.len(), 1);
        assert_eq!(receivers[0].try_recv(), Ok(CallEvent::RelayAllocated));
        assert!(handle.take_events().is_none());
        assert!(handle.clone().take_events().is_none());
    }

    #[test]
    fn drop_does_not_restore_acquisition_or_retain_hidden_receiver() {
        let (handle, sender) = handle();
        let clone = handle.clone();
        let receiver = handle.take_events().unwrap();
        drop(receiver);
        assert!(handle.take_events().is_none());
        assert!(clone.take_events().is_none());
        assert!(
            sender.is_closed(),
            "handles retain no hidden receiver after take"
        );
        assert!(
            !handle.ended.done.load(Ordering::SeqCst),
            "receiver Drop is not hangup"
        );
    }

    #[tokio::test]
    async fn stream_and_recv_share_order_and_drain_before_closed() {
        use futures::StreamExt;

        let (handle, sender) = handle();
        let mut events = handle.take_events().unwrap();
        assert!(futures::poll!(std::pin::pin!(events.next())).is_pending());
        sender.try_send(CallEvent::RelayAllocated).unwrap();
        sender
            .try_send(CallEvent::MediaSetupFailed("synthetic".into()))
            .unwrap();
        sender.close();
        assert_eq!(events.next().await, Some(CallEvent::RelayAllocated));
        assert_eq!(
            events.recv().await,
            Ok(CallEvent::MediaSetupFailed("synthetic".into()))
        );
        assert_eq!(events.next().await, None);
        assert_eq!(events.recv().await, Err(async_channel::RecvError));
        assert_eq!(events.next().await, None);
        assert!(handle.take_events().is_none());
    }

    #[tokio::test]
    async fn cancelled_recv_does_not_restore_acquisition() {
        let (handle, sender) = handle();
        let mut receiver = handle.take_events().unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(1), receiver.recv())
                .await
                .is_err()
        );
        assert!(handle.clone().take_events().is_none());
        sender.try_send(CallEvent::RelayAllocated).unwrap();
        assert_eq!(receiver.recv().await.unwrap(), CallEvent::RelayAllocated);
    }

    #[tokio::test]
    async fn late_acquisition_and_wait_ended_are_independent_and_sticky() {
        let (handle, sender) = handle();
        sender.try_send(CallEvent::RelayAllocated).unwrap();
        sender.close();
        handle.ended.notify();
        let clone = handle.clone();
        let mut receiver = clone.take_events().unwrap();
        for _ in 0..2 {
            tokio::time::timeout(Duration::from_secs(1), handle.wait_ended())
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(1), clone.wait_ended())
                .await
                .unwrap();
        }
        assert_eq!(receiver.try_recv(), Ok(CallEvent::RelayAllocated));
        assert_eq!(
            receiver.try_recv(),
            Err(async_channel::TryRecvError::Closed)
        );
        assert!(handle.take_events().is_none());
    }

    #[test]
    fn bounded_queue_overflow_policy_is_unchanged() {
        let (handle, sender) = handle();
        let mut events = handle.take_events().unwrap();
        for _ in 0..8 {
            sender.try_send(CallEvent::RelayAllocated).unwrap();
        }
        assert!(matches!(
            sender.try_send(CallEvent::RelayAllocated),
            Err(async_channel::TrySendError::Full(_))
        ));
        for _ in 0..8 {
            assert_eq!(events.try_recv(), Ok(CallEvent::RelayAllocated));
        }
        assert_eq!(events.try_recv(), Err(async_channel::TryRecvError::Empty));
    }

    #[tokio::test]
    async fn producer_close_wakes_pending_stream() {
        use futures::StreamExt;

        let (handle, sender) = handle();
        let mut events = handle.take_events().unwrap();
        let mut pending = std::pin::pin!(events.next());
        assert!(futures::poll!(pending.as_mut()).is_pending());
        sender.close();
        assert_eq!(pending.await, None);
    }

    #[test]
    fn retained_receiver_does_not_retain_call_state() {
        let (handle, _sender) = handle();
        let slot = Arc::downgrade(&handle.events);
        let ended = Arc::downgrade(&handle.ended);
        let registry = Arc::downgrade(&handle.client_registry);
        let video = Arc::downgrade(&handle.video);
        let clone = handle.clone();
        let receiver = handle.take_events().unwrap();
        drop(handle);
        drop(clone);
        assert!(slot.upgrade().is_none());
        assert!(ended.upgrade().is_none());
        assert!(registry.upgrade().is_none());
        assert!(video.upgrade().is_none());
        drop(receiver);
    }
}

#[cfg(all(test, feature = "voip-engine-wacore", not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use async_trait::async_trait;
    #[cfg(test)]
    use bytes::Bytes;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use wacore::voip::transport::{RelayDisconnectReason, RelayTransport, RelayTransportEvent};
    use wacore::voip_control::relay_parse::{RelayAddress, RelayData, RelayEndpoint};
    use wacore_binary::{Jid, Server};

    use crate::store::persistence_manager::PersistenceManager;
    use crate::store::traits::Backend;
    use crate::test_utils::{MockHttpClient, create_test_backend, seed_peer_session};

    async fn make_client() -> Arc<Client> {
        let client = crate::test_utils::create_test_client().await;
        // The facade's connect path gates on is_connected; mark connected for the unit tests.
        client.set_connected_for_test(true);
        client
    }

    async fn install_noise_transport(
        client: &Client,
        transport: Arc<dyn crate::transport::Transport>,
    ) {
        use wacore::handshake::NoiseCipher;

        let key = [0u8; 32];
        let noise_socket = crate::socket::NoiseSocket::new(
            Arc::new(crate::runtime_impl::TokioRuntime),
            transport,
            NoiseCipher::new(&key).expect("key"),
            NoiseCipher::new(&key).expect("key"),
        );
        *client.noise_socket.lock().unwrap() = Some(Arc::new(noise_socket));
    }

    struct GatedSendTransport {
        gate_attempt: usize,
        fail_gated_send: bool,
        attempts: AtomicUsize,
        entered: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
    }

    #[async_trait]
    impl crate::transport::Transport for GatedSendTransport {
        async fn send(&self, _data: Bytes) -> Result<(), crate::transport::TransportError> {
            if self.attempts.fetch_add(1, Ordering::SeqCst) != self.gate_attempt {
                return Ok(());
            }
            self.entered
                .send(())
                .await
                .map_err(|_| anyhow::anyhow!("send-gate observer closed"))?;
            self.release
                .recv()
                .await
                .map_err(|_| anyhow::anyhow!("send gate closed"))?;
            if self.fail_gated_send {
                Err("injected gated send failure".into())
            } else {
                Ok(())
            }
        }

        async fn disconnect(&self) {}
    }

    fn gated_send_transport(
        gate_attempt: usize,
        fail_gated_send: bool,
    ) -> (
        Arc<dyn crate::transport::Transport>,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        (
            Arc::new(GatedSendTransport {
                gate_attempt,
                fail_gated_send,
                attempts: AtomicUsize::new(0),
                entered: entered_tx,
                release: release_rx,
            }),
            entered_rx,
            release_tx,
        )
    }

    fn caller() -> Jid {
        Jid::new("222222222222222", Server::Lid)
    }

    fn sample_relay() -> RelayData {
        RelayData {
            relay_key_ascii: Some(crate::VoipIntegrityKey::from_vec(b"relay-key".to_vec())),
            warp_mi_tag_len: Some(4),
            relay_tokens: vec![crate::RelayToken::from_vec(vec![0xAB; 16])],
            endpoints: vec![RelayEndpoint {
                relay_id: 1,
                relay_name: "gru1c02".into(),
                token_id: 0,
                auth_token_id: 1,
                addresses: vec![RelayAddress {
                    protocol: 0,
                    ipv4: Some("203.0.113.7".into()),
                    ipv6: None,
                    port: 3478,
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn sample_group_relay(transaction_id: u32) -> wacore::types::group_call::GroupCallRelay {
        use wacore::types::group_call::{GroupCallRelay, GroupCallRelayEndpoint};

        GroupCallRelay::builder()
            .transaction_id(transaction_id)
            .self_pid(1)
            .uuid("TEST-RELAY".to_string())
            .participant_uuid("TEST-PARTICIPANT".to_string())
            .attribute_padding(false)
            .warp_mi_tag_len(4)
            .key(vec![7; 32])
            .tokens(vec![vec![9; 16]])
            .endpoints(vec![
                GroupCallRelayEndpoint::builder()
                    .relay_id(1)
                    .token_id(0)
                    .auth_token_id(0)
                    .relay_name("test-relay".to_string())
                    .is_fna(false)
                    .ipv4("203.0.113.7".to_string())
                    .port(3478)
                    .build(),
            ])
            .build()
    }

    fn mk_session() -> wacore::voip_control::CallSession {
        wacore::voip_control::CallSession::new_incoming("CID-FACADE", caller(), caller())
    }

    fn rekey_update(client: &Client, recipients: &[Jid]) -> GroupCallUpdate {
        let own_lid = client.lid().expect("own lid");
        let mut own_device = GroupCallDevice::new(own_lid.clone());
        own_device.pid = Some(1);
        let mut participants = vec![GroupCallParticipant::new(
            own_lid.to_non_ad(),
            vec![own_device],
        )];
        participants[0].state = Some("connected".to_string());
        participants.extend(recipients.iter().enumerate().map(|(index, recipient)| {
            let mut device = GroupCallDevice::new(recipient.clone());
            device.pid = Some(index as u32 + 2);
            let mut participant = GroupCallParticipant::new(recipient.to_non_ad(), vec![device]);
            participant.state = Some("connected".to_string());
            participant
        }));
        GroupCallUpdate::builder()
            .call_id("00abcdef0123456789abcdef01234567".to_string())
            .call_creator(own_lid)
            .transaction_id(7)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(true)
            .participants(participants)
            .build()
    }

    fn register_group_update(client: &Client, update: &GroupCallUpdate) -> u64 {
        let mut session = wacore::voip_control::CallSession::new_incoming(
            &update.call_id,
            update.call_creator.clone(),
            update.call_creator.clone(),
        );
        session.group = Some(update.clone());
        client.call_registry().insert(session)
    }

    fn pcm_audio(source: Arc<dyn AudioSource>, sink: Arc<dyn AudioSink>) -> AudioEndpoints {
        AudioEndpoints::Pcm { source, sink }
    }

    fn encoded_audio(format: AudioFormat) -> AudioEndpoints {
        let (_source_tx, source_rx) = async_channel::unbounded::<Bytes>();
        let (sink_tx, _sink_rx) = async_channel::unbounded::<EncodedAudioFrame>();
        AudioEndpoints::Encoded {
            format,
            source: Arc::new(source_rx),
            sink: Arc::new(sink_tx),
        }
    }

    /// A client whose own PN and LID are set, whose `peers` each have one device on record, and
    /// whose group cache holds a group of the local user (under both identities) and `peers`.
    async fn group_call_client(peers: &[&Jid]) -> (Arc<Client>, Jid, Jid) {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use wacore::types::message::AddressingMode;

        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let own_pn = Jid::new("12025550111", Server::Pn);
        let own_lid = Jid::new("111111111111111", Server::Lid).with_device(1);
        for command in [
            crate::store::commands::DeviceCommand::SetId(Some(own_pn.clone())),
            crate::store::commands::DeviceCommand::SetLid(Some(own_lid.clone())),
        ] {
            client.persistence_manager().process_command(command).await;
        }
        for peer in peers {
            client
                .update_device_list(DeviceListRecord {
                    user: peer.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .expect("seed device list");
        }
        let group = Jid::new("120363000000000001", Server::Group);
        let mut members = vec![own_pn, own_lid.to_non_ad()];
        members.extend(peers.iter().map(|peer| (*peer).clone()));
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(members, AddressingMode::Lid)),
            )
            .await;
        (client, own_lid, group)
    }

    /// Start a call to `group`'s roster and return the offer it sends, as the users it rings.
    async fn group_offer_users(client: &Arc<Client>, group: &Jid) -> Vec<Jid> {
        let sent = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        let start_client = client.clone();
        let start_group = group.clone();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (speaker_tx, _speaker_rx) = async_channel::unbounded::<Vec<i16>>();
        let start = tokio::spawn(async move {
            start_client
                .voip()
                .group_call_by_id(&start_group)
                .audio(mic_rx, speaker_tx)
                .start()
                .await
        });
        let node = sent.await.expect("group offer");
        let node_ref = node.as_node_ref();
        let offer = &node_ref.children().expect("call action")[0];
        assert_eq!(
            offer.attrs().optional_jid("group-jid"),
            Some(group.clone()),
            "the roster-derived call must remain bound to its source group"
        );
        let users = offer
            .get_optional_child("group_info")
            .expect("group info")
            .children()
            .expect("group users")
            .iter()
            .map(|user| user.attrs().optional_jid("jid").expect("user jid"))
            .collect::<Vec<_>>();
        start.abort();
        let _ = start.await;
        users
    }

    #[tokio::test]
    async fn group_call_by_id_uses_cached_roster_and_excludes_every_local_identity() {
        let peer_a = Jid::new("222222222222222", Server::Lid);
        let peer_b = Jid::new("333333333333333", Server::Lid);
        let (client, own_lid, group) = group_call_client(&[&peer_a, &peer_b]).await;

        assert_eq!(
            group_offer_users(&client, &group).await,
            [own_lid.to_non_ad(), peer_a, peer_b],
            "the own PN and LID roster entries must collapse into the single local participant"
        );
    }

    #[tokio::test]
    async fn a_two_person_group_call_rings_its_other_member() {
        let peer = Jid::new("222222222222222", Server::Lid);
        let (client, own_lid, group) = group_call_client(&[&peer]).await;

        assert_eq!(
            group_offer_users(&client, &group).await,
            [own_lid.to_non_ad(), peer],
            "a group-bound call needs only one other member"
        );
    }

    #[tokio::test]
    async fn a_group_with_no_other_member_cannot_be_called() {
        let (client, _own_lid, group) = group_call_client(&[]).await;
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (speaker_tx, _speaker_rx) = async_channel::unbounded::<Vec<i16>>();

        let result = client
            .voip()
            .group_call_by_id(&group)
            .audio(mic_rx, speaker_tx)
            .start()
            .await;
        assert!(matches!(
            result,
            Err(CallError::Setup(message))
                if message
                    == format!(
                        "group-bound call requires 1..={GROUP_CALL_MAX_REMOTE_PARTICIPANTS} remote users"
                    )
        ));
    }

    #[tokio::test]
    async fn an_ad_hoc_group_call_still_needs_two_remote_users() {
        let peer = Jid::new("222222222222222", Server::Lid);
        let (client, _own_lid, _group) = group_call_client(&[&peer]).await;
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (speaker_tx, _speaker_rx) = async_channel::unbounded::<Vec<i16>>();

        let result = client
            .voip()
            .group_call(std::slice::from_ref(&peer))
            .audio(mic_rx, speaker_tx)
            .start()
            .await;
        assert!(matches!(
            result,
            Err(CallError::Setup(message))
                if message
                    == format!(
                        "group call requires 2..={GROUP_CALL_MAX_REMOTE_PARTICIPANTS} remote users"
                    )
        ));
    }

    #[tokio::test]
    async fn group_call_by_id_rejects_non_group_jid_before_roster_lookup() {
        let client = make_client().await;
        let peer = Jid::new("222222222222222", Server::Lid);
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (speaker_tx, _speaker_rx) = async_channel::unbounded::<Vec<i16>>();
        assert!(matches!(
            client
                .voip()
                .group_call_by_id(&peer)
                .audio(mic_rx, speaker_tx)
                .start()
                .await,
            Err(CallError::Setup(message))
                if message == "group-bound call requires a valid group JID"
        ));
    }

    #[tokio::test]
    async fn oversized_group_targets_are_rejected_before_recipient_resolution() {
        let client = make_client().await;
        client
            .persistence_manager()
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                Jid::new("111111111111111", Server::Lid).with_device(1),
            )))
            .await;
        let targets = (0..=GROUP_CALL_MAX_REMOTE_PARTICIPANTS)
            .map(|index| Jid::new(format!("1202555{:04}", 100 + index), Server::Pn))
            .collect::<Vec<_>>();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (speaker_tx, _speaker_rx) = async_channel::unbounded::<Vec<i16>>();

        let result = tokio::time::timeout(
            Duration::from_secs(1),
            client
                .voip()
                .group_call(&targets)
                .audio(mic_rx, speaker_tx)
                .start(),
        )
        .await
        .expect("oversized input must fail without waiting for recipient IQs");
        assert!(matches!(
            result,
            Err(CallError::Setup(message))
                if message
                    == format!(
                        "group call requires 2..={GROUP_CALL_MAX_REMOTE_PARTICIPANTS} remote users"
                    )
        ));
    }

    #[tokio::test]
    async fn builder_cycles_repeat_and_video_order_is_free() {
        let client = make_client().await;
        let peer = Jid::new("222222222222222", Server::Lid);
        for i in 0..16 {
            let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
            let (speaker_tx, _speaker_rx) = async_channel::unbounded::<Vec<i16>>();
            let voip = client.voip();
            let builder = voip.call(&peer);
            let new_size = size_of_val(&builder);
            let ready = if i % 2 == 0 {
                let (_video_tx, video_rx) = async_channel::unbounded::<Vec<u8>>();
                let (sink_tx, _sink_rx) = async_channel::unbounded::<VideoFrame>();
                builder.video(video_rx, sink_tx).audio(mic_rx, speaker_tx)
            } else {
                let ready = builder.audio(mic_rx, speaker_tx);
                let (_video_tx, video_rx) = async_channel::unbounded::<Vec<u8>>();
                let (sink_tx, _sink_rx) = async_channel::unbounded::<VideoFrame>();
                ready.video(video_rx, sink_tx)
            };
            assert!(
                ready.video.is_some(),
                "ready builder at cycle {i} must keep the video endpoints in both setter orders"
            );
            assert!(
                matches!(ready.audio, AudioEndpoints::Pcm { .. }),
                "ready builder at cycle {i} must keep the PCM audio endpoints"
            );
            assert!(
                size_of_val(&ready) >= new_size,
                "ready builder at cycle {i} must not shrink below the pre-audio builder"
            );
            drop(ready);
        }
    }

    #[test]
    fn group_invites_enforce_membership_and_connected_limits() {
        let creator = Jid::new("111111111111111", Server::Lid);
        let participant = |index: usize, state: &str| {
            let mut participant = GroupCallParticipant::new(
                Jid::new(format!("200000000000{index:03}"), Server::Lid),
                Vec::new(),
            );
            participant.state = Some(state.to_string());
            participant
        };
        let mut snapshot = GroupCallUpdate::builder()
            .call_id("GROUP-CALL".to_string())
            .call_creator(creator)
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(
                (0..GROUP_CALL_MAX_PARTICIPANTS)
                    .map(|index| participant(index, "disconnected"))
                    .collect(),
            )
            .build();
        assert!(matches!(
            ensure_group_invite_capacity(&snapshot, false),
            Err(CallError::Media("group participant limit reached"))
        ));
        assert!(
            ensure_group_invite_capacity(&snapshot, true).is_ok(),
            "ringing an existing member does not add a membership slot"
        );

        snapshot.participants.truncate(2);
        for participant in &mut snapshot.participants {
            participant.state = Some("connected".to_string());
        }
        snapshot.connected_limit = 2;
        assert!(matches!(
            ensure_group_invite_capacity(&snapshot, false),
            Err(CallError::Media(
                "group connected-participant limit reached"
            ))
        ));
        snapshot.connected_limit = 0;
        assert!(ensure_group_invite_capacity(&snapshot, false).is_ok());
    }

    #[test]
    fn group_invite_context_revalidates_the_latest_roster_and_media() {
        let registry = wacore::voip_control::registry::CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let target = Jid::new("222222222222222", Server::Lid);
        let connected = Jid::new("333333333333333", Server::Lid);
        let generation = registry.insert_group(wacore::voip_control::CallSession::new_outgoing(
            "GROUP-CALL",
            Jid::new("GROUP-CALL", Server::Call),
            creator.clone(),
        ));
        let participant = |jid: Jid, state: &str| {
            let mut participant = GroupCallParticipant::new(jid, Vec::new());
            participant.state = Some(state.to_string());
            participant
        };
        let update = |transaction_id, media: &str, target_state: &str, connected_limit| {
            GroupCallUpdate::builder()
                .call_id("GROUP-CALL".to_string())
                .call_creator(creator.clone())
                .transaction_id(transaction_id)
                .media(media.to_string())
                .connected_limit(connected_limit)
                .joinable(true)
                .av_upgradable(true)
                .rekey_requested(false)
                .participants(vec![
                    participant(connected.clone(), "connected"),
                    participant(target.clone(), target_state),
                ])
                .build()
        };

        assert_eq!(
            registry
                .apply_group_update_if_current(update(1, "audio", "disconnected", 32), generation,),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        assert!(
            !current_group_invite_offer_context(
                &registry,
                "GROUP-CALL",
                generation,
                &target,
                &target,
                true,
            )
            .expect("initial disconnected target")
            .1
        );

        assert_eq!(
            registry
                .apply_group_update_if_current(update(2, "video", "disconnected", 32), generation,),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        assert!(
            current_group_invite_offer_context(
                &registry,
                "GROUP-CALL",
                generation,
                &target,
                &target,
                true,
            )
            .expect("latest disconnected target")
            .1,
            "a newer roster's video mode must replace the pre-await offer mode"
        );

        assert_eq!(
            registry
                .apply_group_update_if_current(update(3, "video", "connected", 32), generation,),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        assert!(matches!(
            current_group_invite_offer_context(
                &registry,
                "GROUP-CALL",
                generation,
                &target,
                &target,
                true,
            ),
            Err(CallError::Media("ring target is already connected"))
        ));

        assert_eq!(
            registry
                .apply_group_update_if_current(update(4, "video", "disconnected", 1), generation,),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        assert!(matches!(
            current_group_invite_offer_context(
                &registry,
                "GROUP-CALL",
                generation,
                &Jid::new("444444444444444", Server::Lid),
                &Jid::new("444444444444444", Server::Lid),
                false,
            ),
            Err(CallError::Media(
                "group connected-participant limit reached"
            ))
        ));
        registry.remove_if_current("GROUP-CALL", generation);
    }

    #[test]
    fn new_group_invite_context_excludes_disconnected_members() {
        let registry = wacore::voip_control::registry::CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let connected = Jid::new("222222222222222", Server::Lid);
        let disconnected = Jid::new("333333333333333", Server::Lid);
        let target = Jid::new("444444444444444", Server::Lid);
        let generation = registry.insert_group(wacore::voip_control::CallSession::new_outgoing(
            "GROUP-CALL",
            Jid::new("GROUP-CALL", Server::Call),
            creator.clone(),
        ));
        let participant = |jid: Jid, state: &str| {
            let mut participant = GroupCallParticipant::new(jid, Vec::new());
            participant.state = Some(state.to_string());
            participant
        };
        let snapshot = GroupCallUpdate::builder()
            .call_id("GROUP-CALL".to_string())
            .call_creator(creator)
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(vec![
                participant(connected.clone(), "connected"),
                participant(disconnected, "disconnected"),
            ])
            .build();
        assert_eq!(
            registry.apply_group_update_if_current(snapshot, generation),
            wacore::voip_control::group::GroupStateApply::Applied
        );

        let (participants, video) = current_group_invite_offer_context(
            &registry,
            "GROUP-CALL",
            generation,
            &target,
            &target,
            false,
        )
        .expect("new target can be invited");
        assert!(!video);
        assert_eq!(participants.len(), 1);
        assert_eq!(participants[0].jid, connected);
    }

    #[test]
    fn group_invite_context_matches_pn_and_lid_roster_aliases() {
        let registry = wacore::voip_control::registry::CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let connected = Jid::new("222222222222222", Server::Lid);
        let target_lid = Jid::new("333333333333333", Server::Lid);
        let target_pn = Jid::new("12025550123", Server::Pn);
        let generation = registry.insert_group(wacore::voip_control::CallSession::new_outgoing(
            "GROUP-CALL",
            Jid::new("GROUP-CALL", Server::Call),
            creator.clone(),
        ));
        let snapshot = GroupCallUpdate::builder()
            .call_id("GROUP-CALL".to_string())
            .call_creator(creator)
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(vec![
                GroupCallParticipant::builder()
                    .jid(connected.clone())
                    .state("connected".to_string())
                    .devices(Vec::new())
                    .build(),
                GroupCallParticipant::builder()
                    .jid(target_pn.clone())
                    .state("disconnected".to_string())
                    .devices(Vec::new())
                    .build(),
            ])
            .build();
        assert_eq!(
            registry.apply_group_update_if_current(snapshot, generation),
            wacore::voip_control::group::GroupStateApply::Applied
        );

        let (participants, video) = current_group_invite_offer_context(
            &registry,
            "GROUP-CALL",
            generation,
            &target_lid,
            &target_pn,
            true,
        )
        .expect("the PN request and resolved LID identify the same disconnected member");
        assert!(!video);
        assert_eq!(
            participants
                .iter()
                .map(|participant| participant.jid.clone())
                .collect::<Vec<_>>(),
            vec![connected]
        );
        assert!(matches!(
            current_group_invite_offer_context(
                &registry,
                "GROUP-CALL",
                generation,
                &target_lid,
                &target_pn,
                false,
            ),
            Err(CallError::Media(
                "invite target already belongs to the call"
            ))
        ));
    }

    #[test]
    fn initial_group_offer_ack_must_preserve_requested_media() {
        let update = |media: &str| {
            GroupCallUpdate::builder()
                .call_id("GROUP-CALL".to_string())
                .call_creator(Jid::new("111111111111111", Server::Lid))
                .transaction_id(1)
                .media(media.to_string())
                .connected_limit(32)
                .joinable(true)
                .av_upgradable(true)
                .rekey_requested(false)
                .participants(Vec::new())
                .build()
        };

        assert!(ensure_group_offer_media(&update("audio"), false).is_ok());
        assert!(ensure_group_offer_media(&update("video"), true).is_ok());
        assert!(ensure_group_offer_media(&update("audio"), true).is_err());
        assert!(ensure_group_offer_media(&update("video"), false).is_err());
    }

    #[test]
    fn overtaken_group_offer_ack_keeps_its_unfulfilled_rekey_request() {
        let ack = GroupCallUpdate::builder()
            .call_id("GROUP-CALL".to_string())
            .call_creator(Jid::new("111111111111111", Server::Lid))
            .transaction_id(5)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(true)
            .participants(Vec::new())
            .build();
        let mut current = ack.clone();
        current.transaction_id = 6;
        current.rekey_requested = false;

        assert_eq!(
            group_offer_epoch_update(&ack, &current, None).map(|update| update.transaction_id),
            Some(6),
            "the ACK request must fan out against the authoritative overtaking roster"
        );
        assert!(group_offer_epoch_update(&ack, &current, Some(4)).is_some());
        assert!(group_offer_epoch_update(&ack, &current, Some(5)).is_none());
        assert!(group_offer_epoch_update(&ack, &current, Some(6)).is_none());
    }

    /// A startup roster with a connected device still missing its PID is not keyed: the request is
    /// parked for the update that completes the PIDs instead of being claimed and retired.
    #[test]
    fn group_offer_rekey_waits_for_every_connected_pid() {
        use wacore::types::group_call::{GroupCallDevice, GroupCallParticipant};
        let registry = wacore::voip_control::registry::CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let mut late = GroupCallParticipant::new(
            Jid::new("222222222222222", Server::Lid),
            vec![GroupCallDevice::new(
                Jid::new("222222222222222", Server::Lid).with_device(1),
            )],
        );
        late.state = Some("connected".to_string());
        let ack = GroupCallUpdate::builder()
            .call_id("GROUP-CALL".to_string())
            .call_creator(creator.clone())
            .transaction_id(5)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(true)
            .participants(vec![late])
            .build();
        let mut session = wacore::voip_control::CallSession::new_outgoing(
            "GROUP-CALL",
            Jid::new("GROUP-CALL", Server::Call),
            creator,
        );
        session.group = Some(ack.clone());
        let generation = registry.insert_group(session);

        assert!(
            claim_group_offer_rekey(&registry, "GROUP-CALL", generation, &ack, &ack, None)
                .is_none(),
            "no key while a connected device has no PID"
        );
        assert!(
            registry.take_deferred_group_rekey_if_current("GROUP-CALL", generation, 5),
            "the request is parked, not retired"
        );

        let mut complete = ack.clone();
        complete.participants[0].devices[0].pid = Some(3);
        assert_eq!(
            claim_group_offer_rekey(&registry, "GROUP-CALL", generation, &ack, &complete, None)
                .map(|update| update.transaction_id),
            Some(5),
            "a complete roster is keyed"
        );
    }

    /// An accepted ack may arrive with neither update-plane integer and still request a rekey.
    /// Its roster holds transaction zero — no roster transaction has been ordered — and a key
    /// fan-out is built for one transaction id, so the request waits instead of aborting the
    /// offer on a stanza `build_group_enc_rekey` would refuse to build.
    #[test]
    fn a_transaction_zero_offer_ack_defers_its_rekey_request() {
        let partial = |transaction_id: u32| {
            GroupCallUpdate::builder()
                .call_id("GROUP-CALL".to_string())
                .call_creator(Jid::new("111111111111111", Server::Lid))
                .transaction_id(transaction_id)
                .media("audio".to_string())
                .connected_limit(0)
                .joinable(true)
                .av_upgradable(true)
                .rekey_requested(true)
                .participants(Vec::new())
                .build()
        };
        let ack = partial(0);

        assert!(
            group_offer_epoch_update(&ack, &ack, None).is_none(),
            "the partial roster carries no valid key transaction to fan out under"
        );

        let mut ordered = partial(1);
        ordered.rekey_requested = false;
        assert_eq!(
            group_offer_epoch_update(&ack, &ordered, None).map(|update| update.transaction_id),
            Some(1),
            "an ordered roster overtaking the ack answers its request at its own transaction"
        );

        let fulfilled = partial(1);
        assert!(
            group_offer_epoch_update(&fulfilled, &ordered, Some(1)).is_none(),
            "a retained equal epoch still stands in for a new fan-out"
        );

        // When an ordered roster arrives before the ack, the ack reports stale and parks
        // nothing: the suppression must then be judged against the roster that carries the
        // request — against zero, every retained epoch would suppress a roster that has none.
        let mut newer = partial(2);
        newer.rekey_requested = false;
        assert_eq!(
            group_offer_epoch_update(&ack, &newer, Some(1)).map(|update| update.transaction_id),
            Some(2),
            "a retained epoch older than the overtaking roster does not answer this request"
        );
        assert!(
            group_offer_epoch_update(&ack, &newer, Some(2)).is_none(),
            "a retained epoch equal to the overtaking roster already answers it"
        );
    }

    #[test]
    fn delayed_call_link_admission_must_preserve_identity_and_requested_media() {
        let creator = Jid::new("111111111111111", Server::Lid);
        let update = |media: &str| {
            GroupCallUpdate::builder()
                .call_id("GROUP-CALL".to_string())
                .call_creator(creator.clone())
                .transaction_id(1)
                .media(media.to_string())
                .connected_limit(32)
                .joinable(true)
                .av_upgradable(true)
                .rekey_requested(false)
                .participants(Vec::new())
                .build()
        };

        assert!(ensure_call_link_admitted_media(&update("audio"), CallLinkMedia::Audio).is_ok());
        assert!(ensure_call_link_admitted_media(&update("video"), CallLinkMedia::Video).is_ok());
        assert!(ensure_call_link_admitted_media(&update("audio"), CallLinkMedia::Video).is_err());
        assert!(ensure_call_link_admitted_media(&update("video"), CallLinkMedia::Audio).is_err());
        assert!(
            ensure_call_link_admitted_snapshot(&update("audio"), &creator, CallLinkMedia::Audio)
                .is_ok()
        );
        assert!(
            ensure_call_link_admitted_snapshot(
                &update("audio"),
                &Jid::new("222222222222222", Server::Lid),
                CallLinkMedia::Audio,
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn accept_rejects_an_audio_profile_the_peer_did_not_offer() {
        let client = make_client().await;
        let incoming = IncomingCall::new_for_test(
            caller(),
            "STANZA-AUDIO-MISMATCH".into(),
            wacore::time::from_secs(1_700_000_000).expect("timestamp"),
            CallAction::Offer {
                call_id: "CALL-AUDIO-MISMATCH".into(),
                call_creator: caller(),
                caller_pn: None,
                caller_country_code: None,
                device_class: None,
                joinable: false,
                is_video: false,
                audio: vec![wacore::types::call::CallAudioCodec {
                    enc: "opus".into(),
                    rate: 8_000,
                }],
                group_jid: None,
            },
        );
        let (_source_tx, source_rx) = async_channel::unbounded::<Bytes>();
        let (sink_tx, _sink_rx) = async_channel::unbounded::<EncodedAudioFrame>();

        let result = client
            .voip()
            .accept(&incoming)
            .encoded_audio(AudioFormat::OPUS_16KHZ_60MS, source_rx, sink_tx)
            .start()
            .await;

        assert!(matches!(
            result,
            Err(CallError::AudioFormatNotOffered(16_000))
        ));
    }

    fn incoming_offer(video: bool) -> IncomingCall {
        IncomingCall::new_for_test(
            caller(),
            "STANZA-ANSWER-SIGNALING".into(),
            wacore::time::from_secs(1_700_000_000).expect("timestamp"),
            CallAction::Offer {
                call_id: "CALL-ANSWER-SIGNALING".into(),
                call_creator: caller(),
                caller_pn: None,
                caller_country_code: None,
                device_class: None,
                joinable: false,
                is_video: video,
                audio: vec![wacore::types::call::CallAudioCodec {
                    enc: "opus".into(),
                    rate: 16_000,
                }],
                group_jid: None,
            },
        )
    }

    async fn register_answer(client: &Client, incoming: &IncomingCall) -> RegisteredCall {
        let mut session = wacore::voip_control::CallSession::new_incoming(
            incoming.action.call_id(),
            incoming.from.clone(),
            incoming.action.call_creator().clone(),
        );
        session.audio_format = Some(crate::voip_control::MediaAudioFormat::MLOW_16KHZ_60MS);
        RegisteredCall::new(client, session).await
    }

    /// An `<offer>` whose `<capability>` carries the given blob, or none at all.
    fn offer_with_capability(capability: Option<(u32, Vec<u8>)>) -> IncomingCall {
        let peer_device = capability
            .map(|(version, bytes)| GroupCallDevice::new(caller()).with_capability(version, bytes));
        incoming_offer(false).with_peer_device_for_test(peer_device)
    }

    // The callee half of the #1105 fix, and the cheaper of the two: the peer's capability is in the
    // offer, before anything is fixed, so the call simply starts on the right codec. It had no test.
    #[test]
    fn a_callee_starts_on_opus_when_the_offer_clears_the_mlow_bit() {
        use wacore::stanza::call::{CAPABILITY_OFFER, CAPABILITY_STANDARD_OPUS_OFFER};
        use wacore::voip::AudioCodec;

        let outside_rollout =
            offer_with_capability(Some((1, CAPABILITY_STANDARD_OPUS_OFFER.to_vec())));
        assert_eq!(
            peer_selected_codec_from_offer(&outside_rollout, AudioFormat::MLOW_16KHZ_60MS),
            Some(AudioCodec::Opus),
            "a peer that cannot decode MLOW must not be sent it"
        );

        let inside_rollout = offer_with_capability(Some((1, CAPABILITY_OFFER.to_vec())));
        assert_eq!(
            peer_selected_codec_from_offer(&inside_rollout, AudioFormat::MLOW_16KHZ_60MS),
            None,
            "both sides asked for MLOW, so nothing changes"
        );

        assert_eq!(
            peer_selected_codec_from_offer(
                &offer_with_capability(None),
                AudioFormat::MLOW_16KHZ_60MS
            ),
            None,
            "a peer that announced nothing resets nothing"
        );
    }

    // A group offer carries the capability of the ONE device that invited us, while the engine
    // applies the call's format to EVERY participant. Read as a call-wide decision, one member
    // outside the MLOW rollout silences every member still inside it -- the roster decoded under a
    // grammar only the inviter uses. A group answers per participant instead, which the engine's
    // classification and probe already provide.
    #[test]
    fn a_group_offer_never_picks_the_roster_codec_from_the_inviting_device() {
        use wacore::stanza::call::CAPABILITY_STANDARD_OPUS_OFFER;
        use wacore::voip::AudioCodec;

        let mut incoming =
            offer_with_capability(Some((1, CAPABILITY_STANDARD_OPUS_OFFER.to_vec())));
        assert_eq!(
            peer_selected_codec_from_offer(&incoming, AudioFormat::MLOW_16KHZ_60MS),
            Some(AudioCodec::Opus),
            "the same capability decides a 1:1 call, which is the case it is for"
        );

        let group = GroupCallUpdate::builder()
            .call_id(incoming.action.call_id().to_string())
            .call_creator(caller())
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        incoming.group = Some(Box::new(group));
        assert_eq!(
            peer_selected_codec_from_offer(&incoming, AudioFormat::MLOW_16KHZ_60MS),
            None,
            "but one device cannot answer it for a roster"
        );
    }

    // A consumer that deliberately configured a profile whose TIMING differs keeps it: the RFC 7587
    // clock is not something a capability bit may silently change under a live stream.
    #[test]
    fn a_profile_with_its_own_timing_is_left_exactly_as_configured() {
        use wacore::stanza::call::CAPABILITY_STANDARD_OPUS_OFFER;

        let outside_rollout =
            offer_with_capability(Some((1, CAPABILITY_STANDARD_OPUS_OFFER.to_vec())));
        for format in [
            AudioFormat::OPUS_RFC7587_16KHZ_60MS,
            AudioFormat::OPUS_RFC7587_48KHZ_60MS,
        ] {
            assert_eq!(
                peer_selected_codec_from_offer(&outside_rollout, format),
                None,
                "{format:?} has its own timing and must be preserved"
            );
        }
    }

    // MLOW's escape profile carries standard Opus inside MLOW's container, so what the capability
    // gates is the container, not the codec name. A peer that cleared the bit registers native Opus
    // on the same payload type and cannot parse the escape's rewritten TOC -- and because the two
    // formats agree on every timing field, dropping the escape costs nothing and changes no RTP
    // header byte. Read as "the codec is already Opus, nothing to do", the call would keep sending
    // a container the peer does not speak.
    #[test]
    fn the_mlow_escape_is_dropped_for_a_peer_outside_the_rollout() {
        use wacore::stanza::call::{CAPABILITY_OFFER, CAPABILITY_STANDARD_OPUS_OFFER};
        use wacore::voip::AudioCodec;

        let outside_rollout =
            offer_with_capability(Some((1, CAPABILITY_STANDARD_OPUS_OFFER.to_vec())));
        assert_eq!(
            peer_selected_codec_from_offer(&outside_rollout, AudioFormat::OPUS_MLOW_16KHZ_60MS),
            Some(AudioCodec::Opus),
            "the escape has to give way to native Opus"
        );
        assert_eq!(
            AudioFormat::OPUS_MLOW_16KHZ_60MS.sibling_for(AudioCodec::Opus),
            Some(AudioFormat::OPUS_16KHZ_60MS),
            "and the timing lets it, so nothing is re-signalled"
        );

        // A peer inside the rollout speaks the container: the escape stays.
        let inside_rollout = offer_with_capability(Some((1, CAPABILITY_OFFER.to_vec())));
        assert_eq!(
            peer_selected_codec_from_offer(&inside_rollout, AudioFormat::OPUS_MLOW_16KHZ_60MS),
            None
        );
    }

    // Which format the ENGINE gets and which one the WIRE gets are two answers, and for an encoded
    // endpoint they differ. Collapsing them told the engine its source was already native Opus,
    // which is exactly the comparison it uses to decide whether the escape's TOCs need translating
    // -- so it translated nothing and the peer got bytes it cannot parse.
    #[test]
    fn an_encoded_endpoint_keeps_its_own_format_while_the_wire_moves() {
        use wacore::voip::AudioCodec;

        let plan = negotiated_audio_plan(
            AudioFormat::OPUS_MLOW_16KHZ_60MS,
            true,
            Some(AudioCodec::Opus),
        )
        .expect("a container change is answerable");
        assert_eq!(
            plan.engine_format,
            AudioFormat::OPUS_MLOW_16KHZ_60MS,
            "the engine has to keep knowing what the source emits"
        );
        assert_eq!(plan.wire_format, AudioFormat::OPUS_16KHZ_60MS);
        assert_eq!(
            plan.engine_switch,
            Some(AudioCodec::Opus),
            "so the move onto the wire format is a switch, applied before any packet"
        );

        // A PCM endpoint has no fixed source, so the engine is simply built on the wire format and
        // there is nothing to switch.
        let plan =
            negotiated_audio_plan(AudioFormat::MLOW_16KHZ_60MS, false, Some(AudioCodec::Opus))
                .expect("PCM follows the negotiation");
        assert_eq!(plan.engine_format, AudioFormat::OPUS_16KHZ_60MS);
        assert_eq!(plan.wire_format, AudioFormat::OPUS_16KHZ_60MS);
        assert_eq!(plan.engine_switch, None);

        // A codec the source cannot emit is still refused: nothing can tell it to encode MLow.
        assert!(matches!(
            negotiated_audio_plan(AudioFormat::OPUS_16KHZ_60MS, true, Some(AudioCodec::Mlow)),
            Err(CallError::EncodedAudioCodecNotNegotiated { .. })
        ));

        // Nothing selected changes nothing, for either kind of endpoint.
        for encoded in [true, false] {
            let plan = negotiated_audio_plan(AudioFormat::MLOW_16KHZ_60MS, encoded, None)
                .expect("no selection is not a failure");
            assert_eq!(plan.engine_format, AudioFormat::MLOW_16KHZ_60MS);
            assert_eq!(plan.wire_format, AudioFormat::MLOW_16KHZ_60MS);
            assert_eq!(plan.engine_switch, None);
        }
    }

    // A blob the peer sent that cannot be read resets everything, unlike a blob it never sent. The
    // two are opposite directions and getting them the same way round is the shape of #1105.
    #[test]
    fn an_unreadable_offer_capability_downgrades_but_an_absent_one_does_not() {
        use wacore::voip::AudioCodec;

        // Present, valid `ver`, but no bitmask at all.
        let empty = offer_with_capability(Some((1, Vec::new())));
        assert_eq!(
            peer_selected_codec_from_offer(&empty, AudioFormat::MLOW_16KHZ_60MS),
            Some(AudioCodec::Opus)
        );
        // A version below the one index 31 belongs to answers false for everything.
        let stale =
            offer_with_capability(Some((0, vec![0x00, 0x05, 0xf7, 0x09, 0xe0, 0xbb, 0x13])));
        assert_eq!(
            peer_selected_codec_from_offer(&stale, AudioFormat::MLOW_16KHZ_60MS),
            Some(AudioCodec::Opus)
        );
    }

    // An `EncodedAudioSource` emits one codec for the life of the call and has nothing to be told
    // a switch on, so a call whose negotiation lands on the other one is refused rather than
    // answered: taking it would send MLow bytes in a profile that accepts any nonempty payload, and
    // the peer would hear noise with nothing on this side noticing.
    #[tokio::test]
    async fn accept_refuses_a_fixed_encoded_codec_the_peer_did_not_negotiate() {
        use wacore::stanza::call::CAPABILITY_STANDARD_OPUS_OFFER;
        use wacore::voip::AudioCodec;

        let client = make_client().await;
        let outside_rollout =
            offer_with_capability(Some((1, CAPABILITY_STANDARD_OPUS_OFFER.to_vec())));
        let (_source_tx, source_rx) = async_channel::unbounded::<Bytes>();
        let (sink_tx, _sink_rx) = async_channel::unbounded::<EncodedAudioFrame>();

        let result = client
            .voip()
            .accept(&outside_rollout)
            .encoded_audio(AudioFormat::MLOW_16KHZ_60MS, source_rx, sink_tx)
            .start()
            .await;

        let error = result.err().expect("the mismatch must be refused");
        assert!(
            matches!(
                error,
                CallError::EncodedAudioCodecNotNegotiated {
                    configured: AudioCodec::Mlow,
                    selected: AudioCodec::Opus,
                }
            ),
            "expected the mismatch to be refused, got {error:?}"
        );
    }

    #[tokio::test]
    async fn audio_offer_rejects_from_start_video_endpoints() {
        let client = make_client().await;
        let incoming = incoming_offer(false);
        let (_audio_tx, audio_rx) = async_channel::unbounded::<Bytes>();
        let (audio_out, _audio_out_rx) = async_channel::unbounded::<EncodedAudioFrame>();
        let (_video_tx, video_rx) = async_channel::unbounded::<Vec<u8>>();
        let (video_out, _video_out_rx) = async_channel::unbounded::<VideoFrame>();

        let result = client
            .voip()
            .accept(&incoming)
            .encoded_audio(AudioFormat::OPUS_16KHZ_60MS, audio_rx, audio_out)
            .video(video_rx, video_out)
            .start()
            .await;

        assert!(matches!(result, Err(CallError::VideoNotOffered)));
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "invalid video configuration must fail before registration"
        );
    }

    #[tokio::test]
    async fn relayless_group_invite_is_answered_before_waiting_for_the_relay() {
        let (client, _sent) = make_sending_client().await;
        let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
        install_noise_transport(&client, transport.clone()).await;
        let mut incoming = incoming_offer(false);
        let call_id = incoming.action.call_id().to_string();
        incoming.group = Some(Box::new(
            GroupCallUpdate::builder()
                .call_id(call_id.clone())
                .call_creator(caller())
                .transaction_id(1)
                .media("audio".to_string())
                .connected_limit(32)
                .joinable(true)
                .av_upgradable(true)
                .rekey_requested(false)
                .participants(Vec::new())
                .build(),
        ));
        let mut session = wacore::voip_control::CallSession::new_incoming(
            incoming.action.call_id(),
            incoming.from.clone(),
            incoming.action.call_creator().clone(),
        );
        session.group = incoming.group.as_deref().cloned();
        let generation = client
            .call_registry()
            .insert_ringing_group_if_inactive(session)
            .expect("valid group snapshot")
            .expect("ringing group generation");
        incoming.set_ringing_generation(generation);
        let call_service = Jid::new(&call_id, Server::Call).to_string();
        let (_source_tx, source_rx) = async_channel::unbounded::<Bytes>();
        let (sink_tx, _sink_rx) = async_channel::unbounded::<EncodedAudioFrame>();
        let voip = client.voip();
        let start = voip
            .accept(&incoming)
            .encoded_audio(AudioFormat::MLOW_16KHZ_60MS, source_rx, sink_tx)
            .start();
        tokio::pin!(start);

        // Both responses can be sent in one polling burst. A second one-shot observer installed
        // after the first response loses that accept; the transport retains the entire wire stream.
        tokio::select! {
            _ = async {
                while transport.sent_count() < 2 {
                    tokio::task::yield_now().await;
                }
            } => {},
            _ = &mut start => panic!("start must not finish before the invitation is answered"),
        }
        let frames = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
        assert_eq!(frames.len(), 2);
        for (frame, expected) in frames.iter().zip(["preaccept", "accept"]) {
            let bytes = wacore_binary::util::unpack(frame).expect("frame");
            let node = wacore_binary::OwnedNodeRef::new(bytes.into_owned()).expect("node");
            assert_eq!(
                node.get().get_attr("to").map(ToString::to_string),
                Some(call_service.clone())
            );
            assert_eq!(
                node.get().children().expect("action")[0].tag.as_ref(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn incoming_group_offer_rejects_conflicting_roster_media() {
        let client = make_client().await;
        let mut incoming = incoming_offer(true);
        let call_id = incoming.action.call_id().to_string();
        let mut group = GroupCallUpdate::builder()
            .call_id(call_id)
            .call_creator(caller())
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        group.relay = Some(sample_group_relay(1));
        incoming.group = Some(Box::new(group));
        let mut session = wacore::voip_control::CallSession::new_incoming(
            incoming.action.call_id(),
            incoming.from.clone(),
            incoming.action.call_creator().clone(),
        );
        session.media = wacore::types::call::CallMedia::Video;
        session.group = incoming.group.as_deref().cloned();
        let generation = client
            .call_registry()
            .insert_ringing_group_if_inactive(session)
            .expect("valid group snapshot")
            .expect("ringing group generation");
        incoming.set_ringing_generation(generation);
        let (_source_tx, source_rx) = async_channel::unbounded::<Bytes>();
        let (sink_tx, _sink_rx) = async_channel::unbounded::<EncodedAudioFrame>();

        let result = client
            .voip()
            .accept(&incoming)
            .encoded_audio(AudioFormat::MLOW_16KHZ_60MS, source_rx, sink_tx)
            .start()
            .await;

        assert!(matches!(
            result,
            Err(CallError::Response(message))
                if message == "group offer signaling and roster media modes differ"
        ));
        assert!(
            client
                .call_registry()
                .is_current(incoming.action.call_id(), generation),
            "conflicting media must fail before accepting or replacing the ringing generation"
        );
        // The eager answers refuse the same offer instead of announcing a media mode.
        for result in [
            client.voip().preaccept_group_invite(&incoming).await,
            client.voip().accept_group_invite(&incoming).await,
        ] {
            assert!(matches!(
                result,
                Err(CallError::Response(message))
                    if message == "group offer signaling and roster media modes differ"
            ));
        }
    }

    fn register_relayless_group_offer(client: &Client) -> IncomingCall {
        let mut incoming = incoming_offer(false);
        incoming.group = Some(Box::new(
            GroupCallUpdate::builder()
                .call_id(incoming.action.call_id().to_string())
                .call_creator(caller())
                .transaction_id(1)
                .media("audio".to_string())
                .connected_limit(32)
                .joinable(true)
                .av_upgradable(true)
                .rekey_requested(false)
                .participants(Vec::new())
                .build(),
        ));
        let mut session = wacore::voip_control::CallSession::new_incoming(
            incoming.action.call_id(),
            incoming.from.clone(),
            incoming.action.call_creator().clone(),
        );
        session.group = incoming.group.as_deref().cloned();
        let generation = client
            .call_registry()
            .insert_ringing_group_if_inactive(session)
            .unwrap()
            .unwrap();
        incoming.set_ringing_generation(generation);
        incoming
    }

    #[tokio::test(start_paused = true)]
    async fn local_only_relayless_group_setup_errors_still_terminate() {
        for timeout in [true, false] {
            let (client, _) = make_sending_client().await;
            let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
            install_noise_transport(&client, transport.clone()).await;
            let incoming = register_relayless_group_offer(&client);
            let call_id = incoming.action.call_id().to_string();
            let generation = incoming.ringing_generation().unwrap();
            let mut conflicting = incoming.group.as_deref().unwrap().clone();
            let (_mic, source) = async_channel::unbounded::<Bytes>();
            let (sink, _speaker) = async_channel::unbounded::<EncodedAudioFrame>();
            let starting_client = client.clone();
            let starting = tokio::spawn(async move {
                starting_client
                    .voip()
                    .accept(&incoming)
                    .local_only_on_cancel()
                    .encoded_audio(AudioFormat::MLOW_16KHZ_60MS, source, sink)
                    .start()
                    .await
            });
            while transport.sent_count() < 2 {
                assert!(!starting.is_finished());
                tokio::task::yield_now().await;
            }
            if timeout {
                tokio::time::advance(OFFER_ACK_RELAY_TIMEOUT).await;
            } else {
                conflicting.transaction_id = 2;
                conflicting.media = "video".to_string();
                conflicting.relay = Some(sample_group_relay(1));
                assert_eq!(
                    client
                        .call_registry()
                        .apply_group_update_if_current(conflicting, generation),
                    wacore::voip_control::group::GroupStateApply::Applied
                );
            }
            let error = starting.await.unwrap().err().expect("setup must fail");
            if timeout {
                assert!(matches!(error, CallError::ResponseTimeout));
            } else {
                assert!(matches!(error, CallError::Response(message)
                    if message == "group offer signaling and roster media modes differ"));
            }
            assert_eq!(client.call_registry().active_count(), 0);
            let frames = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
            assert_eq!(frames.len(), 3, "normal errors await exactly one terminate");
            let bytes = wacore_binary::util::unpack(&frames[2]).unwrap();
            let node = wacore_binary::OwnedNodeRef::new(bytes.into_owned()).unwrap();
            assert_eq!(
                node.get().get_attr("to").map(ToString::to_string),
                Some(Jid::new(&call_id, Server::Call).to_string())
            );
            assert_eq!(node.get().children().unwrap()[0].tag.as_ref(), "terminate");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn local_only_relayless_group_cancellation_sends_no_terminate() {
        let (client, _) = make_sending_client().await;
        let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
        install_noise_transport(&client, transport.clone()).await;
        let incoming = register_relayless_group_offer(&client);
        let (_mic, source) = async_channel::unbounded::<Bytes>();
        let (sink, _speaker) = async_channel::unbounded::<EncodedAudioFrame>();
        let starting_client = client.clone();
        let starting = tokio::spawn(async move {
            starting_client
                .voip()
                .accept(&incoming)
                .local_only_on_cancel()
                .encoded_audio(AudioFormat::MLOW_16KHZ_60MS, source, sink)
                .start()
                .await
        });
        while transport.sent_count() < 2 {
            assert!(!starting.is_finished());
            tokio::task::yield_now().await;
        }
        starting.abort();
        assert!(starting.await.err().unwrap().is_cancelled());
        assert_eq!(client.call_registry().active_count(), 0);
        tokio::time::advance(OFFER_ACK_RELAY_TIMEOUT).await;
        assert_eq!(
            transport.sent_count(),
            2,
            "cancellation cannot send terminate"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn local_only_cancellation_during_setup_error_terminate_never_retries() {
        let (client, _) = make_sending_client().await;
        let (entered_tx, entered) = async_channel::bounded(1);
        let (release, release_rx) = async_channel::bounded(1);
        let transport = Arc::new(GatedSendTransport {
            gate_attempt: 2,
            fail_gated_send: false,
            attempts: AtomicUsize::new(0),
            entered: entered_tx,
            release: release_rx,
        });
        install_noise_transport(&client, transport.clone()).await;
        let incoming = register_relayless_group_offer(&client);
        let call_id = incoming.action.call_id().to_string();
        let (_mic, source) = async_channel::unbounded::<Bytes>();
        let (sink, _speaker) = async_channel::unbounded::<EncodedAudioFrame>();
        let starting_client = client.clone();
        let starting = tokio::spawn(async move {
            starting_client
                .voip()
                .accept(&incoming)
                .local_only_on_cancel()
                .encoded_audio(AudioFormat::MLOW_16KHZ_60MS, source, sink)
                .start()
                .await
        });
        tokio::time::timeout(OFFER_ACK_RELAY_TIMEOUT * 2, entered.recv())
            .await
            .expect("timeout cleanup must reach terminate")
            .unwrap();
        assert_eq!(client.call_registry().active_count(), 0);
        starting.abort();
        assert!(starting.await.err().unwrap().is_cancelled());
        assert!(
            client
                .answer_transition_lock(&call_id)
                .try_lock_arc()
                .is_some()
        );
        tokio::task::yield_now().await;
        // The writer still owns the original terminate. Once released, a later send acts as a
        // queue barrier: cancellation must not have scheduled a second terminal write behind it.
        release.send(()).await.unwrap();
        client
            .send_node(wacore_binary::builder::NodeBuilder::new("presence").build())
            .await
            .unwrap();
        assert_eq!(transport.attempts.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn stale_direct_accept_cannot_borrow_or_replace_a_group_offer() {
        let client = make_client().await;
        let incoming = incoming_offer(false);
        let call_id = incoming.action.call_id().to_string();
        let group_creator = Jid::new("15550003333", Server::Lid);
        let mut group_session = wacore::voip_control::CallSession::new_incoming(
            &call_id,
            group_creator.clone(),
            group_creator.clone(),
        );
        group_session.group = Some(
            GroupCallUpdate::builder()
                .call_id(call_id.clone())
                .call_creator(group_creator)
                .transaction_id(1)
                .media("audio".to_string())
                .connected_limit(32)
                .joinable(true)
                .av_upgradable(true)
                .rekey_requested(false)
                .participants(Vec::new())
                .build(),
        );
        let generation = client
            .call_registry()
            .insert_ringing_group_if_inactive(group_session)
            .expect("valid group snapshot")
            .expect("ringing group generation");
        let (_source_tx, source_rx) = async_channel::unbounded::<Bytes>();
        let (sink_tx, _sink_rx) = async_channel::unbounded::<EncodedAudioFrame>();

        let result = client
            .voip()
            .accept(&incoming)
            .encoded_audio(AudioFormat::MLOW_16KHZ_60MS, source_rx, sink_tx)
            .start()
            .await;

        assert!(matches!(result, Err(CallError::CallEndedDuringSetup)));
        assert!(
            client.call_registry().is_current(&call_id, generation),
            "the newer ringing group generation must survive a stale direct accept"
        );
    }

    #[tokio::test]
    async fn stale_group_accept_cannot_borrow_the_replacement_generation() {
        let client = make_client().await;
        let mut incoming = incoming_offer(false);
        let call_id = incoming.action.call_id().to_string();
        let creator = incoming.action.call_creator().clone();
        let mut update = GroupCallUpdate::builder()
            .call_id(call_id.clone())
            .call_creator(creator.clone())
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        update.relay = Some(sample_group_relay(1));
        incoming.group = Some(Box::new(update.clone()));

        let mut stale_session = wacore::voip_control::CallSession::new_incoming(
            &call_id,
            creator.clone(),
            creator.clone(),
        );
        stale_session.group = Some(update.clone());
        let stale = client
            .call_registry()
            .insert_ringing_group_if_inactive(stale_session)
            .expect("valid group snapshot")
            .expect("ringing group generation");
        incoming.set_ringing_generation(stale);

        let mut replacement_session =
            wacore::voip_control::CallSession::new_incoming(&call_id, creator.clone(), creator);
        replacement_session.group = Some(update);
        let replacement = client
            .call_registry()
            .insert_ringing_group(replacement_session);
        let (_source_tx, source_rx) = async_channel::unbounded::<Bytes>();
        let (sink_tx, _sink_rx) = async_channel::unbounded::<EncodedAudioFrame>();

        let result = client
            .voip()
            .accept(&incoming)
            .encoded_audio(AudioFormat::MLOW_16KHZ_60MS, source_rx, sink_tx)
            .start()
            .await;

        assert!(matches!(result, Err(CallError::CallEndedDuringSetup)));
        assert!(
            client.call_registry().is_current(&call_id, replacement),
            "a retained offer event must not claim a newer same-id group generation"
        );
    }

    #[tokio::test]
    async fn active_group_invite_waits_for_its_usable_relay_snapshot() {
        let registry = wacore::voip_control::registry::CallRegistry::new();
        let call_id = "ACTIVE-GROUP-INVITE";
        let creator = caller();
        let update = GroupCallUpdate::builder()
            .call_id(call_id.to_string())
            .call_creator(creator.clone())
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        let mut session =
            wacore::voip_control::CallSession::new_incoming(call_id, creator.clone(), creator);
        session.group = Some(update.clone());
        let generation = registry
            .insert_ringing_group_if_inactive(session)
            .expect("valid group snapshot")
            .expect("ringing generation");
        let mut wait = Box::pin(wait_for_group_relay(&registry, call_id, generation));

        assert!(
            tokio::time::timeout(Duration::from_millis(20), wait.as_mut())
                .await
                .is_err(),
            "media attachment must not reject while the invitation relay is still racing in"
        );
        let mut admitted = update;
        admitted.transaction_id = 2;
        admitted.relay = Some(sample_group_relay(2));
        assert_eq!(
            registry.apply_group_update_if_current(admitted, generation),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        assert!(
            wait.await.expect("relay update").relay.is_some(),
            "the waiter must return the newly committed usable relay"
        );
    }

    #[tokio::test]
    async fn offer_without_media_reports_media_error() {
        let client = make_client().await;
        let incoming = incoming_offer(false);
        let (_source_tx, source_rx) = async_channel::unbounded::<Bytes>();
        let (sink_tx, _sink_rx) = async_channel::unbounded::<EncodedAudioFrame>();

        let result = client
            .voip()
            .accept(&incoming)
            .encoded_audio(AudioFormat::MLOW_16KHZ_60MS, source_rx, sink_tx)
            .start()
            .await;

        assert!(matches!(
            result,
            Err(CallError::Media("offer carried no media block"))
        ));
    }

    #[tokio::test]
    async fn peer_terminate_before_preaccept_reaps_pending_answer() {
        let (client, sent_count) = make_sending_client().await;
        let incoming = incoming_offer(false);
        client
            .call_registry()
            .mark_incoming_ringing(incoming.action.call_id());
        let registration = register_answer(&client, &incoming).await;
        let mut teardown = AnswerTeardown::new(&client, &registration);

        // A terminal stanza may land after registration but before the first answer send.
        terminate_call(&client, incoming.action.call_id());
        let result = send_answer_signaling_with_ids(
            &client,
            &incoming,
            AudioFormat::MLOW_16KHZ_60MS,
            wacore::types::call::CallMedia::Audio,
            &registration,
            &mut teardown,
            ("PREACCEPT-TERMINATED-ID", "ACCEPT-TERMINATED-ID"),
        )
        .await;

        assert!(matches!(result, Err(CallError::CallEndedDuringSetup)));
        assert_eq!(
            sent_count.load(Ordering::SeqCst),
            0,
            "neither preaccept nor accept may be sent after the caller terminates"
        );
        assert_eq!(client.call_registry().active_count(), 0);
    }

    #[test]
    fn answer_signaling_builds_selected_audio_nodes() {
        let (preaccept, accept) = build_answer_signaling(
            &incoming_offer(false),
            AudioFormat::MLOW_16KHZ_60MS,
            wacore::types::call::CallMedia::Audio,
            wacore::types::call::AnswerScope::Direct,
            "PREACCEPT-ID",
            "ACCEPT-ID",
        )
        .expect("answer signaling");

        let preaccept_ref = preaccept.as_node_ref();
        assert_eq!(
            preaccept_ref.attrs().optional_string("id").as_deref(),
            Some("PREACCEPT-ID")
        );
        let preaccept_action = &preaccept_ref.children().expect("preaccept action")[0];
        assert_eq!(preaccept_action.tag.as_ref(), "preaccept");
        assert_eq!(
            preaccept_action
                .get_optional_child("audio")
                .and_then(|audio| audio.attrs().optional_string("rate"))
                .as_deref(),
            Some("16000")
        );
        assert_eq!(
            preaccept_action
                .get_optional_child("capability")
                .and_then(|capability| capability.content_bytes()),
            Some(CAPABILITY_PREACCEPT.as_slice())
        );

        let accept_ref = accept.as_node_ref();
        assert_eq!(
            accept_ref.attrs().optional_string("id").as_deref(),
            Some("ACCEPT-ID")
        );
        let accept_action = &accept_ref.children().expect("accept action")[0];
        assert_eq!(accept_action.tag.as_ref(), "accept");
        assert_eq!(
            accept_action
                .get_optional_child("capability")
                .and_then(|capability| capability.content_bytes()),
            Some(CAPABILITY_OFFER.as_slice())
        );
    }

    #[test]
    fn group_answer_signaling_targets_the_call_scope() {
        let mut incoming = incoming_offer(false);
        let call_id = incoming.action.call_id().to_string();
        incoming.group = Some(Box::new(
            GroupCallUpdate::builder()
                .call_id(call_id.clone())
                .call_creator(caller())
                .transaction_id(1)
                .media("audio".to_string())
                .connected_limit(32)
                .joinable(true)
                .av_upgradable(true)
                .rekey_requested(false)
                .participants(Vec::new())
                .build(),
        ));
        let (preaccept, accept) = build_answer_signaling(
            &incoming,
            AudioFormat::MLOW_16KHZ_60MS,
            wacore::types::call::CallMedia::Audio,
            wacore::types::call::AnswerScope::Group,
            "PREACCEPT-GROUP-ID",
            "ACCEPT-GROUP-ID",
        )
        .expect("group answer signaling");
        let expected = Jid::new(call_id, Server::Call);
        for node in [preaccept, accept] {
            assert_eq!(
                node.as_node_ref().attrs().optional_jid("to"),
                Some(expected.clone())
            );
        }
    }

    #[tokio::test]
    async fn answer_signaling_sends_preaccept_before_accept() {
        let client = make_client().await;
        let (transport, entered_rx, release_tx) = gated_send_transport(0, false);
        install_noise_transport(&client, transport).await;
        let incoming = incoming_offer(false);
        let registration = register_answer(&client, &incoming).await;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        let preaccept_waiter = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("call").attr("id", "PREACCEPT-ORDER-ID"),
        );
        let mut accept_waiter = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("call").attr("id", "ACCEPT-ORDER-ID"),
        );

        let send = send_answer_signaling_with_ids(
            &client,
            &incoming,
            AudioFormat::MLOW_16KHZ_60MS,
            wacore::types::call::CallMedia::Audio,
            &registration,
            &mut teardown,
            ("PREACCEPT-ORDER-ID", "ACCEPT-ORDER-ID"),
        );
        let observe = async {
            let preaccept = tokio::time::timeout(Duration::from_secs(2), preaccept_waiter)
                .await
                .expect("preaccept must reach send_node")
                .expect("preaccept waiter");
            entered_rx
                .recv()
                .await
                .expect("preaccept transport attempt");
            assert_eq!(
                preaccept
                    .as_node_ref()
                    .children()
                    .expect("preaccept action")[0]
                    .tag
                    .as_ref(),
                "preaccept"
            );
            assert!(
                tokio::time::timeout(Duration::from_millis(20), &mut accept_waiter)
                    .await
                    .is_err(),
                "accept must not be emitted while the preaccept transport write is blocked"
            );
            assert_eq!(
                client.call_registry().phase(incoming.action.call_id()),
                Some(CallPhase::Ringing),
            );

            release_tx.send(()).await.expect("release first send");
            let accept = tokio::time::timeout(Duration::from_secs(2), accept_waiter)
                .await
                .expect("accept must follow preaccept")
                .expect("accept waiter");
            assert_eq!(
                accept.as_node_ref().children().expect("accept action")[0]
                    .tag
                    .as_ref(),
                "accept"
            );
        };

        let (result, ()) = tokio::join!(send, observe);
        result.expect("answer signaling");
        assert_eq!(
            client.call_registry().phase(incoming.action.call_id()),
            Some(CallPhase::Connecting),
        );
        teardown.disarm();
    }

    #[tokio::test]
    async fn preaccept_precedes_slow_answer_preparation() {
        let (client, _sent_count) = make_sending_client().await;
        let incoming = incoming_offer(false);
        let registration = register_answer(&client, &incoming).await;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        let (preaccept, _accept) = build_answer_signaling(
            &incoming,
            AudioFormat::MLOW_16KHZ_60MS,
            wacore::types::call::CallMedia::Audio,
            wacore::types::call::AnswerScope::Direct,
            "PREACCEPT-EARLY-ID",
            "ACCEPT-AFTER-PREPARE-ID",
        )
        .expect("answer signaling");
        let preaccept_waiter = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("call").attr("id", "PREACCEPT-EARLY-ID"),
        );
        let (prepare_tx, prepare_rx) = async_channel::bounded(1);
        let prepared = Arc::new(AtomicBool::new(false));
        let prepare = {
            let prepared = prepared.clone();
            async move {
                prepare_rx.recv().await.expect("release preparation");
                prepared.store(true, Ordering::SeqCst);
                Ok::<_, CallError>(())
            }
        };

        let answer = send_preaccept_then_prepare(
            client.as_ref(),
            &registration,
            &mut teardown,
            Some(preaccept),
            prepare,
        );
        let observe = async {
            preaccept_waiter.await.expect("preaccept waiter");
            assert!(
                !prepared.load(Ordering::SeqCst),
                "preaccept must be sent while answer preparation is still pending"
            );
            prepare_tx.send(()).await.expect("finish preparation");
        };

        let (result, ()) = tokio::join!(answer, observe);
        result.expect("preaccept then prepare");
        teardown.disarm();
    }

    #[tokio::test]
    async fn peer_terminate_during_preparation_stops_before_accept() {
        let (client, sent_count) = make_sending_client().await;
        let incoming = incoming_offer(false);
        let registration = register_answer(&client, &incoming).await;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        let (preaccept, accept) = build_answer_signaling(
            &incoming,
            AudioFormat::MLOW_16KHZ_60MS,
            wacore::types::call::CallMedia::Audio,
            wacore::types::call::AnswerScope::Direct,
            "PREACCEPT-PEER-END-ID",
            "ACCEPT-PEER-END-ID",
        )
        .expect("answer signaling");
        let preaccept_waiter = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("call").attr("id", "PREACCEPT-PEER-END-ID"),
        );
        let (prepare_tx, prepare_rx) = async_channel::bounded(1);

        let answer = async {
            send_preaccept_then_prepare(
                client.as_ref(),
                &registration,
                &mut teardown,
                Some(preaccept),
                async {
                    prepare_rx.recv().await.expect("release preparation");
                    Ok::<_, CallError>(())
                },
            )
            .await?;
            registration.ensure_current()?;
            send_answer_node(client.as_ref(), &registration, &mut teardown, accept).await
        };
        let end_peer = async {
            preaccept_waiter.await.expect("preaccept waiter");
            terminate_call(&client, incoming.action.call_id());
            prepare_tx.send(()).await.expect("finish preparation");
        };

        let (result, ()) = tokio::join!(answer, end_peer);
        assert!(matches!(result, Err(CallError::CallEndedDuringSetup)));
        assert_eq!(
            sent_count.load(Ordering::SeqCst),
            1,
            "peer termination after preaccept must suppress the final accept"
        );
    }

    #[tokio::test]
    async fn accept_send_failure_terminates_after_preaccept() {
        let client = make_client().await;
        let (transport, entered_rx, release_tx) = gated_send_transport(1, true);
        install_noise_transport(&client, transport).await;
        let incoming = incoming_offer(false);
        let registration = register_answer(&client, &incoming).await;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        let preaccept_waiter = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("call").attr("id", "PREACCEPT-FAIL-ID"),
        );
        let accept_waiter = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("call").attr("id", "ACCEPT-FAIL-ID"),
        );

        let send = send_answer_signaling_with_ids(
            &client,
            &incoming,
            AudioFormat::MLOW_16KHZ_60MS,
            wacore::types::call::CallMedia::Audio,
            &registration,
            &mut teardown,
            ("PREACCEPT-FAIL-ID", "ACCEPT-FAIL-ID"),
        );
        let observe = async {
            preaccept_waiter.await.expect("preaccept waiter");
            accept_waiter.await.expect("accept waiter");
            entered_rx.recv().await.expect("accept transport attempt");
            let terminate_waiter =
                client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
            release_tx.send(()).await.expect("release accept send");
            let terminate = tokio::time::timeout(Duration::from_secs(2), terminate_waiter)
                .await
                .expect("terminate must follow the failed accept")
                .expect("terminate waiter");
            assert_eq!(
                terminate
                    .as_node_ref()
                    .children()
                    .expect("terminate action")[0]
                    .tag
                    .as_ref(),
                "terminate"
            );
        };

        let (result, ()) = tokio::join!(send, observe);
        assert!(matches!(result, Err(CallError::Send(_))));
    }

    #[test]
    fn standard_opus_video_answer_keeps_signaling_profile_aligned() {
        let (preaccept, accept) = build_answer_signaling(
            &incoming_offer(true),
            AudioFormat::OPUS_RFC7587_16KHZ_60MS,
            wacore::types::call::CallMedia::Video,
            wacore::types::call::AnswerScope::Direct,
            "PREACCEPT-VIDEO-ID",
            "ACCEPT-VIDEO-ID",
        )
        .expect("video answer signaling");

        let preaccept_ref = preaccept.as_node_ref();
        let preaccept_action = &preaccept_ref.children().expect("preaccept action")[0];
        assert!(preaccept_action.get_optional_child("video").is_some());
        assert_eq!(
            preaccept_action
                .get_optional_child("capability")
                .and_then(|capability| capability.content_bytes()),
            Some(CAPABILITY_STANDARD_OPUS_OFFER.as_slice())
        );

        let accept_ref = accept.as_node_ref();
        let accept_action = &accept_ref.children().expect("accept action")[0];
        assert!(accept_action.get_optional_child("video").is_some());
        assert!(
            accept_action.get_optional_child("capability").is_none(),
            "captured video accepts omit capability"
        );
        assert_eq!(
            accept_action
                .get_optional_child("voip_settings")
                .and_then(|settings| settings.content_bytes()),
            Some(standard_opus_voip_settings(true))
        );
    }

    // peer_jid() is the <terminate> target: bare/direct device until promotion installs group state,
    // then the call-scoped address used by every subsequent group signaling transition.
    #[tokio::test]
    async fn peer_jid_upgrades_to_the_answering_device() {
        let client = make_client().await;
        let generation = client.call_registry().insert(mk_session());
        let (_ev_tx, ev_rx) = async_channel::unbounded::<CallEvent>();
        let handle = CallHandle {
            voice_chat: false,
            call_id: "CID-FACADE".into(),
            generation,
            peer_jid: caller(),
            call_creator: caller(),
            client_registry: client.call_registry(),
            pending_outgoing_calls: client.voip_state().pending_outgoing_calls.clone(),
            client: std::sync::Weak::new(),
            host: None,
            muted: Arc::new(AtomicBool::new(false)),
            video: Arc::new(VideoShared::new()),
            events: Arc::new(Mutex::new(Some(ev_rx))),
            ended: Arc::new(EndedFlag::default()),
            media: None,
        };
        assert_eq!(handle.peer_jid(), caller(), "bare peer before any accept");
        let device = caller().with_device(2);
        client
            .call_registry()
            .set_answering_device("CID-FACADE", device.clone());
        assert_eq!(
            handle.peer_jid(),
            device,
            "after the accept the terminate target is the answering device"
        );

        let update = GroupCallUpdate::builder()
            .call_id("CID-FACADE".to_string())
            .call_creator(caller())
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        assert_eq!(
            client.call_registry().apply_group_update(update),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        assert_eq!(
            handle.peer_jid(),
            Jid::new("CID-FACADE", Server::Call),
            "promotion must retarget later signaling to the call scope"
        );
    }

    /// A relay provider that always hands out the test's own factory, so a migrated test keeps
    /// its in-memory (or gated, or failing) transport while driving the production startup path.
    /// The resident backend dials through the client's installed provider; this is what plugs the
    /// test factory into that dial without touching production.
    #[cfg(feature = "voip-engine-wacore")]
    struct FixedProvider {
        factory: Arc<dyn RelayTransportFactory>,
    }

    #[cfg(feature = "voip-engine-wacore")]
    #[async_trait]
    impl wacore::voip_control::transport::RelayTransportProvider for FixedProvider {
        async fn factory(
            &self,
            _relay: &wacore::voip_control::transport::RelayEndpointParams,
        ) -> wacore::voip_control::transport::RelayResult<Arc<dyn RelayTransportFactory>> {
            Ok(self.factory.clone())
        }
    }

    /// Test-only bridge from the retired `spawn_call` harness to the production startup path.
    ///
    /// Builds the neutral spec for the shared incoming CID-FACADE call over `sample_relay()`,
    /// installs `factory` as the client's relay provider, and
    /// drives `open_registered_media` — the `reserve() + backend.open()` production uses. Migrated
    /// tests keep their asserts; the media startup under them is the one that ships.
    #[cfg(feature = "voip-engine-wacore")]
    async fn spawn_call_via_backend(
        client: &Client,
        session: wacore::voip_control::CallSession,
        factory: Arc<dyn RelayTransportFactory>,
        audio: AudioEndpoints,
        video: Option<VideoEndpoints>,
    ) -> Result<CallHandle, CallError> {
        client.set_relay_transport_provider(Arc::new(FixedProvider { factory }));
        let mut registration = RegisteredCall::new(client, session).await;
        let key = wacore::voip_control::MediaSessionKey::builder()
            .call_id(registration.call_id.clone())
            .generation(registration.generation)
            .build();
        let spec = wacore::voip_control::MediaSessionSpec::from_relay(
            CallDirection::Incoming,
            key,
            "111111111111111:0@lid",
            "222222222222222:0@lid",
            CallKey::from_vec((0u8..32).collect()),
            &sample_relay(),
        )
        .expect("sample spec");
        let result =
            open_registered_media(client, &registration, spec, audio, video, None, None).await;
        if result.is_ok() {
            registration.disarm();
        }
        result
    }

    /// Test-only bridge from the retired `spawn_answered_call` harness to the production path.
    ///
    /// Mirrors `spawn_answered_call` exactly: on success both guards disarm, on failure the armed
    /// teardown terminates the peer. A timeout that drops this future still triggers
    /// `AnswerTeardown::drop`, which sends the terminate — the same cancel semantics as the old
    /// harness, with media startup going through `open_registered_media`.
    #[cfg(feature = "voip-engine-wacore")]
    async fn spawn_answered_via_backend(
        client: &Client,
        registration: &mut RegisteredCall,
        mut teardown: AnswerTeardown,
        factory: Arc<dyn RelayTransportFactory>,
        audio: AudioEndpoints,
        video: Option<VideoEndpoints>,
    ) -> Result<CallHandle, CallError> {
        client.set_relay_transport_provider(Arc::new(FixedProvider { factory }));
        let key = wacore::voip_control::MediaSessionKey::builder()
            .call_id(registration.call_id.clone())
            .generation(registration.generation)
            .build();
        let spec = wacore::voip_control::MediaSessionSpec::from_relay(
            CallDirection::Incoming,
            key,
            "111111111111111:0@lid",
            "222222222222222:0@lid",
            CallKey::from_vec((0u8..32).collect()),
            &sample_relay(),
        )
        .expect("sample spec");
        match open_registered_media(client, registration, spec, audio, video, None, None).await {
            Ok(handle) => {
                teardown.disarm();
                registration.disarm();
                Ok(handle)
            }
            Err(error) => {
                teardown.terminate(client).await;
                Err(error)
            }
        }
    }

    /// A failed `open` must record `SetupFailed` on the entry before the registration guard
    /// drops it: without the record the entry falls back to `Local`, and a lingering handle
    /// cannot tell a failed setup from a hangup.
    #[tokio::test]
    async fn failed_open_records_setup_failed_close_reason() {
        use wacore::voip_control::fake_backend::FakeMediaBackend;

        let backend = Arc::new(FakeMediaBackend::refusing());
        let client = crate::test_utils::create_test_client_with_voip_backend(backend.clone()).await;
        let registration = RegisteredCall::new(&client, mk_session()).await;
        let key = wacore::voip_control::MediaSessionKey::builder()
            .call_id(registration.call_id.clone())
            .generation(registration.generation)
            .build();
        let spec = wacore::voip_control::MediaSessionSpec::from_relay(
            CallDirection::Incoming,
            key.clone(),
            "111111111111111:0@lid",
            "222222222222222:0@lid",
            CallKey::from_vec((0u8..32).collect()),
            &sample_relay(),
        )
        .expect("sample spec");
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded::<Vec<i16>>();

        // CallHandle has no Debug, so match on the Result rather than expect_err.
        let res = open_registered_media(
            &client,
            &registration,
            spec,
            pcm_audio(Arc::new(mic_rx), Arc::new(spk_tx)),
            None,
            None,
            None,
        )
        .await;
        assert!(
            matches!(res, Err(CallError::Setup(_))),
            "a refused open must surface a Setup error"
        );
        let session = backend.session(&key).expect("reserved session");
        drop(registration);
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "a refused open must not leak the registry entry"
        );
        assert!(
            matches!(
                session.record().closed,
                Some(wacore::voip_control::MediaCloseReason::SetupFailed(_))
            ),
            "the session close must carry the setup failure, not Local"
        );
    }

    /// The generation the background drive registered, so a trigger handle can target it. The
    /// bridge registers before dialing; a trigger that lands before that would hang up nothing.
    async fn poll_generation(client: &Arc<Client>) -> u64 {
        for _ in 0..100 {
            if let Some(generation) = client.call_registry().generation_of("CID-FACADE") {
                return generation;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the drive must register before the relay connect");
    }

    /// In-memory relay factory: returns a transport that records sends and a channel the test feeds
    /// inbound events through. Lets the backend's dial be exercised without a real DTLS/SCTP dialer.
    struct MockFactory {
        sent: Arc<Mutex<Vec<Bytes>>>,
        relay_rx: Mutex<Option<async_channel::Receiver<RelayTransportEvent>>>,
        connects: Arc<AtomicUsize>,
    }
    struct MockTransport {
        sent: Arc<Mutex<Vec<Bytes>>>,
    }
    #[async_trait]
    impl RelayTransport for MockTransport {
        async fn send(&self, data: Bytes) -> wacore::voip_control::transport::RelayResult<()> {
            self.sent.lock().unwrap().push(data);
            Ok(())
        }
        async fn disconnect(&self) {}
    }
    #[async_trait]
    impl RelayTransportFactory for MockFactory {
        async fn connect(
            &self,
        ) -> wacore::voip_control::transport::RelayResult<(
            Arc<dyn RelayTransport>,
            async_channel::Receiver<RelayTransportEvent>,
        )> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            let rx = self.relay_rx.lock().unwrap().take().expect("connect once");
            Ok((
                Arc::new(MockTransport {
                    sent: self.sent.clone(),
                }),
                rx,
            ))
        }
    }

    /// A provider that hands out a [`MockFactory`] and records the relay it was asked about.
    struct RecordingProvider {
        asked: Arc<Mutex<Vec<(SocketAddr, String, String)>>>,
    }

    #[async_trait]
    impl wacore::voip_control::transport::RelayTransportProvider for RecordingProvider {
        async fn factory(
            &self,
            relay: &wacore::voip_control::transport::RelayEndpointParams,
        ) -> wacore::voip_control::transport::RelayResult<Arc<dyn RelayTransportFactory>> {
            self.asked.lock().unwrap().push((
                relay.addr,
                relay.ice_ufrag.clone(),
                relay.ice_pwd.clone(),
            ));
            let (_tx, rx) = async_channel::unbounded();
            Ok(Arc::new(MockFactory {
                sent: Arc::new(Mutex::new(Vec::new())),
                relay_rx: Mutex::new(Some(rx)),
                connects: Arc::new(AtomicUsize::new(0)),
            }))
        }
    }

    /// An installed provider is what dials, and it is told which relay to dial.
    ///
    /// This is the seam a page reaches a call through: with no provider a native build falls back
    /// to its own UDP dialer, and a build without one -- wasm32, where there is no UDP socket to
    /// open -- has nothing to fall back to. Guarding it here rather than only in the wasm CI build
    /// is what makes "the browser transport is used" a fact this test suite can hold, since the
    /// browser half itself cannot run in this test suite at all.
    #[tokio::test]
    #[cfg(feature = "voip-engine-wacore")]
    async fn an_installed_relay_transport_provider_is_what_dials() {
        let client = make_client().await;
        let asked = Arc::new(Mutex::new(Vec::new()));
        client.set_relay_transport_provider(Arc::new(RecordingProvider {
            asked: asked.clone(),
        }));

        let addr: SocketAddr = "203.0.113.7:3478".parse().expect("addr");
        let endpoint = wacore::voip_control::transport::RelayEndpointParams {
            addr,
            ice_ufrag: "UFRAG".to_string(),
            ice_pwd: "PWD".to_string(),
        };
        client
            .relay_transport_factory(&endpoint)
            .await
            .expect("the installed provider answers");

        assert_eq!(
            asked.lock().unwrap().as_slice(),
            &[(addr, "UFRAG".to_string(), "PWD".to_string())],
            "the provider is asked about the relay the call named, with the ICE credentials a \
             synthetic SDP answer needs -- an address alone cannot build an RTCPeerConnection"
        );
    }

    /// The ICE credentials a browser signs its connectivity checks with are the call's own, read
    /// off the config the relay walk already resolved. Getting either wrong is a call that dials
    /// the right host and is refused by it, which looks like a network fault and is not one.
    #[test]
    fn a_relay_endpoint_carries_the_call_ice_credentials() {
        let mut config = CallConfig::for_outgoing(
            "CID-ICE",
            "111:0@lid",
            "222:0@lid",
            CallKey::from_vec(vec![7u8; 32]),
            &sample_relay(),
        )
        .expect("config");
        config.relay_ip = "198.51.100.9".to_string();
        config.relay_port = 3480;
        // Deliberately different, because the two are separate indexed sets and building the
        // ufrag from the allocate token is a call the relay refuses at the first ICE check.
        config.relay_token = crate::RelayToken::from_vec(vec![0x11, 0x22, 0x33]);
        config.auth_token = crate::VoipAuthToken::from_vec(vec![0xaa, 0xbb, 0xcc]);
        config.integrity_key =
            crate::VoipIntegrityKey::from_vec(b"EBESExQVFhcYGRobHB0eHw==".to_vec());

        let endpoint = relay_endpoint_from_config(&config).expect("endpoint");
        assert_eq!(endpoint.addr.to_string(), "198.51.100.9:3480");
        assert_eq!(
            endpoint.ice_ufrag,
            wacore::voip_control::relay_parse::token_to_ice_ufrag(&[0xaa, 0xbb, 0xcc]),
            "ice-ufrag is the endpoint's auth token, base64 -- not the allocate token beside it"
        );
        assert_ne!(
            endpoint.ice_ufrag,
            wacore::voip_control::relay_parse::token_to_ice_ufrag(&[0x11, 0x22, 0x33]),
            "and never the relay token"
        );
        assert_eq!(
            endpoint.ice_pwd, "EBESExQVFhcYGRobHB0eHw==",
            "ice-pwd is the relay <key> in the ASCII form it arrived in"
        );
    }

    /// The redaction is the point of the manual Debug: a transport implementation reaching for a
    /// `{:?}` must not put the relay key in a log, nor the ufrag, which is the relay token when
    /// the relay sent no auth token.
    #[test]
    fn a_relay_endpoint_does_not_print_its_ice_credentials() {
        let printed = format!(
            "{:?}",
            wacore::voip_control::transport::RelayEndpointParams {
                addr: "203.0.113.7:3480".parse().expect("addr"),
                ice_ufrag: "UFRAG".to_string(),
                ice_pwd: "SECRET-RELAY-KEY".to_string(),
            }
        );
        assert!(!printed.contains("SECRET-RELAY-KEY"), "got: {printed}");
        assert!(!printed.contains("UFRAG"), "got: {printed}");
        assert!(printed.contains("203.0.113.7:3480"), "got: {printed}");
    }

    /// A factory whose `connect()` never resolves fails the call rather than hanging it.
    ///
    /// The native dialer carries its own `RELAY_CONNECT_TIMEOUT`, so nothing here needed a ceiling
    /// before a provider could supply a factory. One that an installed provider returns carries
    /// whatever bound its author gave it -- a browser whose ICE never settles gives it none -- and
    /// racing `ended` is not a floor on this path: an `accept()` is *awaited* by its caller, so
    /// with no peer terminate there is nothing to notify `ended` and the await would never return.
    #[tokio::test(start_paused = true)]
    async fn a_factory_that_never_connects_fails_the_call() {
        struct NeverConnects;
        #[async_trait]
        impl RelayTransportFactory for NeverConnects {
            async fn connect(
                &self,
            ) -> wacore::voip_control::transport::RelayResult<(
                Arc<dyn RelayTransport>,
                async_channel::Receiver<RelayTransportEvent>,
            )> {
                std::future::pending().await
            }
        }
        // Through the bridge rather than the outgoing relay waiter, deliberately: that path also
        // carries `OFFER_ACK_RELAY_TIMEOUT`, which under a paused clock fires first and ends the
        // call before this ceiling can. Real, and a different mechanism -- what is under test here
        // is the one that has to hold when nothing else ends the call, which is exactly an
        // `accept()` awaiting its own setup.
        let client = make_client().await;

        let error = match spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(NeverConnects),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        {
            Ok(_) => panic!("a factory that never connects must not succeed"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("did not connect within"),
            "the ceiling has to say what it gave up on, got: {error}"
        );
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "and the generation it registered must not be left behind"
        );
    }

    /// A hangup during relay setup cancels the provider rather than waiting it out.
    ///
    /// The timeout beside this is the floor and not the answer: `attach_outgoing_relay` takes the
    /// pending entry out of the map on its way in, so a hangup arriving while the provider is
    /// still building finds no call to end -- and without the race the task would hold the audio,
    /// the video and the call key for the rest of `RELAY_PROVIDER_TIMEOUT`.
    #[tokio::test]
    async fn a_hangup_during_relay_setup_stops_waiting_for_the_provider() {
        /// Answers only when told to, so the test owns the ordering.
        struct Gated {
            release: async_channel::Receiver<()>,
        }
        #[async_trait]
        impl wacore::voip_control::transport::RelayTransportProvider for Gated {
            async fn factory(
                &self,
                _relay: &wacore::voip_control::transport::RelayEndpointParams,
            ) -> wacore::voip_control::transport::RelayResult<Arc<dyn RelayTransportFactory>>
            {
                let _ = self.release.recv().await;
                Err(
                    wacore::voip_control::transport::RelayTransportError::adapter(
                        std::io::Error::other("released"),
                    ),
                )
            }
        }

        let (client, _count) = make_sending_client().await;
        let (handle, call_id) = place_dormant_outgoing(&client).await;
        let (_release_tx, release) = async_channel::bounded::<()>(1);
        client.set_relay_transport_provider(Arc::new(Gated { release }));

        // The attach parks in the provider; the hangup is what has to end it.
        let attaching = {
            let client = client.clone();
            let call_id = call_id.clone();
            tokio::spawn(
                async move { attach_outgoing_relay(&client, &call_id, &sample_relay()).await },
            )
        };
        tokio::task::yield_now().await;
        handle.hangup_local().await;

        let result = tokio::time::timeout(Duration::from_secs(2), attaching)
            .await
            .expect("the hangup must end the attach, not leave it on the provider")
            .expect("task");
        assert!(
            matches!(result, Err(CallError::Connect(_))),
            "a call that ended during setup is a Connect error, got {result:?}"
        );
    }

    /// A hangup while the transport is being built is not a media setup failure.
    ///
    /// The two stop the same way -- no engine attaches and the caller gets a `Connect` error --
    /// and they are not the same event. `MediaSetupFailed` is terminal and means the media never
    /// came up *and nobody asked for that*, so publishing it for a call somebody just hung up
    /// tells the person who pressed the button that the setup they cancelled had broken, with
    /// nothing on the stream to tell them apart. `SetupStop` is that distinction; this is the arm
    /// that must stay silent.
    #[tokio::test]
    async fn a_hangup_during_relay_setup_is_not_a_setup_failure() {
        /// Never answers, so the hangup is what ends the setup.
        struct NeverAnswers;
        #[async_trait]
        impl wacore::voip_control::transport::RelayTransportProvider for NeverAnswers {
            async fn factory(
                &self,
                _relay: &wacore::voip_control::transport::RelayEndpointParams,
            ) -> wacore::voip_control::transport::RelayResult<Arc<dyn RelayTransportFactory>>
            {
                std::future::pending().await
            }
        }

        let (client, _count) = make_sending_client().await;
        let (handle, call_id) = place_dormant_outgoing(&client).await;
        client.set_relay_transport_provider(Arc::new(NeverAnswers));

        let attaching = {
            let client = client.clone();
            let call_id = call_id.clone();
            tokio::spawn(
                async move { attach_outgoing_relay(&client, &call_id, &sample_relay()).await },
            )
        };
        tokio::task::yield_now().await;
        handle.hangup_local().await;

        let result = tokio::time::timeout(Duration::from_secs(2), attaching)
            .await
            .expect("the hangup must end the attach")
            .expect("task");
        assert!(
            matches!(result, Err(CallError::Connect(_))),
            "a call that ended during setup is still a Connect error, got {result:?}"
        );

        // Whatever the stream carries, none of it may claim the media setup failed.
        let mut events = handle.take_events().expect("first acquisition");
        while let Ok(event) = events.try_recv() {
            assert!(
                !matches!(event, CallEvent::MediaSetupFailed(_)),
                "a hangup published a setup failure: {event:?}"
            );
        }
    }

    /// A dial that fails reaches a dormant outgoing handle, rather than only its caller.
    ///
    /// `attach_outgoing_relay` removes the `PendingOutgoing` on its way in, so by the time the
    /// backend's `open` gives up on the dial there is no pending entry left for the relay
    /// waiter's `fail_pending_outgoing_host` to publish through. The held session still
    /// publishes, so the reason is said on the handle's own stream or nowhere.
    ///
    /// Through a `connect()` that refuses rather than one that stalls, deliberately. The stalling
    /// version tests `RELAY_DIAL_CEILING` and cannot be written here: under a paused clock this
    /// path carries a shorter timer of its own, which fires first, ends the call, and sends the
    /// dial into its *cancelled* arm -- so the test would pass or fail on a mechanism it is not
    /// about. The ceiling has its own test through the bridge
    /// (`a_factory_that_never_connects_fails_the_call`); what is under test here is the
    /// publication, and a refusing dial reaches the same exit with no clock involved.
    #[tokio::test]
    async fn a_failed_dial_reaches_a_dormant_handle() {
        struct RefusesToConnect;
        #[async_trait]
        impl RelayTransportFactory for RefusesToConnect {
            async fn connect(
                &self,
            ) -> wacore::voip_control::transport::RelayResult<(
                Arc<dyn RelayTransport>,
                async_channel::Receiver<RelayTransportEvent>,
            )> {
                Err(
                    wacore::voip_control::transport::RelayTransportError::adapter(
                        std::io::Error::other("ICE gathering produced no candidates"),
                    ),
                )
            }
        }
        /// Hands back a factory promptly; it is the dial behind it that refuses.
        struct Hands;
        #[async_trait]
        impl wacore::voip_control::transport::RelayTransportProvider for Hands {
            async fn factory(
                &self,
                _relay: &wacore::voip_control::transport::RelayEndpointParams,
            ) -> wacore::voip_control::transport::RelayResult<Arc<dyn RelayTransportFactory>>
            {
                Ok(Arc::new(RefusesToConnect))
            }
        }

        let (client, _count) = make_sending_client().await;
        let (handle, call_id) = place_dormant_outgoing_with_media(
            &client,
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await;
        client.set_relay_transport_provider(Arc::new(Hands));

        let res = attach_outgoing_relay(&client, &call_id, &sample_relay()).await;
        assert!(
            matches!(res, Err(CallError::Connect(_))),
            "a dial that refuses must fail the attach, got {res:?}"
        );

        let mut events = handle.take_events().expect("first acquisition");
        let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("the dial's reason must reach the handle, not only its caller")
            .expect("the event stream must carry it before it closes");
        match event {
            CallEvent::MediaSetupFailed(reason) => assert!(
                reason.contains("ICE gathering produced no candidates"),
                "the dial's own reason has to survive to the caller, got: {reason}"
            ),
            other => panic!("expected MediaSetupFailed, got {other:?}"),
        }

        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect("and the call must still end rather than hang");
    }

    /// A peer `<terminate>` cancels the provider await on a call that is already registered.
    ///
    /// `RELAY_PROVIDER_TIMEOUT` is the floor and not the answer here. `accept()` and the group
    /// starts are *awaited* by their callers, so a wait that watched only the ceiling would be
    /// the caller's wait too — up to fifteen seconds holding the engine, the audio endpoints and
    /// the call key for a call the peer has already hung up. The production open races the
    /// provider await against the registration's `ended` flag, so the terminate ends it.
    ///
    /// On a real clock deliberately: under `start_paused` the fifteen-second ceiling
    /// auto-advances and fires, so the test would pass without the race and prove nothing. Two
    /// seconds is far inside it, so only the cancellation can satisfy this.
    #[tokio::test]
    async fn a_peer_terminate_cancels_a_registered_call_s_provider_await() {
        struct NeverAnswers;
        #[async_trait]
        impl wacore::voip_control::transport::RelayTransportProvider for NeverAnswers {
            async fn factory(
                &self,
                _relay: &wacore::voip_control::transport::RelayEndpointParams,
            ) -> wacore::voip_control::transport::RelayResult<Arc<dyn RelayTransportFactory>>
            {
                std::future::pending().await
            }
        }

        let (client, _sent) = make_sending_client().await;
        let incoming = incoming_offer(false);
        let registration = register_answer(&client, &incoming).await;
        client.set_relay_transport_provider(Arc::new(NeverAnswers));
        // Drive the production open: it parks inside the provider's factory await, and the
        // peer terminate ends it through the open-vs-ended race.
        let key = wacore::voip_control::MediaSessionKey::builder()
            .call_id(incoming.action.call_id().to_string())
            .generation(registration.generation)
            .build();
        let spec = wacore::voip_control::MediaSessionSpec::from_relay(
            CallDirection::Incoming,
            key,
            "111111111111111:0@lid",
            "222222222222222:0@lid",
            CallKey::from_vec((0u8..32).collect()),
            &sample_relay(),
        )
        .expect("sample spec");
        let drive = open_registered_media(
            &client,
            &registration,
            spec,
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
            None,
            None,
        );
        let end_peer = async {
            tokio::task::yield_now().await;
            terminate_call(&client, incoming.action.call_id());
        };

        let (result, ()) = tokio::time::timeout(
            Duration::from_secs(2),
            futures::future::join(drive, end_peer),
        )
        .await
        .expect("the peer's terminate must end the await, not leave it on the provider");

        let error = match result {
            Ok(_) => panic!("a provider that never answers must not resolve"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("call ended"),
            "the reason has to name the ending rather than the ceiling, got: {error}"
        );
    }

    /// A provider that never answers fails the call rather than parking its setup forever.
    ///
    /// The await this bounds is new: the native dialer it replaced was a synchronous constructor,
    /// so nothing on the setup path could stall here. An installed provider is somebody else's I/O,
    /// and on the outgoing path the pending entry has already been taken out of the map by the time
    /// it is awaited -- so a hangup can no longer find the call to end it, and `wait_ended()` would
    /// wait on the provider rather than on the call.
    #[tokio::test(start_paused = true)]
    #[cfg(feature = "voip-engine-wacore")]
    async fn a_provider_that_never_answers_does_not_park_the_call() {
        struct NeverAnswers;
        #[async_trait]
        impl wacore::voip_control::transport::RelayTransportProvider for NeverAnswers {
            async fn factory(
                &self,
                _relay: &wacore::voip_control::transport::RelayEndpointParams,
            ) -> wacore::voip_control::transport::RelayResult<Arc<dyn RelayTransportFactory>>
            {
                std::future::pending().await
            }
        }

        let client = make_client().await;
        client.set_relay_transport_provider(Arc::new(NeverAnswers));
        let endpoint = wacore::voip_control::transport::RelayEndpointParams {
            addr: "203.0.113.7:3478".parse().expect("addr"),
            ice_ufrag: String::new(),
            ice_pwd: String::new(),
        };

        let error = match client.relay_transport_factory(&endpoint).await {
            Ok(_) => panic!("a provider that never answers must not resolve"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("did not answer"),
            "the timeout has to say what it gave up on, got: {error}"
        );
    }

    /// A provider that refuses fails the call with its reason, rather than falling back to a dialer
    /// the platform may not have. A browser with no `RTCPeerConnection` is exactly this case, and
    /// the reason is the only thing a person ever sees of it.
    #[tokio::test]
    #[cfg(feature = "voip-engine-wacore")]
    async fn a_refusing_provider_fails_the_call_with_its_reason() {
        struct Refuses;
        #[async_trait]
        impl wacore::voip_control::transport::RelayTransportProvider for Refuses {
            async fn factory(
                &self,
                _relay: &wacore::voip_control::transport::RelayEndpointParams,
            ) -> wacore::voip_control::transport::RelayResult<Arc<dyn RelayTransportFactory>>
            {
                Err(
                    wacore::voip_control::transport::RelayTransportError::adapter(
                        std::io::Error::other("this browser has no WebRTC"),
                    ),
                )
            }
        }

        let client = make_client().await;
        client.set_relay_transport_provider(Arc::new(Refuses));
        let endpoint = wacore::voip_control::transport::RelayEndpointParams {
            addr: "203.0.113.7:3478".parse().expect("addr"),
            ice_ufrag: String::new(),
            ice_pwd: String::new(),
        };
        // `expect_err` wants the Ok side to be Debug, and `dyn RelayTransportFactory` is not.
        let error = match client.relay_transport_factory(&endpoint).await {
            Ok(_) => panic!("a refusing provider must not fall through to the native dialer"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("this browser has no WebRTC"),
            "the provider's own reason has to survive to the caller, got: {error}"
        );
    }

    /// Records the relays it is asked for and refuses each, so a test can see the native factory
    /// dial through it without anything reaching the network.
    #[cfg(feature = "voip-relay-native")]
    #[derive(Default)]
    struct RefusingDialer {
        dialed: Mutex<Vec<SocketAddr>>,
    }

    #[cfg(feature = "voip-relay-native")]
    #[async_trait]
    impl crate::voip::transport::DatagramDialer for RefusingDialer {
        async fn dial(
            &self,
            relay: SocketAddr,
        ) -> wacore::voip::transport::RelayResult<crate::voip::transport::BoxedDatagram> {
            self.dialed.lock().unwrap().push(relay);
            Err(wacore::voip::transport::RelayTransportError::adapter(
                std::io::Error::other(format!("refused {relay}")),
            ))
        }
    }

    /// The client's datagram dialer reaches the native factory it hands the call: connecting dials
    /// every candidate through it, and its refusal fails the connect rather than going direct.
    #[tokio::test]
    #[cfg(feature = "voip-relay-native")]
    async fn an_installed_datagram_dialer_carries_the_native_relay_dial() {
        let client = make_client().await;
        let dialer = Arc::new(RefusingDialer::default());
        client.set_relay_datagram_dialer(dialer.clone());

        let addr: SocketAddr = "203.0.113.7:3478".parse().expect("addr");
        let endpoint = wacore::voip_control::transport::RelayEndpointParams {
            addr,
            ice_ufrag: String::new(),
            ice_pwd: String::new(),
        };
        let Ok(factory) = client.relay_transport_factory(&endpoint).await else {
            panic!("a native build always has a factory");
        };
        // Bounded well inside the connect timeout: a refusal is immediate, so only a direct dial
        // to the unanswering documentation address could still be running.
        let error = match tokio::time::timeout(Duration::from_secs(5), factory.connect())
            .await
            .expect("a refused dial fails at once")
        {
            Ok(_) => panic!("a refusing dialer must not yield a channel"),
            Err(error) => error.to_string(),
        };
        assert_eq!(
            dialer.dialed.lock().unwrap().as_slice(),
            &[addr, "203.0.113.7:3480".parse().expect("addr")],
            "both raced ports are dialled through the installed dialer"
        );
        assert!(error.contains("refused 203.0.113.7:3478"), "got: {error}");
    }

    /// A provider replaces the native transport outright, so an installed dialer is not consulted.
    #[tokio::test]
    #[cfg(feature = "voip-relay-native")]
    async fn an_installed_provider_wins_over_the_datagram_dialer() {
        let client = make_client().await;
        let dialer = Arc::new(RefusingDialer::default());
        client.set_relay_datagram_dialer(dialer.clone());
        let asked = Arc::new(Mutex::new(Vec::new()));
        client.set_relay_transport_provider(Arc::new(RecordingProvider {
            asked: asked.clone(),
        }));

        let endpoint = wacore::voip_control::transport::RelayEndpointParams {
            addr: "203.0.113.7:3478".parse().expect("addr"),
            ice_ufrag: String::new(),
            ice_pwd: String::new(),
        };
        let Ok(factory) = client.relay_transport_factory(&endpoint).await else {
            panic!("the installed provider answers");
        };
        assert!(
            factory.connect().await.is_ok(),
            "the provider's factory connects"
        );
        assert_eq!(asked.lock().unwrap().len(), 1, "the provider was asked");
        assert!(
            dialer.dialed.lock().unwrap().is_empty(),
            "the dialer must not be consulted while a provider is installed"
        );
    }

    // The bridge: connects via the injected factory, registers the call, emits the STUN allocate,
    // and tears down (registry empties, handle.wait_ended resolves) when the relay disconnects.
    #[tokio::test]
    async fn spawn_call_registers_drives_and_tears_down() {
        let client = make_client().await;
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let connects = Arc::new(AtomicUsize::new(0));
        let factory = MockFactory {
            sent: sent.clone(),
            relay_rx: Mutex::new(Some(relay_rx)),
            connects: connects.clone(),
        };

        let handle = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(factory),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("spawn_call");

        assert_eq!(connects.load(Ordering::SeqCst), 1, "factory connected once");
        assert_eq!(handle.call_id(), "CID-FACADE");
        assert_eq!(
            client.call_registry().active_count(),
            1,
            "the call is registered while live"
        );

        // The driver started: it emitted the initial STUN allocate over the transport.
        for _ in 0..50 {
            if !sent.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !sent.lock().unwrap().is_empty(),
            "start must emit the STUN allocate"
        );

        // Relay disconnect ends the driver; the call deregisters and wait_ended resolves.
        relay_tx
            .send(RelayTransportEvent::Disconnected(
                RelayDisconnectReason::Closed,
            ))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect("wait_ended must resolve after the relay disconnects");
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "a locally-ended call deregisters itself"
        );
    }

    // An attached call that ends via the media layer (relay disconnect, no <terminate> stanza) drops
    // its sibling-dismiss tracking automatically: the rung devices live on the registry session, which
    // the media task's completion path removes. No separate per-call map to leak.
    #[tokio::test]
    async fn media_task_end_drops_ring_devices() {
        let client = make_client().await;
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let factory = MockFactory {
            sent: Arc::new(Mutex::new(Vec::new())),
            relay_rx: Mutex::new(Some(relay_rx)),
            connects: Arc::new(AtomicUsize::new(0)),
        };

        let mut session =
            wacore::voip_control::CallSession::new_outgoing("CID-FACADE", caller(), caller());
        session.ring_devices = vec![caller().with_device(1), caller().with_device(2)];

        let handle = spawn_call_via_backend(
            &client,
            session,
            Arc::new(factory),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("spawn_call");
        assert!(
            client
                .call_registry()
                .snapshot("CID-FACADE")
                .is_some_and(|s| !s.ring_devices.is_empty()),
            "the rung devices are tracked while the call is live"
        );

        // Relay disconnect ends the driver; the media task's completion path removes the registry
        // entry, taking the rung device set with it.
        relay_tx
            .send(RelayTransportEvent::Disconnected(
                RelayDisconnectReason::Closed,
            ))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect("wait_ended must resolve after the relay disconnects");

        assert!(
            client
                .call_registry()
                .take_dismiss_targets("CID-FACADE")
                .is_none(),
            "media-task completion must drop the rung device set with the registry entry"
        );
    }

    // hangup() aborts the media task and deregisters the call.
    #[tokio::test]
    async fn hangup_tears_down_the_call() {
        let client = make_client().await;
        let (_relay_tx, relay_rx) = async_channel::unbounded();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let factory = MockFactory {
            sent: sent.clone(),
            relay_rx: Mutex::new(Some(relay_rx)),
            connects: Arc::new(AtomicUsize::new(0)),
        };

        let handle = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(factory),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("spawn_call");
        assert_eq!(client.call_registry().active_count(), 1);
        handle.hangup_local().await;
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "hangup deregisters the call"
        );
    }

    /// A handle over an already-registered call with no engine behind it: enough to drive the
    /// signaling-only methods (`terminate`) without standing a media task up.
    fn registry_handle(client: &Arc<Client>, generation: u64) -> CallHandle {
        let (_ev_tx, ev_rx) = async_channel::unbounded::<CallEvent>();
        CallHandle {
            voice_chat: false,
            call_id: "CID-FACADE".into(),
            generation,
            peer_jid: caller(),
            call_creator: caller(),
            client_registry: client.call_registry(),
            pending_outgoing_calls: client.voip_state().pending_outgoing_calls.clone(),
            client: Arc::downgrade(client),
            host: None,
            muted: Arc::new(AtomicBool::new(false)),
            video: Arc::new(VideoShared::new()),
            events: Arc::new(Mutex::new(Some(ev_rx))),
            ended: Arc::new(EndedFlag::default()),
            media: None,
        }
    }

    #[tokio::test]
    async fn media_readiness_is_retained_without_consuming_events_and_cannot_cross_generations() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let handle = registry_handle(&client, generation);
        let cloned = handle.clone();
        let media = registry
            .resident_session(handle.call_id(), generation)
            .unwrap();
        let sender = media.event_sender();
        while sender.try_send(CallEvent::RelayAllocated).is_ok() {}
        let queued = sender.len();
        let stats = media.install_fresh_stats_cell();
        stats.on_media_connected(
            registry.direct_media_connected_hook(
                wacore::voip_control::MediaSessionKey::builder()
                    .call_id(handle.call_id().to_owned())
                    .generation(generation)
                    .build(),
            ),
        );
        assert!(!handle.media_connected());
        stats.notify_media_connected();
        assert!(handle.media_connected());
        assert!(cloned.media_connected());
        assert_eq!(handle.phase(), Some(CallPhase::Active));
        assert_eq!(
            sender.len(),
            queued,
            "lifecycle never consumes the public queue"
        );
        assert!(registry.transition_if_current(handle.call_id(), generation, CallPhase::Ended));
        assert!(
            !handle.media_connected(),
            "a terminal generation is no longer ready before removal"
        );
        assert!(!registry.direct_media_connected_if_current(handle.call_id(), generation));
        assert_eq!(handle.phase(), Some(CallPhase::Ended));
        let replacement_generation = registry.insert(mk_session());
        let replacement = registry_handle(&client, replacement_generation);
        stats.notify_media_connected();
        assert!(!handle.media_connected());
        assert!(!replacement.media_connected());
        assert_eq!(replacement.phase(), Some(CallPhase::Ringing));
        assert_eq!(sends.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn handle_phase_tracks_owned_signaling_without_requiring_media() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let handle = registry_handle(&client, generation);
        let clone = handle.clone();

        assert_eq!(handle.phase(), Some(CallPhase::Ringing));
        assert!(registry.transition_if_current(
            handle.call_id(),
            generation,
            CallPhase::Connecting
        ));
        assert_eq!(handle.phase(), Some(CallPhase::Connecting));
        assert_eq!(clone.phase(), Some(CallPhase::Connecting));
        assert!(
            handle.media.is_none(),
            "signaling does not imply media readiness"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0, "observation sends nothing");

        registry.remove_if_current(handle.call_id(), generation);
        assert_eq!(handle.phase(), None);
        assert_eq!(clone.phase(), None);
    }

    #[tokio::test]
    async fn handle_phase_never_observes_a_same_id_replacement() {
        let (client, _sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let old = registry_handle(&client, generation);
        let replacement_generation = registry.insert(mk_session());
        let replacement = registry_handle(&client, replacement_generation);

        assert_ne!(generation, replacement_generation);
        assert_eq!(old.phase(), None);
        assert_eq!(replacement.phase(), Some(CallPhase::Ringing));
        assert!(registry.transition_if_current(
            replacement.call_id(),
            replacement_generation,
            CallPhase::Connecting
        ));
        assert_eq!(old.phase(), None);
        assert_eq!(replacement.phase(), Some(CallPhase::Connecting));
    }

    // The counters of a call that carried nothing are the ones worth reading, and the natural moment
    // to read them is right after `wait_ended()` -- by which point the registry entry is already
    // gone. A handle that looked its stats up by call id answered that question with zeroes.
    #[tokio::test]
    async fn media_stats_survive_the_end_of_the_call() {
        use wacore::voip_control::fake_backend::FakeMediaBackend;
        let backend = Arc::new(FakeMediaBackend::new());
        let client = crate::test_utils::create_test_client_with_voip_backend(backend.clone()).await;
        client.set_connected_for_test(true);
        let generation = client.call_registry().insert(mk_session());
        let (_ev_tx, ev_rx) = async_channel::unbounded::<CallEvent>();
        let handle = CallHandle {
            voice_chat: false,
            call_id: "CID-FACADE".into(),
            generation,
            peer_jid: caller(),
            call_creator: caller(),
            client_registry: client.call_registry(),
            pending_outgoing_calls: client.voip_state().pending_outgoing_calls.clone(),
            client: std::sync::Weak::new(),
            host: None,
            muted: Arc::new(AtomicBool::new(false)),
            video: Arc::new(VideoShared::new()),
            events: Arc::new(Mutex::new(Some(ev_rx))),
            ended: Arc::new(EndedFlag::default()),
            media: client
                .call_registry()
                .media_session("CID-FACADE", generation),
        };
        let session = backend
            .session(
                &wacore::voip_control::MediaSessionKey::builder()
                    .call_id("CID-FACADE".into())
                    .generation(generation)
                    .build(),
            )
            .expect("the fake backend reserved this call's session");
        // What the drive loop publishes on its way out: a call that heard nothing and said why.
        assert_eq!(
            handle.media_stats(),
            wacore::voip_control::media_stats::CallMediaStats::default()
        );
        session.set_stats(
            wacore::voip_control::MediaStats::builder()
                .rtp_received(120)
                .audio_frames_without_decoder(120)
                .build(),
        );
        client
            .call_registry()
            .remove_if_current("CID-FACADE", generation);
        let stats = handle.media_stats();
        assert_eq!(
            (stats.rtp_received, stats.audio_frames_without_decoder),
            (120, 120),
            "the final counters must outlive the registry entry, read through the seam"
        );
    }

    // The reported symptom: ending a call from the handle used to be local-only, so the peer kept
    // talking until its transport timed out. terminate() must put exactly one <terminate> on the wire,
    // addressed at the device that answered the <accept>, and tear the local call down.
    #[tokio::test]
    async fn terminate_signals_the_answering_device() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let device = caller().with_device(3);
        registry.set_answering_device("CID-FACADE", device.clone());
        let handle = registry_handle(&client, generation);

        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        let outcome = handle.terminate().await;
        assert!(
            outcome.peer_notified(),
            "a reachable peer must be told: {outcome:?}"
        );

        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("terminate must be sent")
            .expect("waiter");
        let wrapper = node.as_node_ref();
        assert_eq!(
            wrapper.attrs().optional_jid("to"),
            Some(device),
            "the terminate must reach the device that answered, not the bare peer"
        );
        let action = &wrapper.children().expect("call action")[0];
        assert_eq!(action.tag.as_ref(), "terminate");
        assert_eq!(
            action.attrs().optional_string("call-id").as_deref(),
            Some("CID-FACADE")
        );
        assert_eq!(action.attrs().optional_jid("call-creator"), Some(caller()));
        assert_eq!(
            sends.load(Ordering::SeqCst),
            1,
            "exactly one terminate, not one per teardown step"
        );
        assert_eq!(
            registry.active_count(),
            0,
            "signaling the peer must still end our own call"
        );
    }

    /// Promote a registered call to a group call, which is what gives it a roster to publish to.
    fn apply_group_state(client: &Arc<Client>) {
        let update = GroupCallUpdate::builder()
            .call_id("CID-FACADE".to_string())
            .call_creator(caller())
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        assert_eq!(
            client.call_registry().apply_group_update(update),
            wacore::voip_control::group::GroupStateApply::Applied
        );
    }

    // Muting in a group call is state the roster shows, so it must reach the participants: one
    // <mute_v2> at the call scope carrying the new state, both ways.
    #[tokio::test]
    async fn muting_a_group_call_announces_the_new_state() {
        let (client, sends) = make_sending_client().await;
        let generation = client.call_registry().insert(mk_session());
        apply_group_state(&client);
        let handle = registry_handle(&client, generation);

        for (muted, expected) in [(true, "1"), (false, "0")] {
            let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
            handle.set_muted(muted).await.expect("announce");
            assert_eq!(handle.is_muted(), muted, "the local half must apply too");

            let node = tokio::time::timeout(Duration::from_secs(2), waiter)
                .await
                .expect("mute must be announced")
                .expect("waiter");
            let wrapper = node.as_node_ref();
            assert_eq!(
                wrapper.attrs().optional_jid("to"),
                Some(Jid::new("CID-FACADE", Server::Call)),
                "the roster lives at the call scope"
            );
            let action = &wrapper.children().expect("call action")[0];
            assert_eq!(action.tag.as_ref(), "mute_v2");
            assert_eq!(
                action.attrs().optional_string("mute-state").as_deref(),
                Some(expected)
            );
            assert_eq!(
                action.attrs().optional_jid("call-creator"),
                Some(caller()),
                "the action must carry the call creator"
            );
        }
        assert_eq!(sends.load(Ordering::SeqCst), 2, "one stanza per transition");
    }

    // A direct call has no roster, but it has a peer device, and mute is addressed there like the
    // rest of its signaling: the answering device, not the bare JID the offer rang.
    #[tokio::test]
    async fn muting_a_direct_call_announces_to_the_answering_device() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(wacore::voip_control::CallSession::new_outgoing(
            "CID-FACADE",
            caller(),
            caller(),
        ));
        let device = caller().with_device(3);
        registry.set_answering_device("CID-FACADE", device.clone());
        let handle = registry_handle(&client, generation);

        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle.set_muted(true).await.expect("announce");

        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("mute must be announced")
            .expect("waiter");
        let wrapper = node.as_node_ref();
        assert_eq!(wrapper.attrs().optional_jid("to"), Some(device));
        let action = &wrapper.children().expect("call action")[0];
        assert_eq!(action.tag.as_ref(), "mute_v2");
        assert_eq!(
            action.attrs().optional_string("mute-state").as_deref(),
            Some("1")
        );
        assert!(handle.is_muted());
        assert_eq!(sends.load(Ordering::SeqCst), 1);
    }

    fn answered_outgoing_call(client: &Arc<Client>) -> (u64, Jid) {
        let registry = client.call_registry();
        let generation = registry.insert(wacore::voip_control::CallSession::new_outgoing(
            "CID-FACADE",
            caller(),
            caller(),
        ));
        let device = caller().with_device(3);
        registry.set_answering_device("CID-FACADE", device.clone());
        (generation, device)
    }

    fn initial_mute_hook(
        client: &Arc<Client>,
        generation: u64,
        muted: Arc<AtomicBool>,
    ) -> wacore::voip_control::MediaConnectedHook {
        let host: Arc<dyn DirectCallHost> = client.clone();
        outgoing_media_connected_hook(
            Box::new(|| true),
            Arc::downgrade(&host),
            "CID-FACADE",
            generation,
            muted,
        )
    }

    async fn sent_mute_state(
        waiter: crate::client::NodeWaiter<wacore_binary::Node>,
    ) -> (Jid, String) {
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("the initial mute state must be announced")
            .expect("waiter");
        let wrapper = node.as_node_ref();
        let action = &wrapper.children().expect("call action")[0];
        assert_eq!(action.tag.as_ref(), "mute_v2");
        (
            wrapper.attrs().optional_jid("to").expect("to"),
            action
                .attrs()
                .optional_string("mute-state")
                .expect("mute-state")
                .into_owned(),
        )
    }

    // The caller tells the answering device its microphone state once the call's media is up,
    // including a mute chosen while the call rang. The callee never waits for it to accept.
    #[tokio::test]
    async fn an_answered_outgoing_call_announces_its_initial_mute_state() {
        for (muted, expected) in [(false, "0"), (true, "1")] {
            let (client, sends) = make_sending_client().await;
            let (generation, device) = answered_outgoing_call(&client);
            let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
            assert!(initial_mute_hook(
                &client,
                generation,
                Arc::new(AtomicBool::new(muted))
            )());
            let (to, state) = sent_mute_state(waiter).await;
            assert_eq!(to, device, "addressed to the device that answered");
            assert_eq!(state, expected);
            assert_eq!(sends.load(Ordering::SeqCst), 1, "announced once");
        }
    }

    // The announcement reads the mute flag only once it holds the call's transition lane, the one
    // set_muted commits under, so a mute committed while it waited is what goes out. An announcement
    // that captured the state when media connected would put "0" on the wire after "1".
    #[tokio::test]
    async fn the_initial_mute_announcement_cannot_overtake_a_newer_set_muted() {
        let (client, _sends) = make_sending_client().await;
        let (generation, _) = answered_outgoing_call(&client);
        let muted = Arc::new(AtomicBool::new(false));
        let lane = client.lock_answer_transition("CID-FACADE").await;
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        assert!(initial_mute_hook(&client, generation, muted.clone())());
        tokio::task::yield_now().await;
        // What a set_muted(true) commits while it holds the lane.
        muted.store(true, Ordering::Relaxed);
        drop(lane);
        let (_, state) = sent_mute_state(waiter).await;
        assert_eq!(state, "1");
    }

    // The registry's direct answer commit submits the answer's keys, which can bring media up and
    // fire the hook, before it records the answering device, all under the call's group-transition
    // lock. The announcement must wait for that commit instead of finding no device and giving up.
    #[tokio::test]
    async fn the_initial_mute_announcement_waits_for_an_in_flight_answer_commit() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(wacore::voip_control::CallSession::new_outgoing(
            "CID-FACADE",
            caller(),
            caller(),
        ));
        let lock = registry
            .group_transition_lock("CID-FACADE", generation)
            .expect("current call");
        let committing = lock.lock().await;
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        assert!(initial_mute_hook(
            &client,
            generation,
            Arc::new(AtomicBool::new(true))
        )());
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        let device = caller().with_device(3);
        registry.set_answering_device("CID-FACADE", device.clone());
        drop(committing);
        let (to, state) = sent_mute_state(waiter).await;
        assert_eq!(to, device);
        assert_eq!(state, "1");
        assert_eq!(sends.load(Ordering::SeqCst), 1);
    }

    // Only the caller announces: an incoming call's peer already chose to call us, and the callee
    // states its own mute with set_muted.
    #[tokio::test]
    async fn an_incoming_call_does_not_announce_an_initial_mute_state() {
        let (client, sends) = make_sending_client().await;
        let generation =
            client
                .call_registry()
                .insert(wacore::voip_control::CallSession::new_incoming(
                    "CID-FACADE",
                    caller(),
                    caller(),
                ));
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        assert!(initial_mute_hook(
            &client,
            generation,
            Arc::new(AtomicBool::new(false))
        )());
        assert!(
            tokio::time::timeout(Duration::from_millis(200), waiter)
                .await
                .is_err()
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0);
    }

    // An unmute is only local once the peer has been told, so a caller that drops it mid-send leaves
    // the microphone muted rather than live while the peer still shows this side muted.
    #[tokio::test]
    async fn cancelling_an_unmute_mid_send_keeps_the_microphone_muted() {
        let client = make_client().await;
        let (transport, entered, _release) = gated_send_transport(0, false);
        install_noise_transport(&client, transport).await;
        let registry = client.call_registry();
        let generation = registry.insert(wacore::voip_control::CallSession::new_outgoing(
            "CID-FACADE",
            caller(),
            caller(),
        ));
        registry.set_answering_device("CID-FACADE", caller().with_device(3));
        let handle = registry_handle(&client, generation);
        handle.muted.store(true, Ordering::Relaxed);

        let unmuting = handle.clone();
        let task = tokio::spawn(async move { unmuting.set_muted(false).await });
        tokio::time::timeout(Duration::from_secs(2), entered.recv())
            .await
            .expect("the unmute send must reach the gate")
            .expect("gate observer");
        task.abort();
        let _ = task.await;

        assert!(
            handle.is_muted(),
            "an unmute nobody was told about must leave the microphone muted"
        );
    }

    // The other half of that rule: an announced unmute does open the microphone again.
    #[tokio::test]
    async fn an_announced_unmute_opens_the_microphone() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(wacore::voip_control::CallSession::new_outgoing(
            "CID-FACADE",
            caller(),
            caller(),
        ));
        registry.set_answering_device("CID-FACADE", caller().with_device(3));
        let handle = registry_handle(&client, generation);

        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle.set_muted(false).await.expect("announce");

        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("the state must be announced")
            .expect("waiter");
        let wrapper = node.as_node_ref();
        let action = &wrapper.children().expect("call action")[0];
        assert_eq!(
            action.attrs().optional_string("mute-state").as_deref(),
            Some("0")
        );
        assert!(!handle.is_muted());
        assert_eq!(sends.load(Ordering::SeqCst), 1);
    }

    // Dropped before the announcement can go out, a mute must leave the microphone where it was:
    // applying it locally alone would show this side muted while the peer still sees it open, and the
    // cancelled caller gets no `Err` to tell it apart.
    #[tokio::test]
    async fn cancelling_a_mute_at_the_lane_leaves_both_sides_on_the_old_state() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(wacore::voip_control::CallSession::new_outgoing(
            "CID-FACADE",
            caller(),
            caller(),
        ));
        registry.set_answering_device("CID-FACADE", caller().with_device(3));
        let handle = registry_handle(&client, generation);
        let held = client.lock_answer_transition("CID-FACADE").await;

        let muting = handle.clone();
        let task = tokio::spawn(async move { muting.set_muted(true).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        task.abort();
        let _ = task.await;
        drop(held);

        assert!(
            !handle.is_muted(),
            "a mute nobody was told about must not apply locally"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0, "the send never started");
    }

    // A superseded handle must not announce a state the replacement never chose.
    #[tokio::test]
    async fn stale_handle_mute_announces_nothing() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let stale_generation = registry.insert(mk_session());
        let stale = registry_handle(&client, stale_generation);
        registry.insert(mk_session());

        assert!(
            stale.set_muted(true).await.is_err(),
            "a superseded handle has no call to mute"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0);
    }

    // A direct call still ringing has no answered call on any device to carry the state, so the mute
    // stays local until one answers. True of a single-device callee too, which retains no rung set.
    #[tokio::test]
    async fn muting_a_ringing_direct_call_stays_local() {
        for ring_devices in [
            Vec::new(),
            vec![caller().with_device(1), caller().with_device(2)],
        ] {
            let (client, sends) = make_sending_client().await;
            let mut session =
                wacore::voip_control::CallSession::new_outgoing("CID-FACADE", caller(), caller());
            session.ring_devices = ring_devices;
            let generation = client.call_registry().insert(session);
            let handle = registry_handle(&client, generation);

            handle
                .set_muted(true)
                .await
                .expect("a ringing mute is local");

            assert!(handle.is_muted(), "the local half still applies");
            assert_eq!(sends.load(Ordering::SeqCst), 0, "nobody to announce it to");
        }
    }

    // An answered incoming call has known its peer device since the offer, so muting it must reach the
    // caller: there is no `<accept>` of ours to learn an answering device from.
    #[tokio::test]
    async fn muting_an_answered_incoming_call_announces_to_the_caller_device() {
        let (client, sends) = make_sending_client().await;
        let device = caller().with_device(5);
        let generation =
            client
                .call_registry()
                .insert(wacore::voip_control::CallSession::new_incoming(
                    "CID-FACADE",
                    device.clone(),
                    caller(),
                ));
        let handle = registry_handle(&client, generation);

        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle.set_muted(true).await.expect("announce");

        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("mute must be announced")
            .expect("waiter");
        let wrapper = node.as_node_ref();
        assert_eq!(
            wrapper.attrs().optional_jid("to"),
            Some(device),
            "an answered incoming call is addressed at the caller's device"
        );
        assert_eq!(
            wrapper.children().expect("call action")[0].tag.as_ref(),
            "mute_v2"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 1);
    }

    // A still-ringing call told some of its devices and not others is not the same as telling nobody:
    // the outcome has to say which, or a consumer logs a silent hangup that was not silent.
    #[tokio::test]
    async fn partly_delivered_terminate_reports_what_reached_the_wire() {
        // The second send fails, so the first device is told and the second is not.
        let (client, sends) = make_sending_client_with_failure_after(Some(1)).await;
        let mut session =
            wacore::voip_control::CallSession::new_outgoing("CID-FACADE", caller(), caller());
        session.ring_devices = vec![caller().with_device(1), caller().with_device(2)];
        let generation = client.call_registry().insert(session);
        let handle = registry_handle(&client, generation);

        let outcome = handle.terminate().await;

        assert!(
            matches!(
                outcome,
                CallTermination::PartlyNotified {
                    notified: 1,
                    unconfirmed: 1
                }
            ),
            "a partial fan-out must be reported as such: {outcome:?}"
        );
        assert!(!outcome.peer_notified(), "not every device was confirmed");
        assert_eq!(sends.load(Ordering::SeqCst), 2, "both sends were attempted");
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "the local call ends either way"
        );
    }

    // The microphone must stop when the user says so, even when the announcement cannot go out: the
    // local half is applied first and the error only reports that the roster is now stale.
    #[tokio::test]
    async fn mute_announce_failure_still_mutes_locally() {
        let client = make_failing_send_client().await; // send_node errors (no noise socket)
        let generation = client.call_registry().insert(mk_session());
        apply_group_state(&client);
        let handle = registry_handle(&client, generation);

        assert!(
            handle.set_muted(true).await.is_err(),
            "a failed announcement must be reported"
        );
        assert!(handle.is_muted(), "the local mute must hold regardless");
    }

    /// The lines of `source` that a release build compiles: `#[cfg(test)]` items are dropped whole,
    /// by brace depth, and `use` lines with them.
    fn runtime_lines(source: &str) -> Vec<String> {
        let mut kept = Vec::new();
        let mut lines = source.lines().peekable();
        while let Some(line) = lines.next() {
            if line.trim() != "#[cfg(test)]" {
                if !line.trim_start().starts_with("use ") {
                    kept.push(line.to_string());
                }
                continue;
            }
            let mut depth = 0i32;
            let mut opened = false;
            for item in lines.by_ref() {
                depth += item.matches('{').count() as i32;
                depth -= item.matches('}').count() as i32;
                opened |= item.contains('{');
                if opened {
                    if depth <= 0 {
                        break;
                    }
                    continue;
                }
                // A brace-less item (a `use`, a const) ends at its `;`. Without this the scan waits
                // for a body that never comes and swallows the runtime code after it, which is how a
                // builder with no caller would slip past the check below.
                if item.trim_end().ends_with(';') {
                    break;
                }
            }
        }
        kept
    }

    #[test]
    fn runtime_lines_resume_after_a_brace_less_test_item() {
        let kept = runtime_lines(
            "fn before() {}\n#[cfg(test)]\nconst ONLY_IN_TESTS: u8 = 1;\nfn after() { build_mute_v2(); }\n",
        );

        assert!(
            kept.iter().any(|line| line.contains("build_mute_v2")),
            "runtime code after a brace-less test item must still be scanned: {kept:?}"
        );
        assert!(
            !kept.iter().any(|line| line.contains("ONLY_IN_TESTS")),
            "the test item itself is not runtime code: {kept:?}"
        );
    }

    // A call-signaling builder nobody sends is the cheap signal of the bug this pair exists for: an
    // action with a wire form that never leaves the process. A new one must be wired to a caller or
    // listed here (suffixes only, so this list is not its own evidence of a caller) with the reason.
    #[test]
    fn call_stanza_builders_are_wired_to_the_runtime() {
        // Media-plane keepalive: no public call-control method claims to send it today, and what
        // the official client emits for it is not established here. See the audit notes.
        // (`transport` and `relay_latency` are sent by the caller since #1098.)
        // Typed peer-report serialization is a public API. Runtime sending remains unwired
        // until outbound reporting/election policy is established; never echo peer endpoints.
        const UNWIRED: &[&str] = &["heartbeat", "relay_latency_report"];
        const CALLERS: &[&str] = &[
            "src/voip/facade.rs",
            "src/client/voip.rs",
            "src/handlers/call.rs",
            "src/voip/direct_control.rs",
            "src/voip/direct_ingress.rs",
            "wacore/src/voip_control/signaling_plan.rs",
            "wacore/src/stanza/group_call.rs",
        ];

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        // Absent when this crate is consumed unpacked from a registry: nothing to check, not a failure.
        let Ok(builders) = std::fs::read_to_string(root.join("wacore/src/stanza/call.rs")) else {
            return;
        };
        // Runtime callers only: `use` lines are imports rather than calls, and a `#[cfg(test)]` item
        // calling a builder says nothing about whether anything sends it.
        let callers = CALLERS
            .iter()
            .filter_map(|path| std::fs::read_to_string(root.join(path)).ok())
            .flat_map(|source| runtime_lines(&source))
            .collect::<Vec<_>>();

        // A call, not a prefix: `build_preaccept_with_capability` must not stand in for a caller of
        // `build_preaccept`.
        let is_wired = |suffix: &str| {
            let call = format!("build_{suffix}(");
            callers.iter().any(|line| line.contains(&call))
        };
        for suffix in builders.lines().filter_map(|line| {
            line.strip_prefix("pub fn build_")
                .and_then(|rest| rest.split('(').next())
        }) {
            assert!(
                is_wired(suffix) || UNWIRED.contains(&suffix),
                "build_{suffix} has no runtime caller: send it, or list it in UNWIRED with why"
            );
        }
        for suffix in UNWIRED {
            assert!(
                !is_wired(suffix),
                "build_{suffix} is wired now; drop it from UNWIRED"
            );
        }
    }

    // Group and call-link calls address every transition at the call scope, not at a device. Ending one
    // must follow that, or the terminate reaches nobody.
    #[tokio::test]
    async fn terminate_of_a_group_call_addresses_the_call_scope() {
        let (client, _sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let handle = registry_handle(&client, generation);
        let update = GroupCallUpdate::builder()
            .call_id("CID-FACADE".to_string())
            .call_creator(caller())
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        assert_eq!(
            registry.apply_group_update(update),
            wacore::voip_control::group::GroupStateApply::Applied
        );

        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        assert!(handle.terminate().await.peer_notified());

        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("terminate must be sent")
            .expect("waiter");
        assert_eq!(
            node.as_node_ref().attrs().optional_jid("to"),
            Some(Jid::new("CID-FACADE", Server::Call)),
            "a promoted call must be ended at its call scope"
        );
    }

    // The generation-less public terminate holds the same lane, so a replacement installed while it
    // sends is not ended by a `<terminate>` the peer cannot tell apart from ours.
    #[tokio::test]
    async fn public_terminate_refuses_a_replaced_call() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        registry.insert(mk_session());
        let live = registry.insert(mk_session());
        let held = client.lock_answer_transition("CID-FACADE").await;

        let terminating = {
            let client = client.clone();
            tokio::spawn(async move {
                client
                    .voip()
                    .terminate("CID-FACADE", &caller(), &caller())
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        // The replacement lands while the terminate waits for the lane.
        let newest = registry.insert(mk_session());
        drop(held);

        assert!(
            tokio::time::timeout(Duration::from_secs(2), terminating)
                .await
                .expect("terminate must finish")
                .expect("join")
                .is_err(),
            "a call replaced under the lane must not be terminated"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0, "no stanza for a dead call");
        assert_ne!(live, newest);
        assert_eq!(
            registry.generation_of("CID-FACADE"),
            Some(newest),
            "the replacement must survive"
        );
    }

    // Waiting for the answer-transition lane is cancellable too: a caller that gives up while another
    // transition holds it must not be left with a live call and an open microphone.
    #[tokio::test]
    async fn cancelling_terminate_while_waiting_for_the_lane_still_ends_the_call() {
        let (client, sends) = make_sending_client().await;
        let generation = client.call_registry().insert(mk_session());
        let handle = registry_handle(&client, generation);
        let held = client.lock_answer_transition("CID-FACADE").await;

        let terminate = tokio::spawn(async move { handle.terminate().await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        terminate.abort();
        let _ = terminate.await;
        drop(held);

        assert_eq!(sends.load(Ordering::SeqCst), 0, "the send never started");
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "a terminate cancelled at the lane must still tear the local call down"
        );
    }

    // A terminate that starts on a call-id nothing is registered under owns no local call. A call
    // registered while it waits for the lane is somebody else's, so it must neither be signalled (the
    // peer cannot tell two same-call-id terminates apart) nor torn down.
    #[tokio::test]
    async fn terminate_of_an_unregistered_call_spares_a_call_registered_while_it_waits() {
        let (client, sends) = make_sending_client().await;
        let held = client.lock_answer_transition("CID-FACADE").await;

        let terminating = client.clone();
        let task = tokio::spawn(async move {
            terminating
                .voip()
                .terminate("CID-FACADE", &caller(), &caller())
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let generation = client.call_registry().insert(mk_session());
        drop(held);

        assert!(
            task.await.expect("join").is_err(),
            "the call-id now belongs to a call this terminate never started on"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0, "nothing to tell the peer");
        assert_eq!(
            client.call_registry().generation_of("CID-FACADE"),
            Some(generation),
            "the call registered meanwhile must survive"
        );
    }

    // An outgoing call still ringing has no answering device yet, and the server does not fan a
    // terminate out: cancelling it must reach every device the offer rang, or the rest keep ringing.
    #[tokio::test]
    async fn terminate_while_ringing_reaches_every_rung_device() {
        let (client, sends) = make_sending_client().await;
        let first = caller().with_device(1);
        let second = caller().with_device(2);
        let mut session =
            wacore::voip_control::CallSession::new_outgoing("CID-FACADE", caller(), caller());
        session.ring_devices = vec![first.clone(), second.clone()];
        let generation = client.call_registry().insert(session);
        let handle = registry_handle(&client, generation);

        let to_first = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("call").attr("to", first.to_string()),
        );
        let to_second = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("call").attr("to", second.to_string()),
        );
        assert!(handle.terminate().await.peer_notified());

        for (waiter, device) in [(to_first, first), (to_second, second)] {
            let node = tokio::time::timeout(Duration::from_secs(2), waiter)
                .await
                .unwrap_or_else(|_| panic!("{device} must be told"))
                .expect("waiter");
            assert_eq!(
                node.as_node_ref().children().expect("call action")[0]
                    .tag
                    .as_ref(),
                "terminate"
            );
        }
        assert_eq!(
            sends.load(Ordering::SeqCst),
            2,
            "one stanza per rung device"
        );
    }

    // A single-device callee is still a device: cancelling before it answers must reach that JID, the
    // one the offer resolved, not the bare peer.
    #[tokio::test]
    async fn terminate_while_ringing_reaches_a_lone_device() {
        let (client, sends) = make_sending_client().await;
        let device = peer_lid();
        seed_peer_session(&client, &device).await;
        let own_lid = client.lid().expect("own lid");
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded::<Vec<i16>>();
        let handle = place_call(
            &client,
            "00abcdef0123456789abcdef01234567".into(),
            &Jid::new("333333333333333", Server::Lid),
            &own_lid,
            &own_lid,
            std::slice::from_ref(&device),
            std::slice::from_ref(&device),
            pcm_audio(Arc::new(mic_rx), Arc::new(spk_tx)),
            None,
        )
        .await
        .expect("place_call");
        let offers = sends.load(Ordering::SeqCst);

        let waiter = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("call").attr("to", device.to_string()),
        );
        assert!(handle.terminate().await.peer_notified());

        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("the lone device must be told")
            .expect("waiter");
        assert_eq!(
            node.as_node_ref().children().expect("call action")[0]
                .tag
                .as_ref(),
            "terminate"
        );
        assert_eq!(sends.load(Ordering::SeqCst), offers + 1);
    }

    // Cancellation (a timeout, a `select!`) at the send await must not strand the media task with the
    // microphone open: the local teardown is a drop guard, not a statement after the await.
    #[tokio::test]
    async fn cancelling_terminate_mid_send_still_ends_the_call() {
        let client = make_client().await;
        let (transport, entered, _release) = gated_send_transport(0, false);
        install_noise_transport(&client, transport).await;
        let generation = client.call_registry().insert(mk_session());
        let handle = registry_handle(&client, generation);

        let terminate = tokio::spawn(async move { handle.terminate().await });
        tokio::time::timeout(Duration::from_secs(2), entered.recv())
            .await
            .expect("the terminate send must reach the gate")
            .expect("gate observer");
        terminate.abort();
        let _ = terminate.await;

        assert_eq!(
            client.call_registry().active_count(),
            0,
            "a cancelled terminate must still tear the local call down"
        );
    }

    // The local teardown is not conditional on the wire: an offline/failing send still ends the call
    // here, and the outcome says the peer was not reached.
    #[tokio::test]
    async fn terminate_send_failure_still_ends_the_call_locally() {
        let client = make_failing_send_client().await; // send_node errors (no noise socket)
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let handle = registry_handle(&client, generation);

        let outcome = handle.terminate().await;
        assert!(
            matches!(outcome, CallTermination::LocalOnly(_)),
            "a failed send must be reported as a local-only hangup: {outcome:?}"
        );
        assert_eq!(
            registry.active_count(),
            0,
            "a failed terminate send must not leave the call registered"
        );
    }

    // hangup_local() is the deliberately silent half of the pair. Naming it is the fix for the trap;
    // this pins the behavior difference so the two can't drift back together.
    #[tokio::test]
    async fn hangup_local_tells_the_peer_nothing() {
        let (client, sends) = make_sending_client().await;
        let generation = client.call_registry().insert(mk_session());
        let handle = registry_handle(&client, generation);

        handle.hangup_local().await;

        assert_eq!(
            sends.load(Ordering::SeqCst),
            0,
            "hangup_local must stay off the wire"
        );
        assert_eq!(client.call_registry().active_count(), 0);
    }

    // A superseded handle (same-call-id glare/retry replaced it) must not signal: the peer would drop
    // the replacement that now owns this call-id.
    #[tokio::test]
    async fn stale_handle_terminate_spares_the_replacement() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let stale_generation = registry.insert(mk_session());
        let stale = registry_handle(&client, stale_generation);
        let live_generation = registry.insert(mk_session());
        assert_ne!(stale_generation, live_generation);

        let outcome = stale.terminate().await;
        assert!(
            matches!(outcome, CallTermination::AlreadyEnded),
            "a superseded handle has nothing to end: {outcome:?}"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0, "no stanza for a dead call");
        assert_eq!(
            registry.generation_of("CID-FACADE"),
            Some(live_generation),
            "the live replacement must survive"
        );
    }

    // A stale handle (superseded by a same-call-id glare/retry) must not tear down the replacement:
    // hangup is generation-guarded.
    #[tokio::test]
    async fn stale_handle_hangup_spares_the_replacement() {
        let client = make_client().await;
        let spawn = |_client: &Client| {
            let (_relay_tx, relay_rx) = async_channel::unbounded();
            MockFactory {
                sent: Arc::new(Mutex::new(Vec::new())),
                relay_rx: Mutex::new(Some(relay_rx)),
                connects: Arc::new(AtomicUsize::new(0)),
            }
        };

        let f1 = spawn(&client);
        let stale = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(f1),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("first spawn_call");
        // A same-call-id re-offer replaces the first (new generation, aborts its task).
        let f2 = spawn(&client);
        let live = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(f2),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("replacement spawn_call");
        assert_eq!(
            client.call_registry().active_count(),
            1,
            "same call-id replaced, not duplicated"
        );

        // The stale handle hangs up: it must NOT abort the replacement.
        stale.hangup_local().await;
        assert_eq!(
            client.call_registry().active_count(),
            1,
            "stale hangup must leave the live replacement registered"
        );
        // The live handle still tears it down.
        live.hangup_local().await;
        assert_eq!(client.call_registry().active_count(), 0);
    }

    #[tokio::test]
    async fn stale_peer_terminate_spares_the_replacement_generation() {
        let client = make_client().await;
        let stale = client.call_registry().insert(mk_session());
        let current = client.call_registry().insert(mk_session());

        terminate_call_if_current(&client, "CID-FACADE", stale);
        assert_eq!(
            client.call_registry().generation_of("CID-FACADE"),
            Some(current),
            "a terminal stanza authorized for an old generation must spare its replacement"
        );

        terminate_call_if_current(&client, "CID-FACADE", current);
    }

    // A stale handle's wait_ended() must resolve (not hang) once a same-call-id replacement aborted
    // its media task: the ended flag is sticky, so the already-fired notification is not missed.
    #[tokio::test]
    async fn stale_handle_wait_ended_resolves_via_sticky_flag() {
        let client = make_client().await;
        let spawn = |_client: &Client| {
            let (_relay_tx, relay_rx) = async_channel::unbounded();
            MockFactory {
                sent: Arc::new(Mutex::new(Vec::new())),
                relay_rx: Mutex::new(Some(relay_rx)),
                connects: Arc::new(AtomicUsize::new(0)),
            }
        };

        let f1 = spawn(&client);
        let stale = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(f1),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("first spawn_call");
        let f2 = spawn(&client);
        let _live = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(f2),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("replacement spawn_call");

        // The replacement aborted the stale task; its wait_ended must still resolve.
        tokio::time::timeout(Duration::from_secs(2), stale.wait_ended())
            .await
            .expect("stale handle wait_ended must resolve, not hang");
    }

    // A wait_ended() already parked on the listener must wake when hangup() aborts the media task:
    // the abort drops the future, the drop guard notifies `ended`. Without the guard the waiter would
    // sleep forever (the clean run_call_tokio continuation never runs under abort).
    #[tokio::test]
    async fn wait_ended_wakes_when_hangup_aborts_the_task() {
        let client = make_client().await;
        let (_relay_tx, relay_rx) = async_channel::unbounded();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let factory = MockFactory {
            sent: sent.clone(),
            relay_rx: Mutex::new(Some(relay_rx)),
            connects: Arc::new(AtomicUsize::new(0)),
        };

        let handle = Arc::new(
            spawn_call_via_backend(
                &client,
                mk_session(),
                Arc::new(factory),
                encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
                None,
            )
            .await
            .expect("spawn_call"),
        );

        let waiter = {
            let h = handle.clone();
            tokio::spawn(async move { h.wait_ended().await })
        };
        // Let the waiter register its listener and pass the still-present phase check, so it is truly
        // parked on `listener.await` (the path the guard must cover), not the early return.
        tokio::time::sleep(Duration::from_millis(20)).await;
        handle.hangup_local().await;
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("wait_ended must resolve after hangup aborts the task")
            .expect("waiter task");
    }

    // The mute gate: a muted 960-frame is zeroed in place (the engine's DTX fast-path), an unmuted
    // frame passes through untouched, and a wrong-length frame is never zeroed (left for the engine
    // to drop).
    #[tokio::test]
    async fn mute_feed_zeroes_muted_frames_only() {
        let (src_tx, src_rx) = async_channel::unbounded::<Vec<i16>>();
        let (out_tx, out_rx) = async_channel::unbounded::<Vec<i16>>();
        let muted = Arc::new(AtomicBool::new(false));
        let feed = MuteFeed {
            src: src_rx,
            out: out_tx,
            muted: muted.clone(),
        };
        let task = tokio::spawn(feed.run());

        // Unmuted: passes through.
        src_tx.send(vec![5i16; WA_FRAME_SAMPLES]).await.unwrap();
        assert!(
            out_rx.recv().await.unwrap().iter().all(|&s| s == 5),
            "unmuted frame passes through untouched"
        );

        // Muted: a 960-frame is zeroed.
        muted.store(true, Ordering::Relaxed);
        src_tx.send(vec![5i16; WA_FRAME_SAMPLES]).await.unwrap();
        assert!(
            out_rx.recv().await.unwrap().iter().all(|&s| s == 0),
            "a muted 960-frame must be zeroed for the engine's DTX fast-path"
        );

        // Muted but wrong length: not zeroed (the engine drops it; we don't fake a 960 frame).
        src_tx.send(vec![5i16; 480]).await.unwrap();
        let short = out_rx.recv().await.unwrap();
        assert_eq!(short.len(), 480);
        assert!(
            short.iter().all(|&s| s == 5),
            "a wrong-length frame is forwarded unchanged"
        );

        drop(src_tx);
        task.await.unwrap();
    }

    // call-id is "00" + 15 random bytes as lowercase hex: 32 hex chars, always "00"-prefixed.
    #[test]
    fn gen_call_id_shape() {
        for _ in 0..32 {
            let id = gen_call_id();
            assert_eq!(id.len(), 32, "call-id must be 32 hex chars");
            assert!(id.starts_with("00"), "call-id must start with 00");
            assert!(
                id.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "call-id must be lowercase hex"
            );
        }
    }

    fn peer_lid() -> Jid {
        // Fictitious peer LID device (no real PII).
        Jid::new("333333333333333", Server::Lid).with_device(0)
    }

    /// A test client with a real NoiseSocket over a counting transport, so the offer send path
    /// (`send_node`) is exercised, plus the own LID set so `place_call` can derive call_creator.
    async fn make_sending_client() -> (Arc<Client>, Arc<AtomicUsize>) {
        make_sending_client_with_failure_after(None).await
    }

    async fn make_sending_client_with_failure_after(
        failure_after: Option<usize>,
    ) -> (Arc<Client>, Arc<AtomicUsize>) {
        let backend = create_test_backend().await;
        make_sending_client_with_backend(backend, failure_after).await
    }

    async fn make_sending_client_with_backend(
        backend: Arc<dyn Backend>,
        failure_after: Option<usize>,
    ) -> (Arc<Client>, Arc<AtomicUsize>) {
        let pm = PersistenceManager::new(backend).await.expect("pm");
        // Set our own LID so lid() resolves (the send-side participant id).
        pm.process_command(crate::store::commands::DeviceCommand::SetLid(Some(
            Jid::new("111111111111111", Server::Lid),
        )))
        .await;
        // Set the ADV account so a pkmsg offer attaches a <device-identity> (as the send path does).
        pm.process_command(crate::store::commands::DeviceCommand::SetAccount(Some({
            let mut proto = wa::ADVSignedDeviceIdentity::default();
            proto.details = Some(vec![0u8; 32]);
            proto.account_signature_key = Some(vec![0u8; 32]);
            proto.account_signature = Some(vec![0u8; 64]);
            proto.device_signature = Some(vec![0u8; 64]);
            proto
        })))
        .await;
        let transport = Arc::new(crate::transport::mock::MockTransportFactory::new());
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(Arc::new(pm))
            .with_transport_factory_arc(transport)
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let count = Arc::new(AtomicUsize::new(0));
        struct CountingTransport {
            count: Arc<AtomicUsize>,
            failure_after: Option<usize>,
        }
        #[async_trait]
        impl crate::transport::Transport for CountingTransport {
            async fn send(&self, _data: Bytes) -> Result<(), crate::transport::TransportError> {
                let attempt = self.count.fetch_add(1, Ordering::SeqCst);
                if self.failure_after.is_some_and(|limit| attempt >= limit) {
                    return Err("injected transport send failure".into());
                }
                Ok(())
            }
            async fn disconnect(&self) {}
        }
        let socket_transport: Arc<dyn crate::transport::Transport> = Arc::new(CountingTransport {
            count: count.clone(),
            failure_after,
        });
        install_noise_transport(&client, socket_transport).await;
        client.set_connected_for_test(true);
        client.enter_live_mode_for_tests();
        (client, count)
    }

    // The offer-build path for an outgoing call: a fresh callKey is generated, encrypted per device
    // (a fresh session yields pkmsg), and the sent <offer> carries the load-bearing child order. The
    // call is registered Outgoing and the relay-attach material is parked, dormant until the relay.
    #[tokio::test]
    async fn place_call_builds_and_sends_offer() {
        let (client, sent_count) = make_sending_client().await;
        let peer_user = Jid::new("333333333333333", Server::Lid);
        let device = peer_lid();
        seed_peer_session(&client, &device).await;

        let own_lid = client.lid().expect("own lid");
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded::<Vec<i16>>();

        // Capture the sent <offer> node for child-order assertions.
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));

        let handle = place_call(
            &client,
            "00abcdef0123456789abcdef01234567".into(),
            &peer_user,
            &own_lid,
            &own_lid,
            std::slice::from_ref(&device),
            std::slice::from_ref(&device),
            pcm_audio(Arc::new(mic_rx), Arc::new(spk_tx)),
            None,
        )
        .await
        .expect("place_call");

        assert_eq!(handle.call_id(), "00abcdef0123456789abcdef01234567");
        assert!(
            sent_count.load(Ordering::SeqCst) >= 1,
            "the offer must be sent"
        );
        assert_eq!(
            client.call_registry().active_count(),
            1,
            "the outgoing call is registered"
        );
        assert!(
            client
                .voip_state()
                .pending_outgoing_calls
                .lock()
                .unwrap()
                .contains_key("00abcdef0123456789abcdef01234567"),
            "the relay-attach material must be parked pending the relay"
        );

        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("offer must be sent")
            .expect("waiter");
        let r = node.as_node_ref();
        assert_eq!(r.tag.as_ref(), "call");
        // The <call> wrapper must carry a stanza id so the server can ack-correlate the offer; the
        // initiator's relay rides back on that ack.
        assert!(
            r.attrs()
                .optional_string("id")
                .is_some_and(|id| !id.is_empty()),
            "the offer <call> must carry a stanza id for ack correlation"
        );
        let offer = &r.children().unwrap()[0];
        assert_eq!(offer.tag.as_ref(), "offer");
        assert_eq!(
            offer.attrs().optional_string("call-id").as_deref(),
            Some("00abcdef0123456789abcdef01234567")
        );
        // call-creator is our own LID (for a LID peer), the send-side SRTP participant id.
        assert_eq!(
            offer.attrs().optional_string("call-creator").as_deref(),
            Some(own_lid.to_string().as_str())
        );
        let tags: Vec<String> = offer
            .children()
            .unwrap()
            .iter()
            .map(|c| c.tag.as_ref().to_string())
            .collect();
        // Single device → bare <enc>; a fresh session is pkmsg, so a <device-identity> follows.
        assert_eq!(
            tags,
            [
                "audio",
                "net",
                "capability",
                "enc",
                "encopt",
                "device-identity"
            ]
        );
        let enc = offer.get_optional_child("enc").unwrap();
        assert_eq!(
            offer
                .get_optional_child("audio")
                .and_then(|audio| audio.attrs().optional_string("rate"))
                .as_deref(),
            Some("16000")
        );
        assert_eq!(
            enc.attrs().optional_string("type").as_deref(),
            Some("pkmsg")
        );
        assert!(
            !enc.content_bytes().unwrap_or_default().is_empty(),
            "the per-device <enc> must carry the encrypted callKey"
        );
    }

    #[tokio::test]
    async fn warm_call_key_fanout_reuses_durable_session_leases() {
        use wacore::store::in_memory::InMemoryBackend;

        let backend = Arc::new(InMemoryBackend::new());
        let (client, _) =
            make_sending_client_with_backend(backend.clone() as Arc<dyn Backend>, None).await;
        let peer = Jid::new("333333333333333", Server::Lid);
        let devices = [peer.clone().with_device(0), peer.clone().with_device(1)];

        for device in &devices {
            seed_peer_session(&client, device).await;
            client
                .signal()
                .encrypt_message(device, b"warm lease")
                .await
                .expect("lease warmup");
        }
        let writes_before = backend.session_batch_write_count();

        client
            .signal_flush_test_block
            .store(true, Ordering::Release);
        let own_lid = client.lid().expect("own lid");
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded::<Vec<i16>>();
        let _handle = place_call(
            &client,
            "001234567890abcdef1234567890abcd".into(),
            &peer,
            &own_lid,
            &own_lid,
            &devices,
            &devices,
            pcm_audio(Arc::new(mic_rx), Arc::new(spk_tx)),
            None,
        )
        .await
        .expect("warm multi-device call");

        assert_eq!(
            backend.session_batch_write_count(),
            writes_before,
            "a warm call-key fanout must not flush durable leases synchronously"
        );
        client
            .signal_flush_test_block
            .store(false, Ordering::Release);
    }

    #[tokio::test]
    async fn empty_group_rekey_fanout_still_commits_a_local_epoch() {
        let (client, sent) = make_sending_client().await;
        let update = rekey_update(&client, &[]);

        let epoch_len = fanout_group_epoch(&client, &update)
            .await
            .expect("empty fanout")
            .commit(|epoch| Ok(epoch.len()))
            .expect("local epoch commit");

        assert_eq!(epoch_len, 32);
        assert_eq!(
            sent.load(Ordering::SeqCst),
            0,
            "an empty recipient set must initialize only the local epoch"
        );
    }

    #[tokio::test]
    async fn group_rekey_fanout_excludes_the_local_pn_device_alias() {
        let (client, sent) = make_sending_client().await;
        let own_pn = Jid::new("12025550111", Server::Pn);
        client
            .persistence_manager()
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                own_pn.clone(),
            )))
            .await;
        let mut update = rekey_update(&client, &[]);
        update.participants[0].devices[0].jid = own_pn.with_device(0);

        let epoch_len = fanout_group_epoch(&client, &update)
            .await
            .expect("local PN alias must not require a Signal session")
            .commit(|epoch| Ok(epoch.len()))
            .expect("local epoch commit");

        assert_eq!(epoch_len, 32);
        assert_eq!(
            sent.load(Ordering::SeqCst),
            0,
            "the local PN device alias must be excluded from remote epoch recipients"
        );
    }

    #[tokio::test]
    async fn group_rekey_fanout_keeps_a_sibling_device_of_the_local_account() {
        let (client, sent) = make_sending_client().await;
        let own_pn = Jid::new("12025550111", Server::Pn);
        client
            .persistence_manager()
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                own_pn.clone(),
            )))
            .await;
        let local_device = own_pn.clone().with_device(0);
        let sibling = own_pn.with_device(2);
        seed_peer_session(&client, &sibling).await;
        let mut update = rekey_update(&client, &[]);
        update.participants[0].pn = Some(local_device.to_non_ad());
        update.participants[0].devices[0].jid = local_device;
        let mut sibling_device = GroupCallDevice::new(sibling.clone());
        sibling_device.pid = Some(2);
        update.participants[0].devices.push(sibling_device);

        fanout_group_epoch(&client, &update)
            .await
            .expect("the local account's sibling remains a remote recipient")
            .commit(|_| Ok(()))
            .expect("local epoch commit");

        assert_eq!(
            sent.load(Ordering::SeqCst),
            1,
            "only the exact local endpoint is excluded from epoch fanout"
        );
    }

    #[tokio::test]
    async fn prepublication_group_rekey_failure_terminates_committed_generation() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let (client, _sent) = make_sending_client_with_backend(backend.clone(), None).await;
        let recipient = peer_lid();
        seed_peer_session(&client, &recipient).await;
        let update = rekey_update(&client, &[recipient]);
        register_group_update(&client, &update);
        backend.set_fail_session_writes(true);

        assert!(
            fanout_group_epoch(&client, &update).await.is_err(),
            "the pre-wire durability failure must abort epoch publication"
        );
        assert!(
            client.call_registry().snapshot(&update.call_id).is_none(),
            "a committed rekey request that cannot be retried must terminate its generation"
        );
    }

    #[cfg(feature = "mobile-core")]
    async fn mobile_call_client(policy: wacore::send::PrimaryDeviceIdentityPolicy) -> Arc<Client> {
        let client = crate::test_utils::primary_startup_client_with_identity_policy(policy).await;
        client
            .persistence_manager()
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                Jid::new("111111111111111", Server::Lid),
            )))
            .await;
        client.persistence_manager().flush().await.unwrap();
        let transport = crate::transport::mock::CapturingMockTransportFactory::new().transport();
        install_noise_transport(&client, transport).await;
        client.set_connected_for_test(true);
        client.enter_live_mode_for_tests();
        assert!(
            client
                .persistence_manager()
                .get_device_snapshot()
                .account
                .is_none()
        );
        assert_eq!(
            client.sending_identity_role(),
            wacore::send::SenderIdentityRole::MobilePrimary(policy)
        );
        client
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn direct_key_preparation_accepts_primary_profiles_without_adv_and_refuses_companion() {
        use wacore::send::PrimaryDeviceIdentityPolicy::{AttachWhenAvailable, Omit};
        for policy in [Omit, AttachWhenAvailable] {
            let client = mobile_call_client(policy).await;
            let recipient = peer_lid();
            seed_peer_session(&client, &recipient).await;
            client
                .update_device_list(wacore::store::traits::DeviceListRecord {
                    user: recipient.user.as_str().into(),
                    devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .unwrap();
            let keys =
                DirectCallHost::prepare_keys(client.as_ref(), &recipient.to_non_ad(), &[9; 32])
                    .await
                    .expect("validated primary permits a fresh pre-key call");
            assert_eq!(keys.ring_devices, vec![recipient.clone()]);
            assert_eq!(keys.device_keys.len(), 1);
            assert_eq!(keys.device_keys[0].device_jid, recipient);
            assert_eq!(keys.device_keys[0].enc_type, "pkmsg");
            assert!(!keys.device_keys[0].ciphertext.is_empty());
            assert!(keys.device_identity.is_none());
        }
        let client = make_no_account_client().await;
        let recipient = peer_lid();
        seed_peer_session(&client, &recipient).await;
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: recipient.user.as_str().into(),
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
        assert!(matches!(
            DirectCallHost::prepare_keys(client.as_ref(), &recipient.to_non_ad(), &[9; 32]).await,
            Err(CallError::MissingDeviceIdentity)
        ));
        assert!(
            client.would_emit_pkmsg(&recipient).await.unwrap(),
            "companion preflight must preserve the fresh session"
        );
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_group_epoch_without_adv_publishes_pkmsg_and_preserves_generation() {
        use wacore::send::PrimaryDeviceIdentityPolicy::{AttachWhenAvailable, Omit};
        for policy in [Omit, AttachWhenAvailable] {
            let client = mobile_call_client(policy).await;
            let recipient = peer_lid();
            seed_peer_session(&client, &recipient).await;
            let update = rekey_update(&client, std::slice::from_ref(&recipient));
            let generation = register_group_update(&client, &update);
            let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
            fanout_group_epoch_for_generation(&client, &update, Some(generation))
                .await
                .expect("primary rekey must permit missing ADV")
                .commit(|epoch| {
                    assert_eq!(epoch.len(), 32);
                    Ok(())
                })
                .unwrap();
            let node = tokio::time::timeout(Duration::from_secs(2), waiter)
                .await
                .unwrap()
                .unwrap();
            let node = node.as_node_ref();
            let rekey = node.get_optional_child("enc_rekey").unwrap();
            let enc = rekey.get_optional_child("enc").unwrap();
            assert_eq!(
                enc.attrs().optional_string("type").as_deref(),
                Some("pkmsg")
            );
            assert!(!enc.content_bytes().unwrap().is_empty());
            assert!(rekey.get_optional_child("device-identity").is_none());
            assert_eq!(
                client.call_registry().generation_of(&update.call_id),
                Some(generation)
            );
        }
    }

    #[tokio::test]
    async fn unknown_group_sender_role_terminates_the_committed_generation() {
        let (client, _) = make_sending_client().await;
        for command in [
            crate::store::commands::DeviceCommand::SetId(Some(Jid::pn("15550000001"))),
            crate::store::commands::DeviceCommand::SetLid(Some(Jid::new(
                "111111111111111",
                Server::Lid,
            ))),
        ] {
            client
                .persistence_manager()
                .try_process_command(command)
                .await
                .expect("primary device-zero addresses");
        }
        let snapshot = client.persistence_manager().get_device_snapshot();
        let binding = wacore::store::MobileSessionBinding::new(
            crate::EnvironmentHash::from_bytes([1; 32]),
            snapshot.mobile_identity_hash(),
            wacore::store::StoredMobilePlatform::Android,
            crate::MobileRegistrationContext::from_vec(Vec::new()),
            None,
        )
        .unwrap();
        client
            .persistence_manager()
            .try_process_command(
                crate::store::commands::DeviceCommand::SetMobileSessionBinding(binding),
            )
            .await
            .expect("valid persisted primary marker without a configured session");
        assert_eq!(
            client.sending_identity_role(),
            wacore::send::SenderIdentityRole::Unknown
        );
        let update = rekey_update(&client, &[]);
        register_group_update(&client, &update);
        assert!(matches!(
            fanout_group_epoch(&client, &update).await,
            Err(CallError::MissingDeviceIdentity)
        ));
        assert!(
            client.call_registry().snapshot(&update.call_id).is_none(),
            "a failed role preflight must retire the already-committed rekey generation"
        );
    }

    #[tokio::test]
    async fn missing_group_identity_is_rejected_before_advancing_fresh_sessions() {
        let (client, _sent) = make_sending_client().await;
        client
            .persistence_manager()
            .process_command(crate::store::commands::DeviceCommand::SetAccount(None))
            .await;
        let recipient = peer_lid();
        seed_peer_session(&client, &recipient).await;
        assert!(
            client
                .would_emit_pkmsg(&recipient)
                .await
                .expect("fresh session inspection"),
            "the seeded recipient must require a pre-key message"
        );
        let update = rekey_update(&client, std::slice::from_ref(&recipient));
        register_group_update(&client, &update);

        assert!(matches!(
            fanout_group_epoch(&client, &update).await,
            Err(CallError::MissingDeviceIdentity)
        ));
        assert!(
            client
                .would_emit_pkmsg(&recipient)
                .await
                .expect("session inspection after rejected fanout"),
            "identity preflight must reject before advancing the fresh Signal session"
        );
    }

    #[tokio::test]
    async fn partial_group_rekey_encryption_publishes_every_successful_ciphertext() {
        let (client, sent) = make_sending_client().await;
        let recipients = [
            peer_lid(),
            Jid::new("444444444444444", Server::Lid).with_device(0),
        ];
        let update = rekey_update(&client, &recipients);
        let generation = register_group_update(&client, &update);
        // One of the two recipients has no ciphertext, which is the drop this fixture is about.
        let encrypted = DirectCallKeys {
            device_keys: vec![wacore::stanza::call::OfferDeviceKey {
                device_jid: recipients[0].clone(),
                enc_type: "msg".into(),
                ciphertext: vec![7; 32],
            }],
            ring_devices: recipients.to_vec(),
            device_identity: None,
        };

        assert!(matches!(
            publish_group_epoch_ciphertexts(
                &*client,
                &update,
                Some(generation),
                &recipients,
                &encrypted,
                wacore::send::SenderIdentityRole::Companion,
            )
            .await,
            Err(CallError::Media(
                "group epoch encryption did not cover every recipient"
            ))
        ));
        assert_eq!(
            sent.load(Ordering::SeqCst),
            1,
            "the successfully encrypted recipient must be published before reporting partial coverage"
        );
        client
            .call_registry()
            .remove_if_current(&update.call_id, generation);
    }

    #[tokio::test]
    async fn partial_group_rekey_send_terminates_instead_of_splitting_the_epoch() {
        let (client, sent) = make_sending_client_with_failure_after(Some(1)).await;
        let recipients = [
            peer_lid(),
            Jid::new("444444444444444", Server::Lid).with_device(0),
        ];
        for recipient in &recipients {
            seed_peer_session(&client, recipient).await;
        }
        let update = rekey_update(&client, &recipients);
        register_group_update(&client, &update);

        assert!(fanout_group_epoch(&client, &update).await.is_err());
        assert_eq!(
            sent.load(Ordering::SeqCst),
            2,
            "the second direct rekey send must exercise the partial-fanout path"
        );
        assert!(
            client.call_registry().snapshot(&update.call_id).is_none(),
            "a partial fanout must tear down the local generation"
        );
    }

    #[tokio::test]
    async fn stale_group_rekey_generation_sends_nothing_and_spares_replacement() {
        let (client, sent) = make_sending_client().await;
        let recipient = peer_lid();
        seed_peer_session(&client, &recipient).await;
        let update = rekey_update(&client, &[recipient]);
        let stale_generation = register_group_update(&client, &update);
        let mut replacement = wacore::voip_control::CallSession::new_incoming(
            &update.call_id,
            update.call_creator.clone(),
            update.call_creator.clone(),
        );
        replacement.group = Some(update.clone());
        let replacement_generation = client.call_registry().insert(replacement);

        assert!(matches!(
            fanout_group_epoch_for_generation(&client, &update, Some(stale_generation)).await,
            Err(CallError::CallEndedDuringSetup)
        ));
        assert_eq!(
            sent.load(Ordering::SeqCst),
            0,
            "a superseded generation must publish no stale rekey stanza"
        );
        assert_eq!(
            client.call_registry().generation_of(&update.call_id),
            Some(replacement_generation),
            "stale fanout validation must spare the replacement generation"
        );
    }

    #[tokio::test]
    async fn cancelled_group_rekey_fanout_terminates_the_local_generation() {
        let (client, _) = make_sending_client().await;
        let (transport, entered, _release) = gated_send_transport(1, false);
        install_noise_transport(&client, transport).await;
        let recipients = [
            peer_lid(),
            Jid::new("444444444444444", Server::Lid).with_device(0),
        ];
        for recipient in &recipients {
            seed_peer_session(&client, recipient).await;
        }
        let update = rekey_update(&client, &recipients);
        register_group_update(&client, &update);

        let task = tokio::spawn({
            let client = client.clone();
            let update = update.clone();
            async move { fanout_group_epoch(&client, &update).await }
        });
        tokio::time::timeout(Duration::from_secs(2), entered.recv())
            .await
            .expect("second rekey send must block")
            .expect("send gate");
        task.abort();
        assert!(matches!(task.await, Err(error) if error.is_cancelled()));
        assert!(
            client.call_registry().snapshot(&update.call_id).is_none(),
            "cancelling after one direct send must tear down the local generation"
        );
    }

    #[tokio::test]
    async fn group_rekey_teardown_does_not_hold_the_answer_lane_during_fanout() {
        let (client, _) = make_sending_client().await;
        let update = rekey_update(&client, &[]);
        let generation = register_group_update(&client, &update);
        let host = client.direct_host().expect("host");
        let mut teardown =
            GroupRekeyTeardown::new(Arc::downgrade(&host), &update, Some(generation), true);

        let transition = tokio::time::timeout(
            Duration::from_millis(50),
            client.lock_answer_transition(&update.call_id),
        )
        .await
        .expect("fanout preparation must leave the answer lane available");
        drop(transition);
        teardown.disarm();
        assert!(
            client
                .call_registry()
                .remove_if_current(&update.call_id, generation)
        );
    }

    #[tokio::test]
    async fn group_rekey_teardown_serializes_replacement_until_terminate_is_sent() {
        let (client, _) = make_sending_client().await;
        let (transport, entered, release) = gated_send_transport(0, false);
        install_noise_transport(&client, transport).await;
        let update = rekey_update(&client, &[]);
        let stale_generation = register_group_update(&client, &update);
        let host = client.direct_host().expect("host");
        drop(GroupRekeyTeardown::new(
            Arc::downgrade(&host),
            &update,
            Some(stale_generation),
            true,
        ));

        tokio::time::timeout(Duration::from_secs(2), entered.recv())
            .await
            .expect("terminate transport attempt")
            .expect("send gate");
        assert_eq!(
            client.call_registry().generation_of(&update.call_id),
            None,
            "the failed generation is claimed before its terminal send"
        );

        let mut replacement_session = wacore::voip_control::CallSession::new_incoming(
            &update.call_id,
            update.call_creator.clone(),
            update.call_creator.clone(),
        );
        replacement_session.group = Some(update.clone());
        let mut replacement = Box::pin(RegisteredCall::new(&client, replacement_session));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), replacement.as_mut())
                .await
                .is_err(),
            "a same-call-id replacement must wait while rekey termination is in flight"
        );

        release.send(()).await.expect("release terminate send");
        let replacement = replacement.await;
        assert_ne!(replacement.generation, stale_generation);
        assert_eq!(
            client.call_registry().generation_of(&update.call_id),
            Some(replacement.generation)
        );
    }

    #[tokio::test]
    async fn cancelled_stale_group_rekey_fanout_spares_a_replacement_generation() {
        let (client, _) = make_sending_client().await;
        let (transport, entered, _release) = gated_send_transport(1, false);
        install_noise_transport(&client, transport).await;
        let recipients = [
            peer_lid(),
            Jid::new("444444444444444", Server::Lid).with_device(0),
        ];
        for recipient in &recipients {
            seed_peer_session(&client, recipient).await;
        }
        let update = rekey_update(&client, &recipients);
        register_group_update(&client, &update);

        let task = tokio::spawn({
            let client = client.clone();
            let update = update.clone();
            async move { fanout_group_epoch(&client, &update).await }
        });
        tokio::time::timeout(Duration::from_secs(2), entered.recv())
            .await
            .expect("second rekey send must block")
            .expect("send gate");
        let replacement_generation = {
            let mut replacement = wacore::voip_control::CallSession::new_incoming(
                &update.call_id,
                update.call_creator.clone(),
                update.call_creator.clone(),
            );
            replacement.group = Some(update.clone());
            client.call_registry().insert(replacement)
        };

        task.abort();
        assert!(matches!(task.await, Err(error) if error.is_cancelled()));
        assert_eq!(
            client.call_registry().generation_of(&update.call_id),
            Some(replacement_generation),
            "a stale rekey guard must not reap a same-call-id replacement"
        );
    }

    #[tokio::test]
    async fn encoded_opus_offer_advertises_only_its_selected_profile() {
        let (client, _sent_count) = make_sending_client().await;
        let peer_user = Jid::new("333333333333333", Server::Lid);
        let device = peer_lid();
        seed_peer_session(&client, &device).await;
        let own_lid = client.lid().expect("own lid");
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));

        let handle = place_call(
            &client,
            "00abcdef0123456789abcdef00c0dec0".into(),
            &peer_user,
            &own_lid,
            &own_lid,
            std::slice::from_ref(&device),
            std::slice::from_ref(&device),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("place encoded call");

        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("offer must be sent")
            .expect("waiter");
        let node_ref = node.as_node_ref();
        let offer = &node_ref.children().unwrap()[0];
        let audio = offer
            .children()
            .unwrap()
            .iter()
            .filter(|child| child.tag.as_ref() == "audio")
            .collect::<Vec<_>>();
        assert_eq!(audio.len(), 1);
        assert_eq!(
            audio[0].attrs().optional_string("rate").as_deref(),
            Some("16000")
        );
        assert_eq!(
            client
                .call_registry()
                .snapshot(handle.call_id())
                .and_then(|session| session.audio_format),
            Some(wacore::voip_control::MediaAudioFormat::OPUS_16KHZ_60MS)
        );
    }

    // A stored token must ride on the offer as the leading `<privacy>` child, or a
    // privacy-restricted callee rejects the call (the no-token case is covered above).
    #[tokio::test]
    async fn place_call_attaches_stored_tctoken_as_privacy_node() {
        use wacore::store::traits::TcTokenEntry;

        let (client, _sent_count) = make_sending_client().await;
        let peer_user = Jid::new("333333333333333", Server::Lid);
        let device = peer_lid();
        seed_peer_session(&client, &device).await;

        // Keyed by the callee's account LID user (resolve_tc_token_key for a LID peer).
        client
            .persistence_manager
            .backend()
            .put_tc_token(
                "333333333333333",
                &TcTokenEntry {
                    token: wacore::types::byte_roles::TcToken::from_vec(vec![0xAB, 0xCD, 0xEF]),
                    token_timestamp: wacore::time::now_secs(),
                    sender_timestamp: None,
                },
            )
            .await
            .unwrap();

        let own_lid = client.lid().expect("own lid");
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded::<Vec<i16>>();

        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));

        place_call(
            &client,
            "00abcdef0123456789abcdef01234567".into(),
            &peer_user,
            &own_lid,
            &own_lid,
            std::slice::from_ref(&device),
            std::slice::from_ref(&device),
            pcm_audio(Arc::new(mic_rx), Arc::new(spk_tx)),
            None,
        )
        .await
        .expect("place_call");

        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("offer must be sent")
            .expect("waiter");
        let r = node.as_node_ref();
        let offer = &r.children().unwrap()[0];
        let children = offer.children().unwrap();
        // `<privacy>` is the load-bearing first child of the offer.
        assert_eq!(
            children[0].tag.as_ref(),
            "privacy",
            "the stored tctoken must ride as the leading <privacy> child"
        );
        assert_eq!(
            children[0].content_bytes(),
            Some([0xAB, 0xCD, 0xEF].as_slice())
        );
    }

    // Finding S: a per-device encrypt failure must SKIP that device, not abort the whole offer (which
    // would strand the already-encrypted devices with an advanced chain for a ciphertext they never
    // receive). Two seeded devices and one with no session: the offer still goes out, addressed to the
    // two survivors only (the multi-device <destination><to> shape, since >1 device encrypted).
    #[tokio::test]
    async fn place_call_skips_undecryptable_device_and_offers_the_rest() {
        let (client, sent_count) = make_sending_client().await;
        let peer_user = Jid::new("333333333333333", Server::Lid);
        // Seed sessions for devices 0 and 1; device 2 has no session, so message_encrypt errors for it.
        let good0 = peer_lid();
        let good1 = Jid::new("333333333333333", Server::Lid).with_device(1);
        let bad = Jid::new("333333333333333", Server::Lid).with_device(2);
        seed_peer_session(&client, &good0).await;
        seed_peer_session(&client, &good1).await;

        let own_lid = client.lid().expect("own lid");
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded::<Vec<i16>>();
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));

        let handle = place_call(
            &client,
            "00abcdef0123456789abcdef0123c0de".into(),
            &peer_user,
            &own_lid,
            &own_lid,
            &[good0.clone(), good1.clone(), bad.clone()],
            &[good0.clone(), good1.clone(), bad.clone()],
            pcm_audio(Arc::new(mic_rx), Arc::new(spk_tx)),
            None,
        )
        .await
        .expect("place_call must succeed with surviving devices");

        assert_eq!(handle.call_id(), "00abcdef0123456789abcdef0123c0de");
        assert!(
            sent_count.load(Ordering::SeqCst) >= 1,
            "the offer for the surviving devices must be sent"
        );

        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("offer must be sent")
            .expect("waiter");
        let r = node.as_node_ref();
        let offer = &r.children().unwrap()[0];
        // >1 device encrypted → a <destination> wrapping a <to> per survivor; the failed device is absent.
        let destination = offer
            .get_optional_child("destination")
            .expect("multi-device offer carries a <destination>");
        let addressed: Vec<String> = destination
            .children()
            .unwrap()
            .iter()
            .filter(|c| c.tag.as_ref() == "to")
            .filter_map(|c| c.attrs().optional_string("jid").map(|j| j.into_owned()))
            .collect();
        assert_eq!(
            addressed,
            [good0.to_string(), good1.to_string()],
            "only the devices with a session are addressed; the undecryptable one is skipped"
        );

        // Regression guard for the device gap: the dismiss target set (ring_devices) is the FULL rung
        // set, INCLUDING the undecryptable `bad` device the server still rings -- so a sibling we can't
        // encrypt for is still dismissed on accept (else it rings on and times the call out at ~45s).
        let session = client
            .call_registry()
            .snapshot(handle.call_id())
            .expect("the outgoing call is registered");
        let mut ring: Vec<String> = session.ring_devices.iter().map(|d| d.to_string()).collect();
        ring.sort();
        let mut expected = [good0.to_string(), good1.to_string(), bad.to_string()];
        expected.sort();
        assert_eq!(
            ring, expected,
            "ring_devices must be the full rung set (incl. the undecryptable device), not just the encrypted offer recipients"
        );
    }

    // Finding S: if EVERY device fails to encrypt (none has a session), there is no one to address the
    // offer to, so place_call returns NoDevices and registers/sends nothing.
    #[tokio::test]
    async fn place_call_all_devices_fail_returns_no_devices() {
        let (client, sent_count) = make_sending_client().await;
        let peer_user = Jid::new("333333333333333", Server::Lid);
        // No session seeded for the device, so its encrypt errors and it is skipped.
        let device = peer_lid();
        let own_lid = client.lid().expect("own lid");
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded::<Vec<i16>>();

        let res = place_call(
            &client,
            "00abcdef0123456789abcdef0123ba1d".into(),
            &peer_user,
            &own_lid,
            &own_lid,
            std::slice::from_ref(&device),
            std::slice::from_ref(&device),
            pcm_audio(Arc::new(mic_rx), Arc::new(spk_tx)),
            None,
        )
        .await;
        assert!(
            matches!(res, Err(CallError::NoDevices)),
            "every device failing to encrypt must surface as NoDevices"
        );
        assert_eq!(
            sent_count.load(Ordering::SeqCst),
            0,
            "no offer is sent when no device could be encrypted for"
        );
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "an unsendable offer must not register the call"
        );
        assert!(
            client
                .voip_state()
                .pending_outgoing_calls
                .lock()
                .unwrap()
                .is_empty(),
            "an unsendable offer must not park a pending entry"
        );
    }

    /// Place a dormant outgoing call (offer sent, relay not yet arrived) and return its handle. Shares
    /// the place_call machinery the offer-send test uses; the call lands in pending_outgoing_calls.
    async fn place_dormant_outgoing(client: &Arc<Client>) -> (CallHandle, String) {
        place_dormant_outgoing_with_media(client, encoded_audio(AudioFormat::OPUS_16KHZ_60MS), None)
            .await
    }

    async fn place_dormant_outgoing_with_media(
        client: &Arc<Client>,
        audio: AudioEndpoints,
        video: Option<VideoEndpoints>,
    ) -> (CallHandle, String) {
        let peer_user = Jid::new("333333333333333", Server::Lid);
        let device = peer_lid();
        seed_peer_session(client, &device).await;
        let own_lid = client.lid().expect("own lid");
        let call_id = "00abcdef0123456789abcdef0123beef".to_string();
        let handle = place_call(
            client,
            call_id.clone(),
            &peer_user,
            &own_lid,
            &own_lid,
            std::slice::from_ref(&device),
            std::slice::from_ref(&device),
            audio,
            video,
        )
        .await
        .expect("place_call");
        (handle, call_id)
    }

    // A dormant outgoing call (relay never arrived, no engine task) that is hung up must: drop its
    // pending_outgoing_calls entry (no leak / no resurrection) AND resolve wait_ended() itself, since
    // no media task exists to fire the drop-guard.
    #[tokio::test]
    async fn dormant_outgoing_hangup_drops_pending_and_resolves_wait_ended() {
        let (client, _count) = make_sending_client().await;
        let (handle, call_id) = place_dormant_outgoing(&client).await;
        assert!(
            client
                .voip_state()
                .pending_outgoing_calls
                .lock()
                .unwrap()
                .contains_key(&call_id),
            "the dormant call is parked pending the relay"
        );

        handle.hangup_local().await;

        assert!(
            client
                .voip_state()
                .pending_outgoing_calls
                .lock()
                .unwrap()
                .is_empty(),
            "hangup must drop the dormant pending entry"
        );
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "hangup must deregister the dormant call"
        );
        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect("dormant hangup must resolve wait_ended (no engine task to notify it)");
    }

    // A call still dormant (offer sent, relay not back yet) terminated through the handle must drop its
    // pending entry, so the relay riding a late ack cannot resurrect it.
    #[tokio::test]
    async fn dormant_outgoing_terminate_signals_and_survives_a_late_relay_ack() {
        let (client, _sends) = make_sending_client().await;
        let (handle, call_id) = place_dormant_outgoing(&client).await;

        let outcome = handle.terminate().await;
        assert!(
            outcome.peer_notified(),
            "a dormant call still rings the peer, so it must be told: {outcome:?}"
        );
        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect("dormant terminate must resolve wait_ended (no engine task to notify it)");

        let attached = attach_outgoing_relay(&client, &call_id, &sample_relay())
            .await
            .expect("late relay ack");
        assert!(!attached, "a terminated call must not attach a late relay");
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "the late ack must not re-register the call"
        );
    }

    // A disconnect must tear down dormant outgoing calls: drain pending_outgoing_calls and notify each
    // `ended`, so a parked wait_ended() resolves instead of hanging across the reconnect.
    #[tokio::test]
    async fn disconnect_drains_dormant_outgoing_and_resolves_wait_ended() {
        let (client, _count) = make_sending_client().await;
        let (handle, _call_id) = place_dormant_outgoing(&client).await;

        drain_direct_pending(&*client);

        assert!(
            client
                .voip_state()
                .pending_outgoing_calls
                .lock()
                .unwrap()
                .is_empty(),
            "disconnect must drain dormant outgoing calls"
        );
        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect("disconnect must resolve a dormant call's wait_ended");
    }

    /// A factory whose connect() parks until `gate` is released, so a test can run cleanup mid-connect
    /// and exercise the register-before-connect ordering: the entry exists before connect, cleanup
    /// removes it during the gap, and set_media_task aborts the just-spawned task.
    struct GatedFactory {
        gate: async_channel::Receiver<()>,
        relay_rx: Mutex<Option<async_channel::Receiver<RelayTransportEvent>>>,
        sent: Arc<Mutex<Vec<Bytes>>>,
    }
    #[async_trait]
    impl RelayTransportFactory for GatedFactory {
        async fn connect(
            &self,
        ) -> wacore::voip_control::transport::RelayResult<(
            Arc<dyn RelayTransport>,
            async_channel::Receiver<RelayTransportEvent>,
        )> {
            // Park until the test releases the gate (after it ran cleanup).
            let _ = self.gate.recv().await;
            let rx = self.relay_rx.lock().unwrap().take().expect("connect once");
            Ok((
                Arc::new(MockTransport {
                    sent: self.sent.clone(),
                }),
                rx,
            ))
        }
    }

    // Finding 1: the call is registered BEFORE the relay connect().await. If cleanup_connection_state
    // (abort_all) runs during that connect gap, the drive's ended race fires off the entry removal
    // and production answers the setup with an error rather than a dead handle: the call must not
    // survive as a stale entry, and the end must still be observable.
    #[tokio::test]
    async fn cleanup_during_connect_gap_aborts_the_spawned_task() {
        let client = make_client().await;
        let (_gate_tx, gate_rx) = async_channel::bounded::<()>(1);
        let (_relay_tx, relay_rx) = async_channel::unbounded();
        let factory = GatedFactory {
            gate: gate_rx,
            relay_rx: Mutex::new(Some(relay_rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
        };

        // The bridge registers the entry, then the production open parks inside the gated connect().
        let drive = tokio::spawn({
            let client = client.clone();
            async move {
                spawn_call_via_backend(
                    &client,
                    mk_session(),
                    Arc::new(factory),
                    encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
                    None,
                )
                .await
            }
        });

        // Wait until the entry is registered (proves register-before-connect), then simulate the
        // disconnect that removes it while connect is still parked. Subscribe the session stream
        // first: with the drive done the session drops, and the stream closing is the end signal
        // a handle would have read through wait_ended.
        for _ in 0..100 {
            if client.call_registry().active_count() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            client.call_registry().active_count(),
            1,
            "the call must be registered before the relay connect"
        );
        let generation = poll_generation(&client).await;
        let stream = {
            let session = client
                .call_registry()
                .media_session("CID-FACADE", generation)
                .expect("registered session");
            session.subscribe()
        };
        assert_eq!(client.call_registry().abort_all(), 1, "cleanup removes it");

        // The gate is never released: a passing test proves the dial was aborted (not awaited).
        let res = drive.await.expect("drive task");
        assert!(
            matches!(
                res,
                Err(CallError::Connect(_) | CallError::CallEndedDuringSetup)
            ),
            "cleanup during the connect gap must fail the setup, not hand out a dead handle"
        );

        assert_eq!(
            client.call_registry().active_count(),
            0,
            "the drive must not resurrect a stale entry after cleanup"
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            while stream.recv().await.is_ok() {}
        })
        .await
        .expect("a cleanup in the connect gap must still end the session stream");
    }

    // Finding T: the disconnected refusal inside the backend's open. The entry is registered, then a
    // disconnect clears is_connected while the gated connect is parked. The open refuses
    // is_connected AFTER the insert but BEFORE connect returns -- here the gate is never released, so
    // the connect would block forever; the refusal must instead self-clean (remove the just-registered
    // entry, notify `ended`) and return a Connect error, so the entry can't leak and wait_ended resolves.
    #[tokio::test]
    async fn cleanup_before_connect_self_cleans_via_preconnect_recheck() {
        let client = make_client().await;
        // Gate is never released: if the re-check didn't fire, connect would park forever and the test
        // would time out instead of asserting.
        let (_gate_tx, gate_rx) = async_channel::bounded::<()>(1);
        let (_relay_tx, relay_rx) = async_channel::unbounded();
        let factory = GatedFactory {
            gate: gate_rx,
            relay_rx: Mutex::new(Some(relay_rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
        };

        // Disconnect clears is_connected before the connect path runs.
        client.set_connected_for_test(false);

        let res = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(factory),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await;
        assert!(
            matches!(res, Err(CallError::Connect(_))),
            "the pre-connect re-check must surface a Connect error when is_connected is false"
        );
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "the pre-connect re-check must reap the just-registered entry (no leak)"
        );
    }

    // Codex window: hangup landing while the backend's open is parked in the relay dial -- registry
    // entry present, media task not registered yet, PendingOutgoing already consumed -- must wake
    // wait_ended() promptly and abort the dial, not park until the dial succeeds or times out. The
    // gate is NEVER released, so a passing test proves the dial was aborted (not awaited).
    #[tokio::test]
    async fn hangup_during_connect_window_resolves_wait_ended_and_aborts_dial() {
        let client = make_client().await;
        let (_gate_tx, gate_rx) = async_channel::bounded::<()>(1);
        let (_relay_tx, relay_rx) = async_channel::unbounded();
        let factory = Arc::new(GatedFactory {
            gate: gate_rx,
            relay_rx: Mutex::new(Some(relay_rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
        });

        // Drive the production open in the background; it parks in the gated connect.
        let drive = tokio::spawn({
            let client = client.clone();
            let factory = factory.clone();
            async move {
                spawn_call_via_backend(
                    &client,
                    mk_session(),
                    factory,
                    encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
                    None,
                )
                .await
            }
        });
        // The bridge registers before dialing; resolve the generation for the trigger handle.
        let generation = poll_generation(&client).await;
        let handle = registry_handle(&client, generation);
        // Let the drive reach the gated connect before hanging up.
        tokio::time::sleep(Duration::from_millis(30)).await;

        handle.hangup_local().await;

        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect(
                "hangup in the connect window must wake wait_ended without the dial completing",
            );

        let res = tokio::time::timeout(Duration::from_secs(2), drive)
            .await
            .expect("the drive must return once hangup aborts the dial")
            .expect("drive task");
        assert!(
            matches!(res, Err(CallError::Connect(_))),
            "an aborted dial surfaces a Connect error"
        );
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "hangup must leave no stale registry entry"
        );
    }

    // A disconnect during the connect window must abort the dial and resolve wait_ended(). The
    // task-less registry entry is cleared by abort_all() without touching `ended`, so the dial is
    // raced against the per-connection shutdown signal; without that arm wait_ended() would park
    // until connect() hit its own timeout.
    #[tokio::test]
    async fn disconnect_during_connect_window_resolves_wait_ended_and_aborts_dial() {
        let client = make_client().await;
        let (_gate_tx, gate_rx) = async_channel::bounded::<()>(1);
        let (_relay_tx, relay_rx) = async_channel::unbounded();
        let factory = Arc::new(GatedFactory {
            gate: gate_rx,
            relay_rx: Mutex::new(Some(relay_rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
        });

        // Drive the production open in the background; it parks in the gated connect.
        let drive = tokio::spawn({
            let client = client.clone();
            let factory = factory.clone();
            async move {
                spawn_call_via_backend(
                    &client,
                    mk_session(),
                    factory,
                    encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
                    None,
                )
                .await
            }
        });
        // The bridge registers before dialing; subscribe the session stream before the trigger
        // so its end is observable. The internal registration owns the entry-wired hook now;
        // the architecture's public end-signal is the session stream closing.
        let generation = poll_generation(&client).await;
        let stream = {
            let session = client
                .call_registry()
                .media_session("CID-FACADE", generation)
                .expect("registered session");
            session.subscribe()
        };
        // Let the drive park in the gated connect.
        tokio::time::sleep(Duration::from_millis(30)).await;

        // A disconnect clears the task-less registry entry, whose on_terminal hook wakes the
        // drive's ended race.
        client.call_registry().abort_all();

        let res = tokio::time::timeout(Duration::from_secs(2), drive)
            .await
            .expect("the drive must return once the disconnect aborts the dial")
            .expect("drive task");
        assert!(
            matches!(res, Err(CallError::Connect(_))),
            "an aborted dial surfaces a Connect error"
        );
        // With the drive done the session drops, closing the public stream: that close is the
        // ended signal, and it must arrive without the dial completing.
        tokio::time::timeout(Duration::from_secs(2), async {
            while stream.recv().await.is_ok() {}
        })
        .await
        .expect("a disconnect in the connect window must end the session stream");
    }

    // A peer <terminate>/<reject> during the connect window removes the task-less registry entry via
    // terminate_call; its on_terminal hook must wake `ended` (no pending entry to drain, no media task
    // to abort), aborting the dial instead of parking wait_ended() until the connect timeout.
    #[tokio::test]
    async fn peer_terminate_during_connect_window_resolves_wait_ended_and_aborts_dial() {
        let client = make_client().await;
        let (_gate_tx, gate_rx) = async_channel::bounded::<()>(1);
        let (_relay_tx, relay_rx) = async_channel::unbounded();
        let factory = Arc::new(GatedFactory {
            gate: gate_rx,
            relay_rx: Mutex::new(Some(relay_rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
        });

        // Drive the production open in the background; it parks in the gated connect.
        let drive = tokio::spawn({
            let client = client.clone();
            let factory = factory.clone();
            async move {
                spawn_call_via_backend(
                    &client,
                    mk_session(),
                    factory,
                    encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
                    None,
                )
                .await
            }
        });
        // The bridge registers before dialing; subscribe the session stream before the trigger
        // so its end is observable. The internal registration owns the entry-wired hook now;
        // the architecture's public end-signal is the session stream closing.
        let generation = poll_generation(&client).await;
        let stream = {
            let session = client
                .call_registry()
                .media_session("CID-FACADE", generation)
                .expect("registered session");
            session.subscribe()
        };
        tokio::time::sleep(Duration::from_millis(30)).await;

        // The peer terminal-stanza path (no pending entry; entry has no media task yet).
        terminate_call(&client, "CID-FACADE");

        let res = tokio::time::timeout(Duration::from_secs(2), drive)
            .await
            .expect("the drive must return once the terminate aborts the dial")
            .expect("drive task");
        assert!(matches!(res, Err(CallError::Connect(_))));
        assert_eq!(client.call_registry().active_count(), 0);
        // With the drive done the session drops, closing the public stream: that close is the
        // ended signal, and it must arrive without the dial completing.
        tokio::time::timeout(Duration::from_secs(2), async {
            while stream.recv().await.is_ok() {}
        })
        .await
        .expect("a peer terminate in the connect window must end the session stream");
    }

    // A pending-outgoing call with no matching call-id leaves attach_outgoing_relay a no-op (returns
    // false), so an unrelated <call> doesn't spuriously spawn an engine.
    #[tokio::test]
    async fn attach_outgoing_relay_ignores_unknown_call_id() {
        let client = make_client().await;
        let attached = attach_outgoing_relay(&client, "NOT-PENDING", &sample_relay())
            .await
            .expect("attach must not error on an unknown call-id");
        assert!(!attached, "no pending call → no attach");
    }

    /// A factory whose connect() always fails, to exercise the backend open's connect-error cleanup.
    struct FailingFactory;
    #[async_trait]
    impl RelayTransportFactory for FailingFactory {
        async fn connect(
            &self,
        ) -> wacore::voip_control::transport::RelayResult<(
            Arc<dyn RelayTransport>,
            async_channel::Receiver<RelayTransportEvent>,
        )> {
            Err(
                wacore::voip_control::transport::RelayTransportError::adapter(
                    std::io::Error::other("relay handshake timeout"),
                ),
            )
        }
    }

    // Finding G: a relay connect() failure must reap the (already-registered) call and wake any
    // wait_ended() waiter. The bridge inserts the registry entry before connect, so without cleanup
    // the call would leak in the registry and an outgoing handle's wait_ended() would hang. Driven
    // here via the incoming bridge path (registry-insert before connect); the outgoing path shares
    // the same backend open.
    #[tokio::test]
    async fn connect_failure_reaps_registry_and_resolves_wait_ended() {
        let client = make_client().await;

        // CallHandle has no Debug, so match on the Result rather than expect_err.
        let res = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(FailingFactory),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await;
        assert!(
            matches!(res, Err(CallError::Connect(_))),
            "a connect failure must surface as a Connect error"
        );
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "a connect failure must not leak the registry entry"
        );
    }

    #[tokio::test]
    async fn answered_call_connect_failure_terminates_the_peer() {
        let (client, sent_count) = make_sending_client().await;
        let mut registration = RegisteredCall::new(&client, mk_session()).await;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        teardown.arm();

        let result = spawn_answered_via_backend(
            &client,
            &mut registration,
            teardown,
            Arc::new(FailingFactory),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await;

        assert!(matches!(result, Err(CallError::Connect(_))));
        assert_eq!(
            sent_count.load(Ordering::SeqCst),
            1,
            "a post-accept relay failure must send one terminate stanza"
        );
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "the failed answer must not leak its registered generation"
        );
    }

    #[tokio::test]
    async fn failed_group_offer_startup_terminates_the_call_scope() {
        let (client, _sent_count) = make_sending_client().await;
        let call_id = "GROUP-OFFER-FAILED";
        let creator = Jid::new("111111111111111", Server::Lid);
        let mut session = wacore::voip_control::CallSession::new_outgoing(
            call_id,
            Jid::new(call_id, Server::Call),
            creator,
        );
        let _ = session.transition_to(CallPhase::Calling);
        let mut registration = RegisteredCall::new(&client, session).await;
        let terminate_waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        drop(GroupOfferTeardown::new(
            &client.direct_host().expect("host"),
            &mut registration,
        ));

        let terminate = tokio::time::timeout(Duration::from_secs(2), terminate_waiter)
            .await
            .expect("group startup failure must send terminate")
            .expect("terminate waiter");
        let node = terminate.as_node_ref();
        assert_eq!(
            node.attrs().optional_jid("to"),
            Some(Jid::new(call_id, Server::Call))
        );
        let action = &node.children().expect("terminate action")[0];
        assert_eq!(action.tag.as_ref(), "terminate");
        assert_eq!(
            action.attrs().optional_string("call-id").as_deref(),
            Some(call_id)
        );
    }

    #[tokio::test]
    async fn group_offer_teardown_serializes_reoffer_until_terminate_is_sent() {
        let client = make_client().await;
        let (transport, entered_rx, release_tx) = gated_send_transport(0, false);
        install_noise_transport(&client, transport).await;
        let mut registration = RegisteredCall::new(&client, mk_session()).await;
        let stale_generation = registration.generation;
        drop(GroupOfferTeardown::new(
            &client.direct_host().expect("host"),
            &mut registration,
        ));

        tokio::time::timeout(Duration::from_secs(2), entered_rx.recv())
            .await
            .expect("terminate transport attempt")
            .expect("send gate");
        assert_eq!(
            client.call_registry().generation_of("CID-FACADE"),
            None,
            "the failed generation is claimed before its terminal send"
        );

        let mut replacement = Box::pin(RegisteredCall::new(&client, mk_session()));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), replacement.as_mut())
                .await
                .is_err(),
            "a same-call-id re-offer must wait while group termination is in flight"
        );
        release_tx.send(()).await.expect("release terminate send");
        let replacement = replacement.await;
        assert_ne!(replacement.generation, stale_generation);
        assert_eq!(
            client.call_registry().generation_of("CID-FACADE"),
            Some(replacement.generation)
        );
    }

    async fn start_waiting_room_call_link(
        call_id: &'static str,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        tokio::task::JoinHandle<Result<CallHandle, CallError>>,
        Jid,
        Jid,
        u64,
    ) {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let own_lid = Jid::new("111111111111111", Server::Lid).with_device(1);
        client
            .persistence_manager()
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;
        let creator = Jid::new("333333333333333", Server::Lid);
        let join_sent = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        let start_client = client.clone();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (speaker_tx, _speaker_rx) = async_channel::unbounded::<Vec<i16>>();
        let start = tokio::spawn(async move {
            start_client
                .voip()
                .call_link("TEST-CALL-LINK", CallLinkMedia::Audio)
                .audio(mic_rx, speaker_tx)
                .start()
                .await
        });
        let request = join_sent.await.expect("call-link join request");
        let request_id = request
            .as_node_ref()
            .attrs()
            .optional_string("id")
            .expect("request id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &request_id,
            &wacore_binary::builder::NodeBuilder::new("ack")
                .attr("class", "call")
                .attr("type", "link_join")
                .attr("id", request_id.as_str())
                .children([wacore_binary::builder::NodeBuilder::new("waiting_room")
                    .attr("call-id", call_id)
                    .attr("call-creator", creator.clone())
                    .attr("link-token", "TEST-CALL-LINK")
                    .attr("media", "audio")
                    .attr("enabled", "1")
                    .attr("is_admin", "0")
                    .attr("transaction-id", "1")
                    .build()])
                .build(),
        )
        .await;

        let generation = loop {
            if let Some(generation) = client.call_registry().generation_of(call_id) {
                break generation;
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(
            client.call_registry().phase_if_current(call_id, generation),
            Some(CallPhase::WaitingRoom)
        );
        (client, transport, start, own_lid, creator, generation)
    }

    #[tokio::test]
    async fn cancelling_call_link_in_waiting_room_sends_no_terminate() {
        let (client, transport, start, _own_lid, _creator, _generation) =
            start_waiting_room_call_link("WAITING-CANCELLATION").await;

        start.abort();
        match start.await {
            Err(error) => assert!(error.is_cancelled()),
            Ok(_) => panic!("call-link start must cancel"),
        }
        for _ in 0..20 {
            if client
                .call_registry()
                .generation_of("WAITING-CANCELLATION")
                .is_none()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            client.call_registry().generation_of("WAITING-CANCELLATION"),
            None,
            "cancellation must reap the exact waiting-room generation"
        );
        for index in 0..transport.sent_count() {
            let node = crate::test_utils::decode_sent_iq(&transport, index).await;
            let node = node.get();
            let sent_terminate = node.tag == "call"
                && node.children().is_some_and(|children| {
                    children.iter().any(|child| {
                        child.tag == "terminate"
                            && child.attrs().optional_string("call-id").as_deref()
                                == Some("WAITING-CANCELLATION")
                    })
                });
            assert!(
                !sent_terminate,
                "leaving a waiting room is local and must not terminate a call scope"
            );
        }
    }

    #[tokio::test]
    async fn cancelling_call_link_after_relayless_admission_terminates_the_call_scope() {
        let call_id = "RELAYLESS-ADMISSION";
        let (client, _transport, start, own_lid, creator, generation) =
            start_waiting_room_call_link(call_id).await;
        let mut participant =
            GroupCallParticipant::new(own_lid.to_non_ad(), vec![GroupCallDevice::new(own_lid)]);
        participant.state = Some("connected".to_string());
        assert_eq!(
            client.call_registry().apply_group_update(
                GroupCallUpdate::builder()
                    .call_id(call_id.to_string())
                    .call_creator(creator.clone())
                    .transaction_id(2)
                    .media("audio".to_string())
                    .connected_limit(32)
                    .joinable(true)
                    .av_upgradable(true)
                    .rekey_requested(false)
                    .participants(vec![participant])
                    .build(),
            ),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            while client.call_registry().phase_if_current(call_id, generation)
                != Some(CallPhase::Connecting)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the admitted snapshot must drive the call into Connecting");

        let terminate_sent = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        start.abort();
        match start.await {
            Err(error) => assert!(error.is_cancelled()),
            Ok(_) => panic!("call-link start must be cancelled"),
        }
        let terminate = tokio::time::timeout(Duration::from_secs(2), terminate_sent)
            .await
            .expect("admitted cancellation must send terminate")
            .expect("terminate stanza");
        let terminate_ref = terminate.as_node_ref();
        let action = &terminate_ref.children().expect("terminate action")[0];
        assert_eq!(action.tag.as_ref(), "terminate");
        assert_eq!(
            action.attrs().optional_string("call-id").as_deref(),
            Some(call_id)
        );
        assert_eq!(client.call_registry().generation_of(call_id), None);
    }

    #[tokio::test(start_paused = true)]
    async fn relayless_call_link_admission_times_out_and_terminates() {
        let call_id = "RELAYLESS-TIMEOUT";
        let (client, _transport, start, own_lid, creator, generation) =
            start_waiting_room_call_link(call_id).await;
        // Someone else is connected, so the relay is due; alone, the join waits for others.
        let mut participant =
            GroupCallParticipant::new(own_lid.to_non_ad(), vec![GroupCallDevice::new(own_lid)]);
        participant.state = Some("connected".to_string());
        let mut other = GroupCallParticipant::new(
            creator.clone(),
            vec![GroupCallDevice::new(creator.with_device(1))],
        );
        other.state = Some("connected".to_string());
        assert_eq!(
            client.call_registry().apply_group_update(
                GroupCallUpdate::builder()
                    .call_id(call_id.to_string())
                    .call_creator(creator)
                    .transaction_id(2)
                    .media("audio".to_string())
                    .connected_limit(32)
                    .joinable(true)
                    .av_upgradable(true)
                    .rekey_requested(false)
                    .participants(vec![participant, other])
                    .build(),
            ),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        assert_eq!(
            client.call_registry().phase_if_current(call_id, generation),
            Some(CallPhase::Connecting)
        );
        let terminate_sent = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        let deadline =
            tokio::time::Instant::now() + OFFER_ACK_RELAY_TIMEOUT + OFFER_ACK_RELAY_TIMEOUT;
        while !start.is_finished() && tokio::time::Instant::now() < deadline {
            tokio::time::advance(Duration::from_millis(100)).await;
            tokio::task::yield_now().await;
        }
        assert!(
            start.is_finished(),
            "the bounded relay setup timeout must complete the call-link task"
        );

        let result = start.await.expect("call-link setup task");
        assert!(matches!(result, Err(CallError::ResponseTimeout)));
        let terminate = terminate_sent.await.expect("timeout terminate stanza");
        let terminate = terminate.as_node_ref();
        let action = &terminate.children().expect("terminate action")[0];
        assert_eq!(action.tag.as_ref(), "terminate");
        assert_eq!(
            action.attrs().optional_string("call-id").as_deref(),
            Some(call_id)
        );
        assert_eq!(client.call_registry().generation_of(call_id), None);
    }

    #[tokio::test]
    async fn cancelling_group_offer_during_send_terminates_the_call_scope() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        struct CancelAwareTransport {
            attempts: AtomicUsize,
            first_started: async_channel::Sender<()>,
            first_release: async_channel::Receiver<()>,
            cleanup_sent: async_channel::Sender<()>,
        }

        #[async_trait]
        impl crate::transport::Transport for CancelAwareTransport {
            async fn send(&self, _data: Bytes) -> Result<(), crate::transport::TransportError> {
                if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = self.first_started.try_send(());
                    self.first_release
                        .recv()
                        .await
                        .map_err(|_| anyhow::anyhow!("offer release closed"))?;
                    return Ok(());
                }
                let _ = self.cleanup_sent.try_send(());
                Ok(())
            }

            async fn disconnect(&self) {}
        }

        let client = make_client().await;
        client
            .persistence_manager()
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                Jid::new("111111111111111", Server::Lid).with_device(1),
            )))
            .await;
        let targets = [
            Jid::new("222222222222222", Server::Lid),
            Jid::new("333333333333333", Server::Lid),
        ];
        for target in &targets {
            client
                .update_device_list(DeviceListRecord {
                    user: target.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .expect("seed target device");
        }
        let (first_tx, first_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let (cleanup_tx, cleanup_rx) = async_channel::bounded(1);
        install_noise_transport(
            &client,
            Arc::new(CancelAwareTransport {
                attempts: AtomicUsize::new(0),
                first_started: first_tx,
                first_release: release_rx,
                cleanup_sent: cleanup_tx,
            }),
        )
        .await;

        let start_client = client.clone();
        let start_targets = targets.clone();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (speaker_tx, _speaker_rx) = async_channel::unbounded::<Vec<i16>>();
        let start = tokio::spawn(async move {
            start_client
                .voip()
                .group_call(&start_targets)
                .audio(mic_rx, speaker_tx)
                .start()
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), first_rx.recv())
            .await
            .expect("group offer send must start")
            .expect("offer observer");
        start.abort();
        match start.await {
            Err(error) => assert!(error.is_cancelled()),
            Ok(_) => panic!("start must be cancelled"),
        }
        release_tx.send(()).await.expect("release ambiguous send");
        tokio::time::timeout(Duration::from_secs(2), cleanup_rx.recv())
            .await
            .expect("cancellation must schedule a terminate send")
            .expect("terminate observer");
    }

    #[tokio::test]
    async fn outgoing_group_offer_registers_before_its_ack_can_be_overtaken() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let own_lid = Jid::new("111111111111111", Server::Lid).with_device(1);
        client
            .persistence_manager()
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;
        let targets = [
            Jid::new("222222222222222", Server::Lid),
            Jid::new("333333333333333", Server::Lid),
        ];
        for target in &targets {
            client
                .update_device_list(DeviceListRecord {
                    user: target.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .expect("seed target device");
        }

        let sent = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        let start_client = client.clone();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (speaker_tx, _speaker_rx) = async_channel::unbounded::<Vec<i16>>();
        let start = tokio::spawn(async move {
            start_client
                .voip()
                .group_call(&targets)
                .audio(mic_rx, speaker_tx)
                .start()
                .await
        });
        let offer = sent.await.expect("initial group offer");
        let offer_ref = offer.as_node_ref();
        let action = &offer_ref.children().expect("offer action")[0];
        let call_id = action
            .attrs()
            .optional_string("call-id")
            .expect("call id")
            .into_owned();
        let generation = client
            .call_registry()
            .generation_of(&call_id)
            .expect("group call must be registered before awaiting its ACK");
        assert!(
            client.call_registry().is_group_call(&call_id),
            "the pre-ACK generation must already reject direct-call teardown semantics"
        );
        let overtaking = GroupCallUpdate::builder()
            .call_id(call_id.clone())
            .call_creator(own_lid)
            .transaction_id(2)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        assert_eq!(
            client
                .call_registry()
                .apply_group_update_if_current(overtaking, generation,),
            wacore::voip_control::group::GroupStateApply::Applied,
            "a group update that overtakes the ACK must be retained"
        );

        start.abort();
        match start.await {
            Err(error) => assert!(error.is_cancelled()),
            Ok(_) => panic!("start should be cancelled"),
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while client.call_registry().generation_of(&call_id).is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancellation must reap the pre-ACK registration");
    }

    #[tokio::test]
    async fn registered_outgoing_group_retains_roster_before_media_attach() {
        use wacore::voip::{GroupControl, GroupStateApply};

        let client = make_client().await;
        let call_id = "OUTGOING-GROUP-SETUP";
        let creator = Jid::new("111111111111111", Server::Lid);
        let update = |transaction_id| {
            GroupCallUpdate::builder()
                .call_id(call_id.to_string())
                .call_creator(creator.clone())
                .transaction_id(transaction_id)
                .media("audio".to_string())
                .connected_limit(32)
                .joinable(true)
                .av_upgradable(true)
                .rekey_requested(false)
                .participants(Vec::new())
                .build()
        };
        let mut session = wacore::voip_control::CallSession::new_outgoing(
            call_id,
            Jid::new(call_id, Server::Call),
            creator.clone(),
        );
        let _ = session.transition_to(CallPhase::Calling);
        let registration = RegisteredCall::new(&client, session).await;

        assert_eq!(
            client.call_registry().apply_group_update(update(2)),
            GroupStateApply::Applied,
            "an update arriving during epoch fan-out must find the early registration"
        );
        assert_eq!(
            client
                .call_registry()
                .apply_group_update_if_current(update(1), registration.generation),
            GroupStateApply::Stale,
            "the older ACK snapshot must not replace an overtaking group update"
        );
        let (tx, rx) = async_channel::bounded(4);
        client.call_registry().set_group_control_sender(
            call_id,
            registration.generation,
            Some(4),
            tx,
        );
        match rx.try_recv().expect("latest roster reaches attached media") {
            GroupControl::Update(update) => assert_eq!(update.transaction_id, 2),
            _ => panic!("expected the retained roster"),
        }
    }

    #[tokio::test]
    async fn call_link_media_attachment_preserves_registered_generation_and_epoch() {
        use wacore::voip::{GroupControl, GroupStateApply};

        let client = make_client().await;
        let call_id = "CALL-LINK-ATTACH";
        let creator = Jid::new("111111111111111", Server::Lid);
        let update = GroupCallUpdate::builder()
            .call_id(call_id.to_string())
            .call_creator(creator.clone())
            .transaction_id(7)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(true)
            .participants(Vec::new())
            .build();
        let mut session = wacore::voip_control::CallSession::new_outgoing(
            call_id,
            Jid::new(call_id, Server::Call),
            creator,
        );
        session.group = Some(update);
        let registry = client.call_registry();
        let generation = registry
            .insert_call_link_checked(session)
            .expect("valid call-link session");
        assert_eq!(
            registry.apply_waiting_room(
                wacore::types::group_call::WaitingRoom::builder()
                    .call_id(call_id.to_string())
                    .call_creator(Jid::new("111111111111111", Server::Lid))
                    .link_token("TEST-CALL-LINK".to_string())
                    .media(CallLinkMedia::Audio)
                    .enabled(false)
                    .is_admin(true)
                    .transaction_id(7)
                    .users(Vec::new())
                    .build(),
            ),
            GroupStateApply::Applied
        );
        assert!(registry.send_group_epoch_if_current(call_id, generation, 7, vec![7; 32]));

        let mut registration =
            RegisteredCall::from_existing(&client, call_id, generation).expect("existing call");
        assert_eq!(
            registry.generation_of(call_id),
            Some(generation),
            "media attachment must not replace the admitted call-link generation"
        );
        assert!(
            registry
                .group_state_if_current(call_id, generation)
                .and_then(|state| state.waiting_room().cloned())
                .is_some_and(|room| room.is_admin),
            "the retained waiting-room/admin snapshot must survive media attachment"
        );

        let (tx, rx) = async_channel::bounded(4);
        registry.set_group_control_sender(call_id, generation, Some(4), tx);
        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Transition { update, epoch })
                if update.transaction_id == 7 && epoch.transaction_id == 7
        ));
        assert!(rx.try_recv().is_err());
        registration.disarm();
        registry.remove_if_current(call_id, generation);
    }

    #[tokio::test]
    async fn answered_call_supersession_does_not_terminate_replacement() {
        let (client, sent_count) = make_sending_client().await;
        let mut registration = RegisteredCall::new(&client, mk_session()).await;
        let stale_generation = registration.generation;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        teardown.arm();
        let (_gate_tx, gate_rx) = async_channel::bounded::<()>(1);
        let (_relay_tx, relay_rx) = async_channel::unbounded();
        let factory = GatedFactory {
            gate: gate_rx,
            relay_rx: Mutex::new(Some(relay_rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
        };

        let spawn = spawn_answered_via_backend(
            &client,
            &mut registration,
            teardown,
            Arc::new(factory),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        );
        let replace = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            RegisteredCall::new(&client, mk_session()).await
        };
        let (result, replacement) = tokio::join!(spawn, replace);

        assert!(matches!(result, Err(CallError::Connect(_))));
        assert_ne!(replacement.generation, stale_generation);
        assert_eq!(
            client.call_registry().generation_of("CID-FACADE"),
            Some(replacement.generation),
            "the replacement generation must remain registered"
        );
        assert_eq!(
            sent_count.load(Ordering::SeqCst),
            0,
            "supersession must not send a terminate for the replacement call"
        );
    }

    #[tokio::test]
    async fn answer_teardown_serializes_reoffer_until_terminate_is_sent() {
        let client = make_client().await;
        let (transport, entered_rx, release_tx) = gated_send_transport(0, false);
        install_noise_transport(&client, transport).await;
        let registration = RegisteredCall::new(&client, mk_session()).await;
        let stale_generation = registration.generation;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        teardown.arm();

        let terminate = teardown.terminate(client.as_ref());
        let replace = async {
            entered_rx
                .recv()
                .await
                .expect("terminate transport attempt");
            assert_eq!(
                client.call_registry().generation_of("CID-FACADE"),
                None,
                "the failed generation is claimed before its terminal send"
            );

            let mut replacement = Box::pin(RegisteredCall::new(&client, mk_session()));
            assert!(
                tokio::time::timeout(Duration::from_millis(20), replacement.as_mut())
                    .await
                    .is_err(),
                "a same-call-id re-offer must wait while terminate is in flight"
            );
            assert_eq!(
                client.call_registry().generation_of("CID-FACADE"),
                None,
                "the replacement must not enter the registry before terminate is written"
            );

            release_tx.send(()).await.expect("release terminate send");
            replacement.await
        };

        let ((), replacement) = tokio::join!(terminate, replace);
        assert_ne!(replacement.generation, stale_generation);
        assert_eq!(
            client.call_registry().generation_of("CID-FACADE"),
            Some(replacement.generation),
            "the replacement may register only after the stale terminal send completes"
        );
    }

    #[tokio::test]
    async fn cancelling_answered_call_startup_terminates_the_peer() {
        let (client, _sent_count) = make_sending_client().await;
        let mut registration = RegisteredCall::new(&client, mk_session()).await;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        teardown.arm();
        let (_gate_tx, gate_rx) = async_channel::bounded::<()>(1);
        let (_relay_tx, relay_rx) = async_channel::unbounded();
        let factory = GatedFactory {
            gate: gate_rx,
            relay_rx: Mutex::new(Some(relay_rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
        };

        let terminate_waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));

        let result = tokio::time::timeout(
            Duration::from_millis(20),
            spawn_answered_via_backend(
                &client,
                &mut registration,
                teardown,
                Arc::new(factory),
                encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
                None,
            ),
        )
        .await;
        assert!(result.is_err(), "relay startup must still be pending");

        let terminate = tokio::time::timeout(Duration::from_secs(2), terminate_waiter)
            .await
            .expect("cancelled startup must send terminate")
            .expect("terminate waiter");
        assert_eq!(
            terminate
                .as_node_ref()
                .children()
                .expect("terminate action")[0]
                .tag
                .as_ref(),
            "terminate"
        );
        assert_eq!(client.call_registry().active_count(), 0);
    }

    /// A sending client with NO noise socket set, so send_node fails (get_noise_socket errors). The
    /// signal encrypt path is independent of the noise socket, so place_call still builds the offer and
    /// only the send fails, exercising the send-failure cleanup.
    async fn make_failing_send_client() -> Arc<Client> {
        let backend = create_test_backend().await;
        let pm = PersistenceManager::new(backend).await.expect("pm");
        pm.process_command(crate::store::commands::DeviceCommand::SetLid(Some(
            Jid::new("111111111111111", Server::Lid),
        )))
        .await;
        pm.process_command(crate::store::commands::DeviceCommand::SetAccount(Some({
            let mut proto = wa::ADVSignedDeviceIdentity::default();
            proto.details = Some(vec![0u8; 32]);
            proto.account_signature_key = Some(vec![0u8; 32]);
            proto.account_signature = Some(vec![0u8; 64]);
            proto.device_signature = Some(vec![0u8; 64]);
            proto
        })))
        .await;
        let transport = Arc::new(crate::transport::mock::MockTransportFactory::new());
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(Arc::new(pm))
            .with_transport_factory_arc(transport)
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();
        // Intentionally leave noise_socket unset so send_node errors.
        client.set_connected_for_test(true);
        client
    }

    // Finding H: place_call registers the outgoing call and parks the pending entry BEFORE send_node,
    // so a fast server answer's relay can be attached even while the send is in flight. If the send then
    // fails, the registration must be undone: the pending entry dropped, the registry generation reaped,
    // and (since a pending entry existed) wait_ended() woken. The call must not leak.
    #[tokio::test]
    async fn place_call_send_failure_cleans_up_registration() {
        let client = make_failing_send_client().await;
        let peer_user = Jid::new("333333333333333", Server::Lid);
        let device = peer_lid();
        seed_peer_session(&client, &device).await;
        let own_lid = client.lid().expect("own lid");
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded::<Vec<i16>>();
        let call_id = "00abcdef0123456789abcdef0123dead".to_string();

        // CallHandle has no Debug, so match on the Result rather than expect_err. The error must come
        // from the send (Send), not the offer build (Setup/Media).
        let res = place_call(
            &client,
            call_id.clone(),
            &peer_user,
            &own_lid,
            &own_lid,
            std::slice::from_ref(&device),
            std::slice::from_ref(&device),
            pcm_audio(Arc::new(mic_rx), Arc::new(spk_tx)),
            None,
        )
        .await;
        assert!(
            matches!(res, Err(CallError::Send(_))),
            "a send failure must surface as a Send error"
        );
        assert!(
            client
                .voip_state()
                .pending_outgoing_calls
                .lock()
                .unwrap()
                .is_empty(),
            "a send failure must drop the parked pending entry"
        );
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "a send failure must reap the registry generation"
        );
    }

    #[tokio::test]
    async fn local_only_builder_cancellation_during_preaccept_reaps_synchronously() {
        let (client, _) = make_sending_client().await;
        let (entered_tx, entered) = async_channel::bounded(1);
        let (_release, release) = async_channel::bounded(1);
        let transport = Arc::new(GatedSendTransport {
            gate_attempt: 0,
            fail_gated_send: false,
            attempts: AtomicUsize::new(0),
            entered: entered_tx,
            release,
        });
        install_noise_transport(&client, transport.clone()).await;
        let (mic_tx, mic_rx) = async_channel::bounded::<Vec<i16>>(1);
        let (speaker_tx, _speaker_rx) = async_channel::bounded::<Vec<i16>>(1);
        let start_client = client.clone();
        let start = tokio::spawn(async move {
            let incoming = incoming_offer(false).with_peer_device_for_test(None);
            start_client
                .voip()
                .accept(&incoming)
                .local_only_on_cancel()
                .audio(mic_rx, speaker_tx)
                .start()
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), entered.recv())
            .await
            .unwrap()
            .unwrap();
        let registry = client.call_registry();
        let generation = registry.generation_of("CALL-ANSWER-SIGNALING").unwrap();
        let media = registry
            .media_session("CALL-ANSWER-SIGNALING", generation)
            .unwrap();
        let events = media.subscribe();
        start.abort();
        assert!(start.await.err().expect("cancelled startup").is_cancelled());
        assert_eq!(registry.active_count(), 0);
        assert!(mic_tx.is_closed());
        assert_eq!(
            events.try_recv(),
            Ok(CallEvent::MediaSetupFailed(CANCELLED_START_REASON.into()))
        );
        // A detached terminate would perform a second transport write after cancellation.
        tokio::task::yield_now().await;
        assert_eq!(transport.attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancelling_direct_offer_send_reaps_pending_waiter_and_reports_uncertainty() {
        let (client, _sends) = make_sending_client().await;
        let (transport, entered, _release) = gated_send_transport(0, false);
        install_noise_transport(&client, transport).await;
        let peer = Jid::new("333333333333333", Server::Lid);
        let device = peer_lid();
        seed_peer_session(&client, &device).await;
        let own_lid = client.lid().expect("own lid");
        let (mic_tx, mic_rx) = async_channel::bounded::<Vec<i16>>(4);
        let (speaker_tx, _speaker_rx) = async_channel::bounded::<Vec<i16>>(8);
        let call_id = "00abcdef0123456789abcdef0123cafe".to_string();
        let starting_client = client.clone();
        let starting_id = call_id.clone();
        let start = tokio::spawn(async move {
            place_call(
                &starting_client,
                starting_id,
                &peer,
                &own_lid,
                &own_lid,
                std::slice::from_ref(&device),
                std::slice::from_ref(&device),
                pcm_audio(Arc::new(mic_rx), Arc::new(speaker_tx)),
                None,
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(2), entered.recv())
            .await
            .expect("offer send gate")
            .expect("observer");
        let generation = client
            .call_registry()
            .generation_of(&call_id)
            .expect("registered before offer await");
        let media = client
            .call_registry()
            .media_session(&call_id, generation)
            .expect("reserved media");
        let events = media.subscribe();
        let waiter_count = client.response_waiters_guard().len();
        assert!(waiter_count > 0);
        start.abort();
        assert!(start.await.err().expect("cancelled startup").is_cancelled());
        assert_eq!(client.call_registry().generation_of(&call_id), None);
        assert!(
            client
                .voip_state()
                .pending_outgoing_calls
                .lock()
                .unwrap()
                .is_empty()
        );
        assert_eq!(client.response_waiters_guard().len(), waiter_count - 1);
        assert!(
            mic_tx.is_closed(),
            "startup drop releases the audio endpoints synchronously"
        );
        assert_eq!(
            events.try_recv(),
            Ok(CallEvent::MediaSetupFailed(CANCELLED_START_REASON.into()))
        );
    }

    #[tokio::test]
    async fn cancelling_owned_direct_answer_startup_is_local_only_and_reports_uncertainty() {
        let (client, sends) = make_sending_client().await;
        let (ready_tx, ready_rx) = async_channel::bounded(1);
        let starting_client = client.clone();
        let start = tokio::spawn(async move {
            let incoming = incoming_offer(false);
            let mut registration = register_answer(&starting_client, &incoming).await;
            let mut teardown = AnswerTeardown::new(&starting_client, &registration);
            teardown.local_only_on_cancel = true;
            registration.disarm();
            let media = registration
                .registry
                .media_session(&registration.call_id, registration.generation)
                .expect("reserved media");
            let events = media.subscribe();
            let (_, accept) = build_answer_signaling(
                &incoming,
                AudioFormat::MLOW_16KHZ_60MS,
                wacore::types::call::CallMedia::Audio,
                wacore::types::call::AnswerScope::Direct,
                "CANCEL-PREACCEPT",
                "CANCEL-ACCEPT",
            )
            .expect("answer signaling");
            send_answer_node(
                starting_client.as_ref(),
                &registration,
                &mut teardown,
                accept,
            )
            .await
            .expect("accept committed");
            ready_tx.send(events).await.expect("observer");
            // These guards are owned inside the cancelled future, matching actual Accept.start.
            std::future::pending::<()>().await;
            teardown.disarm();
            registration.disarm();
        });
        let events = tokio::time::timeout(Duration::from_secs(2), ready_rx.recv())
            .await
            .expect("accepted startup")
            .expect("observer");
        assert_eq!(
            sends.load(Ordering::SeqCst),
            1,
            "only the accepted answer was sent"
        );
        start.abort();
        assert!(matches!(start.await, Err(error) if error.is_cancelled()));
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "local teardown finishes before the cancelled task returns"
        );
        assert_eq!(
            events.try_recv(),
            Ok(CallEvent::MediaSetupFailed(CANCELLED_START_REASON.into()))
        );
        tokio::task::yield_now().await;
        assert_eq!(
            sends.load(Ordering::SeqCst),
            1,
            "cancellation must not enqueue detached wire cleanup"
        );
    }

    #[tokio::test]
    async fn cancelled_start_guard_does_not_touch_a_replacement_generation() {
        let (client, sends) = make_sending_client().await;
        let registration = RegisteredCall::new(&client, mk_session()).await;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        teardown.local_only_on_cancel = true;
        teardown.arm();
        let replacement = client.call_registry().insert(mk_session());
        let events = client
            .call_registry()
            .media_session("CID-FACADE", replacement)
            .expect("replacement media")
            .subscribe();
        drop(teardown);
        drop(registration);
        assert_eq!(
            client.call_registry().generation_of("CID-FACADE"),
            Some(replacement)
        );
        assert!(
            events.try_recv().is_err(),
            "a stale cancellation cannot publish failure into the replacement"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0);
    }

    // Finding I: attach_outgoing_relay removes the pending entry FIRST, then builds the engine. If that
    // build fails (here: a relay with an out-of-range warp_mi_tag_len makes CallEngine::new error), the
    // generation must still be reaped and `ended` notified, else the handed-out handle's wait_ended()
    // hangs forever with no pending entry left for a later hangup to drain.
    #[tokio::test]
    async fn attach_outgoing_relay_setup_error_reaps_and_resolves_wait_ended() {
        let (client, _count) = make_sending_client().await;
        let (handle, call_id) = place_dormant_outgoing(&client).await;
        assert_eq!(client.call_registry().active_count(), 1);

        // A relay whose warp_mi_tag_len is out of the 1..=20 range drives MediaPipeline::new (via
        // CallEngine::new) to None, so attach_outgoing_relay errors in the setup window.
        let mut relay = sample_relay();
        relay.warp_mi_tag_len = Some(99);
        let res = attach_outgoing_relay(&client, &call_id, &relay).await;
        assert!(
            matches!(res, Err(CallError::Setup(_))),
            "an out-of-range warp_mi_tag_len must surface as a Setup error"
        );
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "a setup error in attach_outgoing_relay must reap the registry generation"
        );
        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect("a setup error must resolve the handle's wait_ended, not hang it");
    }

    /// A refusing transport provider reaches the handle, not only the log.
    ///
    /// The regression this pins is subtle and was live: publishing the reason from
    /// `fail_pending_outgoing_host` looks right and cannot work, because `attach_outgoing_relay`
    /// takes the pending entry out of the map on its way in -- so by the time the relay waiter
    /// tries, the `ev_tx` it needs has already been dropped with the entry. The event has to be
    /// sent from inside `attach_outgoing_relay`, which is the last place that still holds it.
    ///
    /// It matters most on the path this whole feature exists for: a browser with no
    /// `RTCPeerConnection` refuses here on *every* outgoing call, and without the event a caller
    /// cannot tell that from the peer hanging up.
    #[tokio::test]
    async fn a_refused_transport_provider_reaches_the_handle() {
        struct Refuses;
        #[async_trait]
        impl wacore::voip_control::transport::RelayTransportProvider for Refuses {
            async fn factory(
                &self,
                _relay: &wacore::voip_control::transport::RelayEndpointParams,
            ) -> wacore::voip_control::transport::RelayResult<Arc<dyn RelayTransportFactory>>
            {
                Err(
                    wacore::voip_control::transport::RelayTransportError::adapter(
                        std::io::Error::other("this browser has no WebRTC"),
                    ),
                )
            }
        }

        let (client, _count) = make_sending_client().await;
        let (handle, call_id) = place_dormant_outgoing(&client).await;
        client.set_relay_transport_provider(Arc::new(Refuses));

        let res = attach_outgoing_relay(&client, &call_id, &sample_relay()).await;
        assert!(
            matches!(res, Err(CallError::Setup(_))),
            "a refusing provider must surface as a Setup error, got {res:?}"
        );

        let mut events = handle.take_events().expect("first acquisition");
        let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("the reason must reach the handle rather than only the log")
            .expect("the event stream must carry it before it closes");
        match event {
            CallEvent::MediaSetupFailed(reason) => {
                assert!(
                    reason.contains("this browser has no WebRTC"),
                    "the provider's own reason has to survive to the caller, got: {reason}"
                );
                assert!(
                    !reason.contains("call setup failed: media session setup failed"),
                    "the reason must not stack error types inside each other, got: {reason}"
                );
            }
            other => panic!("expected MediaSetupFailed, got {other:?}"),
        }

        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect("and the call must still end rather than hang");
    }

    // Finding M: if hangup() races the relay ack -- removing the registry entry while
    // attach_outgoing_relay already holds the pending entry it just removed -- the generation-mismatch
    // branch must notify `ended`, else the handle's wait_ended() hangs (hangup found no pending to
    // notify).
    #[tokio::test]
    async fn attach_outgoing_relay_superseded_resolves_wait_ended() {
        let (client, _count) = make_sending_client().await;
        let (handle, call_id) = place_dormant_outgoing(&client).await;
        assert_eq!(client.call_registry().active_count(), 1);

        // Simulate a hangup landing between attach's pending-remove and its generation check: the
        // registry entry is gone but the pending entry is still present for attach to consume.
        client.call_registry().remove(&call_id);
        let res = attach_outgoing_relay(&client, &call_id, &sample_relay()).await;
        assert!(
            matches!(res, Ok(true)),
            "a superseded attach returns Ok(true)"
        );
        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect("a superseded attach must resolve the handle's wait_ended, not hang it");
    }

    // Finding J: the relay-waiter, on the timeout / closed-channel (no-ack) paths, must remove the
    // ack-waiter it registered in response_waiters, else send_keepalive suppresses pings for the life of
    // the connection. Drive it via the closed-channel branch (drop the sender) and assert the offer's
    // stanza-id waiter is gone.
    #[tokio::test]
    async fn relay_waiter_no_ack_removes_response_waiter() {
        // make_client's builder already sets self_weak, so spawn_outgoing_relay_waiter can upgrade
        // an owned Arc<Client>.
        let client = make_client().await;

        let offer_stanza_id = "OFFER-STANZA-J".to_string();
        let (ack_rx, ack_generation) = client.try_register_ack_waiter(&offer_stanza_id).unwrap();
        let ack_guard = crate::request::ResponseWaiterGuard::new(
            client.response_waiters.clone(),
            offer_stanza_id.clone(),
            ack_generation,
        );
        // Close the original receiver without replacing its map entry. A replacement belongs to
        // another request and must survive this cleanup (covered by ResponseWaiterGuard's tests).
        let mut ack_rx = ack_rx;
        ack_rx.close();

        // No matching pending entry: the task's attach is a harmless no-op, but the response_waiters
        // cleanup must still run.
        spawn_outgoing_relay_waiter(
            &client,
            "00absent00absent00absent00absent".into(),
            0,
            ack_guard,
            ack_rx,
            None,
        );

        // The spawned task drops the now-dangling waiter on the no-ack path.
        for _ in 0..200 {
            if !client
                .response_waiters_guard()
                .contains_key(&offer_stanza_id)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            !client
                .response_waiters_guard()
                .contains_key(&offer_stanza_id),
            "a no-ack relay-waiter must drop its response_waiters entry so keepalive isn't suppressed"
        );
    }

    /// A sending client with an own LID but NO ADV account, so an outgoing pkmsg offer has no
    /// <device-identity> to attach. Mirrors make_sending_client minus the SetAccount.
    async fn make_no_account_client() -> Arc<Client> {
        let backend = create_test_backend().await;
        let pm = PersistenceManager::new(backend).await.expect("pm");
        pm.process_command(crate::store::commands::DeviceCommand::SetLid(Some(
            Jid::new("111111111111111", Server::Lid),
        )))
        .await;
        let transport = Arc::new(crate::transport::mock::MockTransportFactory::new());
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(Arc::new(pm))
            .with_transport_factory_arc(transport)
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();
        client.set_connected_for_test(true);
        client
    }

    // Finding K: a fresh session yields a pkmsg <enc>; if we hold no ADV account the peer can't validate
    // the pre-key message, so place_call must refuse BEFORE any registration/send (mirroring the
    // peer-send path). No registry/pending entry may leak and nothing is sent.
    #[tokio::test]
    async fn place_call_pkmsg_without_account_refuses() {
        let client = make_no_account_client().await;
        let peer_user = Jid::new("333333333333333", Server::Lid);
        let device = peer_lid();
        seed_peer_session(&client, &device).await;
        let own_lid = client.lid().expect("own lid");
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded::<Vec<i16>>();
        let call_id = "00abcdef0123456789abcdef0123feed".to_string();

        let res = place_call(
            &client,
            call_id.clone(),
            &peer_user,
            &own_lid,
            &own_lid,
            std::slice::from_ref(&device),
            std::slice::from_ref(&device),
            pcm_audio(Arc::new(mic_rx), Arc::new(spk_tx)),
            None,
        )
        .await;
        assert!(
            matches!(res, Err(CallError::MissingDeviceIdentity)),
            "a pkmsg offer with no ADV account must refuse before send"
        );
        assert_eq!(
            client.call_registry().active_count(),
            0,
            "a refused offer must not register the call"
        );
        assert!(
            client
                .voip_state()
                .pending_outgoing_calls
                .lock()
                .unwrap()
                .is_empty(),
            "a refused offer must not park a pending entry"
        );
    }

    // Finding P: media keys derive from the peer's LID, so a PN callee whose LID we can't resolve must
    // be rejected rather than deriving non-matching keys from the PN string. On a cache miss the facade
    // now attempts an active usync resolve first; here the test client is not running, so the usync
    // fails fast (Setup) instead of returning a no-LID (Media). Either way the call is rejected and no
    // key is derived off the raw PN.
    #[tokio::test]
    async fn call_pn_callee_without_known_lid_is_rejected() {
        let (client, _count) = make_sending_client().await;
        let pn_peer = Jid::new("559900000000", Server::Pn);
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded::<Vec<i16>>();
        let res = client
            .voip()
            .call(&pn_peer)
            .audio(mic_rx, spk_tx)
            .start()
            .await;
        assert!(
            matches!(res, Err(CallError::Media(_) | CallError::Setup(_))),
            "a PN callee with no resolvable LID must be rejected, not keyed off the raw PN"
        );
    }

    // Item 2: the outgoing-offer device pre-filter, exercised as pure helpers (the async would_pkmsg
    // I/O is split out). Hosted (Cloud-API) companions are dropped; with no ADV account only the
    // plain-msg devices survive and an all-pkmsg set yields MissingDeviceIdentity.
    #[test]
    fn drop_hosted_devices_removes_cloud_api_companions() {
        let regular0 = Jid::new("333333333333333", Server::Lid);
        let hosted_dev99 = Jid::new("333333333333333", Server::Lid).with_device(99);
        let hosted_server = Jid::new("444444444444444", Server::Hosted);

        let kept = drop_hosted_devices(vec![regular0.clone(), hosted_dev99, hosted_server]);
        assert_eq!(
            kept,
            vec![regular0],
            "device 99 and @hosted companions must be dropped, the regular device kept"
        );
    }

    #[test]
    fn keep_non_pkmsg_devices_filters_and_errors() {
        let d0 = Jid::new("333333333333333", Server::Lid);
        let d1 = Jid::new("333333333333333", Server::Lid).with_device(1);

        // Mixed: the msg device is kept, the pkmsg device dropped (no identity to attach).
        let kept = keep_non_pkmsg_devices(vec![d0.clone(), d1.clone()], &[false, true])
            .expect("a non-pkmsg device survives");
        assert_eq!(kept, vec![d0.clone()]);

        // Every device would be pkmsg: nothing to offer without a <device-identity>.
        let err = keep_non_pkmsg_devices(vec![d0, d1], &[true, true]);
        assert!(matches!(err, Err(CallError::MissingDeviceIdentity)));
    }

    #[test]
    fn outgoing_offer_capability_matches_audio_profile() {
        assert_eq!(
            offer_capability(
                wacore::types::call::CallMedia::Audio,
                AudioFormat::MLOW_16KHZ_60MS
            ),
            CAPABILITY_OFFER
        );
        assert_eq!(
            offer_capability(
                wacore::types::call::CallMedia::Video,
                AudioFormat::MLOW_16KHZ_60MS
            ),
            CAPABILITY_VIDEO_OFFER
        );
        assert_eq!(
            offer_capability(
                wacore::types::call::CallMedia::Audio,
                AudioFormat::OPUS_16KHZ_60MS
            ),
            CAPABILITY_STANDARD_OPUS_OFFER
        );
        assert_eq!(
            offer_capability(
                wacore::types::call::CallMedia::Video,
                AudioFormat::OPUS_16KHZ_60MS
            ),
            CAPABILITY_STANDARD_OPUS_VIDEO_OFFER
        );
    }

    /// A live handle over a mock relay + a sending client, for the video handshake tests. The
    /// returned relay sender is a keepalive: dropping it disconnects the relay and ends the call.
    /// Encoded audio keeps these control tests independent of the optional PCM codec.
    async fn sending_handle() -> (
        Arc<Client>,
        Arc<AtomicUsize>,
        CallHandle,
        async_channel::Sender<RelayTransportEvent>,
    ) {
        let (client, sent_count) = make_sending_client().await;
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let factory = MockFactory {
            sent: Arc::new(Mutex::new(Vec::new())),
            relay_rx: Mutex::new(Some(relay_rx)),
            connects: Arc::new(AtomicUsize::new(0)),
        };

        let handle = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(factory),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("spawn_call");
        (client, sent_count, handle, relay_tx)
    }

    fn video_endpoints() -> (
        async_channel::Receiver<Vec<u8>>,
        async_channel::Sender<VideoFrame>,
    ) {
        let (_vin_tx, vin_rx) = async_channel::unbounded::<Vec<u8>>();
        let (vout_tx, _vout_rx) = async_channel::unbounded::<VideoFrame>();
        // Keep the unused halves alive long enough for the test by leaking them into the channels'
        // refcounts via clone-on-return (the closed-channel behavior is covered elsewhere).
        std::mem::forget(_vin_tx);
        std::mem::forget(_vout_rx);
        (vin_rx, vout_tx)
    }

    async fn peer_upgrade_request(handle: &CallHandle) -> VideoUpgradeToken {
        let transition_lock = handle
            .client_registry
            .video_transition_lock(&handle.call_id, handle.generation)
            .expect("active call");
        let _guard = transition_lock.lock().await;
        match handle.client_registry.apply_peer_video_state(
            &handle.call_id,
            handle.generation,
            VideoState::UpgradeRequestV2,
        ) {
            wacore::voip::PeerVideoTransition::UpgradeRequested(token) => token,
            transition => panic!("unexpected transition: {transition:?}"),
        }
    }

    struct TimedVideoSource {
        frames: async_channel::Receiver<Vec<u8>>,
        timestamp_stride: u32,
    }

    struct TimedCaptureSource {
        frames: async_channel::Receiver<TimedVideoFrame>,
    }

    impl VideoSource for TimedCaptureSource {
        fn frames(&self) -> async_channel::Receiver<Vec<u8>> {
            async_channel::bounded(1).1
        }

        fn timed_frames(&self) -> Option<async_channel::Receiver<TimedVideoFrame>> {
            Some(self.frames.clone())
        }
    }

    impl VideoSource for TimedVideoSource {
        fn frames(&self) -> async_channel::Receiver<Vec<u8>> {
            self.frames.clone()
        }

        fn rtp_timestamp_stride(&self) -> u32 {
            self.timestamp_stride
        }
    }

    struct DropTrackedVideoSource {
        frames: async_channel::Receiver<Vec<u8>>,
        drops: Arc<AtomicUsize>,
    }

    struct ChannelVideoSink {
        playout: async_channel::Sender<VideoFrame>,
    }

    impl VideoSink for ChannelVideoSink {
        fn playout(&self) -> async_channel::Sender<VideoFrame> {
            self.playout.clone()
        }
    }

    impl VideoSource for DropTrackedVideoSource {
        fn frames(&self) -> async_channel::Receiver<Vec<u8>> {
            self.frames.clone()
        }
    }

    impl Drop for DropTrackedVideoSource {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The action child of a sent `<call>` node.
    fn call_action_of(node: &wacore_binary::Node) -> wacore_binary::Node {
        node.as_node_ref().children().unwrap()[0].to_owned()
    }

    /// The rotation rides the stanza that announces a direction, so one set
    /// before video starts is announced by the stanza that starts it rather than
    /// waiting for the app to rotate again.
    #[tokio::test]
    async fn orientation_set_before_video_rides_the_upgrade_request() {
        let (client, _sent, handle, _relay_keepalive) = sending_handle().await;
        handle
            .set_video_orientation(3)
            .await
            .expect("no direction yet, so nothing to announce");

        let (vsrc, vsink) = video_endpoints();
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle.start_video(vsrc, vsink).await.expect("start_video");
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("upgrade request must be sent")
            .expect("waiter");
        let action = call_action_of(&node);
        assert_eq!(
            action
                .as_node_ref()
                .attrs()
                .optional_string("device_orientation")
                .as_deref(),
            Some("3"),
            "the stanza that starts video must carry the rotation already set"
        );
        handle.hangup_local().await;
    }

    /// A rotation while video is running is announced on its own, as a `state=1`
    /// that re-states the direction — which is how the peer's own rotations
    /// arrive, and a no-op there beyond the new orientation.
    #[tokio::test]
    async fn rotating_mid_call_announces_the_new_orientation() {
        let (client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        handle.start_video(vsrc, vsink).await.expect("start_video");
        client.call_registry().apply_peer_video_state(
            "CID-FACADE",
            handle.generation,
            VideoState::UpgradeAccept,
        );
        // Answered: a call still ringing has no entry on the peer's side to
        // apply a `<video>` against, and deliberately sends none.
        assert!(client.call_registry().transition_if_current(
            "CID-FACADE",
            handle.generation,
            CallPhase::Connecting
        ));

        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle.set_video_orientation(1).await.expect("rotate");
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("a rotation with video running must reach the peer")
            .expect("waiter");
        let action = call_action_of(&node);
        let ar = action.as_node_ref();
        assert_eq!(ar.tag, "video");
        assert_eq!(ar.attrs().optional_string("state").as_deref(), Some("1"));
        assert_eq!(
            ar.attrs().optional_string("device_orientation").as_deref(),
            Some("1")
        );
        handle.hangup_local().await;
    }

    /// Every mutating method on `CallHandle` refuses a handle a replacement has
    /// superseded, and a rotation is no exception: it would otherwise write the
    /// live call's orientation from a handle that no longer owns it.
    #[tokio::test]
    async fn a_stale_handle_cannot_rotate_the_replacement() {
        let client = make_client().await;
        let spawn = |_client: &Client| {
            let (_relay_tx, relay_rx) = async_channel::unbounded();
            MockFactory {
                sent: Arc::new(Mutex::new(Vec::new())),
                relay_rx: Mutex::new(Some(relay_rx)),
                connects: Arc::new(AtomicUsize::new(0)),
            }
        };

        let f1 = spawn(&client);
        let stale = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(f1),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("first spawn_call");
        let f2 = spawn(&client);
        let live = spawn_call_via_backend(
            &client,
            mk_session(),
            Arc::new(f2),
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            None,
        )
        .await
        .expect("replacement spawn_call");

        stale
            .set_video_orientation(3)
            .await
            .expect_err("a superseded handle must not rotate the call");
        assert_eq!(
            client
                .call_registry()
                .local_video_orientation(&stale.call_id, live.generation),
            Some(0),
            "the live call keeps the rotation it had"
        );
        live.hangup_local().await;
    }

    /// A camera does not un-rotate because a negotiation restarted. Six paths
    /// rebuild `VideoNegotiation` — a group downgrade among them — and a rotation
    /// stored before one of them has to still be there for the `<video>` that
    /// starts video again.
    #[tokio::test]
    async fn a_rotation_survives_a_video_negotiation_rebuild() {
        let (client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        handle.start_video(vsrc, vsink).await.expect("start_video");
        handle.set_video_orientation(3).await.expect("rotate");
        handle.stop_video().await.expect("stop_video");

        assert_eq!(
            client
                .call_registry()
                .local_video_orientation("CID-FACADE", handle.generation),
            Some(3),
            "the device is still rotated, whatever the negotiation did"
        );

        let (vsrc, vsink) = video_endpoints();
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle.start_video(vsrc, vsink).await.expect("restart");
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("restart must be sent")
            .expect("waiter");
        assert_eq!(
            call_action_of(&node)
                .as_node_ref()
                .attrs()
                .optional_string("device_orientation")
                .as_deref(),
            Some("3"),
            "restarting video must announce the rotation still in force"
        );
        handle.hangup_local().await;
    }

    /// A video-from-start offer leaves `self_state` Enabled while the peer is
    /// still ringing, so the direction check alone would send a `<video>` the
    /// peer has no call entry to apply — dropped, and never resent, because such
    /// a caller sends no further video stanza of its own. The value waits for
    /// the answer instead.
    #[tokio::test]
    async fn a_ringing_call_stores_the_rotation_without_announcing_it() {
        let (client, sent, handle, _relay_keepalive) = sending_handle().await;
        // What a video-from-start offer leaves behind: the direction is already
        // Enabled, from the offer, while the call is still ringing. The direction
        // check alone would take that for a call that can be told about a
        // rotation.
        assert!(client.call_registry().set_media(
            "CID-FACADE",
            handle.generation,
            wacore::types::call::CallMedia::Video,
        ));
        assert_eq!(
            client
                .call_registry()
                .video_states("CID-FACADE", handle.generation)
                .map(|(self_state, _)| self_state),
            Some(VideoState::Enabled)
        );
        assert_eq!(
            client
                .call_registry()
                .phase_if_current("CID-FACADE", handle.generation),
            Some(CallPhase::Ringing),
            "and still ringing, which is the case under test"
        );

        let before = sent.load(Ordering::SeqCst);
        handle.set_video_orientation(2).await.expect("store it");
        assert_eq!(
            sent.load(Ordering::SeqCst),
            before,
            "a ringing call has nobody to announce to"
        );
        assert_eq!(
            client
                .call_registry()
                .local_video_orientation("CID-FACADE", handle.generation),
            Some(2),
            "and the rotation is kept for the answer"
        );
        handle.hangup_local().await;
    }

    /// One validated value announces each signaling spelling, including the
    /// turn back to upright. The `u8` entry point keeps its range refusal;
    /// this entry point cannot be refused for range, because
    /// [`VideoOrientation::from_signaling`] already turned it away.
    #[tokio::test]
    async fn validated_orientation_value_announces_each_signaling_spelling() {
        let (client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        handle.start_video(vsrc, vsink).await.expect("start_video");
        client.call_registry().apply_peer_video_state(
            "CID-FACADE",
            handle.generation,
            VideoState::UpgradeAccept,
        );
        assert!(client.call_registry().transition_if_current(
            "CID-FACADE",
            handle.generation,
            CallPhase::Connecting
        ));
        for signaling in [1u8, 3, 2, 0] {
            let orientation =
                VideoOrientation::from_signaling(signaling).expect("quarter turns in range");
            assert_eq!(orientation.signaling(), signaling);
            let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
            handle
                .set_video_orientation_value(orientation)
                .await
                .expect("rotate");
            let node = tokio::time::timeout(Duration::from_secs(2), waiter)
                .await
                .expect("announcement must be sent")
                .expect("waiter");
            let expected = signaling.to_string();
            assert_eq!(
                call_action_of(&node)
                    .as_node_ref()
                    .attrs()
                    .optional_string("device_orientation")
                    .as_deref(),
                Some(expected.as_str()),
                "signaling {signaling} reaches the wire verbatim"
            );
            assert_eq!(
                client
                    .call_registry()
                    .local_video_orientation("CID-FACADE", handle.generation),
                Some(signaling)
            );
        }
        handle.hangup_local().await;
    }

    /// Out of range is refused rather than folded in: `4` is a caller counting
    /// something other than quarter turns, and answering it with `0` would leave
    /// the call upright and wrong. The stored value must survive the attempt.
    #[tokio::test]
    async fn an_out_of_range_orientation_is_refused_and_does_not_replace_the_stored_one() {
        let (client, _sent, handle, _relay_keepalive) = sending_handle().await;
        handle.set_video_orientation(2).await.expect("in range");

        for rejected in [4u8, 255] {
            handle
                .set_video_orientation(rejected)
                .await
                .expect_err("out of range must not be accepted");
        }
        assert_eq!(
            client
                .call_registry()
                .local_video_orientation("CID-FACADE", handle.generation),
            Some(2),
            "a rejected value must not have replaced the one in force"
        );
        handle.hangup_local().await;
    }

    /// Stopping leaves no direction for a rotation to describe, so the stanza
    /// omits the attribute rather than asserting `0`, which is a real rotation.
    #[tokio::test]
    async fn stopping_video_announces_no_orientation() {
        let (client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        handle.start_video(vsrc, vsink).await.expect("start_video");
        handle.set_video_orientation(3).await.expect("rotate");

        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle.stop_video().await.expect("stop_video");
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("stop must be sent")
            .expect("waiter");
        let action = call_action_of(&node);
        let ar = action.as_node_ref();
        assert_eq!(ar.attrs().optional_string("state").as_deref(), Some("6"));
        assert_eq!(
            ar.attrs().optional_string("device_orientation"),
            None,
            "a stopped direction has no rotation to announce"
        );
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn start_video_sends_upgrade_request_with_marker() {
        let (client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle.start_video(vsrc, vsink).await.expect("start_video");
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("upgrade request must be sent")
            .expect("waiter");
        let r = node.as_node_ref();
        assert!(
            r.attrs()
                .optional_string("id")
                .is_some_and(|id| !id.is_empty()),
            "the <call> wrapper needs an id so the peer's typed video ack correlates"
        );
        let action = call_action_of(&node);
        let ar = action.as_node_ref();
        assert_eq!(ar.tag, "video");
        assert_eq!(ar.attrs().optional_string("state").as_deref(), Some("11"));
        assert_eq!(ar.attrs().optional_string("dec").as_deref(), Some("H264"));
        assert_eq!(
            ar.attrs().optional_string("device_orientation").as_deref(),
            Some("0")
        );
        assert_eq!(
            ar.attrs().optional_string("voip_settings").as_deref(),
            Some("video"),
            "the upgrade request must carry the marker attr"
        );
        assert!(
            client
                .call_registry()
                .snapshot("CID-FACADE")
                .expect("session")
                .is_video(),
            "start_video must mark the session as video"
        );
        handle.hangup_local().await;
    }

    // Re-request path: identical stanza shape under a fresh epoch.
    #[tokio::test]
    async fn re_request_video_upgrade_resends_request_shape_on_live_video() {
        let (client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        handle.start_video(vsrc, vsink).await.expect("start_video");
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle
            .re_request_video_upgrade()
            .await
            .expect("re-request on live video");
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("re-request must be sent")
            .expect("waiter");
        let r = node.as_node_ref();
        assert!(
            r.attrs()
                .optional_string("id")
                .is_some_and(|id| !id.is_empty()),
            "the <call> wrapper needs an id so the peer's typed video ack correlates"
        );
        let action = call_action_of(&node);
        let ar = action.as_node_ref();
        assert_eq!(ar.tag, "video");
        assert_eq!(ar.attrs().optional_string("state").as_deref(), Some("11"));
        assert_eq!(ar.attrs().optional_string("dec").as_deref(), Some("H264"));
        assert_eq!(
            ar.attrs().optional_string("device_orientation").as_deref(),
            Some("0")
        );
        assert_eq!(
            ar.attrs().optional_string("voip_settings").as_deref(),
            Some("video"),
            "the re-request must carry the marker attr like the initial request"
        );
        handle.hangup_local().await;
    }

    // Audio-only calls stay on the begin path: with no video state there is
    // nothing to re-request.
    #[tokio::test]
    async fn re_request_video_upgrade_refuses_audio_only_call() {
        let (_client, _sent, handle, _relay_keepalive) = sending_handle().await;
        assert!(
            handle.re_request_video_upgrade().await.is_err(),
            "audio-only call must refuse the re-request"
        );
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn start_video_rejects_zero_timestamp_stride() {
        let (_client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let (frames, sink) = video_endpoints();
        let source = TimedVideoSource {
            frames,
            timestamp_stride: 0,
        };

        assert!(matches!(
            handle.start_video(source, sink).await,
            Err(CallError::Media(
                "video RTP timestamp stride must be non-zero"
            ))
        ));
        assert!(
            handle.video.sink_slot.lock().unwrap().is_none(),
            "invalid timing must not attach endpoints"
        );
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn start_video_rejects_audio_group_before_attaching() {
        let (client, sent_count, handle, _relay_keepalive) = sending_handle().await;
        let update = GroupCallUpdate::builder()
            .call_id("CID-FACADE".to_string())
            .call_creator(caller())
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        assert_eq!(
            client.call_registry().apply_group_update(update),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        let sent_before = sent_count.load(Ordering::SeqCst);
        let (source, sink) = video_endpoints();

        assert!(matches!(
            handle.start_video(source, sink).await,
            Err(CallError::Media(
                "group media mode does not allow a video upgrade"
            ))
        ));
        assert_eq!(
            sent_count.load(Ordering::SeqCst),
            sent_before,
            "an ineligible group call must not send video signaling"
        );
        assert!(
            handle.video.sink_slot.lock().unwrap().is_none(),
            "an ineligible group call must not attach video endpoints"
        );
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn group_downgrade_serializes_with_video_setup() {
        let (client, sent_count, handle, _relay_keepalive) = sending_handle().await;
        let update = GroupCallUpdate::builder()
            .call_id("CID-FACADE".to_string())
            .call_creator(caller())
            .transaction_id(1)
            .media("video".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        assert_eq!(
            client.call_registry().apply_group_update(update.clone()),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        let group_transition_lock = client
            .call_registry()
            .group_transition_lock("CID-FACADE", handle.generation)
            .expect("current group transition");
        let group_transition_guard = group_transition_lock.lock().await;
        let sent_before = sent_count.load(Ordering::SeqCst);
        let video_handle = handle.clone();
        let (source, sink) = video_endpoints();
        let upgrade = tokio::spawn(async move { video_handle.start_video(source, sink).await });
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        assert!(
            handle.video.sink_slot.lock().unwrap().is_none(),
            "video setup must wait behind an authoritative group transition"
        );
        assert_eq!(sent_count.load(Ordering::SeqCst), sent_before);

        let mut downgrade = update;
        downgrade.transaction_id = 2;
        downgrade.media = "audio".to_string();
        assert_eq!(
            client.call_registry().apply_group_update(downgrade),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        drop(group_transition_guard);

        assert!(matches!(
            upgrade.await.expect("video task"),
            Err(CallError::Media(
                "group media mode does not allow a video upgrade"
            ))
        ));
        assert_eq!(
            sent_count.load(Ordering::SeqCst),
            sent_before,
            "the overtaken upgrade must not send video signaling"
        );
        assert!(
            handle.video.sink_slot.lock().unwrap().is_none(),
            "the overtaken upgrade must not attach video endpoints"
        );
        handle.hangup_local().await;
    }

    /// A group call whose roster already says video, as after another participant
    /// turned a camera on.
    fn apply_group_media(client: &Client, transaction_id: u32, media: &str) {
        let update = GroupCallUpdate::builder()
            .call_id("CID-FACADE".to_string())
            .call_creator(caller())
            .transaction_id(transaction_id)
            .media(media.to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build();
        assert_eq!(
            client.call_registry().apply_group_update(update),
            wacore::voip_control::group::GroupStateApply::Applied
        );
    }

    /// Start video from a source that counts its drops, and return the `<call>` node sent.
    async fn start_tracked_video(
        client: &Client,
        handle: &CallHandle,
        drops: &Arc<AtomicUsize>,
    ) -> wacore_binary::Node {
        let (frames_tx, frames) = async_channel::unbounded();
        std::mem::forget(frames_tx);
        let source = DropTrackedVideoSource {
            frames,
            drops: drops.clone(),
        };
        let (_, sink) = video_endpoints();
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle.start_video(source, sink).await.expect("start_video");
        let node = waiter.await.expect("video stanza");
        Arc::unwrap_or_clone(node)
    }

    /// Run the clock past the 1:1 upgrade timeout and let whatever it woke finish.
    async fn pass_video_upgrade_timeout() {
        tokio::time::pause();
        tokio::task::yield_now().await;
        tokio::time::advance(VIDEO_UPGRADE_TIMEOUT + Duration::from_secs(1)).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        tokio::time::resume();
    }

    fn assert_bare_group_enabled(node: &wacore_binary::Node) {
        assert_eq!(
            node.as_node_ref().attrs().optional_string("to").as_deref(),
            Some("CID-FACADE@call")
        );
        let action = call_action_of(node);
        let ar = action.as_node_ref();
        assert_eq!(ar.tag, "video");
        assert_eq!(ar.attrs().optional_string("state").as_deref(), Some("1"));
        assert_eq!(ar.attrs().optional_string("dec").as_deref(), Some("H264"));
        assert_eq!(ar.attrs().optional_string("voip_settings"), None);
    }

    // A participant's `<video>` never reaches the negotiation, so no accept can
    // answer a handshake here: opening one only arms a timeout that always fires.
    #[tokio::test]
    async fn start_video_in_a_video_group_opens_no_upgrade_handshake() {
        let (client, sends, handle, _relay_keepalive) = sending_handle().await;
        apply_group_media(&client, 1, "video");
        let drops = Arc::new(AtomicUsize::new(0));

        let node = start_tracked_video(&client, &handle, &drops).await;
        let sent = sends.load(Ordering::SeqCst);
        pass_video_upgrade_timeout().await;

        assert_eq!(drops.load(Ordering::SeqCst), 0, "the source must survive");
        assert!(handle.video.sink_slot.lock().unwrap().is_some());
        assert_eq!(sends.load(Ordering::SeqCst), sent, "no cancel may follow");
        assert_eq!(
            handle.video_states(),
            Some((VideoState::Enabled, VideoState::Disabled))
        );
        assert_bare_group_enabled(&node);
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn direct_video_upgrade_survives_promotion_to_a_video_group() {
        let (client, sends, handle, _relay_keepalive) = sending_handle().await;
        let drops = Arc::new(AtomicUsize::new(0));
        start_tracked_video(&client, &handle, &drops).await;

        apply_group_media(&client, 1, "video");
        let sent = sends.load(Ordering::SeqCst);
        pass_video_upgrade_timeout().await;

        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert!(handle.video.sink_slot.lock().unwrap().is_some());
        assert_eq!(sends.load(Ordering::SeqCst), sent);
        assert_eq!(
            handle.video_states(),
            Some((VideoState::Enabled, VideoState::Disabled))
        );
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn direct_video_upgrade_stops_on_promotion_to_an_audio_group() {
        let (client, sends, handle, _relay_keepalive) = sending_handle().await;
        let drops = Arc::new(AtomicUsize::new(0));
        start_tracked_video(&client, &handle, &drops).await;

        apply_group_media(&client, 1, "audio");
        assert!(handle.video.sink_slot.lock().unwrap().is_none());
        let sent = sends.load(Ordering::SeqCst);
        pass_video_upgrade_timeout().await;
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(sends.load(Ordering::SeqCst), sent);
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn start_video_uses_group_mode_when_promotion_wins_the_transition() {
        let (client, _sends, handle, _relay_keepalive) = sending_handle().await;
        let lane = client
            .call_registry()
            .video_transition_lock("CID-FACADE", handle.generation)
            .unwrap();
        let guard = lane.lock().await;
        let started = {
            let client = client.clone();
            let handle = handle.clone();
            tokio::spawn(async move {
                start_tracked_video(&client, &handle, &Arc::new(AtomicUsize::new(0))).await
            })
        };
        tokio::task::yield_now().await;
        apply_group_media(&client, 1, "video");
        drop(guard);

        assert_bare_group_enabled(&started.await.unwrap());
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn start_video_in_a_group_re_adds_a_stopped_direction() {
        let (client, _sends, handle, _relay_keepalive) = sending_handle().await;
        apply_group_media(&client, 1, "video");
        let drops = Arc::new(AtomicUsize::new(0));
        start_tracked_video(&client, &handle, &drops).await;
        handle.stop_video().await.expect("stop_video");
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        let node = start_tracked_video(&client, &handle, &drops).await;
        pass_video_upgrade_timeout().await;

        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_bare_group_enabled(&node);
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn start_video_in_a_group_refuses_to_replace_a_sending_source() {
        let (client, sends, handle, _relay_keepalive) = sending_handle().await;
        apply_group_media(&client, 1, "video");
        let drops = Arc::new(AtomicUsize::new(0));
        start_tracked_video(&client, &handle, &drops).await;
        let sent = sends.load(Ordering::SeqCst);

        let (source, sink) = video_endpoints();
        assert!(matches!(
            handle.start_video(source, sink).await,
            Err(CallError::Media("own video direction is already sending"))
        ));
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(sends.load(Ordering::SeqCst), sent);
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn group_audio_downgrade_releases_video_started_mid_call() {
        let (client, _sends, handle, _relay_keepalive) = sending_handle().await;
        apply_group_media(&client, 1, "video");
        let drops = Arc::new(AtomicUsize::new(0));
        start_tracked_video(&client, &handle, &drops).await;

        apply_group_media(&client, 2, "audio");
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }

        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(handle.video.sink_slot.lock().unwrap().is_none());
        assert_eq!(
            handle.video_states(),
            Some((VideoState::Disabled, VideoState::Disabled))
        );
        let (source, sink) = video_endpoints();
        assert!(matches!(
            handle.start_video(source, sink).await,
            Err(CallError::Media(
                "group media mode does not allow a video upgrade"
            ))
        ));
        handle.hangup_local().await;
    }

    #[test]
    fn audio_call_links_are_not_video_upgradable() {
        let mut group = wacore::voip_control::group::GroupCallState::new("CALL-LINK", caller());
        assert_eq!(
            group.apply_waiting_room(
                wacore::types::group_call::WaitingRoom::builder()
                    .call_id("CALL-LINK".to_string())
                    .call_creator(caller())
                    .link_token("TEST-CALL-LINK".to_string())
                    .media(CallLinkMedia::Audio)
                    .enabled(true)
                    .is_admin(false)
                    .transaction_id(1)
                    .users(Vec::new())
                    .build(),
            ),
            wacore::voip_control::group::GroupStateApply::Applied
        );
        assert!(!group_video_upgrade_allowed(&group));
    }

    // A signaling send failure during an upgrade must roll the local video setup back: endpoints
    // detached and the session flag cleared, so the source isn't left encoding into a call the peer
    // never transitioned.
    #[tokio::test]
    async fn start_video_send_failure_rolls_back_local_setup() {
        let client = make_failing_send_client().await; // send_node errors (no noise socket)
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let video_shared = Arc::new(VideoShared::new());
        let (ev_tx, ev_rx) = async_channel::unbounded::<CallEvent>();
        registry.set_video_channels(
            "CID-FACADE",
            generation,
            ev_tx,
            video_shared.ctl_tx.clone(),
            video_teardown_hook(&video_shared),
        );
        let handle = CallHandle {
            voice_chat: false,
            call_id: "CID-FACADE".into(),
            generation,
            peer_jid: caller(),
            call_creator: caller(),
            client_registry: registry.clone(),
            pending_outgoing_calls: client.voip_state().pending_outgoing_calls.clone(),
            client: Arc::downgrade(&client),
            host: None,
            muted: Arc::new(AtomicBool::new(false)),
            video: video_shared.clone(),
            events: Arc::new(Mutex::new(Some(ev_rx))),
            ended: Arc::new(EndedFlag::default()),
            media: None,
        };

        let (vsrc, vsink) = video_endpoints();
        let res = handle.start_video(vsrc, vsink).await;
        assert!(res.is_err(), "a failed upgrade send must surface an error");
        assert!(
            video_shared.sink_slot.lock().unwrap().is_none(),
            "the video endpoints must be detached after a failed upgrade"
        );
        assert!(
            !registry.snapshot("CID-FACADE").expect("session").is_video(),
            "a failed upgrade must clear the video flag"
        );
    }

    #[tokio::test]
    async fn accept_video_sends_accept_then_enabled() {
        let (client, sent_count, handle, _relay_keepalive) = sending_handle().await;
        let request = peer_upgrade_request(&handle).await;
        let (vsrc, vsink) = video_endpoints();
        let before = sent_count.load(Ordering::SeqCst);
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle
            .accept_video(request, vsrc, vsink)
            .await
            .expect("accept_video");
        assert_eq!(
            sent_count.load(Ordering::SeqCst) - before,
            2,
            "accept_video sends UpgradeAccept then Enabled"
        );
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("accept must be sent")
            .expect("waiter");
        let action = call_action_of(&node);
        let ar = action.as_node_ref();
        assert_eq!(ar.attrs().optional_string("state").as_deref(), Some("4"));
        assert_eq!(
            ar.attrs().optional_string("dec").as_deref(),
            Some("H264,AV1")
        );
        assert_eq!(
            ar.attrs().optional_string("device_orientation").as_deref(),
            Some("0")
        );
        assert_eq!(
            ar.attrs().optional_string("voip_settings"),
            None,
            "an accept must not carry the upgrade marker"
        );
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn accept_video_enabled_failure_rolls_back_local_plane() {
        let (client, sent) = make_sending_client_with_failure_after(Some(1)).await;
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let video = Arc::new(VideoShared::new());
        let (event_tx, events) = async_channel::unbounded::<CallEvent>();
        registry.set_video_channels(
            "CID-FACADE",
            generation,
            event_tx,
            video.ctl_tx.clone(),
            video_teardown_hook(&video),
        );
        let handle = CallHandle {
            voice_chat: false,
            call_id: "CID-FACADE".into(),
            generation,
            peer_jid: caller(),
            call_creator: caller(),
            client_registry: registry.clone(),
            pending_outgoing_calls: client.voip_state().pending_outgoing_calls.clone(),
            client: Arc::downgrade(&client),
            host: None,
            muted: Arc::new(AtomicBool::new(false)),
            video: video.clone(),
            events: Arc::new(Mutex::new(Some(events))),
            ended: Arc::new(EndedFlag::default()),
            media: None,
        };

        let request = peer_upgrade_request(&handle).await;
        let (source, sink) = video_endpoints();
        assert!(handle.accept_video(request, source, sink).await.is_err());
        assert_eq!(sent.load(Ordering::SeqCst), 2);
        assert!(video.sink_slot.lock().unwrap().is_none());
        assert!(!registry.snapshot("CID-FACADE").unwrap().is_video());
    }

    #[tokio::test]
    async fn stale_peer_request_cannot_accept_a_newer_request() {
        let (_client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let first = peer_upgrade_request(&handle).await;
        let transition_lock = handle
            .client_registry
            .video_transition_lock(&handle.call_id, handle.generation)
            .expect("active call");
        let second = {
            let _guard = transition_lock.lock().await;
            assert!(matches!(
                handle.client_registry.apply_peer_video_state(
                    &handle.call_id,
                    handle.generation,
                    VideoState::UpgradeCancel,
                ),
                wacore::voip::PeerVideoTransition::Applied(_)
            ));
            match handle.client_registry.apply_peer_video_state(
                &handle.call_id,
                handle.generation,
                VideoState::UpgradeRequestV2,
            ) {
                wacore::voip::PeerVideoTransition::UpgradeRequested(token) => token,
                transition => panic!("unexpected transition: {transition:?}"),
            }
        };
        assert_ne!(first, second);

        let drops = Arc::new(AtomicUsize::new(0));
        let (frames_tx, frames) = async_channel::unbounded();
        let source = DropTrackedVideoSource {
            frames,
            drops: drops.clone(),
        };
        let (_sink_rx, sink) = {
            let (sink, receiver) = async_channel::unbounded::<VideoFrame>();
            (receiver, sink)
        };
        assert!(matches!(
            handle.accept_video(first, source, sink).await,
            Err(CallError::VideoUpgradeExpired)
        ));
        drop(frames_tx);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(handle.video.sink_slot.lock().unwrap().is_none());
        assert!(
            handle
                .client_registry
                .peer_video_request_is_current(&handle.call_id, second)
        );
        handle.hangup_local().await;
    }

    #[tokio::test(start_paused = true)]
    async fn unanswered_local_upgrade_times_out_and_releases_source() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let video = Arc::new(VideoShared::new());
        let (event_tx, events) = async_channel::unbounded::<CallEvent>();
        registry.set_video_channels(
            "CID-FACADE",
            generation,
            event_tx,
            video.ctl_tx.clone(),
            video_teardown_hook(&video),
        );
        let handle = CallHandle {
            voice_chat: false,
            call_id: "CID-FACADE".into(),
            generation,
            peer_jid: caller(),
            call_creator: caller(),
            client_registry: registry.clone(),
            pending_outgoing_calls: client.voip_state().pending_outgoing_calls.clone(),
            client: Arc::downgrade(&client),
            host: None,
            muted: Arc::new(AtomicBool::new(false)),
            video: video.clone(),
            events: Arc::new(Mutex::new(Some(events))),
            ended: Arc::new(EndedFlag::default()),
            media: None,
        };

        let drops = Arc::new(AtomicUsize::new(0));
        let (_frames_tx, frames) = async_channel::unbounded();
        let source = DropTrackedVideoSource {
            frames,
            drops: drops.clone(),
        };
        let (sink, _sink_rx) = async_channel::unbounded::<VideoFrame>();
        handle
            .start_video(source, sink)
            .await
            .expect("request sent");
        assert_eq!(sends.load(Ordering::SeqCst), 1);

        let timeout_waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        tokio::task::yield_now().await;
        tokio::time::advance(VIDEO_UPGRADE_TIMEOUT).await;
        for _ in 0..10 {
            if drops.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(sends.load(Ordering::SeqCst), 2);
        let timeout_node = timeout_waiter.await.expect("timeout stanza");
        let timeout_action = call_action_of(&timeout_node);
        assert_eq!(
            timeout_action
                .as_node_ref()
                .attrs()
                .optional_string("state")
                .as_deref(),
            Some("9")
        );
        assert!(!registry.snapshot("CID-FACADE").unwrap().is_video());
        assert_eq!(
            registry.video_states("CID-FACADE", generation),
            Some((VideoState::Disabled, VideoState::Disabled))
        );
        handle.hangup_local().await;
    }

    async fn apply_paused_peer(handle: &CallHandle) {
        let transition_lock = handle
            .client_registry
            .video_transition_lock(&handle.call_id, handle.generation)
            .expect("active call");
        let _guard = transition_lock.lock().await;
        assert!(matches!(
            handle.client_registry.apply_peer_video_state(
                &handle.call_id,
                handle.generation,
                VideoState::Paused,
            ),
            wacore::voip::PeerVideoTransition::Applied(_)
        ));
    }

    // An upgrade asked of a peer that is already video is unanswerable, so
    // the begin refuses and names the re-add instead of arming the kill-timer.
    #[tokio::test]
    async fn start_video_refuses_when_peer_video_is_up() {
        let (client, sends, handle, _relay_keepalive) = sending_handle().await;
        apply_paused_peer(&handle).await;
        let (vsrc, vsink) = video_endpoints();
        let err = handle
            .start_video(vsrc, vsink)
            .await
            .expect_err("an upgrade the peer would ignore must be refused");
        assert!(
            matches!(err, CallError::Media(msg) if msg.contains("resume_video")),
            "the refusal must name the re-add, got: {err}"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0, "refusal sends nothing");
        assert!(
            handle.video.sink_slot.lock().unwrap().is_none(),
            "refusal attaches nothing"
        );
        assert_eq!(
            client
                .call_registry()
                .video_states(&handle.call_id, handle.generation),
            Some((VideoState::Disabled, VideoState::Paused)),
            "the refusal must not disturb the negotiation"
        );
        handle.hangup_local().await;
    }

    // The retry of an unanswerable upgrade is unanswerable too.
    #[tokio::test]
    async fn re_request_refuses_when_peer_went_video_mid_handshake() {
        let (_client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        handle.start_video(vsrc, vsink).await.expect("start_video");
        apply_paused_peer(&handle).await;
        assert!(
            handle.re_request_video_upgrade().await.is_err(),
            "re-asking an active peer must be refused like asking"
        );
        handle.hangup_local().await;
    }

    // The timeout's direction-local half end to end: our upgrade goes
    // unanswered against a peer that stayed video, so the timer stands our
    // direction down with `Stopped` instead of killing both with `9`.
    #[tokio::test(start_paused = true)]
    async fn unanswered_upgrade_against_an_active_peer_stands_down_locally() {
        let (client, sends) = make_sending_client().await;
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let video = Arc::new(VideoShared::new());
        let (event_tx, events) = async_channel::unbounded::<CallEvent>();
        registry.set_video_channels(
            "CID-FACADE",
            generation,
            event_tx,
            video.ctl_tx.clone(),
            video_teardown_hook(&video),
        );
        let handle = CallHandle {
            voice_chat: false,
            call_id: "CID-FACADE".into(),
            generation,
            peer_jid: caller(),
            call_creator: caller(),
            client_registry: registry.clone(),
            pending_outgoing_calls: client.voip_state().pending_outgoing_calls.clone(),
            client: Arc::downgrade(&client),
            host: None,
            muted: Arc::new(AtomicBool::new(false)),
            video: video.clone(),
            events: Arc::new(Mutex::new(Some(events))),
            ended: Arc::new(EndedFlag::default()),
            media: None,
        };

        let drops = Arc::new(AtomicUsize::new(0));
        let (_frames_tx, frames) = async_channel::unbounded();
        let source = DropTrackedVideoSource {
            frames,
            drops: drops.clone(),
        };
        let (sink_tx, _sink_rx) = async_channel::unbounded::<VideoFrame>();
        let sink = ChannelVideoSink { playout: sink_tx };
        std::mem::forget(_sink_rx);
        handle
            .start_video(source, sink)
            .await
            .expect("request sent");
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        apply_paused_peer(&handle).await;

        let timeout_waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        tokio::task::yield_now().await;
        tokio::time::advance(VIDEO_UPGRADE_TIMEOUT).await;
        for _ in 0..10 {
            if drops.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(sends.load(Ordering::SeqCst), 2);
        let timeout_node = timeout_waiter.await.expect("timeout stanza");
        let timeout_action = call_action_of(&timeout_node);
        assert_eq!(
            timeout_action
                .as_node_ref()
                .attrs()
                .optional_string("state")
                .as_deref(),
            Some("6"),
            "an unanswered upgrade against an active peer stands down locally, it does not cancel both"
        );
        assert!(
            registry.snapshot("CID-FACADE").unwrap().is_video(),
            "the peer's direction keeps the call video"
        );
        assert_eq!(
            registry.video_states("CID-FACADE", generation),
            Some((VideoState::Stopped, VideoState::Paused))
        );
        assert!(
            handle.video.sink_slot.lock().unwrap().is_some(),
            "a direction-local abort must not drop the peer's picture"
        );
        handle.hangup_local().await;
    }

    async fn apply_upgrade_accept(handle: &CallHandle) {
        let transition_lock = handle
            .client_registry
            .video_transition_lock(&handle.call_id, handle.generation)
            .expect("active call");
        let _guard = transition_lock.lock().await;
        assert!(matches!(
            handle.client_registry.apply_peer_video_state(
                &handle.call_id,
                handle.generation,
                VideoState::UpgradeAccept,
            ),
            wacore::voip::PeerVideoTransition::Applied(
                wacore::voip::AppliedVideoTransition::EnablePlane
            )
        ));
    }

    // The mute-path re-add end to end: a stopped direction inside an
    // already-video call returns ungated with a bare `Enabled` (no handshake,
    // no marker, no timeout), and both directions read enabled afterwards.
    #[tokio::test]
    async fn resume_video_re_adds_a_stopped_direction_ungated() {
        let (client, sends, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        handle.start_video(vsrc, vsink).await.expect("start_video");
        apply_upgrade_accept(&handle).await;
        handle.stop_video().await.expect("stop_video");
        assert_eq!(
            client
                .call_registry()
                .video_states(&handle.call_id, handle.generation),
            Some((VideoState::Stopped, VideoState::Enabled))
        );

        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        let (vsrc, vsink) = video_endpoints();
        handle
            .resume_video(vsrc, vsink)
            .await
            .expect("resume_video");
        assert_eq!(sends.load(Ordering::SeqCst), 3);
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("re-add must be announced")
            .expect("waiter");
        let action = call_action_of(&node);
        let ar = action.as_node_ref();
        assert_eq!(ar.tag, "video");
        assert_eq!(ar.attrs().optional_string("state").as_deref(), Some("1"));
        assert_eq!(ar.attrs().optional_string("dec").as_deref(), Some("H264"));
        assert_eq!(
            ar.attrs().optional_string("device_orientation").as_deref(),
            Some("0")
        );
        assert_eq!(
            ar.attrs().optional_string("voip_settings"),
            None,
            "a re-add is not an upgrade request and must not carry the marker"
        );
        assert!(
            handle.video.sink_slot.lock().unwrap().is_some(),
            "resume_video attaches the sink"
        );
        assert_eq!(
            client
                .call_registry()
                .video_states(&handle.call_id, handle.generation),
            Some((VideoState::Enabled, VideoState::Enabled))
        );
        assert!(
            client
                .call_registry()
                .snapshot(&handle.call_id)
                .expect("session")
                .is_video()
        );
        handle.hangup_local().await;
    }

    // A fresh upgrade is not a re-add.
    #[tokio::test]
    async fn resume_video_refuses_an_audio_call() {
        let (_client, sends, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        let err = handle
            .resume_video(vsrc, vsink)
            .await
            .expect_err("an audio call has no direction to re-add");
        assert!(
            matches!(err, CallError::Media(msg) if msg.contains("start_video")),
            "the refusal must point at the upgrade path, got: {err}"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0, "refusal sends nothing");
        assert!(
            handle.video.sink_slot.lock().unwrap().is_none(),
            "refusal attaches nothing"
        );
        handle.hangup_local().await;
    }

    // A pending peer request is answered explicitly, not consumed implicitly.
    #[tokio::test]
    async fn resume_video_refuses_a_pending_peer_request() {
        let (_client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let _token = peer_upgrade_request(&handle).await;
        let (vsrc, vsink) = video_endpoints();
        let err = handle
            .resume_video(vsrc, vsink)
            .await
            .expect_err("a peer request belongs on accept_video");
        assert!(
            matches!(err, CallError::Media(msg) if msg.contains("accept_video")),
            "the refusal must point at the accept path, got: {err}"
        );
        handle.hangup_local().await;
    }

    // The previously stuck cell end to end: a paused peer keeps the call
    // video, so the begin path refuses and the re-add must take it. A bare
    // `Enabled` is what an already-video peer answers.
    #[tokio::test]
    async fn resume_video_re_adds_against_a_paused_peer() {
        let (client, sends, handle, _relay_keepalive) = sending_handle().await;
        apply_paused_peer(&handle).await;
        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        let (vsrc, vsink) = video_endpoints();
        handle
            .resume_video(vsrc, vsink)
            .await
            .expect("a paused peer still holds the call video");
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("re-add must be announced")
            .expect("waiter");
        assert_eq!(
            call_action_of(&node)
                .as_node_ref()
                .attrs()
                .optional_string("state")
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            client
                .call_registry()
                .video_states(&handle.call_id, handle.generation),
            Some((VideoState::Enabled, VideoState::Paused))
        );
        handle.hangup_local().await;
    }

    // A re-add whose stanza never reaches the peer releases the plane and
    // restores the stopped direction, so a retry stays a resume.
    #[tokio::test]
    async fn resume_video_send_failure_restores_stopped_and_releases() {
        let (client, _sent) = make_sending_client_with_failure_after(Some(0)).await;
        let registry = client.call_registry();
        let generation = registry.insert(mk_session());
        let video = Arc::new(VideoShared::new());
        let (event_tx, events) = async_channel::unbounded::<CallEvent>();
        registry.set_video_channels(
            "CID-FACADE",
            generation,
            event_tx,
            video.ctl_tx.clone(),
            video_teardown_hook(&video),
        );
        let handle = CallHandle {
            voice_chat: false,
            call_id: "CID-FACADE".into(),
            generation,
            peer_jid: caller(),
            call_creator: caller(),
            client_registry: registry.clone(),
            pending_outgoing_calls: client.voip_state().pending_outgoing_calls.clone(),
            client: Arc::downgrade(&client),
            host: None,
            muted: Arc::new(AtomicBool::new(false)),
            video: video.clone(),
            events: Arc::new(Mutex::new(Some(events))),
            ended: Arc::new(EndedFlag::default()),
            media: None,
        };
        assert!(registry.stop_local_video("CID-FACADE", generation));
        {
            let transition_lock = registry
                .video_transition_lock("CID-FACADE", generation)
                .expect("active call");
            let _guard = transition_lock.lock().await;
            assert!(matches!(
                registry.apply_peer_video_state("CID-FACADE", generation, VideoState::Enabled,),
                wacore::voip::PeerVideoTransition::Applied(_)
            ));
        }

        let (source, sink) = video_endpoints();
        assert!(handle.resume_video(source, sink).await.is_err());
        assert!(video.sink_slot.lock().unwrap().is_none());
        assert_eq!(
            registry.video_states("CID-FACADE", generation),
            Some((VideoState::Stopped, VideoState::Enabled))
        );
        assert!(registry.snapshot("CID-FACADE").unwrap().is_video());
        handle.hangup_local().await;
    }

    // A caller stopping its camera must not lose the picture it is
    // watching: the peer is still sending, so only the local feed goes.
    #[tokio::test]
    async fn stop_video_keeps_the_incoming_sink_attached() {
        let (_client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        handle.start_video(vsrc, vsink).await.expect("start_video");
        handle.stop_video().await.expect("stop_video");
        assert!(
            handle.video.sink_slot.lock().unwrap().is_some(),
            "the remote picture must keep flowing after our camera stops"
        );
        handle.hangup_local().await;
    }

    #[tokio::test]
    async fn stop_video_sends_stopped_and_keeps_the_remote_sink() {
        let (client, _sent, handle, _relay_keepalive) = sending_handle().await;
        let (vsrc, vsink) = video_endpoints();
        handle.start_video(vsrc, vsink).await.expect("start_video");
        assert!(
            handle.video.sink_slot.lock().unwrap().is_some(),
            "start_video attaches the sink"
        );

        let waiter = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
        handle.stop_video().await.expect("stop_video");
        let node = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("downgrade must be sent")
            .expect("waiter");
        let action = call_action_of(&node);
        let ar = action.as_node_ref();
        assert_eq!(ar.tag, "video");
        assert_eq!(ar.attrs().optional_string("state").as_deref(), Some("6"));
        assert_eq!(
            ar.attrs().optional_string("voip_settings"),
            None,
            "a downgrade must NOT carry the marker (it re-arms the peer's video)"
        );
        assert!(
            handle.video.sink_slot.lock().unwrap().is_some(),
            "stopping our camera must not drop the peer's picture"
        );
        assert!(
            handle
                .video
                .feed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none(),
            "stopping our camera must stop the local capture feed"
        );
        assert!(
            !client
                .call_registry()
                .snapshot("CID-FACADE")
                .expect("session")
                .is_video(),
            "stop_video must clear the session's video flag"
        );

        let (vsrc, vsink) = video_endpoints();
        handle
            .start_video(vsrc, vsink)
            .await
            .expect("restart_video");
        assert!(handle.video.sink_slot.lock().unwrap().is_some());
        handle.hangup_local().await;
        assert!(
            handle.video.sink_slot.lock().unwrap().is_none(),
            "a restarted video plane must rearm terminal teardown"
        );
    }

    #[tokio::test]
    async fn dormant_stop_video_clears_pending_endpoints() {
        let (client, _sent) = make_sending_client().await;
        let (source, sink) = video_endpoints();
        let (handle, call_id) = place_dormant_outgoing_with_media(
            &client,
            encoded_audio(AudioFormat::OPUS_16KHZ_60MS),
            Some(VideoEndpoints::new(source, sink)),
        )
        .await;
        assert!(
            client
                .voip_state()
                .pending_outgoing_calls
                .lock()
                .unwrap()
                .get(&call_id)
                .is_some_and(|pending| pending.video.is_some())
        );

        handle.stop_video().await.expect("dormant downgrade");
        assert!(
            client
                .voip_state()
                .pending_outgoing_calls
                .lock()
                .unwrap()
                .get(&call_id)
                .is_some_and(|pending| pending.video.is_none()),
            "relay attach must not resurrect endpoints removed before its ack"
        );
        let registry = client.call_registry();
        assert_eq!(
            registry.video_states(&call_id, handle.generation),
            Some((VideoState::Stopped, VideoState::Enabled))
        );
        assert!(registry.snapshot(&call_id).unwrap().is_video());
        handle.hangup_local().await;
    }

    // The VideoFeed pumps the consumer's source into the drive loop's channel and dies on the
    // call's ended flag (not only on channel closure), so a silent source can't park it forever.
    #[tokio::test]
    async fn video_feed_forwards_and_stops_on_ended() {
        let client = make_client().await;
        let shared = VideoShared::new();
        let (in_rx, _timed_rx, ctl_rx) = shared.take_receivers();
        let (src_tx, src_rx) = async_channel::unbounded::<Vec<u8>>();
        let sink: Arc<dyn VideoSink> = {
            let (vout_tx, _vout_rx) = async_channel::unbounded::<VideoFrame>();
            std::mem::forget(_vout_rx);
            Arc::new(vout_tx)
        };
        let source: Arc<dyn VideoSource> = Arc::new(TimedVideoSource {
            frames: src_rx,
            timestamp_stride: 4500,
        });
        let ended = Arc::new(EndedFlag::default());
        shared.attach_endpoints(&*client, &source, &sink, ended.clone());

        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::SetInputGeneration(1)
        );
        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::SetTimestampStride(4500)
        );

        src_tx.send(vec![1, 2, 3]).await.expect("feed source");
        let got = tokio::time::timeout(Duration::from_secs(2), in_rx.recv())
            .await
            .expect("AU must be forwarded")
            .expect("channel open");
        assert_eq!(got, vec![1, 2, 3]);

        // Ending the call stops the feed even though the source channel stays open: a later AU
        // must NOT be forwarded. (The channel itself stays open — VideoShared retains a sender —
        // so absence of traffic, not closure, is the observable.)
        ended.notify();
        tokio::task::yield_now().await;
        src_tx.send(vec![9, 9, 9]).await.expect("source still open");
        let after = tokio::time::timeout(Duration::from_millis(300), in_rx.recv()).await;
        assert!(
            after.is_err(),
            "an AU sent after ended must not be forwarded (feed stopped)"
        );
    }

    #[tokio::test]
    async fn timed_video_feed_forwards_capture_timestamp_and_orientation() {
        let client = make_client().await;
        let shared = VideoShared::new();
        let (_legacy_rx, timed_rx, ctl_rx) = shared.take_receivers();
        let (src_tx, src_rx) = async_channel::unbounded::<TimedVideoFrame>();
        let (vout_tx, _vout_rx) = async_channel::unbounded::<VideoFrame>();
        let source_impl = Arc::new(TimedCaptureSource { frames: src_rx });
        assert!(
            source_impl.frames().is_closed(),
            "timed sources may leave legacy input closed"
        );
        let source: Arc<dyn VideoSource> = source_impl;
        let sink: Arc<dyn VideoSink> = Arc::new(vout_tx);
        shared.attach_endpoints(&*client, &source, &sink, Arc::new(EndedFlag::default()));
        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::SetInputGeneration(1)
        );
        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::SetTimestampStride(6000)
        );
        let captured_at = wacore::time::Instant::now();
        src_tx
            .send(
                TimedVideoFrame::builder()
                    .data(vec![1, 2, 3])
                    .timestamp(12_000)
                    .orientation(3)
                    .captured_at(captured_at)
                    .build(),
            )
            .await
            .unwrap();
        let forwarded = timed_rx.recv().await.unwrap();
        assert_eq!(forwarded.data, vec![1, 2, 3]);
        assert_eq!(forwarded.timestamp, 12_000);
        assert_eq!(forwarded.orientation, 3);
        assert_eq!(forwarded.generation, 1);
        assert_eq!(forwarded.captured_at, Some(captured_at));
    }

    /// The producer side of the contract: one validated orientation per frame,
    /// stamped through `frame_rotation`, with the inverse mapping applied
    /// exactly once. Frames keep their own timestamp and the feed's
    /// generation while the rotation changes, including the turn back to
    /// upright. A relayed frame arrives in frame spelling already, so its
    /// explicit rotation passes through unchanged and is never inverted a
    /// second time.
    #[tokio::test]
    async fn timed_feed_stamps_each_validated_rotation_and_copies_relayed_ones() {
        let client = make_client().await;
        let shared = VideoShared::new();
        let (_legacy_rx, timed_rx, ctl_rx) = shared.take_receivers();
        let (src_tx, src_rx) = async_channel::unbounded::<TimedVideoFrame>();
        let (vout_tx, _vout_rx) = async_channel::unbounded::<VideoFrame>();
        let source: Arc<dyn VideoSource> = Arc::new(TimedCaptureSource { frames: src_rx });
        let sink: Arc<dyn VideoSink> = Arc::new(vout_tx);
        shared.attach_endpoints(&*client, &source, &sink, Arc::new(EndedFlag::default()));
        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::SetInputGeneration(1)
        );
        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::SetTimestampStride(6000)
        );

        let mut timestamp = 12_000u32;
        for (signaling, rotation) in [(1u8, 3u8), (2, 2), (3, 1), (0, 0)] {
            let orientation =
                VideoOrientation::from_signaling(signaling).expect("quarter turns in range");
            src_tx
                .send(
                    TimedVideoFrame::builder()
                        .data(vec![1, 2, 3])
                        .timestamp(timestamp)
                        .orientation(orientation.frame_rotation())
                        .build(),
                )
                .await
                .unwrap();
            let forwarded = timed_rx.recv().await.unwrap();
            assert_eq!(
                forwarded.orientation, rotation,
                "signaling {signaling} stamps rotation {rotation}"
            );
            assert_eq!(forwarded.timestamp, timestamp);
            assert_eq!(forwarded.generation, 1);
            timestamp += 6000;
        }

        src_tx
            .send(
                TimedVideoFrame::builder()
                    .data(vec![4, 5, 6])
                    .timestamp(timestamp)
                    .orientation(3)
                    .build(),
            )
            .await
            .unwrap();
        let forwarded = timed_rx.recv().await.unwrap();
        assert_eq!(
            forwarded.orientation, 3,
            "an explicit relayed rotation is copied, not inverted again"
        );
        assert_eq!(forwarded.timestamp, timestamp);
        assert_eq!(forwarded.generation, 1);
    }

    #[tokio::test]
    async fn legacy_video_reattach_keeps_new_first_au_before_disable_is_consumed() {
        let client = make_client().await;
        let shared = VideoShared::new();
        let (in_rx, _timed_rx, ctl_rx) = shared.take_receivers();
        let (old_tx, old_rx) = async_channel::unbounded::<Vec<u8>>();
        let (new_tx, new_rx) = async_channel::unbounded::<Vec<u8>>();
        let (vout_tx, _vout_rx) = async_channel::unbounded::<VideoFrame>();
        let sink: Arc<dyn VideoSink> = Arc::new(vout_tx);
        let old: Arc<dyn VideoSource> = Arc::new(TimedVideoSource {
            frames: old_rx,
            timestamp_stride: 6000,
        });
        let new: Arc<dyn VideoSource> = Arc::new(TimedVideoSource {
            frames: new_rx,
            timestamp_stride: 6000,
        });
        let ended = Arc::new(EndedFlag::default());
        shared.attach_endpoints(&*client, &old, &sink, ended.clone());
        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::SetInputGeneration(1)
        );
        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::SetTimestampStride(6000)
        );
        shared.attach_endpoints(&*client, &new, &sink, ended);
        new_tx.send(vec![7, 7, 7]).await.unwrap();
        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::DisableKeepLegacy
        );
        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::SetInputGeneration(2)
        );
        assert_eq!(
            ctl_rx.recv().await.unwrap(),
            VideoControl::SetTimestampStride(6000)
        );
        let got = tokio::time::timeout(Duration::from_secs(2), in_rx.recv())
            .await
            .expect("new AU must not be drained")
            .expect("channel open");
        assert_eq!(got, vec![7, 7, 7]);
        drop(old_tx);
    }

    /// Runs a caller-supplied hook inline on `abort()`, standing in for a `Runtime` that
    /// finishes cancellation synchronously and therefore drops the task on the spot.
    #[derive(Clone, Default)]
    struct AbortHook(Arc<std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>>);

    struct ReentrantAbortRuntime {
        handle: tokio::runtime::Handle,
        hook: AbortHook,
    }

    impl wacore::runtime::Runtime for ReentrantAbortRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(
            &self,
            future: std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> wacore::runtime::AbortHandle {
            let task = self.handle.spawn(future);
            let hook = self.hook.clone();
            wacore::runtime::AbortHandle::new(move || {
                task.abort();
                if let Some(reenter) = hook.0.get() {
                    reenter();
                }
            })
        }

        fn spawn_detached(
            &self,
            future: std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) {
            self.handle.spawn(future);
        }

        fn sleep(&self, duration: Duration) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(tokio::time::sleep(duration))
        }

        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send + 'static>,
        ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {
                let _ = tokio::task::spawn_blocking(f).await;
            })
        }

        fn yield_now(&self) -> Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    /// The old feed must be aborted with the `feed` mutex already released: cancellation runs
    /// runtime-supplied code, and on a runtime that cancels synchronously that code runs the
    /// task's drop inline, re-entering this non-reentrant mutex.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn feed_swap_does_not_abort_while_holding_the_feed_lock() {
        let hook = AbortHook::default();
        let persistence_manager = Arc::new(
            PersistenceManager::new(create_test_backend().await)
                .await
                .expect("persistence manager"),
        );
        let client = Client::builder()
            .with_runtime_arc(Arc::new(ReentrantAbortRuntime {
                handle: tokio::runtime::Handle::current(),
                hook: hook.clone(),
            }))
            .with_persistence_manager(persistence_manager)
            .with_transport_factory(crate::transport::mock::MockTransportFactory::new())
            .with_http_client(MockHttpClient)
            .build()
            .await
            .expect("client build")
            .into_client();

        let shared = Arc::new(VideoShared::new());
        let _receivers = shared.take_receivers();
        hook.0
            .set({
                let shared = Arc::clone(&shared);
                Box::new(move || {
                    let _guard = shared.feed.lock().unwrap_or_else(|e| e.into_inner());
                })
            })
            .ok()
            .expect("the hook is installed once");

        let (src_rx, vout_tx) = video_endpoints();
        let source: Arc<dyn VideoSource> = Arc::new(src_rx);
        let sink: Arc<dyn VideoSink> = Arc::new(vout_tx);
        let ended = Arc::new(EndedFlag::default());

        // A re-entrant lock parks its thread for good, so drive the sequence on a thread of its
        // own and let the timeout report the deadlock instead of hanging the suite.
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            shared.attach_endpoints(&*client, &source, &sink, ended.clone());
            // Replacing an existing feed aborts it...
            shared.attach_endpoints(&*client, &source, &sink, ended.clone());
            // ...and so does releasing the endpoints.
            shared.detach_endpoints();
            let _ = done_tx.send(());
        });

        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("attach/detach must not hold the feed lock while aborting the old feed");
    }

    // A second take is defensive: it must yield closed channels (their driver arms self-disable),
    // never panic or hand out a duplicate of the live receivers.
    #[test]
    fn video_shared_second_take_yields_closed_channels() {
        let shared = VideoShared::new();
        let _live = shared.take_receivers();
        let (in_rx, _timed_rx, ctl_rx) = shared.take_receivers();
        assert!(in_rx.is_closed());
        assert!(ctl_rx.is_closed());
    }

    #[test]
    fn video_control_queue_preserves_state_and_coalesces_orientation() {
        let shared = VideoShared::new();
        let (_in_rx, _timed_rx, ctl_rx) = shared.take_receivers();
        shared.send_control(VideoControl::Disable);
        for orientation in 0..100u8 {
            shared.send_control(VideoControl::SetOrientation(orientation % 4));
        }
        shared.send_control(VideoControl::Enable);

        assert_eq!(ctl_rx.try_recv(), Ok(VideoControl::Disable));
        assert_eq!(ctl_rx.try_recv(), Ok(VideoControl::Enable));
        assert_eq!(ctl_rx.try_recv(), Ok(VideoControl::SetOrientation(3)));
        assert_eq!(ctl_rx.try_recv(), Err(async_channel::TryRecvError::Empty));
    }
}

#[cfg(test)]
mod invited_group_tests;

/// The control-plane vertical slice: a real `Client` with an injected `FakeMediaBackend`, compiled
/// **without** the resident engine. This is the architectural gate for the seam — if any production
/// path it exercises reached for `CallEngine` or the engine feature, this module would not build.
#[cfg(all(test, feature = "voip-control", not(feature = "voip-engine-wacore")))]
mod control_only_tests {
    use super::*;
    use wacore::voip_control::fake_backend::FakeMediaBackend;
    use wacore::voip_control::{
        CallDirection, CallSession, MediaAudioIo, MediaAudioSpec, MediaCloseReason, MediaCommand,
        MediaEvent, MediaOpenContext, MediaSessionKey, MediaSessionSpec, MediaSetupError,
        MediaStats, VoipMediaBackend, VoipMediaSession,
    };

    async fn client_with_fake_backend() -> (Arc<Client>, Arc<FakeMediaBackend>) {
        let backend = Arc::new(FakeMediaBackend::new());
        let client = crate::test_utils::create_test_client_with_voip_backend(backend.clone()).await;
        client.set_connected_for_test(true);
        (client, backend)
    }

    /// A sending client with the fake backend: the offer path needs our LID, an ADV account for
    /// pkmsg devices, a NoiseSocket over an always-ok transport, and a seeded peer session —
    /// the same recipe the engine-gated `make_sending_client` uses, minus the engine.
    async fn sending_client_with_fake_backend() -> (Arc<Client>, Arc<FakeMediaBackend>) {
        use wacore::handshake::NoiseCipher;

        let (client, backend) = client_with_fake_backend().await;
        let pm = client.persistence_manager();
        pm.process_command(crate::store::commands::DeviceCommand::SetLid(Some(
            Jid::new("111111111111111", Server::Lid),
        )))
        .await;
        pm.process_command(crate::store::commands::DeviceCommand::SetAccount(Some({
            let mut proto = wa::ADVSignedDeviceIdentity::default();
            proto.details = Some(vec![0u8; 32]);
            proto.account_signature_key = Some(vec![0u8; 32]);
            proto.account_signature = Some(vec![0u8; 64]);
            proto.device_signature = Some(vec![0u8; 64]);
            proto
        })))
        .await;
        let peer = Jid::new("333333333333333", Server::Lid).with_device(0);
        crate::test_utils::seed_peer_session(&client, &peer).await;
        // Publish the peer's device list locally so the public `call()` builder resolves its
        // devices from the registry instead of the network (which the mock never answers).
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: Arc::from("333333333333333"),
                devices: vec![wacore::store::traits::DeviceInfo::new(0, None)].into_boxed_slice(),
                timestamp: wacore::time::now_utc().as_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .expect("device list");
        struct OkTransport;
        #[async_trait::async_trait]
        impl crate::transport::Transport for OkTransport {
            async fn send(
                &self,
                _data: bytes::Bytes,
            ) -> std::result::Result<(), crate::transport::TransportError> {
                Ok(())
            }
            async fn disconnect(&self) {}
        }
        let key = [0u8; 32];
        let noise_socket = crate::socket::NoiseSocket::new(
            Arc::new(crate::runtime_impl::TokioRuntime),
            Arc::new(OkTransport),
            NoiseCipher::new(&key).expect("key"),
            NoiseCipher::new(&key).expect("key"),
        );
        *client.noise_socket.lock().unwrap() = Some(Arc::new(noise_socket));
        (client, backend)
    }

    /// A backend whose `open` parks until the test releases it, so the test can end or
    /// supersede the call mid-open. Everything else delegates to the fake.
    struct StalledOpenBackend {
        inner: Arc<FakeMediaBackend>,
        entered: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
    }

    #[async_trait::async_trait]
    impl VoipMediaBackend for StalledOpenBackend {
        fn reserve(
            &self,
            key: &MediaSessionKey,
            direction: CallDirection,
        ) -> Arc<dyn VoipMediaSession> {
            self.inner.reserve(key, direction)
        }

        async fn open(
            &self,
            spec: MediaSessionSpec,
            ctx: MediaOpenContext,
        ) -> Result<(), MediaSetupError> {
            let _ = self.entered.send(()).await;
            self.release
                .recv()
                .await
                .map_err(|_| MediaSetupError::Backend("open released".into()))?;
            self.inner.open(spec, ctx).await
        }
    }

    fn sample_relay() -> RelayData {
        use wacore::voip_control::relay_parse::{RelayAddress, RelayEndpoint};
        RelayData {
            relay_key_ascii: Some(crate::VoipIntegrityKey::from_vec(b"relay-key".to_vec())),
            warp_mi_tag_len: Some(4),
            relay_tokens: vec![crate::RelayToken::from_vec(vec![0xAB; 16])],
            endpoints: vec![RelayEndpoint {
                relay_id: 1,
                relay_name: "gru1c02".into(),
                token_id: 0,
                auth_token_id: 1,
                addresses: vec![RelayAddress {
                    protocol: 0,
                    ipv4: Some("203.0.113.7".into()),
                    ipv6: None,
                    port: 3478,
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn session(id: &str) -> CallSession {
        CallSession::new_outgoing(
            id,
            Jid::new("222222222222222", Server::Lid),
            Jid::new("111111111111111", Server::Lid),
        )
    }

    /// Injecting a backend through the builder means the registry reserves a fake session, the
    /// control plane can drive it, publish events into its stream, read its stats, and close it —
    /// all with the engine feature off.
    #[tokio::test]
    async fn a_fake_backend_drives_the_control_plane_end_to_end() {
        let (client, backend) = client_with_fake_backend().await;
        let registry = client.call_registry();
        assert_eq!(
            registry
                .backend()
                .reserve(
                    &MediaSessionKey::builder()
                        .call_id("SEAM".into())
                        .generation(0)
                        .build(),
                    CallDirection::Outgoing,
                )
                .stats(),
            MediaStats::default(),
            "the injected backend is the one the registry reserves from"
        );

        let generation = registry.insert(session("SEAM-VERTICAL"));
        let key = MediaSessionKey::builder()
            .call_id("SEAM-VERTICAL".into())
            .generation(generation)
            .build();
        let media = backend
            .session(&key)
            .expect("the fake backend reserved a session");

        // The public event stream the `CallHandle` reads is the session's: a backend event reaches
        // a subscriber, and a signaling event published through the registry lands there too.
        let events = media.subscribe();
        assert!(registry.send_call_event("SEAM-VERTICAL", MediaEvent::RelayAllocated));
        assert_eq!(events.try_recv(), Ok(MediaEvent::RelayAllocated));

        // A command the control plane submits reaches the session.
        assert!(media.submit(MediaCommand::RequireVideoKeyframe));
        assert!(
            media
                .record()
                .commands
                .iter()
                .any(|(c, _)| matches!(c, MediaCommand::RequireVideoKeyframe))
        );

        // Stats flow through the seam and outlive the registry entry.
        media.set_stats(MediaStats::builder().rtp_received(42).build());
        let handle_stats = registry.media_session("SEAM-VERTICAL", generation);
        assert_eq!(handle_stats.expect("session held").stats().rtp_received, 42);

        // Terminal close runs through the session and records its reason.
        client.call_registry().set_close_reason(
            "SEAM-VERTICAL",
            generation,
            MediaCloseReason::Local,
        );
        assert!(registry.remove_if_current("SEAM-VERTICAL", generation));
        assert_eq!(media.record().closed, Some(MediaCloseReason::Local));
    }

    /// Starting media with no backend injected is the typed refusal the control-only build promises,
    /// never a panic or a silent no-op.
    #[tokio::test]
    async fn starting_media_without_a_backend_is_a_typed_refusal() {
        let client = crate::test_utils::create_test_client().await;
        client.set_connected_for_test(true);
        let registry = client.call_registry();
        let generation = registry.insert(session("NO-BACKEND"));
        registry
            .media_session("NO-BACKEND", generation)
            .expect("the default registry still reserves a session");
        assert_eq!(
            registry
                .backend()
                .open(
                    MediaSessionSpec::builder()
                        .key(
                            MediaSessionKey::builder()
                                .call_id("NO-BACKEND".into())
                                .generation(generation)
                                .build()
                        )
                        .direction(CallDirection::Outgoing)
                        .self_lid("1:0@lid".into())
                        .peer_lid("2:0@lid".into())
                        .call_key(crate::CallKey::from_vec(vec![0u8; 32]))
                        .ssrc(1)
                        .audio(
                            MediaAudioSpec::builder()
                                .format(AudioFormat::MLOW_16KHZ_60MS)
                                .io(MediaAudioIo::Pcm)
                                .build()
                        )
                        .relay_token(crate::RelayToken::from_vec(vec![]))
                        .auth_token(crate::VoipAuthToken::from_vec(vec![]))
                        .relay_ip("127.0.0.1".into())
                        .relay_port(3478)
                        .integrity_key(crate::VoipIntegrityKey::from_vec(vec![]))
                        .warp_mi_tag_len(4)
                        .enable_media(false)
                        .enable_video(false)
                        .enable_sframe(false)
                        .build(),
                    MediaOpenContext::for_test(),
                )
                .await,
            Err(MediaSetupError::NoBackend)
        );
    }

    /// ABA: two generations of the same call-id do not cross. A command for the superseded
    /// generation is refused, and the old session is closed while the live one stays open.
    #[tokio::test]
    async fn a_superseded_generation_does_not_cross_into_the_live_one() {
        let (client, backend) = client_with_fake_backend().await;
        let registry = client.call_registry();

        let old = registry.insert(session("ABA"));
        backend
            .session(
                &MediaSessionKey::builder()
                    .call_id("ABA".into())
                    .generation(old)
                    .build(),
            )
            .expect("old reserved");

        let live = registry.insert(session("ABA"));
        assert_ne!(old, live);
        let live_media = backend
            .session(
                &MediaSessionKey::builder()
                    .call_id("ABA".into())
                    .generation(live)
                    .build(),
            )
            .expect("live reserved");

        // A late command/close for the old generation must not reach the live session.
        registry.set_close_reason("ABA", old, MediaCloseReason::SendFailed("stale".into()));
        assert!(registry.remove_if_current("ABA", live));
        assert_eq!(
            live_media.record().closed,
            Some(MediaCloseReason::Local),
            "the live generation closed with its own reason"
        );
        assert!(
            backend
                .session(
                    &MediaSessionKey::builder()
                        .call_id("ABA".into())
                        .generation(old)
                        .build()
                )
                .is_some(),
            "the old session is not confused with the live one"
        );
    }

    /// A real outgoing call on the fake backend, engine off: `place_call` sends the offer,
    /// `attach_outgoing_relay` opens the fake through the production path, and the dormant
    /// handle then steers video, reads signaling events and stats, and tears down — proving the
    /// whole control flow reaches the handle without ever naming the engine.
    #[tokio::test]
    async fn a_real_outgoing_call_runs_on_the_fake_backend_end_to_end() {
        use wacore::types::call::VideoState;

        let (client, backend) = sending_client_with_fake_backend().await;
        let peer = Jid::new("333333333333333", Server::Lid);
        let (_mic_tx, mic_rx) = async_channel::bounded::<Vec<i16>>(1);
        let (spk_tx, _spk_rx) = async_channel::bounded::<Vec<i16>>(1);
        let handle = client
            .voip()
            .call(&peer)
            .audio(mic_rx, spk_tx)
            .start()
            .await
            .expect("place_call sends the offer");
        let call_id = handle.call_id.clone();
        let generation = handle.generation;
        assert!(
            attach_outgoing_relay(&client, &call_id, &sample_relay())
                .await
                .expect("attach_outgoing_relay runs the production open"),
            "the relay attaches through the production path"
        );

        // Steering video attaches the endpoints and asks the peer; the fake owns no video plane,
        // so this only proves the dormant handle drives the flow without the engine present.
        let (_video_tx, video_rx) = async_channel::bounded::<Vec<u8>>(1);
        let (sink_tx, _sink_rx) = async_channel::bounded::<VideoFrame>(1);
        handle
            .start_video(video_rx, sink_tx)
            .await
            .expect("start_video steers the dormant call");
        let key = MediaSessionKey::builder()
            .call_id(call_id.clone())
            .generation(generation)
            .build();
        let media = backend.session(&key).expect("the fake reserved a session");

        // Commands cross through the registry's production translation — the same
        // `send_video_ctl` the signaling handler calls once `voip-runtime` accepts the peer's
        // upgrade (that handler path is covered by the fixture suite, which runs with the
        // runtime on; here there is no runtime, only the seam).
        client
            .call_registry()
            .send_video_ctl(&call_id, generation, VideoControl::Enable);
        assert!(
            media
                .record()
                .commands
                .iter()
                .any(|(c, _)| matches!(c, MediaCommand::EnableVideo { .. })),
            "a control-plane command crossed into the backend"
        );

        // Signaling published through the registry lands on the handle's own stream.
        let peer_video = MediaEvent::PeerVideoStateChanged {
            source: peer.clone().with_device(2),
            call_creator: client.lid().expect("own lid"),
            state: VideoState::Stopped,
            orientation: None,
            upgrade_token: None,
        };
        assert!(client.call_registry().send_call_event_if_current(
            &call_id,
            generation,
            peer_video.clone()
        ));
        let mut events = handle.take_events().expect("first acquisition");
        assert_eq!(events.try_recv(), Ok(peer_video));

        // Counters the backend sets are what the handle reports.
        media.set_stats(MediaStats::builder().rtp_received(42).build());
        assert_eq!(handle.media_stats().rtp_received, 42);

        // Terminal close records its reason on the session and ends the handle's stream, so a
        // lingering `recv` ends instead of parking; the entry is gone afterwards.
        handle.hangup_local().await;
        tokio::time::timeout(Duration::from_secs(2), handle.wait_ended())
            .await
            .expect("hangup resolves wait_ended");
        assert_eq!(media.record().closed, Some(MediaCloseReason::Local));
        assert!(
            matches!(events.try_recv(), Err(async_channel::TryRecvError::Closed)),
            "the closed stream ends the consumer instead of parking it"
        );
        assert!(
            !client
                .call_registry()
                .send_call_event(&call_id, MediaEvent::RelayAllocated),
            "a removed entry publishes nothing"
        );
    }

    /// Registration plus an open spec for the mid-open race tests: the backend parks inside
    /// `open` until the test releases it.
    async fn stalled_open_setup(
        call_id: &str,
    ) -> (
        Arc<Client>,
        Arc<FakeMediaBackend>,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
        RegisteredCall,
    ) {
        let (entered_tx, entered_rx) = async_channel::bounded::<()>(1);
        let (release_tx, release_rx) = async_channel::bounded::<()>(1);
        let inner = Arc::new(FakeMediaBackend::new());
        let stalled: Arc<dyn VoipMediaBackend> = Arc::new(StalledOpenBackend {
            inner: inner.clone(),
            entered: entered_tx,
            release: release_rx,
        });
        let client = crate::test_utils::create_test_client_with_voip_backend(stalled).await;
        let peer = Jid::new("333333333333333", Server::Lid);
        let session = CallSession::new_incoming(call_id, peer.clone(), peer);
        let registration = RegisteredCall::new(&client, session).await;
        (client, inner, entered_rx, release_tx, registration)
    }

    fn open_spec(key: MediaSessionKey) -> MediaSessionSpec {
        MediaSessionSpec::builder()
            .key(key)
            .direction(CallDirection::Incoming)
            .self_lid("111111111111111:0@lid".into())
            .peer_lid("333333333333333:0@lid".into())
            .call_key(crate::CallKey::from_vec(vec![0u8; 32]))
            .ssrc(1)
            .audio(
                MediaAudioSpec::builder()
                    .format(AudioFormat::MLOW_16KHZ_60MS)
                    .io(MediaAudioIo::Pcm)
                    .build(),
            )
            .relay_token(crate::RelayToken::from_vec(vec![]))
            .auth_token(crate::VoipAuthToken::from_vec(vec![]))
            .relay_ip("127.0.0.1".into())
            .relay_port(3478)
            .integrity_key(crate::VoipIntegrityKey::from_vec(vec![]))
            .warp_mi_tag_len(4)
            .enable_media(false)
            .enable_video(false)
            .enable_sframe(false)
            .build()
    }

    fn pcm_endpoints() -> AudioEndpoints {
        let (_mic_tx, mic_rx) = async_channel::bounded::<Vec<i16>>(1);
        let (spk_tx, _spk_rx) = async_channel::bounded::<Vec<i16>>(1);
        AudioEndpoints::Pcm {
            source: Arc::new(mic_rx),
            sink: Arc::new(spk_tx),
        }
    }

    /// Terminating the call while `open` awaits the relay dial must not hand out a handle: the
    /// generation check after the await closes what open started and reports the end.
    #[tokio::test]
    async fn terminate_during_open_ends_without_a_handle() {
        let (client, inner, entered_rx, release_tx, registration) =
            stalled_open_setup("RACE-CALL").await;
        let call_id = registration.call_id.clone();
        let generation = registration.generation;
        let key = MediaSessionKey::builder()
            .call_id(call_id.clone())
            .generation(generation)
            .build();
        let spec = open_spec(key.clone());
        let open = tokio::spawn({
            let client = client.clone();
            async move {
                open_registered_media(
                    &client,
                    &registration,
                    spec,
                    pcm_endpoints(),
                    None,
                    None,
                    None,
                )
                .await
            }
        });
        entered_rx
            .recv()
            .await
            .expect("the backend parks inside open");
        client
            .call_registry()
            .remove_if_current(&call_id, generation);
        release_tx.send(()).await.expect("release the open");
        let result = open.await.expect("open task joins");
        assert!(
            matches!(result, Err(CallError::CallEndedDuringSetup)),
            "a call terminated mid-open ends in setup"
        );
        assert_eq!(
            inner
                .session(&key)
                .expect("the session outlives the entry")
                .record()
                .closed,
            Some(MediaCloseReason::Local),
            "the mid-open session is closed, not leaked running"
        );
        assert_eq!(
            client.call_registry().generation_of(&call_id),
            None,
            "the terminated entry stays reaped"
        );
    }

    /// Superseding the call while `open` awaits must retire the old generation without touching
    /// the replacement: same stale-handle refusal, and the live generation stays current.
    #[tokio::test]
    async fn replacement_during_open_retires_only_the_stale_generation() {
        let (client, inner, entered_rx, release_tx, registration) =
            stalled_open_setup("RACE-CALL").await;
        let call_id = registration.call_id.clone();
        let generation = registration.generation;
        let key = MediaSessionKey::builder()
            .call_id(call_id.clone())
            .generation(generation)
            .build();
        let spec = open_spec(key.clone());
        let open = tokio::spawn({
            let client = client.clone();
            async move {
                open_registered_media(
                    &client,
                    &registration,
                    spec,
                    pcm_endpoints(),
                    None,
                    None,
                    None,
                )
                .await
            }
        });
        entered_rx
            .recv()
            .await
            .expect("the backend parks inside open");
        let peer = Jid::new("333333333333333", Server::Lid);
        let replacement_session = CallSession::new_incoming(&call_id, peer.clone(), peer);
        let replacement = RegisteredCall::new(&client, replacement_session).await;
        let live_generation = replacement.generation;
        assert_ne!(live_generation, generation);
        release_tx.send(()).await.expect("release the open");
        let result = open.await.expect("open task joins");
        assert!(
            matches!(result, Err(CallError::CallEndedDuringSetup)),
            "a superseded mid-open ends in setup"
        );
        assert_eq!(
            inner
                .session(&key)
                .expect("the stale session outlives the entry")
                .record()
                .closed,
            Some(MediaCloseReason::Local),
            "the stale mid-open session is closed"
        );
        assert_eq!(
            client.call_registry().generation_of(&call_id),
            Some(live_generation),
            "the replacement generation stays current"
        );
    }

    /// An outgoing registration plus parked relay-attach material for the dormant-path
    /// mid-open race tests: the backend parks inside `open` until the test releases it.
    async fn stalled_outgoing_setup(
        call_id: &str,
    ) -> (
        Arc<Client>,
        Arc<FakeMediaBackend>,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
    ) {
        let inner = Arc::new(FakeMediaBackend::new());
        let (entered_tx, entered_rx) = async_channel::bounded::<()>(1);
        let (release_tx, release_rx) = async_channel::bounded::<()>(1);
        let stalled: Arc<dyn VoipMediaBackend> = Arc::new(StalledOpenBackend {
            inner: inner.clone(),
            entered: entered_tx,
            release: release_rx,
        });
        let client = crate::test_utils::create_test_client_with_voip_backend(stalled).await;
        client.set_connected_for_test(true);
        let peer = Jid::new("333333333333333", Server::Lid);
        let generation =
            client
                .call_registry()
                .insert(CallSession::new_outgoing(call_id, peer.clone(), peer));
        let media = client
            .call_registry()
            .media_session(call_id, generation)
            .expect("insert reserves the session");
        let video_shared = Arc::new(VideoShared::new());
        let (_mic_tx, mic_rx) = async_channel::bounded::<Vec<i16>>(1);
        let (spk_tx, _spk_rx) = async_channel::bounded::<Vec<i16>>(1);
        let pending = PendingOutgoing {
            generation,
            self_lid: "111111111111111:0@lid".into(),
            peer_lid: "333333333333333:0@lid".into(),
            call_key: vec![0u8; 32],
            audio: AudioEndpoints::Pcm {
                source: Arc::new(mic_rx),
                sink: Arc::new(spk_tx),
            },
            video: None,
            video_shared: video_shared.clone(),
            video_teardown: video_teardown_hook(&video_shared),
            muted: Arc::new(AtomicBool::new(false)),
            host: {
                let host: Arc<dyn DirectCallHost> = client.clone();
                Arc::downgrade(&host)
            },
            ended: Arc::new(EndedFlag::default()),
            media,
        };
        client
            .voip_state()
            .pending_outgoing_calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(call_id.into(), pending);
        (client, inner, entered_rx, release_tx)
    }

    /// Terminating an outgoing call while `open` awaits the relay dial must not leave a live
    /// drive task behind a stale handle: the post-open generation check closes what open
    /// started and reports the end, mirroring `open_registered_media`.
    #[tokio::test]
    async fn outgoing_terminate_during_open_ends_in_setup() {
        let (client, inner, entered_rx, release_tx) = stalled_outgoing_setup("RACE-OUT").await;
        let call_id = "RACE-OUT".to_string();
        let generation = client
            .call_registry()
            .generation_of(&call_id)
            .expect("registered");
        let key = MediaSessionKey::builder()
            .call_id(call_id.clone())
            .generation(generation)
            .build();
        let attaching = tokio::spawn({
            let client = client.clone();
            let call_id = call_id.clone();
            async move { attach_outgoing_relay(&client, &call_id, &sample_relay()).await }
        });
        entered_rx
            .recv()
            .await
            .expect("the backend parks inside open");
        client
            .call_registry()
            .remove_if_current(&call_id, generation);
        release_tx.send(()).await.expect("release the open");
        let result = attaching.await.expect("attach task joins");
        assert!(
            matches!(result, Err(CallError::CallEndedDuringSetup)),
            "an outgoing call terminated mid-open ends in setup, got {result:?}"
        );
        assert_eq!(
            inner
                .session(&key)
                .expect("the session outlives the entry")
                .record()
                .closed,
            Some(MediaCloseReason::Local),
            "the mid-open session is closed, not leaked running"
        );
        assert_eq!(
            client.call_registry().generation_of(&call_id),
            None,
            "the terminated entry stays reaped"
        );
    }

    /// Superseding an outgoing call while `open` awaits must retire the old generation without
    /// touching the replacement: same stale-handle refusal, and the live generation stays
    /// current. No removal here would be a second bug: reaping would end the wrong call.
    #[tokio::test]
    async fn outgoing_replacement_during_open_retires_only_the_stale_generation() {
        let (client, inner, entered_rx, release_tx) = stalled_outgoing_setup("RACE-OUT").await;
        let call_id = "RACE-OUT".to_string();
        let generation = client
            .call_registry()
            .generation_of(&call_id)
            .expect("registered");
        let key = MediaSessionKey::builder()
            .call_id(call_id.clone())
            .generation(generation)
            .build();
        let attaching = tokio::spawn({
            let client = client.clone();
            let call_id = call_id.clone();
            async move { attach_outgoing_relay(&client, &call_id, &sample_relay()).await }
        });
        entered_rx
            .recv()
            .await
            .expect("the backend parks inside open");
        let peer = Jid::new("333333333333333", Server::Lid);
        let replacement = RegisteredCall::new(
            &client,
            CallSession::new_incoming(&call_id, peer.clone(), peer),
        )
        .await;
        let live_generation = replacement.generation;
        assert_ne!(live_generation, generation);
        release_tx.send(()).await.expect("release the open");
        let result = attaching.await.expect("attach task joins");
        assert!(
            matches!(result, Err(CallError::CallEndedDuringSetup)),
            "an outgoing call superseded mid-open ends in setup, got {result:?}"
        );
        assert_eq!(
            inner
                .session(&key)
                .expect("the stale session outlives the entry")
                .record()
                .closed,
            Some(MediaCloseReason::Local),
            "the stale mid-open session is closed"
        );
        assert_eq!(
            client.call_registry().generation_of(&call_id),
            Some(live_generation),
            "the replacement generation stays current"
        );
    }
}
