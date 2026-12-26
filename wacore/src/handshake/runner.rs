use log::{debug, info, warn};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

use crate::net::{Transport, TransportEvent};
use crate::runtime::{Runtime, timeout as rt_timeout};
use crate::store::Device;
use crate::types::byte_roles::NoiseCertKey;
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
    Ik(NoiseCertKey),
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

/// Coalesced bytes are the rare path; boxing keeps every handshake and
/// read-loop future that carries them at one word instead of a `Bytes`.
fn boxed_buffered(buffered: bytes::Bytes) -> Option<Box<bytes::Bytes>> {
    (!buffered.is_empty()).then(|| Box::new(buffered))
}

/// `server_cert_chain` is `Some` for an XX / XX-fallback chain whose
/// signatures were actually checked, and `None` for IK Continue (on-disk
/// cache stays authoritative) or a bypass-accepted chain (nothing trusted
/// to persist).
pub struct HandshakeSuccess {
    pub write_cipher: NoiseCipher,
    pub read_cipher: NoiseCipher,
    pub server_cert_chain: Option<VerifiedServerCertChain>,
    /// Bytes read after ServerHello. Feed these into the transport frame
    /// decoder before processing further transport events: on a byte-stream
    /// transport the first encrypted frame can arrive coalesced with the
    /// ServerHello, and dropping it desyncs the read counter for good.
    pub buffered_bytes: Option<Box<bytes::Bytes>>,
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
    let handshake_state = XxHandshakeState::new(
        device.noise_key.clone(),
        client_payload,
        &WA_CONN_HEADER,
        cert_policy,
        &mut rand::rng(),
    )?;
    let mut frame_decoder = crate::framing::FrameDecoder::new();

    let client_hello_bytes = handshake_state.build_client_hello()?;
    send_first_handshake_message(&transport, device, &client_hello_bytes).await?;

    let resp_frame = recv_frame(runtime, transport_events, &mut frame_decoder).await?;
    let buffered_bytes = boxed_buffered(frame_decoder.take_buffered());
    debug!("[socket] openChatSocket rcv hello");

    let client_finish = handshake_state.into_client_finish(&resp_frame)?;

    debug!("[socket] continueFullHandshakeCore client finish and deriving secrets");
    let success = send_xx_client_finish(&transport, client_finish, buffered_bytes).await?;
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
    server_static_pub: NoiseCertKey,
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
        server_static_pub.into_bytes(),
        client_payload,
        &WA_CONN_HEADER,
        &mut rand::rng(),
    )?;
    let mut frame_decoder = crate::framing::FrameDecoder::new();

    debug!("[socket] resumeNoiseHandshake send hello");
    let awaiting = {
        let (client_hello, awaiting) = ik.into_client_hello()?;
        send_first_handshake_message(&transport, device, &client_hello).await?;
        awaiting
    };

    let resp_frame = recv_frame(runtime, transport_events, &mut frame_decoder).await?;
    let buffered_bytes = boxed_buffered(frame_decoder.take_buffered());
    debug!("[socket] resumeNoiseHandshake rcv hello");

    match awaiting.read_server_hello(&resp_frame)? {
        IkServerHelloOutcome::Continue(out) => {
            debug!("[socket] resumeNoiseHandshake deriving secrets");
            info!("Handshake complete (IK), switching to encrypted communication");
            Ok(HandshakeSuccess {
                write_cipher: out.write_cipher,
                read_cipher: out.read_cipher,
                server_cert_chain: None,
                buffered_bytes,
            })
        }
        IkServerHelloOutcome::Fallback(inputs) => {
            *fallback_taken = true;
            debug!(
                "[socket] resumeNoiseHandshake failed: serverStaticCiphertext not null: \
                 doFallbackHandshake continuing handshake with given server hello"
            );
            let fb =
                XxFallbackHandshakeState::from_ik_failure(*inputs, &WA_CONN_HEADER, cert_policy)?;
            let client_finish = fb.into_client_finish()?;
            debug!(
                "[socket] continueFullHandshakeCore client finish and deriving secrets (XXfallback)"
            );
            let success = send_xx_client_finish(&transport, client_finish, buffered_bytes).await?;
            info!("Handshake complete (XXfallback), switching to encrypted communication");
            Ok(success)
        }
    }
}

async fn send_xx_client_finish(
    transport: &Arc<dyn Transport>,
    client_finish: XxClientFinish,
    buffered_bytes: Option<Box<bytes::Bytes>>,
) -> Result<HandshakeSuccess> {
    let framed = crate::framing::encode_frame(client_finish.message(), None)?;
    transport.send(bytes::Bytes::from(framed)).await?;

    let outcome = client_finish.finish()?;
    Ok(HandshakeSuccess {
        write_cipher: outcome.write_cipher,
        read_cipher: outcome.read_cipher,
        server_cert_chain: outcome.server_cert_chain,
        buffered_bytes,
    })
}

/// Resumption keys obtained together from a verified PQ handshake.
#[derive(Clone)]
pub struct PqResumptionCredentials {
    cert_chain: VerifiedServerCertChain,
    server_mlkem512_pub: [u8; MLKEM512_PUBLIC_KEY_LEN],
}

impl PqResumptionCredentials {
    fn is_usable_at(&self, now_secs: i64, cert_policy: NoiseCertPolicy) -> bool {
        cert_policy.reuse_cached_chain()
            && now_secs >= self.cert_chain.leaf_not_before
            && now_secs >= self.cert_chain.intermediate_not_before
            && now_secs < self.cert_chain.leaf_not_after
            && now_secs < self.cert_chain.intermediate_not_after
    }
}

/// Completed post-quantum Noise handshake.
pub struct PqHandshakeSuccess {
    pub write_cipher: NoiseCipher,
    pub read_cipher: NoiseCipher,
    /// Credentials issued by a signature-verified XXkem-FS or XXkem-FSfallback.
    /// A successful IKkem-FS resumption keeps the caller's existing credentials.
    pub resumption_credentials: Option<PqResumptionCredentials>,
    /// Bytes read after ServerHello. Feed these into the transport frame decoder
    /// before processing further transport events.
    pub buffered_bytes: Option<Box<bytes::Bytes>>,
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
    let handshake_state = XxKemFsHandshakeState::new(
        device.noise_key.clone(),
        client_payload,
        &WA_CONN_HEADER,
        cert_policy,
        &mut rand::rng(),
    )?;
    let mut frame_decoder = crate::framing::FrameDecoder::new();

    let client_hello_bytes = handshake_state.build_client_hello()?;
    send_first_handshake_message(&transport, device, &client_hello_bytes).await?;

    let resp_frame = recv_frame(runtime, transport_events, &mut frame_decoder).await?;
    let buffered_bytes = boxed_buffered(frame_decoder.take_buffered());
    let client_finish = handshake_state.into_client_finish(&resp_frame, &mut rand::rng())?;
    let success = send_pq_xx_client_finish(&transport, client_finish, buffered_bytes).await?;
    info!("Handshake complete (XXkem-FS), switching to encrypted communication");
    Ok(success)
}

/// Execute `Noise_IKkem-FS+X25519+MLKEM512+AESGCM256+SHA256` over `transport`,
/// transparently falling back to `Noise_XXkem-FSfallback_25519_MLKEM512_AESGCM_SHA256`
/// when `ServerHello.static` is present.
///
/// `resumption` bundles the verified certificate chain with both server
/// keys. The bundle is checked against the current wall time and the
/// certificate policy before any 0-RTT payload is built. Stale or
/// out-of-window credentials, and a bypass policy, run a fresh `XXkem-FS`
/// instead of sending anything under the cached keys.
#[allow(clippy::too_many_arguments)]
pub async fn run_ikkem_fs_handshake(
    runtime: &Arc<dyn Runtime>,
    device: &Device,
    resumption: &PqResumptionCredentials,
    transport: Arc<dyn Transport>,
    transport_events: &mut async_channel::Receiver<TransportEvent>,
    fallback_taken: &mut bool,
    cert_policy: NoiseCertPolicy,
) -> Result<PqHandshakeSuccess> {
    if device.mobile_session.is_some() {
        return Err(HandshakeError::MobileDeviceRequiresProfile);
    }
    if !resumption.is_usable_at(runtime.wall_time_secs(), cert_policy) {
        debug!("PQ resumption credentials are not usable now, running fresh XXkem-FS");
        return run_xxkem_fs_handshake(runtime, device, transport, transport_events, cert_policy)
            .await;
    }
    let client_payload = waproto::codec::client_payload_to_vec(&device.get_client_payload());
    let ik = IkKemFsHandshakeState::new(
        device.noise_key.clone(),
        resumption.cert_chain.leaf_key,
        resumption.server_mlkem512_pub,
        client_payload,
        &WA_CONN_HEADER,
        &mut rand::rng(),
    )?;
    let mut frame_decoder = crate::framing::FrameDecoder::new();

    let awaiting = {
        let (client_hello, awaiting) = ik.into_client_hello(&mut rand::rng())?;
        send_first_handshake_message(&transport, device, &client_hello).await?;
        awaiting
    };

    let resp_frame = recv_frame(runtime, transport_events, &mut frame_decoder).await?;
    let buffered_bytes = boxed_buffered(frame_decoder.take_buffered());
    match awaiting.read_server_hello(&resp_frame)? {
        IkKemFsServerHelloOutcome::Continue(out) => {
            info!("Handshake complete (IKkem-FS), switching to encrypted communication");
            Ok(PqHandshakeSuccess {
                write_cipher: out.write_cipher,
                read_cipher: out.read_cipher,
                resumption_credentials: None,
                buffered_bytes,
            })
        }
        IkKemFsServerHelloOutcome::Fallback(inputs) => {
            *fallback_taken = true;
            let fb = XxKemFsFallbackHandshakeState::from_ik_failure(
                *inputs,
                &WA_CONN_HEADER,
                cert_policy,
            )?;
            let client_finish = fb.into_client_finish(&mut rand::rng())?;
            let success =
                send_pq_xx_client_finish(&transport, client_finish, buffered_bytes).await?;
            info!("Handshake complete (XXkem-FSfallback), switching to encrypted communication");
            Ok(success)
        }
    }
}

async fn send_pq_xx_client_finish(
    transport: &Arc<dyn Transport>,
    client_finish: XxKemFsClientFinish,
    buffered_bytes: Option<Box<bytes::Bytes>>,
) -> Result<PqHandshakeSuccess> {
    let framed = crate::framing::encode_frame(client_finish.message(), None)?;
    transport.send(bytes::Bytes::from(framed)).await?;

    let outcome = client_finish.finish()?;
    let resumption_credentials =
        outcome
            .server_cert_chain
            .map(|cert_chain| PqResumptionCredentials {
                cert_chain,
                server_mlkem512_pub: outcome.server_mlkem512_pub,
            });
    Ok(PqHandshakeSuccess {
        write_cipher: outcome.write_cipher,
        read_cipher: outcome.read_cipher,
        resumption_credentials,
        buffered_bytes,
    })
}

pub async fn send_first_handshake_message(
    transport: &Arc<dyn Transport>,
    device: &Device,
    payload_bytes: &[u8],
) -> Result<()> {
    let (header, used_edge_routing) = handshake_header(
        device
            .edge_routing_info
            .as_ref()
            .map(|info| info.as_slice()),
    );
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
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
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
            crate::types::byte_roles::EnvironmentHash::from_bytes([1; 32]),
            keys.mobile_identity_hash(),
            StoredMobilePlatform::Android,
            crate::types::byte_roles::MobileRegistrationContext::from_vec(vec![]),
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
                    NoiseCertKey::from_bytes([2; 32]),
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

#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(clippy::disallowed_methods)]
mod pq_runner_tests {
    use super::*;
    use crate::runtime::{AbortHandle, BoxFuture};
    use libcrux_ml_kem::mlkem512;
    use std::time::Duration;
    use wacore_libsignal::protocol::KeyPair;
    use wacore_noise::NoiseHandshake;
    use waproto::protobuf::{Message as _, MessageField};
    use waproto::whatsapp::{self as wa, HandshakeMessage};

    struct TokioTestRuntime;

    #[async_trait::async_trait]
    impl Runtime for TokioTestRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, future: BoxFuture<'static, ()>) -> AbortHandle {
            let handle = tokio::spawn(future);
            AbortHandle::new(move || handle.abort())
        }
        fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
            Box::pin(tokio::time::sleep(duration))
        }
        fn spawn_blocking(
            &self,
            task: Box<dyn FnOnce() + Send + 'static>,
        ) -> BoxFuture<'static, ()> {
            Box::pin(async move {
                let _ = tokio::task::spawn_blocking(task).await;
            })
        }
        fn yield_now(&self) -> Option<BoxFuture<'static, ()>> {
            None
        }
    }

    struct RecordingTransport {
        sent: async_channel::Sender<bytes::Bytes>,
    }

    #[async_trait::async_trait]
    impl Transport for RecordingTransport {
        async fn send(
            &self,
            data: bytes::Bytes,
        ) -> std::result::Result<(), crate::net::TransportError> {
            self.sent.send(data).await?;
            Ok(())
        }
        async fn disconnect(&self) {}
    }

    fn unframe_first(bytes: &[u8]) -> Vec<u8> {
        assert_eq!(&bytes[..4], &WA_CONN_HEADER);
        let len = u32::from_be_bytes([0, bytes[4], bytes[5], bytes[6]]) as usize;
        bytes[7..7 + len].to_vec()
    }

    fn unframe(bytes: &[u8]) -> Vec<u8> {
        let len = u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]) as usize;
        bytes[3..3 + len].to_vec()
    }

    fn cert_chain_bytes(server_static_pub: &[u8; 32]) -> Vec<u8> {
        use waproto::whatsapp::cert_chain::noise_certificate;
        let mut intermediate_details = noise_certificate::Details::default();
        intermediate_details.serial = Some(1);
        intermediate_details.issuer_serial = Some(0);
        intermediate_details.key = Some(vec![0xCC; 32]);
        intermediate_details.not_before = Some(1_700_000_000);
        intermediate_details.not_after = Some(1_900_000_000);
        let mut leaf_details = noise_certificate::Details::default();
        leaf_details.serial = Some(2);
        leaf_details.issuer_serial = Some(1);
        leaf_details.key = Some(server_static_pub.to_vec());
        leaf_details.not_before = Some(1_700_000_500);
        leaf_details.not_after = Some(1_899_999_500);
        let mut chain = wa::CertChain::default();
        chain.leaf = MessageField::some({
            let mut proto = wa::cert_chain::NoiseCertificate::default();
            proto.details = Some(leaf_details.encode_to_vec());
            proto.signature = Some(vec![0u8; 64]);
            proto
        });
        chain.intermediate = MessageField::some({
            let mut proto = wa::cert_chain::NoiseCertificate::default();
            proto.details = Some(intermediate_details.encode_to_vec());
            proto.signature = Some(vec![0u8; 64]);
            proto
        });
        chain.encode_to_vec()
    }

    struct PqServer {
        identity: KeyPair,
        kem_priv: mlkem512::MlKem512PrivateKey,
        kem_pub: [u8; MLKEM512_PUBLIC_KEY_LEN],
        cert_chain: Vec<u8>,
    }

    impl PqServer {
        fn new() -> Self {
            let identity = KeyPair::generate(&mut rand::rng());
            let server_static_pub: [u8; 32] = *identity.public_key.public_key_bytes();
            let (kem_priv, kem_pub) = mlkem512::generate_key_pair([0x5A; 64]).into_parts();
            let cert_chain = cert_chain_bytes(&server_static_pub);
            Self {
                identity,
                kem_priv,
                kem_pub: *kem_pub.as_slice(),
                cert_chain,
            }
        }

        fn static_pub(&self) -> [u8; 32] {
            *self.identity.public_key.public_key_bytes()
        }

        fn server_hello_payload(&self) -> Vec<u8> {
            let mut out = Vec::with_capacity(814 + self.cert_chain.len());
            out.push(0x01);
            out.extend_from_slice(&8u16.to_be_bytes());
            out.extend_from_slice(b"MLKEM512");
            out.push(0x02);
            out.extend_from_slice(&(MLKEM512_PUBLIC_KEY_LEN as u16).to_be_bytes());
            out.extend_from_slice(&self.kem_pub);
            out.extend_from_slice(&self.cert_chain);
            out
        }

        fn respond_xx(
            &self,
            pattern: &str,
            client_hello_bytes: &[u8],
        ) -> (Vec<u8>, NoiseHandshake, KeyPair) {
            let msg = waproto::codec::handshake_message_decode(client_hello_bytes).unwrap();
            let ch = msg.client_hello.into_option().unwrap();
            let ce_pub: [u8; 32] = ch.ephemeral.unwrap().try_into().unwrap();
            let se_kp = KeyPair::generate(&mut rand::rng());
            let mut nh = NoiseHandshake::new(pattern, &WA_CONN_HEADER).unwrap();
            nh.authenticate(&ce_pub);
            nh.authenticate(se_kp.public_key.public_key_bytes());
            nh.mix_shared_secret(se_kp.private_key.serialize(), &ce_pub)
                .unwrap();
            let enc_s = nh
                .encrypt(self.identity.public_key.public_key_bytes())
                .unwrap();
            nh.mix_shared_secret(self.identity.private_key.serialize(), &ce_pub)
                .unwrap();
            let enc_payload = nh.encrypt(&self.server_hello_payload()).unwrap();
            let mut sh_body = wa::handshake_message::ServerHello::default();
            sh_body.ephemeral = Some(se_kp.public_key.public_key_bytes().to_vec());
            sh_body.r#static = Some(enc_s);
            sh_body.payload = Some(enc_payload);
            let mut sh = HandshakeMessage::default();
            sh.server_hello = MessageField::some(sh_body);
            (waproto::codec::handshake_message_to_vec(&sh), nh, se_kp)
        }

        fn finish_xx(
            &self,
            mut nh: NoiseHandshake,
            se_kp: &KeyPair,
            client_finish_bytes: &[u8],
        ) -> (NoiseCipher, NoiseCipher, Vec<u8>) {
            let msg = waproto::codec::handshake_message_decode(client_finish_bytes).unwrap();
            let cf = msg.client_finish.into_option().unwrap();
            let ct: [u8; 768] = cf.extended_ciphertext.unwrap().try_into().unwrap();
            let ss =
                mlkem512::decapsulate(&self.kem_priv, &mlkem512::MlKem512Ciphertext::from(&ct));
            nh.authenticate(&ct);
            nh.mix_into_key(&ss[..]).unwrap();
            let cs: [u8; 32] = nh
                .decrypt(&cf.r#static.unwrap())
                .unwrap()
                .try_into()
                .unwrap();
            nh.mix_shared_secret(se_kp.private_key.serialize(), &cs)
                .unwrap();
            let payload = nh.decrypt(&cf.payload.unwrap()).unwrap();
            let (first, second) = nh.finish().unwrap();
            // split is role-agnostic: the initiator writes with the first
            // key, so the responder reads with it and writes with the second.
            (second, first, payload)
        }

        fn respond_ikkem(&self, client_hello_bytes: &[u8]) -> (Vec<u8>, NoiseCipher, NoiseCipher) {
            let msg = waproto::codec::handshake_message_decode(client_hello_bytes).unwrap();
            let ch = msg.client_hello.into_option().unwrap();
            assert_eq!(
                ch.pq_mode,
                Some(wa::handshake_message::HandshakePqMode::IKKEM_FS)
            );
            assert!(ch.r#static.is_none());
            let ce_pub: [u8; 32] = ch.ephemeral.unwrap().try_into().unwrap();
            let ext_ct = ch.extended_ciphertext.unwrap();
            assert_eq!(ext_ct.len(), 771);
            assert_eq!(&ext_ct[1..3], &768u16.to_be_bytes());
            let ct1: [u8; 768] = ext_ct[3..].try_into().unwrap();
            let ext_eph = ch.extended_ephemeral.unwrap();
            assert_eq!(ext_eph.len(), 805);
            assert_eq!(&ext_eph[1..3], &802u16.to_be_bytes());
            let eph_payload = &ext_eph[3..];
            assert_eq!(&eph_payload[..2], &[0x11, 0x00]);
            let ckem_eph_pub: [u8; MLKEM512_PUBLIC_KEY_LEN] = eph_payload[2..].try_into().unwrap();

            let mut nh = NoiseHandshake::new(
                wacore_binary::consts::NOISE_PATTERN_IKKEM_FS,
                &WA_CONN_HEADER,
            )
            .unwrap();
            nh.authenticate(self.identity.public_key.public_key_bytes());
            nh.authenticate(&ce_pub);
            let ss1 =
                mlkem512::decapsulate(&self.kem_priv, &mlkem512::MlKem512Ciphertext::from(&ct1));
            nh.authenticate(&ct1);
            nh.mix_into_key(&ss1[..]).unwrap();
            nh.authenticate(eph_payload);
            nh.mix_shared_secret(self.identity.private_key.serialize(), &ce_pub)
                .unwrap();
            let combined = nh.decrypt(&ch.payload.unwrap()).unwrap();
            let cs: [u8; 32] = combined[..32].try_into().unwrap();
            nh.mix_shared_secret(self.identity.private_key.serialize(), &cs)
                .unwrap();

            let se_kp = KeyPair::generate(&mut rand::rng());
            nh.authenticate(se_kp.public_key.public_key_bytes());
            let pk = mlkem512::MlKem512PublicKey::from(&ckem_eph_pub);
            let (ct2, ss2) = mlkem512::encapsulate(&pk, [9u8; 32]);
            nh.authenticate(ct2.as_slice());
            nh.mix_into_key(&ss2[..]).unwrap();
            nh.mix_shared_secret(se_kp.private_key.serialize(), &ce_pub)
                .unwrap();
            nh.mix_shared_secret(se_kp.private_key.serialize(), &cs)
                .unwrap();
            let enc_sp = nh.encrypt(&[]).unwrap();

            let mut ct2_tlv = Vec::with_capacity(771);
            ct2_tlv.push(0x04);
            ct2_tlv.extend_from_slice(&768u16.to_be_bytes());
            ct2_tlv.extend_from_slice(ct2.as_slice());

            let mut sh_body = wa::handshake_message::ServerHello::default();
            sh_body.ephemeral = Some(se_kp.public_key.public_key_bytes().to_vec());
            sh_body.payload = Some(enc_sp);
            sh_body.extended_ciphertext = Some(ct2_tlv);
            let mut sh = HandshakeMessage::default();
            sh.server_hello = MessageField::some(sh_body);
            let (first, second) = nh.finish().unwrap();
            (waproto::codec::handshake_message_to_vec(&sh), second, first)
        }
    }

    fn assert_cross_decrypt(
        client_write: &NoiseCipher,
        client_read: &NoiseCipher,
        server_write: &NoiseCipher,
        server_read: &NoiseCipher,
    ) {
        let mut c2s = client_write
            .encrypt_with_counter(0, b"client to server")
            .unwrap();
        server_read
            .decrypt_in_place_with_counter(0, &mut c2s)
            .unwrap();
        assert_eq!(c2s.as_slice(), b"client to server");
        let mut s2c = server_write
            .encrypt_with_counter(0, b"server to client")
            .unwrap();
        client_read
            .decrypt_in_place_with_counter(0, &mut s2c)
            .unwrap();
        assert_eq!(s2c.as_slice(), b"server to client");
    }

    #[tokio::test]
    async fn xxkem_fs_under_bypass_withholds_unverified_resumption_keys() {
        let server = PqServer::new();
        let device = Device::new();
        let runtime: Arc<dyn Runtime> = Arc::new(TokioTestRuntime);
        let (sent_tx, sent_rx) = async_channel::bounded::<bytes::Bytes>(8);
        let transport: Arc<dyn Transport> = Arc::new(RecordingTransport { sent: sent_tx });
        let (events_tx, mut events_rx) = async_channel::bounded::<TransportEvent>(8);

        let driver = run_xxkem_fs_handshake(
            &runtime,
            &device,
            transport.clone(),
            &mut events_rx,
            NoiseCertPolicy::DangerSkipCertChainVerify,
        );
        let server_fut = async {
            let ch = unframe_first(
                &sent_rx
                    .recv()
                    .await
                    .map_err(|_| HandshakeError::StreamClosed)?,
            );
            let (sh, nh, se_kp) =
                server.respond_xx(wacore_binary::consts::NOISE_PATTERN_XXKEM_FS, &ch);
            let sh_frame = crate::framing::encode_frame(&sh, None)?;
            events_tx
                .send(TransportEvent::DataReceived(bytes::Bytes::from(sh_frame)))
                .await
                .map_err(|_| HandshakeError::StreamClosed)?;
            let cf = unframe(
                &sent_rx
                    .recv()
                    .await
                    .map_err(|_| HandshakeError::StreamClosed)?,
            );
            Ok(server.finish_xx(nh, &se_kp, &cf))
        };
        let (success, (server_write, server_read, payload)) =
            futures::try_join!(driver, server_fut).unwrap();

        assert_eq!(
            payload,
            waproto::codec::client_payload_to_vec(&device.get_client_payload())
        );
        assert!(success.resumption_credentials.is_none());
        assert!(success.buffered_bytes.is_none());
        assert_cross_decrypt(
            &success.write_cipher,
            &success.read_cipher,
            &server_write,
            &server_read,
        );
    }

    #[tokio::test]
    async fn ikkem_fs_preserves_frame_coalesced_behind_server_hello() {
        let server = PqServer::new();
        let device = Device::new();
        let runtime: Arc<dyn Runtime> = Arc::new(TokioTestRuntime);
        let (sent_tx, sent_rx) = async_channel::bounded::<bytes::Bytes>(8);
        let transport: Arc<dyn Transport> = Arc::new(RecordingTransport { sent: sent_tx });
        let (events_tx, mut events_rx) = async_channel::bounded::<TransportEvent>(8);
        let mut fallback_taken = false;
        let resumption = PqResumptionCredentials {
            cert_chain: VerifiedServerCertChain {
                intermediate_key: [0xCC; 32],
                intermediate_not_before: i64::MIN,
                intermediate_not_after: i64::MAX,
                leaf_key: server.static_pub(),
                leaf_not_before: i64::MIN,
                leaf_not_after: i64::MAX,
            },
            server_mlkem512_pub: server.kem_pub,
        };

        let driver = run_ikkem_fs_handshake(
            &runtime,
            &device,
            &resumption,
            transport.clone(),
            &mut events_rx,
            &mut fallback_taken,
            NoiseCertPolicy::Strict,
        );
        let server_fut = async {
            let ch = unframe_first(&sent_rx.recv().await.unwrap());
            let (sh, server_write, server_read) = server.respond_ikkem(&ch);
            let first_ct = server_write
                .encrypt_with_counter(0, b"first server frame")
                .unwrap();
            let transport_frame = crate::framing::encode_frame(&first_ct, None).unwrap();
            let mut coalesced = crate::framing::encode_frame(&sh, None).unwrap();
            coalesced.extend_from_slice(&transport_frame);
            events_tx
                .send(TransportEvent::DataReceived(bytes::Bytes::from(coalesced)))
                .await
                .unwrap();
            (server_write, server_read, transport_frame)
        };
        let (result, (server_write, server_read, transport_frame)) =
            futures::join!(driver, server_fut);
        let success = result.unwrap();

        assert!(!fallback_taken);
        assert!(success.resumption_credentials.is_none());
        assert_eq!(
            success.buffered_bytes.as_deref().map(|b| b.as_ref()),
            Some(transport_frame.as_slice())
        );

        let mut decoder = crate::framing::FrameDecoder::new();
        decoder.feed(success.buffered_bytes.as_deref().unwrap());
        let mut frame = decoder.decode_frame().unwrap();
        success
            .read_cipher
            .decrypt_in_place_with_counter(0, &mut frame)
            .unwrap();
        assert_eq!(frame.as_ref(), b"first server frame");

        let mut s2c = server_write.encrypt_with_counter(1, b"second").unwrap();
        success
            .read_cipher
            .decrypt_in_place_with_counter(1, &mut s2c)
            .unwrap();
        assert_eq!(s2c.as_slice(), b"second");
        let _ = &server_read;
    }

    #[tokio::test]
    async fn expired_resumption_starts_fresh_even_under_strict_policy() {
        let server = PqServer::new();
        let device = Device::new();
        let runtime: Arc<dyn Runtime> = Arc::new(TokioTestRuntime);
        let (sent_tx, sent_rx) = async_channel::bounded::<bytes::Bytes>(1);
        let transport: Arc<dyn Transport> = Arc::new(RecordingTransport { sent: sent_tx });
        let (events_tx, mut events_rx) = async_channel::bounded::<TransportEvent>(1);
        events_tx.close();
        let mut fallback_taken = false;
        let resumption = PqResumptionCredentials {
            cert_chain: VerifiedServerCertChain {
                intermediate_key: [0xCC; 32],
                intermediate_not_before: i64::MIN,
                intermediate_not_after: i64::MAX,
                leaf_key: server.static_pub(),
                leaf_not_before: i64::MIN,
                leaf_not_after: i64::MIN,
            },
            server_mlkem512_pub: server.kem_pub,
        };

        let result = run_ikkem_fs_handshake(
            &runtime,
            &device,
            &resumption,
            transport,
            &mut events_rx,
            &mut fallback_taken,
            NoiseCertPolicy::Strict,
        )
        .await;

        assert!(matches!(result, Err(HandshakeError::StreamClosed)));
        assert!(!fallback_taken);
        let first = unframe_first(&sent_rx.try_recv().unwrap());
        let msg = waproto::codec::handshake_message_decode(&first).unwrap();
        let client_hello = msg.client_hello.into_option().unwrap();
        assert_eq!(
            client_hello.pq_mode,
            Some(wa::handshake_message::HandshakePqMode::XXKEM_FS)
        );
        assert!(client_hello.r#static.is_none());
    }

    #[test]
    fn resumption_requires_both_certificate_windows_and_strict_policy() {
        let mut resumption = PqResumptionCredentials {
            cert_chain: VerifiedServerCertChain {
                intermediate_key: [0xCC; 32],
                intermediate_not_before: 100,
                intermediate_not_after: 400,
                leaf_key: [0xAA; 32],
                leaf_not_before: 200,
                leaf_not_after: 300,
            },
            server_mlkem512_pub: [0xBB; MLKEM512_PUBLIC_KEY_LEN],
        };
        let strict = NoiseCertPolicy::Strict;
        assert!(!resumption.is_usable_at(199, strict));
        assert!(resumption.is_usable_at(200, strict));
        assert!(resumption.is_usable_at(299, strict));
        assert!(!resumption.is_usable_at(300, strict));

        resumption.cert_chain.intermediate_not_before = 225;
        resumption.cert_chain.intermediate_not_after = 275;
        assert!(!resumption.is_usable_at(224, strict));
        assert!(resumption.is_usable_at(225, strict));
        assert!(resumption.is_usable_at(274, strict));
        assert!(!resumption.is_usable_at(275, strict));
        assert!(!resumption.is_usable_at(250, NoiseCertPolicy::DangerSkipCertChainVerify));
    }
}
