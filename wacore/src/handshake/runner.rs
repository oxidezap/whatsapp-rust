use log::{debug, info, warn};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

use crate::net::{Transport, TransportEvent};
use crate::runtime::{Runtime, timeout as rt_timeout};
use crate::store::Device;
use wacore_binary::consts::WA_CONN_HEADER;
use wacore_noise::{
    HandshakeError as CoreHandshakeError, IkHandshakeState, IkKemFsHandshakeState,
    IkKemFsServerHelloOutcome, IkServerHelloOutcome, MLKEM512_PUBLIC_KEY_LEN, NoiseCertPolicy,
    NoiseCipher, NoiseError, VerifiedServerCertChain, XxClientFinish, XxFallbackHandshakeState,
    XxHandshakeState, XxKemFsClientFinish, XxKemFsFallbackHandshakeState, XxKemFsHandshakeState,
    handshake_header,
};

pub const NOISE_HANDSHAKE_RESPONSE_TIMEOUT: Duration = Duration::from_secs(20);

/// One IK failure per process before falling back to XX (matches WA Web).
pub const IK_FAILURE_THRESHOLD: u32 = 1;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum HandshakeError {
    #[error("Mobile-bound devices require an explicitly configured mobile handshake")]
    MobileDeviceRequiresProfile,
    #[cfg(feature = "mobile")]
    #[error("Mobile handshake error: {0}")]
    Mobile(#[from] crate::mobile::MobileSessionError),
    #[error("Transport error: {0}")]
    Transport(#[from] crate::net::TransportError),
    #[error("Framing error: {0}")]
    Framing(#[from] NoiseError),
    #[error("Core handshake error: {0}")]
    Core(#[from] CoreHandshakeError),
    #[error("Timed out waiting for handshake response")]
    Timeout,
    /// Producer side of `transport_events` was dropped; distinct from a
    /// timeout because nothing more will ever arrive on the channel,
    /// regardless of how long we wait. Surfaced separately so callers can
    /// log it accurately and so retry policies that pace themselves on
    /// timeout don't silently swallow a teardown.
    #[error("Transport event stream closed before handshake completed")]
    StreamClosed,
    #[error("Disconnected during handshake")]
    Disconnected,
    #[error("Unexpected event during handshake: {0}")]
    UnexpectedEvent(String),
}

impl HandshakeError {
    /// The handshake ran out of time, as opposed to being torn down.
    pub fn is_timeout(&self) -> bool {
        match self {
            HandshakeError::Timeout => true,
            #[cfg(feature = "mobile")]
            HandshakeError::Mobile(_) => false,
            HandshakeError::MobileDeviceRequiresProfile
            | HandshakeError::Transport(_)
            | HandshakeError::Framing(_)
            | HandshakeError::Core(_)
            | HandshakeError::StreamClosed
            | HandshakeError::Disconnected
            | HandshakeError::UnexpectedEvent(_) => false,
        }
    }

    /// Transient errors that are expected during reconnect and will resolve
    /// on retry. These never invalidate the cached server static.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Transport(_) | Self::Timeout | Self::Disconnected | Self::StreamClosed
        )
    }

    /// Crypto-fatal: a cached server static or cert chain is no longer
    /// trustworthy. The orchestration layer must clear the IK cache and
    /// fall back to XX on the next attempt.
    pub fn is_crypto_fatal(&self) -> bool {
        let Self::Core(inner) = self else {
            return false;
        };
        match inner {
            CoreHandshakeError::Noise(NoiseError::Decrypt(_))
            | CoreHandshakeError::Noise(NoiseError::CiphertextTooShort)
            | CoreHandshakeError::Noise(NoiseError::InvalidKeyLength { .. }) => true,
            CoreHandshakeError::CertVerification(_) => true,
            CoreHandshakeError::IncompleteResponse
            | CoreHandshakeError::InvalidLength { .. }
            | CoreHandshakeError::InvalidKeyLength
            | CoreHandshakeError::ProtoDecode(_) => true,
            CoreHandshakeError::Crypto(_)
            | CoreHandshakeError::Noise(NoiseError::Encrypt(_))
            | CoreHandshakeError::Noise(NoiseError::HkdfExpandFailed)
            | CoreHandshakeError::Noise(NoiseError::InvalidPatternLength { .. })
            | CoreHandshakeError::Noise(NoiseError::CounterExhausted)
            | CoreHandshakeError::Noise(NoiseError::FrameTooLarge { .. }) => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, HandshakeError>;

/// Pattern picked at the start of a handshake based on cached state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakePattern {
    /// Cold start / pairing / forced fallback after an earlier IK failure.
    Xx,
    /// Cached server static + valid cert chain available; attempt IK.
    Ik([u8; 32]),
}

pub fn select_pattern(
    device: &Device,
    ik_failures: u32,
    now_secs: i64,
    cert_policy: NoiseCertPolicy,
) -> HandshakePattern {
    if !cert_policy.reuse_cached_chain() {
        return HandshakePattern::Xx;
    }
    if !device.is_registered() {
        return HandshakePattern::Xx;
    }
    if ik_failures >= IK_FAILURE_THRESHOLD {
        return HandshakePattern::Xx;
    }
    let Some(chain) = device.server_cert_chain.as_ref() else {
        return HandshakePattern::Xx;
    };
    if !chain.signature_verified {
        return HandshakePattern::Xx;
    }
    if now_secs < chain.leaf.not_before
        || now_secs < chain.intermediate.not_before
        || now_secs >= chain.leaf.not_after
        || now_secs >= chain.intermediate.not_after
    {
        return HandshakePattern::Xx;
    }
    HandshakePattern::Ik(chain.leaf.key)
}

/// `server_cert_chain` is `Some` for an XX / XX-fallback chain whose
/// signatures were actually checked, and `None` for IK Continue (on-disk
/// cache stays authoritative) or a bypass-accepted chain (nothing trusted
/// to persist).
pub struct HandshakeSuccess {
    pub write_cipher: NoiseCipher,
    pub read_cipher: NoiseCipher,
    pub server_cert_chain: Option<VerifiedServerCertChain>,
}

#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.conn.handshake.xx", level = "debug", skip_all, err(Debug))
)]
pub async fn run_xx_handshake(
    runtime: &Arc<dyn Runtime>,
    device: &Device,
    transport: Arc<dyn Transport>,
    transport_events: &mut async_channel::Receiver<TransportEvent>,
    cert_policy: NoiseCertPolicy,
) -> Result<HandshakeSuccess> {
    if device.mobile_session.is_some() {
        return Err(HandshakeError::MobileDeviceRequiresProfile);
    }
    let client_payload = waproto::codec::client_payload_to_vec(&device.get_client_payload());
    let handshake_state = XxHandshakeState::new_with_cert_policy(
        device.noise_key.clone(),
        client_payload,
        &WA_CONN_HEADER,
        cert_policy,
    )?;
    let mut frame_decoder = crate::framing::FrameDecoder::new();

    let client_hello_bytes = handshake_state.build_client_hello()?;
    send_first_handshake_message(&transport, device, &client_hello_bytes).await?;

    let resp_frame = recv_frame(runtime, transport_events, &mut frame_decoder).await?;
    debug!("[socket] openChatSocket rcv hello");

    let client_finish = handshake_state.into_client_finish(&resp_frame)?;

    debug!("[socket] continueFullHandshakeCore client finish and deriving secrets");
    let success = send_xx_client_finish(&transport, client_finish).await?;
    info!("Handshake complete (XX), switching to encrypted communication");
    Ok(success)
}

#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.conn.handshake.ik", level = "debug", skip_all, err(Debug))
)]
pub async fn run_ik_handshake(
    runtime: &Arc<dyn Runtime>,
    device: &Device,
    server_static_pub: [u8; 32],
    transport: Arc<dyn Transport>,
    transport_events: &mut async_channel::Receiver<TransportEvent>,
    fallback_taken: &mut bool,
    cert_policy: NoiseCertPolicy,
) -> Result<HandshakeSuccess> {
    if device.mobile_session.is_some() {
        return Err(HandshakeError::MobileDeviceRequiresProfile);
    }
    let client_payload = waproto::codec::client_payload_to_vec(&device.get_client_payload());
    let ik = IkHandshakeState::new(
        device.noise_key.clone(),
        server_static_pub,
        client_payload,
        &WA_CONN_HEADER,
    )?;
    let mut frame_decoder = crate::framing::FrameDecoder::new();

    debug!("[socket] resumeNoiseHandshake send hello");
    let awaiting = {
        let (client_hello, awaiting) = ik.into_client_hello()?;
        send_first_handshake_message(&transport, device, &client_hello).await?;
        awaiting
    };

    let resp_frame = recv_frame(runtime, transport_events, &mut frame_decoder).await?;
    debug!("[socket] resumeNoiseHandshake rcv hello");

    match awaiting.read_server_hello(&resp_frame)? {
        IkServerHelloOutcome::Continue(out) => {
            debug!("[socket] resumeNoiseHandshake deriving secrets");
            info!("Handshake complete (IK), switching to encrypted communication");
            Ok(HandshakeSuccess {
                write_cipher: out.write_cipher,
                read_cipher: out.read_cipher,
                server_cert_chain: None,
            })
        }
        IkServerHelloOutcome::Fallback(inputs) => {
            *fallback_taken = true;
            debug!(
                "[socket] resumeNoiseHandshake failed: serverStaticCiphertext not null: \
                 doFallbackHandshake continuing handshake with given server hello"
            );
            let fb = XxFallbackHandshakeState::from_ik_failure_with_cert_policy(
                *inputs,
                &WA_CONN_HEADER,
                cert_policy,
            )?;
            let client_finish = fb.into_client_finish()?;
            debug!(
                "[socket] continueFullHandshakeCore client finish and deriving secrets (XXfallback)"
            );
            let success = send_xx_client_finish(&transport, client_finish).await?;
            info!("Handshake complete (XXfallback), switching to encrypted communication");
            Ok(success)
        }
    }
}

async fn send_xx_client_finish(
    transport: &Arc<dyn Transport>,
    client_finish: XxClientFinish,
) -> Result<HandshakeSuccess> {
    let framed = crate::framing::encode_frame(client_finish.message(), None)?;
    transport.send(bytes::Bytes::from(framed)).await?;

    let outcome = client_finish.finish()?;
    Ok(HandshakeSuccess {
        write_cipher: outcome.write_cipher,
        read_cipher: outcome.read_cipher,
        server_cert_chain: outcome.server_cert_chain,
    })
}

/// Completed post-quantum Noise handshake (`XXkem-FS`, `IKkem-FS`, or
/// `XXkem-FSfallback`).
///
/// `server_static_pub` and `server_mlkem512_pub` are `Some` after `XXkem-FS`
/// or `XXkem-FSfallback` so callers can cache them for subsequent `IKkem-FS`
/// 0-RTT resumptions, and `None` when `IKkem-FS` resumed cleanly.
pub struct PqHandshakeSuccess {
    pub write_cipher: NoiseCipher,
    pub read_cipher: NoiseCipher,
    pub server_cert_chain: Option<VerifiedServerCertChain>,
    pub server_static_pub: Option<[u8; 32]>,
    pub server_mlkem512_pub: Option<[u8; MLKEM512_PUBLIC_KEY_LEN]>,
}

/// Execute `Noise_XXkem-FS_25519_MLKEM512_AESGCM_SHA256` over `transport`.
pub async fn run_xxkem_fs_handshake(
    runtime: &Arc<dyn Runtime>,
    device: &Device,
    transport: Arc<dyn Transport>,
    transport_events: &mut async_channel::Receiver<TransportEvent>,
    cert_policy: NoiseCertPolicy,
) -> Result<PqHandshakeSuccess> {
    if device.mobile_session.is_some() {
        return Err(HandshakeError::MobileDeviceRequiresProfile);
    }
    let client_payload = waproto::codec::client_payload_to_vec(&device.get_client_payload());
    let handshake_state = XxKemFsHandshakeState::new_with_cert_policy(
        device.noise_key.clone(),
        client_payload,
        &WA_CONN_HEADER,
        cert_policy,
    )?;
    let mut frame_decoder = crate::framing::FrameDecoder::new();

    let client_hello_bytes = handshake_state.build_client_hello()?;
    send_first_handshake_message(&transport, device, &client_hello_bytes).await?;

    let resp_frame = recv_frame(runtime, transport_events, &mut frame_decoder).await?;
    let client_finish = handshake_state.into_client_finish(&resp_frame)?;
    let success = send_pq_xx_client_finish(&transport, client_finish).await?;
    info!("Handshake complete (XXkem-FS), switching to encrypted communication");
    Ok(success)
}

/// Execute `Noise_IKkem-FS+X25519+MLKEM512+AESGCM256+SHA256` over `transport`,
/// transparently falling back to `Noise_XXkem-FSfallback_25519_MLKEM512_AESGCM_SHA256`
/// when `ServerHello.static` is present.
#[allow(clippy::too_many_arguments)]
pub async fn run_ikkem_fs_handshake(
    runtime: &Arc<dyn Runtime>,
    device: &Device,
    server_static_pub: [u8; 32],
    server_mlkem512_pub: [u8; MLKEM512_PUBLIC_KEY_LEN],
    transport: Arc<dyn Transport>,
    transport_events: &mut async_channel::Receiver<TransportEvent>,
    fallback_taken: &mut bool,
    cert_policy: NoiseCertPolicy,
) -> Result<PqHandshakeSuccess> {
    if device.mobile_session.is_some() {
        return Err(HandshakeError::MobileDeviceRequiresProfile);
    }
    let client_payload = waproto::codec::client_payload_to_vec(&device.get_client_payload());
    let ik = IkKemFsHandshakeState::new(
        device.noise_key.clone(),
        server_static_pub,
        server_mlkem512_pub,
        client_payload,
        &WA_CONN_HEADER,
    )?;
    let mut frame_decoder = crate::framing::FrameDecoder::new();

    let awaiting = {
        let (client_hello, awaiting) = ik.into_client_hello()?;
        send_first_handshake_message(&transport, device, &client_hello).await?;
        awaiting
    };

    let resp_frame = recv_frame(runtime, transport_events, &mut frame_decoder).await?;
    match awaiting.read_server_hello(&resp_frame)? {
        IkKemFsServerHelloOutcome::Continue(out) => {
            info!("Handshake complete (IKkem-FS), switching to encrypted communication");
            Ok(PqHandshakeSuccess {
                write_cipher: out.write_cipher,
                read_cipher: out.read_cipher,
                server_cert_chain: None,
                server_static_pub: None,
                server_mlkem512_pub: None,
            })
        }
        IkKemFsServerHelloOutcome::Fallback(inputs) => {
            *fallback_taken = true;
            let fb = XxKemFsFallbackHandshakeState::from_ik_failure_with_cert_policy(
                *inputs,
                &WA_CONN_HEADER,
                cert_policy,
            )?;
            let client_finish = fb.into_client_finish()?;
            let success = send_pq_xx_client_finish(&transport, client_finish).await?;
            info!("Handshake complete (XXkem-FSfallback), switching to encrypted communication");
            Ok(success)
        }
    }
}

async fn send_pq_xx_client_finish(
    transport: &Arc<dyn Transport>,
    client_finish: XxKemFsClientFinish,
) -> Result<PqHandshakeSuccess> {
    let framed = crate::framing::encode_frame(client_finish.message(), None)?;
    transport.send(bytes::Bytes::from(framed)).await?;

    let outcome = client_finish.finish()?;
    Ok(PqHandshakeSuccess {
        write_cipher: outcome.write_cipher,
        read_cipher: outcome.read_cipher,
        server_cert_chain: outcome.server_cert_chain,
        server_static_pub: Some(outcome.server_static_pub),
        server_mlkem512_pub: Some(outcome.server_mlkem512_pub),
    })
}

pub async fn send_first_handshake_message(
    transport: &Arc<dyn Transport>,
    device: &Device,
    payload_bytes: &[u8],
) -> Result<()> {
    let (header, used_edge_routing) = handshake_header(device.edge_routing_info.as_deref());
    if used_edge_routing {
        debug!("Sending edge routing pre-intro for optimized reconnection");
    } else if device.edge_routing_info.is_some() {
        warn!("Edge routing info provided but not used (possibly too large)");
    }
    let framed = crate::framing::encode_frame(payload_bytes, Some(&header))?;
    transport.send(bytes::Bytes::from(framed)).await?;
    Ok(())
}

pub async fn recv_frame(
    runtime: &Arc<dyn Runtime>,
    transport_events: &mut async_channel::Receiver<TransportEvent>,
    frame_decoder: &mut crate::framing::FrameDecoder,
) -> Result<bytes::BytesMut> {
    recv_frame_with_limit(
        runtime,
        transport_events,
        frame_decoder,
        crate::framing::FRAME_MAX_SIZE - 1,
    )
    .await
}

/// Apply a handshake-specific payload budget as soon as its prefix is available.
pub async fn recv_frame_with_limit(
    runtime: &Arc<dyn Runtime>,
    transport_events: &mut async_channel::Receiver<TransportEvent>,
    frame_decoder: &mut crate::framing::FrameDecoder,
    max_payload_len: usize,
) -> Result<bytes::BytesMut> {
    let assemble = async {
        loop {
            if let Some(got) = frame_decoder.pending_frame_len()
                && got > max_payload_len
            {
                return Err(NoiseError::FrameTooLarge {
                    max: max_payload_len,
                    got,
                }
                .into());
            }
            if let Some(frame) = frame_decoder.decode_frame() {
                return Ok(frame);
            }
            match transport_events.recv().await {
                Ok(TransportEvent::DataReceived(data)) => {
                    frame_decoder.feed_owned(data);
                }
                Ok(TransportEvent::Connected) => continue,
                Ok(TransportEvent::Disconnected(reason)) => {
                    debug!("Transport disconnected during handshake: {reason}");
                    return Err(HandshakeError::Disconnected);
                }
                Err(_) => return Err(HandshakeError::StreamClosed),
            }
        }
    };
    match rt_timeout(&**runtime, NOISE_HANDSHAKE_RESPONSE_TIMEOUT, assemble).await {
        Ok(result) => result,
        Err(_) => Err(HandshakeError::Timeout),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod mobile_boundary_tests {
    use super::*;
    use crate::runtime::{AbortHandle, BoxFuture};
    use crate::store::{MobileDeviceKeys, MobileSessionBinding, StoredMobilePlatform};

    struct NoRuntime;
    impl Runtime for NoRuntime {
        fn spawn(&self, _: BoxFuture<'static, ()>) -> AbortHandle {
            panic!("rejected handshake must not spawn")
        }
        fn sleep(&self, _: Duration) -> BoxFuture<'static, ()> {
            panic!("rejected handshake must not wait")
        }
        fn spawn_blocking(&self, _: Box<dyn FnOnce() + Send + 'static>) -> BoxFuture<'static, ()> {
            panic!("rejected handshake must not perform blocking work")
        }
        fn yield_now(&self) -> Option<BoxFuture<'static, ()>> {
            panic!("rejected handshake must not yield")
        }
    }

    struct NoTransport;
    #[async_trait::async_trait]
    impl Transport for NoTransport {
        async fn send(
            &self,
            _: bytes::Bytes,
        ) -> std::result::Result<(), crate::net::TransportError> {
            panic!("mobile credentials must never be sent by the Web runner")
        }
        async fn disconnect(&self) {
            panic!("rejected handshake must leave the supplied transport untouched")
        }
    }

    #[test]
    fn web_runners_reject_mobile_bound_devices_before_io_with_mobile_feature_off_too() {
        let keys = Device::new();
        let binding = MobileSessionBinding::new(
            [1; 32],
            keys.mobile_identity_hash(),
            StoredMobilePlatform::Android,
            vec![],
            None,
        )
        .unwrap();
        let device = MobileDeviceKeys {
            registration_id: keys.registration_id,
            noise_key: keys.noise_key,
            identity_key: keys.identity_key,
            signed_pre_key: keys.signed_pre_key,
            signed_pre_key_id: keys.signed_pre_key_id,
            signed_pre_key_signature: keys.signed_pre_key_signature,
            adv_secret_key: keys.adv_secret_key,
        }
        .into_device(binding)
        .unwrap();
        let runtime: Arc<dyn Runtime> = Arc::new(NoRuntime);
        let transport: Arc<dyn Transport> = Arc::new(NoTransport);
        let (_sender, mut events) = async_channel::unbounded();
        futures::executor::block_on(async {
            let error = run_xx_handshake(
                &runtime,
                &device,
                transport.clone(),
                &mut events,
                NoiseCertPolicy::Strict,
            )
            .await
            .err()
            .unwrap();
            assert!(matches!(error, HandshakeError::MobileDeviceRequiresProfile));
            assert!(!error.is_timeout());
            assert!(!error.is_transient());
            assert!(!error.is_crypto_fatal());
            let mut fallback_taken = false;
            assert!(matches!(
                run_ik_handshake(
                    &runtime,
                    &device,
                    [2; 32],
                    transport,
                    &mut events,
                    &mut fallback_taken,
                    NoiseCertPolicy::Strict,
                )
                .await,
                Err(HandshakeError::MobileDeviceRequiresProfile)
            ));
            assert!(!fallback_taken);
        });
    }
}
