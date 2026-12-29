//! VoIP calls media plane: the call state machine, the media pipeline, encoded audio, and the
//! relay transport that carries them. Pure protocol/crypto lives in `wacore::voip`.
//!
//! # Two halves, and only one of them owns a socket
//!
//! Everything here except [`transport`] is portable: it drives `wacore`'s sans-IO engine over an
//! injected [`Runtime`](wacore::runtime::Runtime) and an injected
//! [`wacore::voip::transport::RelayTransportFactory`], so it names no clock
//! and opens no descriptor. That half is `voip-runtime`, and it builds wherever `wacore` does.
//!
//! [`transport`] is the other half -- a UDP socket per call with DTLS, SCTP and the pre-negotiated
//! DataChannel over it -- and it is `voip-relay-native`, because a UDP socket is exactly what
//! wasm32 and espidf do not have. A page reaches the same relay through an `RTCPeerConnection`,
//! which is a factory it supplies with [`Client::set_relay_transport_provider`]; it needs no part of
//! this module's native half, and asking for one used to be a `compile_error!` across the whole
//! feature rather than across the socket.
//!
//! [`Client::set_relay_transport_provider`]: crate::client::Client::set_relay_transport_provider

// Fail fast with an actionable message instead of a confusing link error further down. Narrowed to
// the transport: `voip-runtime` alone is portable, and the message now names the way forward
// rather than only the wall.
#[cfg(all(
    feature = "voip-relay-native",
    any(target_arch = "wasm32", target_os = "espidf")
))]
compile_error!(
    "`voip-relay-native` drives the relay media stack over a Tokio UDP socket and does not build \
     on wasm32/espidf. Enable `voip-mlow` (or `voip-encoded`) without it and supply your own \
     `RelayTransportProvider` through `Client::set_relay_transport_provider` -- in a browser an \
     `RTCPeerConnection` with a pre-negotiated DataChannel reaches the same relay."
);

pub mod audio;
pub(crate) mod call_ingress;
pub(crate) mod call_link;
pub(crate) mod call_link_pending;
pub mod direct;
mod direct_client;
pub(crate) use direct_client::LeaveObserver;
pub(crate) mod direct_control;
pub mod direct_ingress;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod direct_tests;
pub mod driver;
mod events;
pub mod facade;
pub(crate) mod group_control;
pub mod registry;
pub mod session;
mod state;
// Not gated, and its own docs say why.
pub mod transport;
pub mod video;

pub use state::collections;

pub(crate) use state::Voip;

pub use audio::{AudioSink, AudioSource, EncodedAudioSink, EncodedAudioSource};
pub use events::CallEvents;
pub use facade::{
    AcceptCall, CallHandle, CallLinkCall, CallTermination, GroupBoundCall, OutgoingCall,
    OutgoingGroupCall, ReadyAcceptCall, ReadyCallLinkCall, ReadyGroupBoundCall, ReadyOutgoingCall,
    ReadyOutgoingGroupCall, VIDEO_UPGRADE_TIMEOUT,
};
pub use video::{TimedVideoFrame, VideoFrame, VideoOrientation, VideoSink, VideoSource};
// Surface core types carried by the facade next to the builders and handle that expose them.
// The audio format types and the encoded payload live in the neutral contract now; the engine-only
// aliases come from `wacore::voip` and are gated with it.
#[cfg(feature = "voip-engine-wacore")]
pub use wacore::voip::{
    AudioConfig, OpusMlowPacketError, depacketize_opus_from_mlow, packetize_opus_for_mlow,
};
pub use wacore::voip_control::{
    MediaAudioCodec as AudioCodec, MediaAudioFormat as AudioFormat, MediaAudioIo as AudioIo,
    MediaAudioRtpProfile as AudioRtpProfile, MediaEncodedFrame as EncodedAudioFrame,
};
// `KeyframeUrgency` is a parameter of `CallHandle::request_peer_keyframe`, so a consumer
// cannot call it without naming the type.
pub use wacore::voip_control::group::{GroupCallState, GroupStateApply};
pub use wacore::voip_control::{
    CallEvent, MediaKeyframeUrgency as KeyframeUrgency,
    MediaVideoUpgradeToken as VideoUpgradeToken, VideoFecConfig,
};
// The platform transport seam, beside the facade that consults it: a consumer installing one
// through `Client::set_relay_transport_provider` reaches for the whole set below, and having to
// name `wacore` for them while naming `whatsapp_rust` for the call is a paper cut on the one path
// this crate now asks a platform to implement.
pub use wacore::voip_control::transport::{
    RelayEndpointParams, RelayResult, RelayTransport, RelayTransportError, RelayTransportErrorKind,
    RelayTransportEvent, RelayTransportFactory, RelayTransportProvider,
};
// `CallEvent::PeerVideoStateChanged` carries this; surface it next to CallEvent (it lives in wacore).
pub use wacore::types::call::VideoState;
pub use wacore::types::group_call::{
    CallLink, CallLinkJoin, CallLinkMedia, CallLinkPreview, GROUP_CALL_MAX_PARTICIPANTS,
    GroupCallDevice, GroupCallEncRekey, GroupCallParticipant, GroupCallRelay,
    GroupCallRelayEndpoint, GroupCallUpdate, ScreenShare, ScreenShareState, WaitingRoom,
    WaitingRoomUser,
};
