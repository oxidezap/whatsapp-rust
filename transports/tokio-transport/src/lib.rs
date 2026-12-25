//! Tokio WebSocket transport for whatsapp-rust.
//!
//! For custom byte streams (including proxy tunnels), use
//! [`TokioWebSocketTransportFactory::with_dialer`]. For already-upgraded sockets,
//! use [`from_websocket`]. This transport requires a native Tokio runtime; it
//! does not support browser WASM.

#[cfg(feature = "tcp")]
mod tcp;
#[cfg(feature = "tcp")]
pub use tcp::{TokioTcpTransportFactory, from_byte_stream};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use log::{debug, warn};
use rustls::crypto::CryptoProvider;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Mutex, OnceCell};
use tokio_rustls::TlsConnector;
use tokio_websockets::{ClientBuilder, Message, WebSocketStream};
use wacore::net::{
    DisconnectReason, Transport, TransportError, TransportEvent, TransportFactory,
    WHATSAPP_WEB_ORIGIN, WHATSAPP_WEB_WS_URL,
};

pub use tokio_websockets::Connector;

/// Typed error for [`TokioWebSocketTransportFactory`] and associated transport adapters.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TokioTransportError {
    #[error("Socket is closed")]
    SocketClosed,

    #[error("WebSocket send error: {0}")]
    WebSocketSend(#[source] tokio_websockets::Error),

    #[error("WebSocket connect failed: {0}")]
    Connect(#[source] tokio_websockets::Error),

    #[error("Stream dial failed: {0}")]
    Dial(#[source] Box<TokioTransportError>),

    #[error("Failed to parse URL")]
    UrlParse(#[source] http::uri::InvalidUri),

    #[error("Invalid Origin {origin:?}: {source}")]
    InvalidOrigin {
        origin: String,
        #[source]
        source: http::header::InvalidHeaderValue,
    },

    #[error("Failed to set Origin header: {0}")]
    SetOriginHeader(#[source] tokio_websockets::Error),

    #[error("cannot resolve host")]
    CannotResolveHost,

    #[error("No rustls crypto provider configured")]
    MissingCryptoProvider,

    #[error("Invalid rustls client configuration")]
    TlsConfig(#[source] rustls::Error),

    #[error("unsupported scheme")]
    UnsupportedScheme,

    #[error("Invalid URL port")]
    InvalidPort,

    #[cfg(feature = "tcp")]
    #[error("invalid bracketed IPv6 TCP host")]
    InvalidBracketedIpv6,

    #[cfg(feature = "tcp")]
    #[error("TCP destination requires a host without URL syntax and a nonzero port")]
    InvalidTcpDestination,

    #[cfg(feature = "tcp")]
    #[error("TCP connection failed: {0}")]
    TcpConnect(#[source] std::io::Error),

    #[cfg(feature = "tcp")]
    #[error("setting TCP_NODELAY: {0}")]
    TcpNoDelay(#[source] std::io::Error),

    #[cfg(feature = "tcp")]
    #[error("TCP transport is closed")]
    TcpClosed,

    #[cfg(feature = "tcp")]
    #[error("TCP transport closed during write")]
    TcpClosedDuringWrite,

    #[cfg(feature = "tcp")]
    #[error("TCP write failed: {0}")]
    TcpWrite(#[source] std::io::Error),

    #[cfg(feature = "tcp")]
    #[error("TCP flush failed: {0}")]
    TcpFlush(#[source] std::io::Error),

    #[error("{0}")]
    Custom(#[source] Box<dyn std::error::Error + Send + Sync>),

    #[error("{0}")]
    Io(#[from] std::io::Error),
}

impl TokioTransportError {
    pub fn custom(err: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self::Custom(err.into())
    }
}

/// A connected byte stream on which the factory performs TLS and WebSocket upgrade.
pub trait DialStream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<S: AsyncRead + AsyncWrite + Send + Unpin> DialStream for S {}

/// Type-erased stream returned by a [`StreamDialer`].
pub type BoxedStream = Box<dyn DialStream>;

/// Supplies a connected, unencrypted byte stream, without a WebSocket upgrade.
///
/// `host` is the URL hostname (IPv6 without brackets), and `port` is its explicit
/// port or 80/443 for ws/wss. A tunnel must target these, not replace the URL:
/// the factory still uses the URL for TLS verification/SNI and HTTP Host/path.
/// Implementations own DNS, proxy negotiation, authentication and socket options.
///
/// The future is awaited inline, inside the client's existing transport timeout.
/// Cancellation drops it (and any stream it owns); implementations must not leave
/// detached connection tasks running. Errors retain their source chain.
#[async_trait]
pub trait StreamDialer: Send + Sync {
    async fn dial(&self, host: &str, port: u16) -> Result<BoxedStream, TokioTransportError>;
}

const EVENT_CHANNEL_CAPACITY: usize = 64;

// Best-effort per-session footprint estimates for `Transport::resource_report`.
// tokio-websockets and rustls don't expose their live buffer sizes, so these
// are documented static estimates of steady-state cost, not measurements: a
// WebSocket read + write framing buffer, plus rustls record buffers and key
// schedule for one TLS session. They exist to give a consumer a realistic
// order-of-magnitude for the transport's ~tens-of-KiB-per-session contribution.
const EST_READ_BUFFER_BYTES: u64 = 16 * 1024;
const EST_WRITE_BUFFER_BYTES: u64 = 16 * 1024;
const EST_TLS_STATE_BYTES: u64 = 32 * 1024;

/// The static per-session footprint estimate reported by every WebSocket
/// transport. Factored out so its numbers are unit-testable without a live
/// socket.
fn transport_resource_estimate() -> wacore::stats::TransportResourceReport {
    wacore::stats::TransportResourceReport {
        read_buffer_bytes: Some(EST_READ_BUFFER_BYTES),
        write_buffer_bytes: Some(EST_WRITE_BUFFER_BYTES),
        tls_state_bytes: Some(EST_TLS_STATE_BYTES),
    }
}

#[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
static BUILT_IN_PROVIDER: std::sync::LazyLock<Arc<CryptoProvider>> =
    std::sync::LazyLock::new(|| {
        #[cfg(feature = "aws-lc-rs")]
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        // rustls deprecated the ring provider for lacking post-quantum
        // algorithms; ring stays the default here and aws-lc-rs is the
        // opt-in provider that provides them.
        #[cfg(all(feature = "ring", not(feature = "aws-lc-rs")))]
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        Arc::new(provider)
    });

fn tls_provider() -> Result<Arc<CryptoProvider>, TokioTransportError> {
    if let Some(provider) = CryptoProvider::get_default() {
        return Ok(Arc::clone(provider));
    }
    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    return Ok(Arc::clone(&BUILT_IN_PROVIDER));

    #[cfg(not(any(feature = "ring", feature = "aws-lc-rs")))]
    Err(TokioTransportError::MissingCryptoProvider)
}

#[cfg(not(feature = "danger-skip-tls-verify"))]
static DEFAULT_WEBPKI_ROOTS: std::sync::LazyLock<Arc<rustls::RootCertStore>> =
    std::sync::LazyLock::new(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Arc::new(roots)
    });

/// rustls 0.23.43 divides this budget by eight to size its server-name queue,
/// then evicts when the queue reaches capacity. Two slots retain one name;
/// one slot immediately evicts it. The per-server TLS 1.3 ticket limit stays eight.
const RESUMPTION_TICKETS: usize = 16;

/// Applies the single-host resumption sizing to a freshly built config.
fn size_for_one_host(mut config: rustls::ClientConfig) -> rustls::ClientConfig {
    config.resumption = rustls::client::Resumption::in_memory_sessions(RESUMPTION_TICKETS);
    config
}

/// Returns the default TLS connector used by [`TokioWebSocketTransportFactory`].
///
/// Useful as a starting point when users need to inspect or replicate the
/// default TLS configuration before customizing it via [`TokioWebSocketTransportFactory::with_connector`].
///
/// Its session-resumption store is sized for the one host a factory dials,
/// rather than the many rustls provisions for by default. Reused across several
/// hosts it still works, but only the most recent ones keep their tickets; size
/// it back up if that is the shape you need.
///
/// Uses the application's installed rustls provider when available. Otherwise,
/// AWS-LC takes precedence over Ring when both Cargo features are enabled.
/// Returns an error if neither source supplies a usable provider.
pub fn default_tls_connector() -> Result<Connector, TokioTransportError> {
    let builder = rustls::ClientConfig::builder_with_provider(tls_provider()?)
        .with_safe_default_protocol_versions()
        .map_err(TokioTransportError::TlsConfig)?;

    #[cfg(feature = "danger-skip-tls-verify")]
    let builder = {
        warn!("TLS certificate verification is DISABLED");

        #[derive(Debug)]
        struct NoVerifier;

        impl rustls::client::danger::ServerCertVerifier for NoVerifier {
            fn verify_server_cert(
                &self,
                _end_entity: &rustls::pki_types::CertificateDer<'_>,
                _intermediates: &[rustls::pki_types::CertificateDer<'_>],
                _server_name: &rustls::pki_types::ServerName<'_>,
                _ocsp_response: &[u8],
                _now: rustls::pki_types::UnixTime,
            ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            }

            fn verify_tls12_signature(
                &self,
                _message: &[u8],
                _cert: &rustls::pki_types::CertificateDer<'_>,
                _dss: &rustls::DigitallySignedStruct,
            ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
            {
                Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
            }

            fn verify_tls13_signature(
                &self,
                _message: &[u8],
                _cert: &rustls::pki_types::CertificateDer<'_>,
                _dss: &rustls::DigitallySignedStruct,
            ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
            {
                Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
            }

            fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                vec![
                    rustls::SignatureScheme::RSA_PKCS1_SHA256,
                    rustls::SignatureScheme::RSA_PKCS1_SHA384,
                    rustls::SignatureScheme::RSA_PKCS1_SHA512,
                    rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
                    rustls::SignatureScheme::ECDSA_NISTP384_SHA384,
                    rustls::SignatureScheme::ECDSA_NISTP521_SHA512,
                    rustls::SignatureScheme::RSA_PSS_SHA256,
                    rustls::SignatureScheme::RSA_PSS_SHA384,
                    rustls::SignatureScheme::RSA_PSS_SHA512,
                    rustls::SignatureScheme::ED25519,
                ]
            }
        }

        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerifier))
    };

    #[cfg(not(feature = "danger-skip-tls-verify"))]
    let builder = builder.with_root_certificates(Arc::clone(&DEFAULT_WEBPKI_ROOTS));

    let config = size_for_one_host(builder.with_no_client_auth());
    Ok(Connector::Rustls(TlsConnector::from(Arc::new(config))))
}

type Sink<S> = SplitSink<WebSocketStream<S>, Message>;

struct WsTransport<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> {
    // Inline: every `WsTransport` is owned by the `Arc<dyn Transport>` minted
    // in `from_websocket`, and `Transport` methods take `&self`.
    sink: Mutex<Option<Sink<S>>>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> WsTransport<S> {
    fn new(sink: Sink<S>, shutdown_tx: tokio::sync::watch::Sender<bool>) -> Self {
        Self {
            sink: Mutex::new(Some(sink)),
            shutdown_tx,
        }
    }
}

#[async_trait]
impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Transport for WsTransport<S> {
    async fn send(&self, data: Bytes) -> Result<(), TransportError> {
        let mut guard = self.sink.lock().await;
        let sink = guard.as_mut().ok_or(TokioTransportError::SocketClosed)?;
        debug!("--> Sending {} bytes", data.len());
        sink.send(Message::binary(data))
            .await
            .map_err(TokioTransportError::WebSocketSend)?;
        Ok(())
    }

    async fn disconnect(&self) {
        let _ = self.shutdown_tx.send(true);
        // Take the sink in its own statement so the sink guard drops before
        // the close write. As an `if let` scrutinee the guard temporary
        // would stay alive across the await, parking concurrent sends and a
        // second disconnect behind a close the peer may never read.
        let sink = self.sink.lock().await.take();
        if let Some(mut sink) = sink {
            let _ = sink
                .send(Message::close(
                    Some(tokio_websockets::CloseCode::NORMAL_CLOSURE),
                    "",
                ))
                .await;
        }
    }

    fn resource_report(&self) -> Option<wacore::stats::TransportResourceReport> {
        // Static best-effort estimates (see the constants): tokio-websockets and
        // rustls don't surface their live buffer sizes.
        Some(transport_resource_estimate())
    }
}

/// Shared reads at or above this size get their own allocation before handoff.
///
/// tokio-websockets cuts each unfragmented message out of its read buffer
/// (`BytesMut::split_to`, which always promotes the buffer to shared), so the
/// `Bytes` inside a message is a shared view into it: `FrameDecoder::feed_owned`
/// could never adopt such a read (`Bytes::try_into_mut` fails while the codec
/// holds the other reference) and would copy every large frame anyway, while
/// the view kept the codec's whole read buffer — and any frames coalesced into
/// it — alive until the read loop got around to that copy. Moving a large read
/// into its own `Vec` hands the decoder a uniquely-owned buffer it adopts with
/// no further copy, and drops the shared view here so the codec reuses its
/// buffer for the next read. A reassembled WebSocket message can already own
/// its buffer and can be handed off directly.
///
/// Reads below this size keep the zero-copy shared handoff: the decoder copies
/// those into its amortized chunk buffer regardless, so a `Vec` here would add
/// an allocation and a copy per small stanza.
///
/// Must match `CHUNK_SIZE` in `wacore-noise`'s framing module, the size at and
/// above which `feed_owned` adopts. Drift in either direction stays correct (a
/// fallback copy), only less optimal.
const ADOPT_THRESHOLD: usize = 1024;

/// Moves a received message's payload into the `Bytes` handed to the read loop.
///
/// Large reads get their own allocation (adoptable by `feed_owned`); small
/// reads keep the zero-copy shared view (copied into the decoder's chunk
/// buffer regardless). Rationale on [`ADOPT_THRESHOLD`].
fn handoff_bytes(payload: tokio_websockets::Payload) -> Bytes {
    let bytes = Bytes::from(payload);
    if bytes.len() >= ADOPT_THRESHOLD && !bytes.is_unique() {
        Bytes::from(bytes.to_vec())
    } else {
        bytes
    }
}

macro_rules! until_shutdown {
    ($shutdown:expr, $future:expr) => {{
        let mut work = ::std::pin::pin!($future);
        let mut stop = ::std::pin::pin!(($shutdown).changed());
        ::std::future::poll_fn(|cx| {
            if !tokio::task::coop::has_budget_remaining() {
                // Register a wake without spending budget before polling the branches.
                let _ = tokio::task::coop::poll_proceed(cx);
                return ::std::task::Poll::Pending;
            }
            if ::std::future::Future::poll(stop.as_mut(), cx).is_ready() {
                ::std::task::Poll::Ready(None)
            } else {
                ::std::future::Future::poll(work.as_mut(), cx).map(Some)
            }
        })
        .await
    }};
}

async fn read_pump<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    mut stream: SplitStream<WebSocketStream<S>>,
    tx: async_channel::Sender<TransportEvent>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    // Default covers the shutdown-initiated breaks (our own disconnect, where
    // the client already knows the cause); the receive arms overwrite it with
    // the real reason so a clean server recycle is distinguishable from an
    // abrupt EOF or a read error in the logs.
    let mut reason = DisconnectReason::Unknown;
    loop {
        let Some(next) = until_shutdown!(shutdown, stream.next()) else {
            break;
        };
        match next {
            Some(Ok(msg)) if msg.is_binary() => {
                let payload = msg.into_payload();
                debug!("<-- Received WebSocket data: {} bytes", payload.len());
                let bytes = handoff_bytes(payload);
                let Some(result) =
                    until_shutdown!(shutdown, tx.send(TransportEvent::DataReceived(bytes)))
                else {
                    break;
                };
                if result.is_err() {
                    warn!("Event receiver dropped");
                    break;
                }
            }
            Some(Ok(msg)) if msg.is_close() => {
                reason = match msg.as_close() {
                    Some((code, text)) => DisconnectReason::ServerClose {
                        code: Some(u16::from(code)),
                        reason: text.to_owned(),
                    },
                    None => DisconnectReason::ServerClose {
                        code: None,
                        reason: String::new(),
                    },
                };
                debug!("Received close frame: {reason}");
                break;
            }
            Some(Ok(_)) => {} // ping/pong/text handled by tokio-websockets
            Some(Err(e)) => {
                reason = DisconnectReason::ReadError(e.to_string());
                warn!("WebSocket read error: {e}");
                break;
            }
            None => {
                reason = DisconnectReason::StreamEnded;
                debug!("WebSocket stream ended");
                break;
            }
        }
    }

    if *shutdown.borrow() {
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            tx.send(TransportEvent::Disconnected(reason)),
        )
        .await;
    } else {
        let _ = until_shutdown!(shutdown, tx.send(TransportEvent::Disconnected(reason)));
    }
}

/// Wraps an already-upgraded [`WebSocketStream`] into a [`Transport`] + event channel.
///
/// For custom dialing (e.g. proxy tunnels, IPv4 preference, TCP keepalive), prefer
/// [`TokioWebSocketTransportFactory::with_dialer`] to retain the canonical upgrade.
/// This function remains available when the caller intentionally owns the upgrade.
pub fn from_websocket<S>(
    ws: WebSocketStream<S>,
) -> (Arc<dyn Transport>, async_channel::Receiver<TransportEvent>)
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (sink, stream) = ws.split();
    let (event_tx, event_rx) = async_channel::bounded(EVENT_CHANNEL_CAPACITY);
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let transport = Arc::new(WsTransport::new(sink, shutdown_tx));

    // Enqueue Connected before spawning so it precedes any DataReceived.
    let _ = event_tx.try_send(TransportEvent::Connected);

    tokio::task::spawn(read_pump(stream, event_tx, shutdown_rx));

    (transport, event_rx)
}

/// Default [`TransportFactory`] using system DNS, TCP, and TLS.
///
/// Use [`Self::with_dialer`] to replace only the connection step while retaining
/// TLS configuration, resumption, and the canonical WebSocket upgrade.
pub struct TokioWebSocketTransportFactory {
    url: String,
    connector: Option<Connector>,
    /// Built on the first dial and kept. Rebuilding it per connection cost a
    /// fresh TLS config every reconnect and left the resumption store inside
    /// it permanently empty, so resumption could never fire.
    default_connector: OnceCell<Connector>,
    origin: Option<String>,
    dialer: Option<Arc<dyn StreamDialer>>,
}

impl TokioWebSocketTransportFactory {
    pub fn new() -> Self {
        Self {
            url: WHATSAPP_WEB_WS_URL.to_string(),
            connector: None,
            default_connector: OnceCell::new(),
            origin: Some(WHATSAPP_WEB_ORIGIN.to_string()),
            dialer: None,
        }
    }

    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();
        self
    }

    /// Replace system DNS/TCP dialing with a caller-supplied connected byte stream.
    ///
    /// The factory still performs TLS for `wss` using its retained default or
    /// [`Self::with_connector`] connector, then the same upgrade and Origin policy
    /// as direct dialing. `ws` stays plaintext, even with a TLS connector selected.
    /// The hook accepts `ws`/`wss` URLs with a hostname and a valid optional `u16`
    /// port; malformed destinations are rejected before the dialer runs. The
    /// no-hook path retains tokio-websockets' URL handling.
    /// No proxy protocol is implemented here. Unlike [`from_websocket`], the caller
    /// must supply a stream **before** TLS/HTTP upgrade. Existing factory callers
    /// need no changes. This adds one stream allocation and dynamic I/O dispatch
    /// only on the custom path; the direct path remains unboxed.
    ///
    /// ```
    /// use async_trait::async_trait;
    /// use whatsapp_rust_tokio_transport::{
    ///     BoxedStream, StreamDialer, TokioTransportError, TokioWebSocketTransportFactory,
    /// };
    ///
    /// struct Dialer;
    /// #[async_trait]
    /// impl StreamDialer for Dialer {
    ///     async fn dial(&self, host: &str, port: u16) -> Result<BoxedStream, TokioTransportError> {
    ///         // A proxy implementation would establish its tunnel here instead.
    ///         Ok(Box::new(tokio::net::TcpStream::connect((host, port)).await?))
    ///     }
    /// }
    /// let factory = TokioWebSocketTransportFactory::new().with_dialer(Dialer);
    /// ```
    pub fn with_dialer(mut self, dialer: impl StreamDialer + 'static) -> Self {
        self.dialer = Some(Arc::new(dialer));
        self
    }

    /// Send a different `Origin` on the upgrade request.
    ///
    /// The default is [`WHATSAPP_WEB_ORIGIN`], and it stays correct when
    /// [`with_url`](Self::with_url) points at a relay or a mock — the origin
    /// names the endpoint the peer is standing in for, not the host dialled.
    /// Reach for this only when something in front of WhatsApp demands its own.
    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    /// Open the socket with no `Origin` at all, as this crate did before the
    /// header was added. For a peer that rejects the upgrade over it; no known
    /// WhatsApp endpoint does.
    pub fn without_origin(mut self) -> Self {
        self.origin = None;
        self
    }

    /// Use a custom TLS [`Connector`] instead of the built-in default.
    ///
    /// This is the primary extension point for custom TLS configuration
    /// (e.g. custom CA certificates, client certs). For proxy tunnels, use
    /// [`Self::with_dialer`] so the factory retains ownership of TLS and upgrade.
    ///
    /// Repeated dials on one factory retain its default connector. Separate
    /// factories build separate defaults. To share TLS configuration and session
    /// storage across factories, clone the rustls payload, not `Connector`:
    ///
    /// ```no_run
    /// use whatsapp_rust_tokio_transport::{
    ///     Connector, TokioWebSocketTransportFactory, default_tls_connector,
    /// };
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let Connector::Rustls(tls) = default_tls_connector()? else {
    ///     panic!("expected the default rustls connector");
    /// };
    /// let primary = TokioWebSocketTransportFactory::new()
    ///     .with_connector(Connector::Rustls(tls.clone()));
    /// let secondary = TokioWebSocketTransportFactory::new()
    ///     .with_url("wss://web.whatsapp.com:5222/ws/chat")
    ///     .with_connector(Connector::Rustls(tls.clone()));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The clones share an `Arc<ClientConfig>`, not an open socket. Share only
    /// within the intended trust, client-identity, and tenant policy. The default
    /// store holds tickets for one server name; supply your own configuration
    /// for a larger multi-host cache. Changing a port or ED query does not change
    /// the server-name key, but resumption still requires processed tickets and
    /// server acceptance. Certificate validation, SNI, and Origin are unchanged.
    pub fn with_connector(mut self, connector: Connector) -> Self {
        self.connector = Some(connector);
        self
    }
}

impl Default for TokioWebSocketTransportFactory {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl TransportFactory for TokioWebSocketTransportFactory {
    async fn create_transport(
        &self,
    ) -> Result<(Arc<dyn Transport>, async_channel::Receiver<TransportEvent>), TransportError> {
        let uri: http::Uri = self.url.parse().map_err(TokioTransportError::UrlParse)?;
        let custom_dial = if let Some(dialer) = &self.dialer {
            let (host, port) = dial_destination(&uri)?;
            Some((dialer, host, port))
        } else {
            None
        };

        let connector = match (uri.scheme_str(), &self.connector) {
            (Some("ws"), _) => &Connector::Plain,
            (Some("wss"), Some(connector)) => connector,
            (Some("wss"), None) => {
                self.default_connector
                    .get_or_try_init(|| async { default_tls_connector() })
                    .await?
            }
            _ => return Err(TokioTransportError::UnsupportedScheme.into()),
        };

        let mut builder = ClientBuilder::from_uri(uri).connector(connector);
        if let Some(origin) = &self.origin {
            let value = http::HeaderValue::from_str(origin).map_err(|source| {
                TokioTransportError::InvalidOrigin {
                    origin: origin.clone(),
                    source,
                }
            })?;
            builder = builder
                .add_header(http::header::ORIGIN, value)
                .map_err(TokioTransportError::SetOriginHeader)?;
        }

        debug!("Dialing WebSocket");
        if let Some((dialer, host, port)) = custom_dial {
            let stream = dialer
                .dial(&host, port)
                .await
                .map_err(|error| TokioTransportError::Dial(Box::new(error)))?;
            let stream = connector.wrap(&host, stream).await.map_err(connect_error)?;
            let (ws, _) = builder.connect_on(stream).await.map_err(connect_error)?;
            Ok(from_websocket(ws))
        } else {
            let (ws, _) = builder.connect().await.map_err(connect_error)?;
            Ok(from_websocket(ws))
        }
    }
}

fn dial_destination(uri: &http::Uri) -> Result<(String, u16), TokioTransportError> {
    let authority = uri
        .authority()
        .ok_or(TokioTransportError::CannotResolveHost)?;
    let host = authority.host();
    if host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .is_empty()
    {
        return Err(TokioTransportError::CannotResolveHost);
    }
    let default_port = match uri.scheme_str() {
        Some("ws") => 80,
        Some("wss") => 443,
        _ => return Err(TokioTransportError::UnsupportedScheme),
    };
    // http::Uri accepts invalid explicit ports, then port_u16() returns None.
    // Do not hand caller code a different target via a silent 80/443 fallback.
    // The no-hook path deliberately retains upstream connect() behavior.
    let host_port = authority.as_str().rsplit('@').next().unwrap_or_default();
    let suffix = host_port.strip_prefix(host).unwrap_or_default();
    let port = if let Some(port) = suffix.strip_prefix(':') {
        // Integer parsing accepts a leading '+', but URL ports are digits only.
        if !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(TokioTransportError::InvalidPort);
        }
        port.parse::<u16>()
            .map_err(|_| TokioTransportError::InvalidPort)?
    } else {
        default_port
    };
    // Match tokio-websockets: IPv6 brackets belong in HTTP Host, not TLS/DNS.
    Ok((
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
        port,
    ))
}

fn connect_error(error: tokio_websockets::Error) -> TokioTransportError {
    TokioTransportError::Connect(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_selector_prioritizes_shutdown() {
        let (signal, mut shutdown) = tokio::sync::watch::channel(false);
        signal.send_replace(true);
        let result = until_shutdown!(
            shutdown,
            std::future::poll_fn(|_| -> std::task::Poll<()> {
                panic!("read was polled after shutdown");
            })
        );
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn read_selector_yields_when_task_budget_is_spent() {
        use std::cell::Cell;
        use std::future::poll_fn;
        use std::pin::pin;
        use std::task::Poll;

        let (signal, mut shutdown) = tokio::sync::watch::channel(false);
        let polled = Cell::new(false);
        let mut future = pin!(async {
            until_shutdown!(
                shutdown,
                poll_fn(|_| {
                    polled.set(true);
                    Poll::Ready(())
                })
            )
        });
        while tokio::task::coop::has_budget_remaining() {
            tokio::task::consume_budget().await;
        }
        poll_fn(|cx| {
            assert!(future.as_mut().poll(cx).is_pending());
            assert!(!polled.get());
            Poll::Ready(())
        })
        .await;
        assert_eq!(future.await, Some(()));
        drop(signal);
    }

    /// A large read must reach the frame decoder as a uniquely-owned `Bytes`
    /// or `feed_owned` cannot adopt it. The production input is always shared
    /// (the codec cuts messages out of its read buffer via `split_to`), so
    /// this feeds the handoff a clone-held payload — the shape that must still
    /// come out unique — and asserts adoption-ability by pointer semantics:
    /// `try_into_mut` succeeds only for a single owner.
    #[test]
    fn large_reads_hand_over_uniquely_owned_bytes() {
        let backing = Bytes::from(vec![0xA5u8; ADOPT_THRESHOLD * 4]);
        // `clone` keeps a second owner alive, as the codec's read buffer does.
        let shared = tokio_websockets::Payload::from(backing.clone());
        assert!(
            backing.clone().try_into_mut().is_err(),
            "test setup must be shared to mean anything"
        );

        let bytes = handoff_bytes(shared);
        assert_eq!(&bytes[..], &backing[..]);
        assert!(
            bytes.try_into_mut().is_ok(),
            "a large read must be adoptable by feed_owned"
        );
    }

    #[test]
    fn large_owned_reads_keep_the_original_allocation() {
        let backing = Bytes::from(vec![0xA5u8; ADOPT_THRESHOLD * 4]);
        let original = backing.as_ptr();
        let bytes = handoff_bytes(tokio_websockets::Payload::from(backing));
        assert_eq!(bytes.as_ptr(), original);
        assert!(bytes.try_into_mut().is_ok());
    }

    /// Small reads keep the shared handoff: the decoder copies them into its
    /// chunk buffer either way. Pinned both ways: intact bytes, and still
    /// shared — a regression to a per-read copy would pass the first assert
    /// while breaking the zero-copy handoff this documents.
    #[test]
    fn small_reads_hand_over_shared_bytes_intact() {
        let backing = Bytes::from(vec![0x5Au8; ADOPT_THRESHOLD / 4]);
        // `clone` keeps a second owner alive, as the codec's read buffer does.
        let bytes = handoff_bytes(tokio_websockets::Payload::from(backing.clone()));
        assert_eq!(&bytes[..], &backing[..]);
        assert!(
            bytes.try_into_mut().is_err(),
            "small reads must preserve the shared handoff"
        );
    }

    /// Workstream C: the transport's reported footprint is the sum of its
    /// read/write framing buffers and the TLS state estimate.
    #[test]
    fn resource_estimate_totals_present_fields() {
        let report = transport_resource_estimate();
        assert_eq!(report.read_buffer_bytes, Some(EST_READ_BUFFER_BYTES));
        assert_eq!(report.write_buffer_bytes, Some(EST_WRITE_BUFFER_BYTES));
        assert_eq!(report.tls_state_bytes, Some(EST_TLS_STATE_BYTES));
        assert_eq!(
            report.total_bytes(),
            EST_READ_BUFFER_BYTES + EST_WRITE_BUFFER_BYTES + EST_TLS_STATE_BYTES
        );
    }

    /// A transport over a 1 byte duplex whose peer nobody reads from. A
    /// masked close frame is longer than the buffer, so the close write
    /// blocks deterministically mid-frame.
    fn duplex_transport() -> (Arc<dyn Transport>, WebSocketStream<tokio::io::DuplexStream>) {
        let (client_io, server_io) = tokio::io::duplex(1);
        let client_ws = ClientBuilder::new().take_over(client_io);
        let server_ws = tokio_websockets::ServerBuilder::new().serve(server_io);
        (from_websocket(client_ws).0, server_ws)
    }

    fn duplex_raw_peer() -> (Arc<dyn Transport>, tokio::io::DuplexStream) {
        let (client_io, server_io) = tokio::io::duplex(1);
        let client_ws = ClientBuilder::new().take_over(client_io);
        (from_websocket(client_ws).0, server_io)
    }

    async fn assert_pending<F: Future<Output = ()> + Unpin>(future: &mut F) {
        std::future::poll_fn(|cx| {
            assert!(
                <F as Future>::poll(std::pin::Pin::new(future), cx).is_pending(),
                "future completed where a blocked write was expected"
            );
            std::task::Poll::Ready(())
        })
        .await;
    }

    async fn assert_send_closed(transport: &Arc<dyn Transport>) {
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            transport.send(Bytes::from_static(b"late")),
        )
        .await
        .expect("send blocked behind the parked close")
        .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<TokioTransportError>(),
            Some(TokioTransportError::SocketClosed)
        ));
    }

    #[tokio::test]
    async fn disconnect_close_write_does_not_hold_the_sink_lock() {
        const GUARD: std::time::Duration = std::time::Duration::from_secs(5);

        let (transport, _peer) = duplex_transport();
        let mut close = transport.disconnect();
        assert_pending(&mut close).await;
        tokio::time::timeout(GUARD, transport.disconnect())
            .await
            .expect("second disconnect blocked behind the parked close");
        assert_send_closed(&transport).await;

        drop(close);
        assert_send_closed(&transport).await;

        let (transport, mut peer) = duplex_raw_peer();
        let mut close = transport.disconnect();
        assert_pending(&mut close).await;
        tokio::time::timeout(GUARD, transport.disconnect())
            .await
            .expect("second disconnect blocked behind the parked close");
        let mut frame = Vec::new();
        let ((), _) = tokio::time::timeout(GUARD, async {
            tokio::join!(
                &mut close,
                tokio::io::AsyncReadExt::read_to_end(&mut peer, &mut frame)
            )
        })
        .await
        .expect("close never completed after the peer drained");
        let key = &frame[2..6];
        assert_eq!(frame.len(), 8, "expected one masked close frame: {frame:?}");
        assert_eq!(&frame[..2], &[0x88, 0x82]);
        assert_eq!([frame[6] ^ key[0], frame[7] ^ key[1]], [0x03, 0xE8]);
    }

    struct TcpDialer;

    #[async_trait]
    impl StreamDialer for TcpDialer {
        async fn dial(&self, host: &str, port: u16) -> Result<BoxedStream, TokioTransportError> {
            Ok(Box::new(
                tokio::net::TcpStream::connect((host, port)).await?,
            ))
        }
    }

    fn with_test_dialer(
        factory: TokioWebSocketTransportFactory,
        custom: bool,
    ) -> TokioWebSocketTransportFactory {
        if custom {
            factory.with_dialer(TcpDialer)
        } else {
            factory
        }
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    async fn attempt_dial(factory: &mut TokioWebSocketTransportFactory) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            factory.url = format!("wss://{}/ws/chat", listener.local_addr().unwrap());
            let server = async { drop(listener.accept().await.unwrap()) };
            let client = async { assert!(factory.create_transport().await.is_err()) };
            tokio::join!(server, client);
        })
        .await
        .expect("local dial timed out");
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn the_default_connector_is_retained_across_dials() {
        check_default_connector_retention(false).await;
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn custom_dials_retain_the_default_connector() {
        check_default_connector_retention(true).await;
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    async fn check_default_connector_retention(custom: bool) {
        let mut factory = with_test_dialer(TokioWebSocketTransportFactory::new(), custom);
        assert!(factory.default_connector.get().is_none());

        attempt_dial(&mut factory).await;
        let config = rustls_config(factory.default_connector.get().unwrap()).clone();

        attempt_dial(&mut factory).await;
        assert!(Arc::ptr_eq(
            &config,
            rustls_config(factory.default_connector.get().unwrap()),
        ));

        let mut other = with_test_dialer(TokioWebSocketTransportFactory::new(), custom);
        attempt_dial(&mut other).await;
        assert!(!Arc::ptr_eq(
            &config,
            rustls_config(other.default_connector.get().unwrap()),
        ));
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    fn rustls_config(connector: &Connector) -> &Arc<rustls::ClientConfig> {
        match connector {
            Connector::Rustls(tls) => tls.config(),
            _ => panic!("expected rustls"),
        }
    }

    #[cfg(not(any(feature = "ring", feature = "aws-lc-rs")))]
    #[tokio::test]
    async fn wss_reports_a_missing_provider_before_dialing() {
        let factory = TokioWebSocketTransportFactory::new().with_url("wss://127.0.0.1:9");
        let Err(error) = factory.create_transport().await else {
            panic!("expected a configuration error");
        };
        assert!(matches!(
            error.downcast_ref::<TokioTransportError>(),
            Some(TokioTransportError::MissingCryptoProvider)
        ));
        assert!(factory.default_connector.get().is_none());
    }

    #[test]
    fn single_host_session_cache_retains_state() {
        use rustls::client::ClientSessionStore;
        let cache = rustls::client::ClientSessionMemoryCache::new(RESUMPTION_TICKETS);
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        cache.set_kx_hint(name.clone(), rustls::NamedGroup::X25519);
        assert_eq!(cache.kx_hint(&name), Some(rustls::NamedGroup::X25519));
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[derive(Debug)]
    struct TicketStore {
        cache: rustls::client::ClientSessionMemoryCache,
        received: tokio::sync::Semaphore,
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    impl TicketStore {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                cache: rustls::client::ClientSessionMemoryCache::new(RESUMPTION_TICKETS),
                received: tokio::sync::Semaphore::new(0),
            })
        }
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    impl rustls::client::ClientSessionStore for TicketStore {
        fn set_kx_hint(
            &self,
            name: rustls::pki_types::ServerName<'static>,
            group: rustls::NamedGroup,
        ) {
            self.cache.set_kx_hint(name, group);
        }

        fn kx_hint(&self, name: &rustls::pki_types::ServerName<'_>) -> Option<rustls::NamedGroup> {
            self.cache.kx_hint(name)
        }

        fn set_tls12_session(
            &self,
            name: rustls::pki_types::ServerName<'static>,
            value: rustls::client::Tls12ClientSessionValue,
        ) {
            self.cache.set_tls12_session(name, value);
        }

        fn tls12_session(
            &self,
            name: &rustls::pki_types::ServerName<'_>,
        ) -> Option<rustls::client::Tls12ClientSessionValue> {
            self.cache.tls12_session(name)
        }

        fn remove_tls12_session(&self, name: &rustls::pki_types::ServerName<'static>) {
            self.cache.remove_tls12_session(name);
        }

        fn insert_tls13_ticket(
            &self,
            name: rustls::pki_types::ServerName<'static>,
            value: rustls::client::Tls13ClientSessionValue,
        ) {
            self.cache.insert_tls13_ticket(name, value);
            self.received.add_permits(1);
        }

        fn take_tls13_ticket(
            &self,
            name: &rustls::pki_types::ServerName<'static>,
        ) -> Option<rustls::client::Tls13ClientSessionValue> {
            self.cache.take_tls13_ticket(name)
        }
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[test]
    fn default_connector_uses_selected_provider_without_installing_it() {
        let connector = default_tls_connector().unwrap();
        let provider = rustls_config(&connector).crypto_provider();
        assert!(Arc::ptr_eq(provider, &BUILT_IN_PROVIDER));
        let expected = if cfg!(feature = "aws-lc-rs") {
            "AwsLcRs"
        } else {
            "Ring"
        };
        assert_eq!(format!("{:?}", provider.key_provider), expected);
        assert!(CryptoProvider::get_default().is_none());
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    fn tls_server_config(
        name: &str,
    ) -> (
        Arc<rustls::ServerConfig>,
        rustls::pki_types::CertificateDer<'static>,
    ) {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec![name.into()]).unwrap();
        let mut config =
            rustls::ServerConfig::builder_with_provider(Arc::clone(&BUILT_IN_PROVIDER))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![cert.der().clone()],
                    rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
                )
                .unwrap();
        config.send_tls13_tickets = 1;
        (Arc::new(config), cert.der().clone())
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    fn trusted_connector(
        cert: rustls::pki_types::CertificateDer<'static>,
        store: &Arc<TicketStore>,
    ) -> TlsConnector {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert).unwrap();
        let mut config =
            rustls::ClientConfig::builder_with_provider(Arc::clone(&BUILT_IN_PROVIDER))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
        config.resumption = rustls::client::Resumption::store(store.clone());
        TlsConnector::from(Arc::new(config))
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    async fn tls_dial(
        listener: &tokio::net::TcpListener,
        server_config: &Arc<rustls::ServerConfig>,
        factory: &TokioWebSocketTransportFactory,
        store: &TicketStore,
        expected_target: &str,
    ) -> rustls::HandshakeKind {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let server = async {
                let (tcp, _) = listener.accept().await.unwrap();
                let tls = tokio_rustls::TlsAcceptor::from(server_config.clone())
                    .accept(tcp)
                    .await
                    .unwrap();
                assert_eq!(tls.get_ref().1.server_name(), None);
                let kind = tls.get_ref().1.handshake_kind().unwrap();
                let (request, mut ws) = tokio_websockets::ServerBuilder::new()
                    .accept(tls)
                    .await
                    .unwrap();
                assert_eq!(
                    request.uri().path_and_query().unwrap().as_str(),
                    expected_target
                );
                assert_eq!(request.headers()[http::header::ORIGIN], WHATSAPP_WEB_ORIGIN);
                assert!(ws.next().await.unwrap().unwrap().is_close());
                kind
            };
            let client = async {
                let (transport, events) = factory.create_transport().await.unwrap();
                assert!(matches!(
                    events.recv().await.unwrap(),
                    TransportEvent::Connected
                ));
                // A completed handshake alone does not mean the client has read its ticket.
                store.received.acquire().await.unwrap().forget();
                transport.disconnect().await;
                assert!(matches!(
                    events.recv().await.unwrap(),
                    TransportEvent::Disconnected(_)
                ));
            };
            let (kind, ()) = tokio::join!(server, client);
            kind
        })
        .await
        .expect("local TLS dial timed out")
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn shared_factories_retain_tls_sessions_across_ed_and_ports() {
        check_shared_tls_sessions(false).await;
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn custom_dials_retain_selected_connector_and_tls_sessions() {
        check_shared_tls_sessions(true).await;
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    async fn check_shared_tls_sessions(custom: bool) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let (server_config, cert) = tls_server_config("127.0.0.1");
            let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let store = TicketStore::new();
            let tls = trusted_connector(cert.clone(), &store);
            let make_factory = |port, target: &str, tls: TlsConnector| {
                with_test_dialer(
                    TokioWebSocketTransportFactory::new()
                        .with_url(format!("wss://127.0.0.1:{port}{target}"))
                        .with_connector(Connector::Rustls(tls)),
                    custom,
                )
            };
            let a = make_factory(
                first.local_addr().unwrap().port(),
                "/ws/chat?ED=AQ==",
                tls.clone(),
            );
            let b = make_factory(
                second.local_addr().unwrap().port(),
                "/ws/chat?ED=Ag==",
                tls.clone(),
            );
            assert!(Arc::ptr_eq(
                rustls_config(a.connector.as_ref().unwrap()),
                rustls_config(b.connector.as_ref().unwrap())
            ));
            assert_eq!(
                tls_dial(&first, &server_config, &a, &store, "/ws/chat?ED=AQ==").await,
                rustls::HandshakeKind::Full
            );
            assert_eq!(
                tls_dial(&first, &server_config, &a, &store, "/ws/chat?ED=AQ==").await,
                rustls::HandshakeKind::Resumed
            );
            drop(a);
            assert_eq!(
                tls_dial(&second, &server_config, &b, &store, "/ws/chat?ED=Ag==").await,
                rustls::HandshakeKind::Resumed
            );
            assert!(b.default_connector.get().is_none());

            let isolated_store = TicketStore::new();
            let isolated_tls = trusted_connector(cert, &isolated_store);
            assert!(!Arc::ptr_eq(tls.config(), isolated_tls.config()));
            let isolated = make_factory(
                second.local_addr().unwrap().port(),
                "/ws/chat?ED=Aw==",
                isolated_tls,
            );
            assert_eq!(
                tls_dial(
                    &second,
                    &server_config,
                    &isolated,
                    &isolated_store,
                    "/ws/chat?ED=Aw=="
                )
                .await,
                rustls::HandshakeKind::Full
            );
            assert_eq!(
                tls_dial(&second, &server_config, &b, &store, "/ws/chat?ED=Ag==").await,
                rustls::HandshakeKind::Resumed
            );
        })
        .await
        .expect("shared TLS factory test timed out");
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn tls_rejects_untrusted_certificates_and_wrong_server_names() {
        let (server_config, cert) = tls_server_config("localhost");
        let unrelated_key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(vec!["unrelated.invalid".into()]).unwrap();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Unrelated test root");
        let unrelated_cert = params.self_signed(&unrelated_key).unwrap().der().clone();
        for (root, expected_error) in [
            (unrelated_cert, "UnknownIssuer"),
            (cert, "certificate not valid for name"),
        ] {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let factory = TokioWebSocketTransportFactory::new()
                    .with_url(format!(
                        "wss://127.0.0.1:{}/ws/chat",
                        listener.local_addr().unwrap().port()
                    ))
                    .with_connector(Connector::Rustls(trusted_connector(
                        root,
                        &TicketStore::new(),
                    )));
                let server = async {
                    let (tcp, _) = listener.accept().await.unwrap();
                    assert!(
                        tokio_rustls::TlsAcceptor::from(server_config.clone())
                            .accept(tcp)
                            .await
                            .is_err()
                    );
                };
                let client = async {
                    let error = match factory.create_transport().await {
                        Ok(_) => panic!("invalid TLS peer was accepted"),
                        Err(error) => error,
                    };
                    assert!(error.to_string().contains(expected_error), "{error}");
                };
                tokio::join!(server, client);
            })
            .await
            .expect("local TLS rejection timed out");
        }
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn direct_rustls_connector_sends_dns_sni_and_checks_hostname() {
        let (server_config, cert) = tls_server_config("localhost");
        let connector = trusted_connector(cert, &TicketStore::new());
        assert!(connector.config().enable_sni);
        for name in ["localhost", "wrong.invalid"] {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                // DNS names go only to rustls, never to the socket resolver or factory.
                let server = async {
                    let (tcp, _) = listener.accept().await.unwrap();
                    tokio_rustls::TlsAcceptor::from(server_config.clone())
                        .accept(tcp)
                        .await
                };
                let client = async {
                    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
                    connector
                        .connect(rustls::pki_types::ServerName::try_from(name).unwrap(), tcp)
                        .await
                };
                let (server, client) = tokio::join!(server, client);
                if name == "localhost" {
                    assert_eq!(server.unwrap().get_ref().1.server_name(), Some(name));
                    assert!(client.is_ok());
                } else {
                    assert!(server.is_err());
                    let error = match client {
                        Ok(_) => panic!("wrong DNS name was accepted"),
                        Err(error) => error,
                    };
                    assert!(
                        error.to_string().contains("certificate not valid for name"),
                        "{error}"
                    );
                }
            })
            .await
            .expect("direct rustls DNS-name test timed out");
        }
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    struct RoutedDialer(std::net::SocketAddr);

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[async_trait]
    impl StreamDialer for RoutedDialer {
        async fn dial(&self, host: &str, port: u16) -> Result<BoxedStream, TokioTransportError> {
            assert!(matches!(host, "localhost" | "wrong.invalid"));
            assert_eq!(port, self.0.port());
            Ok(Box::new(tokio::net::TcpStream::connect(self.0).await?))
        }
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn custom_dials_use_the_url_hostname_for_sni_and_verification() {
        let (server_config, cert) = tls_server_config("localhost");
        let tls = trusted_connector(cert, &TicketStore::new());
        for name in ["localhost", "wrong.invalid"] {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let factory = TokioWebSocketTransportFactory::new()
                    .with_url(format!("wss://{name}:{}/ws/chat?ED=AQ==", addr.port()))
                    .with_connector(Connector::Rustls(tls.clone()))
                    .with_dialer(RoutedDialer(addr));
                let server = async {
                    let (tcp, _) = listener.accept().await.unwrap();
                    let result = tokio_rustls::TlsAcceptor::from(server_config.clone())
                        .accept(tcp)
                        .await;
                    if name == "localhost" {
                        let stream = result.unwrap();
                        assert_eq!(stream.get_ref().1.server_name(), Some(name));
                        let (request, mut ws) = tokio_websockets::ServerBuilder::new()
                            .accept(stream)
                            .await
                            .unwrap();
                        assert_eq!(
                            request.headers()[http::header::HOST],
                            format!("{name}:{}", addr.port())
                        );
                        assert_eq!(
                            request.uri().path_and_query().unwrap().as_str(),
                            "/ws/chat?ED=AQ=="
                        );
                        assert_eq!(request.headers()[http::header::ORIGIN], WHATSAPP_WEB_ORIGIN);
                        assert!(ws.next().await.unwrap().unwrap().is_close());
                    } else {
                        assert!(result.is_err());
                    }
                };
                let client = async {
                    match factory.create_transport().await {
                        Ok((transport, _events)) => {
                            assert_eq!(name, "localhost");
                            transport.disconnect().await;
                        }
                        Err(error) => {
                            assert_eq!(name, "wrong.invalid");
                            assert!(
                                error.to_string().contains("certificate not valid for name"),
                                "{error}"
                            );
                            assert!(matches!(
                                error.downcast_ref::<TokioTransportError>(),
                                Some(TokioTransportError::Connect(_))
                            ));
                        }
                    }
                };
                tokio::join!(server, client);
                assert!(factory.default_connector.get().is_none());
                assert!(Arc::ptr_eq(
                    tls.config(),
                    rustls_config(factory.connector.as_ref().unwrap())
                ));
            })
            .await
            .unwrap();
        }
    }

    /// The retained default must stay unbuilt when the caller supplied one:
    /// building it anyway would pay for a TLS config nothing ever dials with.
    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn a_custom_connector_leaves_the_default_unbuilt() {
        let mut factory =
            TokioWebSocketTransportFactory::new().with_connector(default_tls_connector().unwrap());

        attempt_dial(&mut factory).await;

        assert!(
            factory.default_connector.get().is_none(),
            "a caller-supplied connector was bypassed"
        );
    }

    /// Runs one upgrade attempt against a throwaway listener and returns the
    /// request bytes the peer read.
    ///
    /// tokio-websockets exposes no view of the request it builds, so the socket
    /// is the only place the header is observable — which is also the only
    /// place it matters. `ws://` keeps the listener plain: `connect()` routes
    /// that scheme through `Connector::Plain` and ignores our TLS connector.
    /// The connect itself always fails, because the listener answers nothing.
    async fn captured_upgrade_request(
        factory: TokioWebSocketTransportFactory,
        custom: bool,
    ) -> Result<String, Box<dyn std::error::Error>> {
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;

        let server = tokio::task::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            let mut request = Vec::new();
            let mut buf = [0u8; 512];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf).await? {
                    0 => break,
                    n => request.extend_from_slice(&buf[..n]),
                }
            }
            Ok::<_, std::io::Error>(String::from_utf8_lossy(&request).into_owned())
        });

        let _ = with_test_dialer(factory, custom)
            .with_url(format!("ws://{addr}/ws/chat?ED=AQ=="))
            .create_transport()
            .await;

        Ok(server.await??)
    }

    #[tokio::test]
    async fn direct_and_custom_upgrade_requests_are_equivalent() {
        let direct = captured_upgrade_request(TokioWebSocketTransportFactory::new(), false)
            .await
            .unwrap();
        let custom = captured_upgrade_request(TokioWebSocketTransportFactory::new(), true)
            .await
            .unwrap();
        let stable_headers = |request: &str| {
            request
                .lines()
                .filter(|line| {
                    // Each fixture has its own ephemeral port and random nonce.
                    !line.starts_with("Host:") && !line.starts_with("Sec-WebSocket-Key:")
                })
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(stable_headers(&direct), stable_headers(&custom));
    }

    #[tokio::test]
    async fn upgrade_carries_the_web_origin_by_default() -> Result<(), Box<dyn std::error::Error>> {
        for custom in [false, true] {
            let request =
                captured_upgrade_request(TokioWebSocketTransportFactory::new(), custom).await?;
            assert!(request.starts_with("GET /ws/chat?ED=AQ== HTTP/1.1\r\n"));
            assert!(
                request.contains(&format!("origin: {WHATSAPP_WEB_ORIGIN}\r\n")),
                "upgrade must carry the WA Web origin, got:\n{request}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn with_origin_replaces_the_default() -> Result<(), Box<dyn std::error::Error>> {
        for custom in [false, true] {
            let request = captured_upgrade_request(
                TokioWebSocketTransportFactory::new().with_origin("https://relay.example"),
                custom,
            )
            .await?;
            assert!(
                request.contains("origin: https://relay.example\r\n"),
                "{request}"
            );
            assert!(!request.contains(WHATSAPP_WEB_ORIGIN), "{request}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn without_origin_omits_the_header() -> Result<(), Box<dyn std::error::Error>> {
        for custom in [false, true] {
            let request = captured_upgrade_request(
                TokioWebSocketTransportFactory::new().without_origin(),
                custom,
            )
            .await?;
            assert!(
                !request.to_ascii_lowercase().contains("origin:"),
                "{request}"
            );
        }
        Ok(())
    }
}
