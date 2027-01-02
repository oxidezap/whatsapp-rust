// ureq is a blocking HTTP client that depends on std::net and OS threads.
// It cannot work on wasm32 targets — users must provide their own HttpClient.
#![cfg(not(target_arch = "wasm32"))]

use async_trait::async_trait;
use rustls::crypto::CryptoProvider;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use thiserror::Error;
use ureq::tls::{TlsConfig, TlsConfigBuilder};
use wacore::net::HttpError;
type Result<T> = std::result::Result<T, HttpError>;
use wacore::net::{HttpClient, HttpRequest, HttpResponse, StreamingHttpResponse, UploadBody};
use wacore::stats::HttpResourceReport;

mod link_preview;
pub use link_preview::UreqLinkPreviewFetcher;

/// Strongly typed HTTP error for the ureq-based client.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum UreqHttpError {
    #[error("Unsupported HTTP method: {0}")]
    UnsupportedMethod(String),
    #[error("Streaming only supports GET, got: {0}")]
    StreamingUnsupportedMethod(String),
    #[error("Upload streaming only supports POST, got: {0}")]
    UploadStreamingUnsupportedMethod(String),
    #[error("{0}")]
    Ureq(#[from] ureq::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Join(#[from] tokio::task::JoinError),
}

impl From<UreqHttpError> for HttpError {
    fn from(error: UreqHttpError) -> Self {
        match &error {
            UreqHttpError::Ureq(ureq::Error::Timeout(_)) => Self::timeout(error),
            UreqHttpError::Ureq(ureq::Error::Io(cause)) | UreqHttpError::Io(cause)
                if cause.kind() == std::io::ErrorKind::TimedOut =>
            {
                Self::timeout(error)
            }
            _ => Self::adapter(error),
        }
    }
}

/// Default per-response transport cap (2 GiB), independent of media policy.
/// Overrides ureq's 10 MiB default on `read_to_vec()`.
pub const DEFAULT_MAX_BODY_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Per-buffer size for the default agent (16 KiB vs ureq's 128 KiB default):
/// WA API payloads are small JSON; media uses streaming I/O.
const INPUT_BUFFER_BYTES: u64 = 16 * 1024;
const OUTPUT_BUFFER_BYTES: u64 = 16 * 1024;
/// Idle connections the default agent's pool may retain.
const MAX_IDLE_CONNECTIONS: u64 = 3;
/// Longest the default agent waits for a single socket read or write to make
/// progress. Restarts with every transfer, so a slow link is never cut off for
/// being slow; only a host that went silent is.
const IO_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// HTTP client implementation using `ureq` for synchronous HTTP requests.
/// Buffered network requests run in `tokio::task::spawn_blocking`.
#[derive(Clone)]
pub struct UreqHttpClient {
    agent: ureq::Agent,
    /// Total-bytes cap for both [`UreqHttpClient::execute`] and the reader from
    /// [`UreqHttpClient::execute_streaming`]. Bounds an in-memory sink so a
    /// hostile CDN can't grow it indefinitely; defaults to this adapter's 2 GiB cap.
    max_body_bytes: u64,
    /// Provenance of `agent`: true when built by [`build_agent`]. The pool
    /// report is a constant of that config, so [`UreqHttpClient::resource_report`]
    /// reconstructs it instead of storing a copy per client.
    is_default_agent: bool,
    /// Set by the first request. Shared, because cloning shares the agent and
    /// therefore the pool. Read by [`UreqHttpClient::resource_report`].
    requested: Arc<AtomicBool>,
}

// Manual `Debug` so the `pool_report` field below keeps rendering exactly what
// the stored `Option<HttpResourceReport>` used to render.
impl std::fmt::Debug for UreqHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UreqHttpClient")
            .field("agent", &self.agent)
            .field("max_body_bytes", &self.max_body_bytes)
            .field("pool_report", &self.stored_pool_report())
            .field("requested", &self.requested)
            .finish()
    }
}

/// Pool footprint of the default agent once it has connected: each idle
/// connection keeps an input and an output buffer. ureq exposes neither the live
/// pool size nor in-flight buffering, so this is an upper-bound estimate, not a
/// measurement.
fn default_pool_report() -> HttpResourceReport {
    HttpResourceReport {
        pool_connections: Some(MAX_IDLE_CONNECTIONS),
        pool_buffer_bytes: Some(MAX_IDLE_CONNECTIONS * (INPUT_BUFFER_BYTES + OUTPUT_BUFFER_BYTES)),
        inflight_bytes: None,
    }
}

/// What the pool holds before the first request: nothing.
const EMPTY_POOL_REPORT: HttpResourceReport = HttpResourceReport {
    pool_connections: Some(0),
    pool_buffer_bytes: Some(0),
    inflight_bytes: None,
};

/// Latches that ureq is about to be handed a request it can actually send.
///
/// Decided before dispatch rather than from the error afterwards, because the
/// two are not the same question: a redirect to a malformed `Location` fails
/// with the same `BadUri` as a malformed request, long after the first one
/// reached the wire. Anything ureq refuses to build never opens a socket, so
/// the pool stays provably empty; everything past this point is its business.
///
/// The three refusals: `headers_ref` reports a builder carrying a bad header
/// name or value, ureq rejects a URI with no host or no known scheme, and a
/// request carrying `Connection: close` returns its socket to nobody. Erring
/// towards "not dispatchable" if those rules ever widen keeps the estimate a
/// lower bound, which is the direction that stays honest.
///
/// Relaxed: the flag feeds an on-demand estimate, not a happens-before.
fn mark_if_dispatchable<Any>(requested: &AtomicBool, req: &ureq::RequestBuilder<Any>, url: &str) {
    let Some(headers) = req.headers_ref() else {
        return;
    };
    // Mirrors ureq's own rule (`ureq_proto`'s `Call::new` asks its
    // `HeaderIterExt::has` for the `close` token), because the question here is
    // what ureq will do with the socket, not what the RFC lets a caller write.
    // `has` reads `Connection` as the comma-separated token list RFC 9110 says
    // it is: each element trimmed and compared case-insensitively. `keep-alive,
    // close` therefore closes the connection, which the earlier whole-value
    // comparison against `close` got wrong.
    let pools = !headers
        .get_all(ureq::http::header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|element| element.trim().eq_ignore_ascii_case("close"));
    let dispatchable = pools
        && ureq::http::Uri::try_from(url).is_ok_and(|uri| {
            uri.authority().is_some() && matches!(uri.scheme_str(), Some("http" | "https"))
        });
    if dispatchable {
        requested.store(true, Ordering::Relaxed);
    }
}

impl UreqHttpClient {
    /// Create a client with a 10-second connection establishment budget,
    /// including proxy negotiation and TLS. Both IP families remain enabled.
    /// A request also fails with a timeout once the host neither accepts nor
    /// sends a byte for 60 seconds.
    /// Use [`Self::with_agent`] to supply a different connection policy.
    pub fn new() -> Self {
        Self {
            agent: build_agent(),
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            is_default_agent: true,
            requested: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Create a client with a pre-configured [`ureq::Agent`].
    ///
    /// The agent retains its own TLS and connection policy. For HTTPS, configure
    /// its TLS provider explicitly, install a process-wide rustls provider, or
    /// build its TLS configuration with [`Self::tls_config_builder`].
    pub fn with_agent(agent: ureq::Agent) -> Self {
        Self {
            agent,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            // A custom agent's buffer/pool sizes are opaque — don't guess.
            is_default_agent: false,
            requested: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Start from the SDK's TLS settings when building a custom agent.
    ///
    /// An application-installed rustls provider takes precedence over AWS-LC
    /// and Ring, in that order. With neither feature enabled, HTTPS requires
    /// an application-supplied provider.
    ///
    /// ```
    /// use whatsapp_rust_ureq_http_client::UreqHttpClient;
    ///
    /// let agent = ureq::Agent::config_builder()
    ///     .max_idle_connections(16)
    ///     .max_idle_connections_per_host(16)
    ///     .tls_config(UreqHttpClient::tls_config_builder().build())
    ///     .build()
    ///     .new_agent();
    /// let client = UreqHttpClient::with_agent(agent);
    /// ```
    pub fn tls_config_builder() -> TlsConfigBuilder {
        let builder =
            TlsConfig::builder().disable_verification(cfg!(feature = "danger-skip-tls-verify"));
        match tls_provider() {
            Some(provider) => builder.unversioned_rustls_crypto_provider(provider),
            None => builder,
        }
    }

    /// Override the per-response cap for [`UreqHttpClient::execute`] and
    /// [`UreqHttpClient::execute_streaming`]. Set to `u64::MAX` to disable; a
    /// hostile server can then exhaust memory.
    pub fn with_max_body_bytes(mut self, max_body_bytes: u64) -> Self {
        self.max_body_bytes = max_body_bytes;
        self
    }

    /// Typed dispatch entry point for the same exchange the
    /// [`HttpClient::execute`] impl performs, without the trait-object future
    /// box. Closed-dispatch holders (`AnyHttpClient` in the SDK crate) call
    /// this directly; the trait impl below forwards here so both paths share
    /// one body and cannot drift.
    pub async fn execute_typed(&self, request: HttpRequest) -> Result<HttpResponse> {
        enum Method {
            Get,
            Post,
        }
        let method = match request.method.as_str() {
            "GET" => Method::Get,
            "POST" => Method::Post,
            _ => return Err(UreqHttpError::UnsupportedMethod(request.method).into()),
        };
        let agent = self.agent.clone();
        let max_body_bytes = self.max_body_bytes;
        let requested = self.requested.clone();
        // Since ureq is blocking, we must use spawn_blocking
        let result = tokio::task::spawn_blocking(
            move || -> std::result::Result<HttpResponse, UreqHttpError> {
                let response = match method {
                    Method::Get => {
                        let mut req = status_as_response(agent.get(&request.url));
                        for (key, value) in &request.headers {
                            req = req.header(key, value);
                        }
                        mark_if_dispatchable(&requested, &req, &request.url);
                        req.call()?
                    }
                    Method::Post => {
                        let mut req = status_as_response(agent.post(&request.url));
                        for (key, value) in &request.headers {
                            req = req.header(key, value);
                        }
                        mark_if_dispatchable(&requested, &req, &request.url);
                        if let Some(body) = request.body {
                            req.send(&body[..])?
                        } else {
                            req.send(&[])?
                        }
                    }
                };

                let status_code = response.status().as_u16();
                let body = read_body(response, max_body_bytes)?;

                Ok(HttpResponse::new(status_code, body))
            },
        )
        .await
        .map_err(UreqHttpError::Join)??;

        Ok(result)
    }

    /// The constant report a stored field used to hold: the default agent's
    /// pool footprint, or `None` for a caller-supplied agent whose buffer/pool
    /// config is opaque to us.
    fn stored_pool_report(&self) -> Option<HttpResourceReport> {
        self.is_default_agent.then(default_pool_report)
    }
}

impl Default for UreqHttpClient {
    fn default() -> Self {
        Self::new()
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

fn tls_provider() -> Option<Arc<CryptoProvider>> {
    if let Some(provider) = CryptoProvider::get_default() {
        return Some(Arc::clone(provider));
    }
    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    return Some(Arc::clone(&BUILT_IN_PROVIDER));

    #[cfg(not(any(feature = "ring", feature = "aws-lc-rs")))]
    None
}

fn build_agent() -> ureq::Agent {
    agent_config(IO_IDLE_TIMEOUT).build().new_agent()
}

fn agent_config(
    idle: std::time::Duration,
) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    ureq::Agent::config_builder()
        // 16 KB per buffer instead of the 128 KB default.
        // WA API payloads are small JSON; media uses streaming I/O.
        .input_buffer_size(INPUT_BUFFER_BYTES as usize)
        .output_buffer_size(OUTPUT_BUFFER_BYTES as usize)
        .max_idle_connections(MAX_IDLE_CONNECTIONS as usize)
        .max_idle_connections_per_host(2)
        // ureq divides this budget across resolved addresses. Without it, a
        // silent first address uses the OS connect deadline and can outlive
        // the SDK's 20s version-fetch timeout before trying the other family.
        // Leave time for DNS and the response; retain both IP families and
        // avoid racing blocking workers that cannot be cancelled on drop.
        .timeout_connect(Some(std::time::Duration::from_secs(10)))
        // Media host rotation only advances on an error, so a host that takes
        // the connection and then goes silent has to produce one. Per
        // operation rather than per phase: a total budget would also cut off a
        // large transfer that is still moving.
        .timeout_per_read(Some(idle))
        .timeout_per_write(Some(idle))
        .tls_config(UreqHttpClient::tls_config_builder().build())
}

/// Deliver 4xx/5xx as a response instead of `ureq::Error::StatusCode`.
///
/// [`HttpClient`] reserves `Err` for transport failures: the media paths read
/// `status_code` to decide whether a failure is retryable on the same host
/// (5xx), needs a refreshed media-auth token (401/403), or a re-derived URL
/// (404/410). ureq's default would collapse all of those into one opaque error
/// and take the media-conn refresh with it.
///
/// Set per request rather than on the agent, so a caller-supplied agent
/// ([`UreqHttpClient::with_agent`]) — which carries ureq's defaults, not ours —
/// still honors the contract.
fn status_as_response<Any>(req: ureq::RequestBuilder<Any>) -> ureq::RequestBuilder<Any> {
    req.config()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
}

/// Ceiling on a non-2xx body, on top of [`UreqHttpClient::max_body_bytes`]
/// rather than instead of it — that knob is the caller's memory bound, and an
/// error page is not a reason to overrun it.
///
/// A CDN error page is diagnostic text, not payload: `upload.rs` puts it in the
/// error message, and WhatsApp Web goes further, reclassifying a 403 whose body
/// says `URL signature expired` as an expired URL rather than a refusal. Worth
/// a few KiB, never worth the megabytes a hostile host could send.
const ERROR_BODY_CAP: u64 = 64 * 1024;

/// Read the response body, keeping the status readable no matter what.
///
/// A 2xx body IS the payload, so an over-cap read there stays an error — the
/// caller must not mistake a truncated media file for a complete one. A non-2xx
/// body is diagnostic, so it is truncated instead: losing the tail of an error
/// page costs nothing, while losing the status costs the media-conn refresh
/// (see [`status_as_response`]).
///
/// Truncating leaves bytes unread, so ureq drops the connection instead of
/// pooling it. That is the intended trade: draining an unbounded error body to
/// save a socket hands a broken or hostile host a way to spend our time, and
/// the host that just answered 401/403 is the one this attempt is about to
/// rotate away from anyway.
fn read_body(
    response: ureq::http::Response<ureq::Body>,
    max_body_bytes: u64,
) -> std::result::Result<Vec<u8>, UreqHttpError> {
    if response.status().is_success() {
        // ureq's `read_to_vec()` default cap is 10 MiB.
        return Ok(response
            .into_body()
            .into_with_config()
            .limit(max_body_bytes)
            .read_to_vec()?);
    }

    let mut body = Vec::new();
    let mut reader = std::io::Read::take(
        response.into_body().into_reader(),
        max_body_bytes.min(ERROR_BODY_CAP),
    );
    // A read that fails partway still leaves the status worth returning.
    let _ = std::io::Read::read_to_end(&mut reader, &mut body);
    Ok(body)
}

#[async_trait]
impl HttpClient for UreqHttpClient {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse> {
        self.execute_typed(request).await
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn execute_streaming(&self, request: HttpRequest) -> Result<StreamingHttpResponse> {
        // Note: no spawn_blocking here — this is called FROM within spawn_blocking
        // by the streaming download code. The entire HTTP fetch + decrypt happens
        // in one blocking thread.
        let response = match request.method.as_str() {
            "GET" => {
                let mut req = status_as_response(self.agent.get(&request.url));
                for (key, value) in &request.headers {
                    req = req.header(key, value);
                }
                mark_if_dispatchable(&self.requested, &req, &request.url);
                req.call().map_err(UreqHttpError::Ureq)?
            }
            method => {
                return Err(UreqHttpError::StreamingUnsupportedMethod(method.to_string()).into());
            }
        };

        let status_code = response.status().as_u16();
        // Bound the streaming reader to the same cap `execute` enforces: an
        // in-memory sink (`Client::download` buffers into a `Vec`) must not be
        // driveable to OOM by a CDN that streams past the declared length. Over
        // the cap the reader hits EOF and the downstream MAC/SHA check fails,
        // rather than growing the sink unbounded. `DOWNLOAD_PREALLOC_CAP` only
        // sizes the initial allocation, not the total read.
        let reader = std::io::Read::take(response.into_body().into_reader(), self.max_body_bytes);

        Ok(StreamingHttpResponse::new(status_code, Box::new(reader)))
    }

    fn supports_upload_streaming(&self) -> bool {
        true
    }

    fn execute_upload(
        &self,
        request: HttpRequest,
        body: UploadBody,
        content_length: u64,
    ) -> Result<HttpResponse> {
        // No spawn_blocking — like execute_streaming, this is driven from within
        // a blocking context, and the reader is read on this thread.
        if request.method != "POST" {
            return Err(UreqHttpError::UploadStreamingUnsupportedMethod(request.method).into());
        }

        let mut req = status_as_response(self.agent.post(&request.url));
        for (key, value) in &request.headers {
            req = req.header(key, value);
        }
        // Explicit Content-Length keeps ureq length-delimited instead of chunked
        // (which WhatsApp's CDN rejects) for an arbitrary reader body.
        let content_length = content_length.to_string();
        req = req.header("content-length", content_length.as_str());

        mark_if_dispatchable(&self.requested, &req, &request.url);
        let response = req
            .send(ureq::SendBody::from_owned_reader(body))
            .map_err(UreqHttpError::Ureq)?;

        let status_code = response.status().as_u16();
        let body = read_body(response, self.max_body_bytes)?;

        Ok(HttpResponse::new(status_code, body))
    }

    /// An empty pool before the first request, the configured cap after it.
    ///
    /// ureq allocates per connection, not per agent, so an agent that has never
    /// connected holds no buffers at all: 2.8 KiB of measured RSS against the
    /// 96 KiB the cap advertises. Reporting the cap there put a quarter of a
    /// session's estimate on memory that was not resident, and the client's
    /// `resource_report()` total promises a lower bound.
    ///
    /// A latch, not a timer, even though ureq does expire idle connections
    /// (`max_idle_age`, 15s): it expires them lazily, from `connect` and
    /// `reuse`, so the buffers of an aged-out connection stay resident until
    /// some later request touches the pool. Residency is what this reports, so
    /// dropping the estimate on a clock would understate it for as long as
    /// nothing asks ureq for a connection — the one direction a lower bound
    /// must never take.
    ///
    /// Both answers need an agent we built. A caller-supplied one
    /// ([`UreqHttpClient::with_agent`]) may already have connected before it
    /// reached us, since agents share their pool with every clone, so its pool
    /// is as opaque as its buffer sizes and stays unreported.
    fn resource_report(&self) -> Option<HttpResourceReport> {
        let pool_report = self.stored_pool_report()?;
        if !self.requested.load(Ordering::Relaxed) {
            return Some(EMPTY_POOL_REPORT);
        }
        Some(pool_report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    mod rejection;

    #[test]
    fn maps_ureq_timeouts_to_the_portable_http_error() {
        let error = HttpError::from(UreqHttpError::Ureq(ureq::Error::Timeout(
            ureq::Timeout::Connect,
        )));
        assert!(error.is_timeout());
        assert!(
            std::error::Error::source(&error).is_some_and(|source| source.is::<UreqHttpError>())
        );
    }

    #[test]
    fn adapter_error_retains_the_concrete_io_source() {
        use std::error::Error;
        let error = HttpError::from(UreqHttpError::Io(std::io::Error::other("fixture")));
        let adapter = error.source().expect("adapter source");
        assert!(adapter.is::<UreqHttpError>());
        assert!(
            adapter
                .source()
                .is_some_and(|source| source.is::<std::io::Error>())
        );
    }

    #[test]
    fn default_connect_budget_preserves_custom_agent_policy() {
        let client = UreqHttpClient::new();
        assert_eq!(
            client.agent.config().timeouts().connect,
            Some(Duration::from_secs(10))
        );
        assert_eq!(
            client.agent.config().ip_family(),
            ureq::config::IpFamily::Any
        );
        // A connect bound must not impose a whole-transfer deadline on media.
        assert_eq!(client.agent.config().timeouts().global, None);
        assert_eq!(
            client.agent.config().timeout_per_read(),
            Some(IO_IDLE_TIMEOUT)
        );
        assert_eq!(
            client.agent.config().timeout_per_write(),
            Some(IO_IDLE_TIMEOUT)
        );

        let custom = UreqHttpClient::with_agent(
            ureq::config::Config::builder()
                .timeout_connect(Some(Duration::from_secs(42)))
                .build()
                .into(),
        );
        assert_eq!(
            custom.agent.config().timeouts().connect,
            Some(Duration::from_secs(42))
        );
    }

    /// Takes one connection, reads at most `take` bytes of it and then holds it
    /// open without ever answering.
    fn spawn_mute_server(take: u64) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let _ = std::io::copy(&mut (&stream).take(take), &mut std::io::sink());
            thread::sleep(Duration::from_secs(60));
            drop(stream);
        });
        format!("http://{addr}")
    }

    /// Upload `len` bytes on a thread of its own, so a request that hangs fails
    /// the test instead of hanging it.
    fn upload_outcome(url: String, len: u64) -> Result<HttpResponse> {
        let client = UreqHttpClient::with_agent(
            agent_config(Duration::from_millis(300))
                // The servers are on loopback, whatever proxy the environment names.
                .proxy(None)
                .build()
                .new_agent(),
        );
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let body = Box::new(std::io::repeat(7).take(len));
            let _ = tx.send(client.execute_upload(HttpRequest::post(url), body, len));
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("the upload must not wait on a silent host")
    }

    #[test]
    fn upload_times_out_when_the_host_never_answers() {
        let error = upload_outcome(spawn_mute_server(u64::MAX), 5000)
            .expect_err("no answer must fail the upload");
        assert!(error.is_timeout(), "{error:?}");
    }

    #[test]
    fn upload_times_out_when_the_host_stops_reading() {
        // Larger than both loopback socket buffers, so the write itself blocks.
        let error = upload_outcome(spawn_mute_server(1024), 64 * 1024 * 1024)
            .expect_err("a stalled body must fail the upload");
        assert!(error.is_timeout(), "{error:?}");
    }

    /// The bound is on silence, not on the exchange: this answer takes several
    /// times the idle timeout to arrive, one byte at a time.
    #[test]
    fn a_slow_answer_that_keeps_moving_is_not_cut_off() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            for byte in b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}" {
                if stream.write_all(&[*byte]).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
            // Drain the request so closing does not reset the connection.
            let _ = std::io::copy(&mut stream, &mut std::io::sink());
        });
        let response = upload_outcome(url, 5).expect("a moving answer must succeed");
        assert_eq!(response.status_code, 200);
        assert_eq!(response.body, b"{}");
    }

    // Linux drops SYNs once a listener's accept queue is full. Keep its
    // established sockets alive without accepting them to create a silent TCP
    // destination entirely on loopback, with no routing/firewall changes.
    #[cfg(target_os = "linux")]
    fn silent_listener(addr: &str) -> (TcpListener, Vec<std::net::TcpStream>) {
        let listener = TcpListener::bind(addr).expect("bind silent loopback listener");
        let addr = listener.local_addr().unwrap();
        let mut queued = Vec::new();
        for _ in 0..512 {
            match std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(50)) {
                Ok(stream) => queued.push(stream),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                    return (listener, queued);
                }
                Err(e) => panic!("filling accept queue: {e}"),
            }
        }
        panic!("loopback accept queue did not saturate");
    }

    #[cfg(target_os = "linux")]
    #[derive(Debug)]
    struct FixedResolver(Vec<std::net::SocketAddr>);

    #[cfg(target_os = "linux")]
    impl ureq::unversioned::resolver::Resolver for FixedResolver {
        fn resolve(
            &self,
            _: &ureq::http::Uri,
            _: &ureq::config::Config,
            _: ureq::unversioned::transport::NextTimeout,
        ) -> std::result::Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error>
        {
            let mut addrs = self.empty();
            for addr in &self.0 {
                addrs.push(*addr);
            }
            Ok(addrs)
        }
    }

    #[cfg(target_os = "linux")]
    fn fallback_from_silent_family(silent: &str, working: &str) {
        use ureq::unversioned::transport::DefaultConnector;

        // Both directions need IPv6 loopback, which can be disabled on Linux.
        match TcpListener::bind("[::1]:0") {
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
                ) =>
            {
                eprintln!("skipping dual-stack fallback: IPv6 loopback unavailable: {error}");
                return;
            }
            Err(error) => panic!("probe IPv6 loopback: {error}"),
        }
        let (silent, _queued) = silent_listener(silent);
        let working = TcpListener::bind(working).expect("bind working loopback listener");
        let working_addr = working.local_addr().unwrap();
        let server = thread::spawn(move || {
            working.set_nonblocking(true).unwrap();
            let deadline = wacore::time::Instant::now() + Duration::from_secs(35);
            let mut stream = loop {
                match working.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            wacore::time::Instant::now() < deadline,
                            "fallback never dialed"
                        );
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("accept fallback: {e}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
        });
        let agent = ureq::Agent::with_parts(
            build_agent().config().clone(),
            DefaultConnector::default(),
            FixedResolver(vec![silent.local_addr().unwrap(), working_addr]),
        );
        let start = wacore::time::Instant::now();
        let result = agent
            .get("http://fallback.invalid/")
            .config()
            .proxy(None)
            // A watchdog for the old unbounded config. With two addresses,
            // it spends 20s on the first; the fixed 10s connect budget spends
            // about 6.7s there, leaving time inside the SDK's outer 20s bound.
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .call();
        let elapsed = start.elapsed();
        server.join().expect("fallback HTTP server");
        assert_eq!(result.unwrap().body_mut().read_to_string().unwrap(), "ok");
        assert!(
            elapsed < Duration::from_secs(15),
            "fallback took {elapsed:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn silent_ipv6_reaches_ipv4_within_connect_budget() {
        fallback_from_silent_family("[::1]:0", "127.0.0.1:0");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn silent_ipv4_reaches_ipv6_within_connect_budget() {
        fallback_from_silent_family("127.0.0.1:0", "[::1]:0");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn silent_only_address_preserves_typed_connect_timeout() {
        let (silent, _queued) = silent_listener("127.0.0.1:0");
        let agent = ureq::Agent::with_parts(
            build_agent().config().clone(),
            ureq::unversioned::transport::DefaultConnector::default(),
            FixedResolver(vec![silent.local_addr().unwrap()]),
        );
        let error = agent
            .get("http://fallback.invalid/")
            .config()
            .proxy(None)
            .timeout_connect(Some(Duration::from_millis(100)))
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .call()
            .expect_err("the only address cannot connect");
        assert!(matches!(
            error,
            ureq::Error::Timeout(ureq::Timeout::Connect)
        ));
    }

    fn spawn_fixed_size_server(body_size: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let mut total = Vec::new();
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    return;
                }
                total.extend_from_slice(&buf[..n]);
                if total.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body_size
            );
            stream.write_all(header.as_bytes()).unwrap();
            let chunk = vec![0xABu8; 64 * 1024];
            let mut sent = 0usize;
            while sent < body_size {
                let take = chunk.len().min(body_size - sent);
                stream.write_all(&chunk[..take]).unwrap();
                sent += take;
            }
        });
        format!("http://{}", addr)
    }

    /// Regression: ureq 3.x caps `read_to_vec()` at 10 MiB by default.
    #[tokio::test(flavor = "current_thread")]
    async fn execute_accepts_body_larger_than_ureq_default_limit() {
        const SIZE: usize = 12 * 1024 * 1024;
        let url = spawn_fixed_size_server(SIZE);
        let resp = UreqHttpClient::new()
            .execute(HttpRequest::get(url))
            .await
            .expect("body must fit under the configured cap");
        assert_eq!(resp.status_code, 200);
        assert_eq!(resp.body.len(), SIZE);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn with_max_body_bytes_enforces_tighter_cap() {
        const SIZE: usize = 4 * 1024 * 1024;
        let url = spawn_fixed_size_server(SIZE);
        UreqHttpClient::new()
            .with_max_body_bytes(1024)
            .execute(HttpRequest::get(url))
            .await
            .expect_err("1 KiB cap must reject a 4 MiB body");
    }

    // The streaming reader must honor the same cap: an over-cap body is
    // truncated at EOF (the caller's decrypt/MAC check then rejects it) instead
    // of growing an in-memory sink to OOM.
    #[tokio::test(flavor = "current_thread")]
    async fn execute_streaming_bounds_body_at_cap() {
        const SIZE: usize = 4 * 1024 * 1024;
        const CAP: u64 = 1024;
        let url = spawn_fixed_size_server(SIZE);
        let read = tokio::task::spawn_blocking(move || {
            let mut resp = UreqHttpClient::new()
                .with_max_body_bytes(CAP)
                .execute_streaming(HttpRequest::get(url))
                .expect("streaming GET should start");
            let mut sink = std::io::sink();
            std::io::copy(&mut resp.body, &mut sink).expect("draining the reader should not error")
        })
        .await
        .unwrap();
        assert_eq!(read, CAP, "streaming body must stop at the cap");
    }

    /// Captures the raw request headers and body of a single POST, then replies 200.
    fn spawn_capture_server() -> (String, std::sync::mpsc::Receiver<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let header_end = loop {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&tmp[..n]);
            };
            let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let content_length = headers.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-length") {
                    v.trim().parse::<usize>().ok()
                } else {
                    None
                }
            });
            let mut body = buf[header_end..].to_vec();
            if let Some(cl) = content_length {
                while body.len() < cl {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&tmp[..n]);
                }
            }
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
            let _ = tx.send((headers, body));
        });
        (format!("http://{addr}"), rx)
    }

    fn parsed_content_length(headers: &str) -> Option<usize> {
        headers.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
    }

    /// The key invariant: an arbitrary (non-`File`) reader body must be sent with
    /// an explicit Content-Length and never chunked — matching WhatsApp Web.
    #[test]
    fn upload_streaming_sets_content_length_not_chunked() {
        let (url, rx) = spawn_capture_server();
        let payload: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        let client = UreqHttpClient::new();

        let resp = client
            .execute_upload(
                HttpRequest::post(url),
                Box::new(std::io::Cursor::new(payload.clone())),
                payload.len() as u64,
            )
            .expect("upload should succeed");
        assert_eq!(resp.status_code, 200);

        let (headers, body) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("server should capture the request");
        assert_eq!(
            parsed_content_length(&headers),
            Some(payload.len()),
            "exact Content-Length expected, headers:\n{headers}"
        );
        assert!(
            !headers.to_ascii_lowercase().contains("transfer-encoding"),
            "body must not be chunked, headers:\n{headers}"
        );
        assert_eq!(body, payload, "server must receive the exact bytes");
    }

    /// A body larger than the 16 KiB output buffer exercises real chunked reads
    /// from the reader while still arriving intact and length-delimited.
    #[test]
    fn upload_streaming_large_body_integrity() {
        let (url, rx) = spawn_capture_server();
        let payload: Vec<u8> = (0..200_000usize).map(|i| (i % 251) as u8).collect();
        let client = UreqHttpClient::new();

        let resp = client
            .execute_upload(
                HttpRequest::post(url),
                Box::new(std::io::Cursor::new(payload.clone())),
                payload.len() as u64,
            )
            .expect("upload should succeed");
        assert_eq!(resp.status_code, 200);

        let (headers, body) = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("server should capture the request");
        assert_eq!(parsed_content_length(&headers), Some(payload.len()));
        assert_eq!(body, payload);
    }

    /// Workstream D: once it has connected, the default agent reports its
    /// idle-pool buffer estimate; a custom agent (opaque config) reports nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn resource_report_estimates_default_pool_after_a_request() {
        let url = spawn_status_server(200, "OK");
        let client = UreqHttpClient::new();
        client.execute(get(url)).await.expect("request should run");

        let report = client
            .resource_report()
            .expect("default agent reports a pool estimate");
        assert_eq!(report.pool_connections, Some(MAX_IDLE_CONNECTIONS));
        assert_eq!(
            report.pool_buffer_bytes,
            Some(MAX_IDLE_CONNECTIONS * (INPUT_BUFFER_BYTES + OUTPUT_BUFFER_BYTES))
        );
        assert_eq!(report.inflight_bytes, None);
        assert!(report.total_bytes() > 0);

        // A custom agent's buffer/pool config is opaque — don't guess.
        let custom = UreqHttpClient::with_agent(build_agent());
        custom
            .execute(get(spawn_status_server(200, "OK")))
            .await
            .expect("request should run");
        assert!(
            custom.resource_report().is_none(),
            "custom-agent client reports no estimate"
        );

        // with_max_body_bytes preserves the pool estimate.
        let capped = UreqHttpClient::new().with_max_body_bytes(1024);
        capped
            .execute(get(spawn_status_server(200, "OK")))
            .await
            .expect("request should run");
        assert!(capped.resource_report().is_some());
    }

    /// An agent we built and never used holds no pool buffers, so it reports
    /// the measured `Some(0)` rather than the cap. `Some(0)` and not `None`
    /// because an empty pool is knowable here, unlike a component that cannot
    /// introspect itself at all.
    #[test]
    fn resource_report_is_empty_before_the_first_request() {
        for client in [
            UreqHttpClient::new(),
            UreqHttpClient::new().with_max_body_bytes(1024),
        ] {
            let report = client
                .resource_report()
                .expect("an empty pool is a fact, not an absence");
            assert_eq!(report.pool_connections, Some(0));
            assert_eq!(report.pool_buffer_bytes, Some(0));
            assert_eq!(report.total_bytes(), 0);
        }
    }

    /// The pool report is a constant of the agent's provenance, not per-client
    /// state: a provenance flag plus the shared request latch reconstruct the
    /// same answers the stored `Option<HttpResourceReport>` used to hold.
    #[test]
    fn provenance_reconstructs_the_stored_report() {
        assert_eq!(
            UreqHttpClient::new().resource_report(),
            Some(EMPTY_POOL_REPORT)
        );
        assert_eq!(
            UreqHttpClient::new()
                .with_max_body_bytes(1024)
                .resource_report(),
            Some(EMPTY_POOL_REPORT)
        );
        assert_eq!(
            UreqHttpClient::with_agent(build_agent()).resource_report(),
            None
        );
        assert_eq!(
            UreqHttpClient::new().stored_pool_report(),
            Some(default_pool_report())
        );
        assert_eq!(
            UreqHttpClient::with_agent(build_agent()).stored_pool_report(),
            None
        );

        // The flag (+ cap + shared latch) stays smaller than the stored
        // `Option<HttpResourceReport>` it replaces; the 24-byte overhead
        // below only holds where `usize` is 8 bytes.
        assert!(
            size_of::<UreqHttpClient>()
                < size_of::<ureq::Agent>() + size_of::<Option<HttpResourceReport>>(),
            "provenance flag must stay smaller than the stored report it replaces"
        );
        // Budget on top of the contract above: our own overhead floats with
        // the compiler layout, so only growth past 24 fails. Rebaseline per
        // [layout asserts](../../../agent_docs/testing.md).
        #[cfg(target_pointer_width = "64")]
        assert!(
            size_of::<UreqHttpClient>() <= size_of::<ureq::Agent>() + 24,
            "client overhead grew to {} B past the agent (budget 24)",
            size_of::<UreqHttpClient>() - size_of::<ureq::Agent>()
        );

        // `Debug` still renders the reconstructed `pool_report` field.
        assert!(format!("{:?}", UreqHttpClient::new()).contains("pool_report: Some("));
        assert!(
            format!("{:?}", UreqHttpClient::with_agent(build_agent()))
                .contains("pool_report: None")
        );
    }

    /// A caller-supplied agent is opaque in both directions: its buffer sizes
    /// are unknown, and it may already have connected before it reached us,
    /// because every clone of an agent shares one pool. Answering `Some(0)`
    /// there would understate a pool we cannot see.
    #[test]
    fn a_custom_agent_reports_nothing_even_before_the_first_request() {
        let shared = build_agent();
        assert!(
            UreqHttpClient::with_agent(shared.clone())
                .resource_report()
                .is_none(),
            "a pool this client did not create is not knowably empty"
        );

        // The case that makes it unknowable: the agent connected before we
        // wrapped it. Two requests answered over one accepted connection is the
        // proof that the first one is sitting in the pool, and draining each
        // body is what makes it poolable at all.
        let (url, accepted) = spawn_keep_alive_server();
        for _ in 0..2 {
            let response = shared
                .get(&url)
                .call()
                .expect("the warm-up request must reach the fixture");
            assert_eq!(
                response
                    .into_body()
                    .read_to_vec()
                    .expect("draining leaves a poolable connection"),
                b"ok"
            );
        }
        assert_eq!(
            accepted.load(Ordering::Relaxed),
            1,
            "the second request must have reused a pooled connection"
        );

        assert!(
            UreqHttpClient::with_agent(shared)
                .resource_report()
                .is_none()
        );
    }

    /// Cloning shares the agent and therefore the pool, so it has to share the
    /// latch too. Otherwise the original keeps reporting an empty pool while a
    /// clone fills it.
    #[tokio::test(flavor = "current_thread")]
    async fn a_clone_that_requests_marks_the_original() {
        let client = UreqHttpClient::new();
        let clone = client.clone();
        clone
            .execute(get(spawn_status_server(200, "OK")))
            .await
            .expect("request should run");

        assert_eq!(
            client.resource_report().and_then(|r| r.pool_connections),
            Some(MAX_IDLE_CONNECTIONS),
            "the original shares the clone's pool, so it must share its estimate"
        );
    }

    /// A supported method is not enough: a request ureq rejects while building
    /// it never reaches a socket either, so the pool stays reported empty.
    #[tokio::test(flavor = "current_thread")]
    async fn a_request_rejected_before_the_wire_leaves_the_pool_reported_empty() {
        let client = UreqHttpClient::new();
        client
            .execute(get("not-a-uri".into()))
            .await
            .expect_err("a URI with no scheme or host cannot be sent");
        client
            .execute(
                HttpRequest::post("http://127.0.0.1:1/never")
                    .with_header("bad header name", "v")
                    .with_body(b"x".to_vec()),
            )
            .await
            .expect_err("an invalid header name cannot be sent");

        assert_eq!(
            client.resource_report().and_then(|r| r.pool_buffer_bytes),
            Some(0),
            "nothing was built, so nothing connected"
        );
    }

    /// An ordinary request keeps landing on the connection the last one left.
    #[tokio::test(flavor = "current_thread")]
    async fn an_ordinary_request_reuses_the_pooled_connection() {
        let (url, accepted) = spawn_keep_alive_server();
        let client = UreqHttpClient::new();
        for _ in 0..2 {
            client
                .execute(get(url.clone()))
                .await
                .expect("the request to answer");
        }

        assert_eq!(
            accepted.load(Ordering::Relaxed),
            1,
            "the second request opened its own connection instead of reusing the pooled one"
        );
        assert_eq!(
            client.resource_report().and_then(|r| r.pool_connections),
            Some(MAX_IDLE_CONNECTIONS)
        );
    }

    /// A closing request opens its own connection, and the estimate must not
    /// then claim a pool the agent does not hold.
    #[tokio::test(flavor = "current_thread")]
    async fn a_connection_close_request_pools_nothing_and_reports_nothing() {
        let (url, accepted) = spawn_keep_alive_server();
        let client = UreqHttpClient::new();
        for _ in 0..2 {
            client
                .execute(get(url.clone()).with_header("connection", "close"))
                .await
                .expect("the request to answer");
        }

        assert_eq!(
            accepted.load(Ordering::Relaxed),
            2,
            "a connection the caller asked to close was pooled and reused"
        );
        assert_eq!(
            client.resource_report().and_then(|r| r.pool_buffer_bytes),
            Some(0),
            "nothing was pooled, so the estimate must not claim the cap"
        );
    }

    /// RFC 9110 lets `Connection` carry a token list, and ureq reads it as one:
    /// `keep-alive, close` contains the `close` token, so the connection is not
    /// pooled. This pins our estimate to ureq's rule, since the estimate is a
    /// claim about what ureq did with the socket.
    #[tokio::test(flavor = "current_thread")]
    async fn a_token_list_close_is_not_pooled_by_ureq() {
        let (url, accepted) = spawn_keep_alive_server();
        let client = UreqHttpClient::new();
        for _ in 0..2 {
            client
                .execute(get(url.clone()).with_header("connection", "keep-alive, close"))
                .await
                .expect("the request to answer");
        }

        assert_eq!(
            accepted.load(Ordering::Relaxed),
            2,
            "a token list containing `close` must not reuse a pooled connection"
        );
        assert_eq!(
            client.resource_report().and_then(|r| r.pool_buffer_bytes),
            Some(0),
            "nothing was pooled, so the estimate must not claim the cap"
        );
    }

    /// The other half of the token-list rule: a list without `close` still
    /// pools. `close` has to be matched as a whole token, so `keep-alive` and a
    /// value like `closer` must not be read as a close.
    #[tokio::test(flavor = "current_thread")]
    async fn a_token_list_without_close_is_pooled_by_ureq() {
        let (url, accepted) = spawn_keep_alive_server();
        let client = UreqHttpClient::new();
        for _ in 0..2 {
            client
                .execute(get(url.clone()).with_header("connection", "keep-alive, closer"))
                .await
                .expect("the request to answer");
        }

        assert_eq!(
            accepted.load(Ordering::Relaxed),
            1,
            "no `close` token means the connection is pooled and reused"
        );
        assert_eq!(
            client.resource_report().and_then(|r| r.pool_connections),
            Some(MAX_IDLE_CONNECTIONS),
            "a pooled connection must not be reported as an empty pool"
        );
    }

    /// Redirects are returned without parsing or following their target.
    #[tokio::test(flavor = "current_thread")]
    async fn a_redirect_to_a_bad_location_still_counts_as_dispatched() {
        let url = spawn_status_server_with_headers(
            302,
            "Found",
            &[("location", "://not-a-uri")],
            Vec::new(),
        );
        let client = UreqHttpClient::new();
        let response = client.execute(get(url)).await.expect("return the redirect");
        assert_eq!(response.status_code, 302);

        assert_eq!(
            client.resource_report().and_then(|r| r.pool_connections),
            Some(MAX_IDLE_CONNECTIONS),
            "the first hop connected, so the pool is no longer provably empty"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redirects_cannot_escape_to_another_origin_even_with_a_custom_agent() {
        let canary = TcpListener::bind("127.0.0.1:0").unwrap();
        canary.set_nonblocking(true).unwrap();
        let target = format!("http://{}/private", canary.local_addr().unwrap());
        for streaming in [false, true] {
            let url = spawn_status_server_with_headers(
                302,
                "Found",
                &[("location", &target)],
                Vec::new(),
            );
            let client = UreqHttpClient::with_agent(ureq::Agent::new_with_defaults());
            let status = if streaming {
                tokio::task::spawn_blocking(move || {
                    client.execute_streaming(get(url)).unwrap().status_code
                })
                .await
                .unwrap()
            } else {
                client.execute(get(url)).await.unwrap().status_code
            };
            assert_eq!(status, 302);
            assert!(
                matches!(canary.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
            );
        }
    }

    /// A transport failure still attempts a connection, so the estimate must
    /// switch on: what the pool holds after a failed connect is ureq's business,
    /// not something this client can rule out.
    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_request_still_switches_the_estimate_on() {
        let client = UreqHttpClient::new();
        client
            .execute(get(spawn_disconnecting_server()))
            .await
            .expect_err("the peer hangs up before answering");

        assert_eq!(
            client.resource_report().and_then(|r| r.pool_connections),
            Some(MAX_IDLE_CONNECTIONS)
        );
    }

    fn spawn_status_server(status: u16, reason: &str) -> String {
        spawn_status_server_with_body(status, reason, b"denied".to_vec())
    }

    /// Answers every request with a small 200 and leaves the connection open,
    /// so a drained response goes back into the agent's pool. The counter is
    /// how a test tells a reused connection from a fresh one.
    fn spawn_keep_alive_server() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = accepted.clone();
        thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                counter.fetch_add(1, Ordering::Relaxed);
                thread::spawn(move || {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    loop {
                        match stream.read(&mut tmp) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                        while let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            buf.drain(..pos + 4);
                            if stream
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                });
            }
        });
        (format!("http://{addr}"), accepted)
    }

    /// Accepts one connection and hangs up without answering. An owned port
    /// rather than a well-known one nothing is expected to use, so the failure
    /// is the fixture's doing and not the machine's.
    fn spawn_disconnecting_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });
        format!("http://{addr}")
    }

    /// Answers one request with `status` and `body`. The request body is drained
    /// first so a rejected upload never races a broken pipe against the response.
    fn spawn_status_server_with_body(status: u16, reason: &str, body: Vec<u8>) -> String {
        spawn_status_server_with_headers(status, reason, &[], body)
    }

    fn spawn_status_server_with_headers(
        status: u16,
        reason: &str,
        extra_headers: &[(&str, &str)],
        body: Vec<u8>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap();
        let reason = reason.to_string();
        let extra: String = extra_headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}\r\n"))
            .collect();
        thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let header_end = loop {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
                match stream.read(&mut tmp) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            };
            let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
            if let Some(cl) = parsed_content_length(&headers) {
                let mut body_len = buf.len() - header_end;
                while body_len < cl {
                    match stream.read(&mut tmp) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => body_len += n,
                    }
                }
            }
            let header = format!(
                "HTTP/1.1 {status} {reason}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            // Either write can fail: the client is free to hang up once it has
            // all of the body it intends to keep.
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
        });
        format!("http://{addr}")
    }

    fn get(url: String) -> HttpRequest {
        HttpRequest::get(url)
    }

    /// A completed exchange preserves its status so the SDK can apply the
    /// calling operation's error and retry policy.
    #[tokio::test(flavor = "current_thread")]
    async fn execute_surfaces_non_2xx_status_instead_of_erroring() {
        for (status, reason) in [
            (401u16, "Unauthorized"),
            (403, "Forbidden"),
            (404, "Not Found"),
        ] {
            let url = spawn_status_server(status, reason);
            let resp = UreqHttpClient::new()
                .execute(get(url))
                .await
                .unwrap_or_else(|e| panic!("{status} must arrive as a response, got error: {e}"));
            assert_eq!(resp.status_code, status);
            assert_eq!(resp.body, b"denied");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn execute_post_surfaces_non_2xx_status_instead_of_erroring() {
        let url = spawn_status_server(403, "Forbidden");
        let resp = UreqHttpClient::new()
            .execute(HttpRequest::post(url).with_body(b"payload".to_vec()))
            .await
            .expect("403 must arrive as a response, not an error");
        assert_eq!(resp.status_code, 403);
    }

    /// The streaming path is what media downloads actually use.
    #[tokio::test(flavor = "current_thread")]
    async fn execute_streaming_surfaces_non_2xx_status_instead_of_erroring() {
        let url = spawn_status_server(403, "Forbidden");
        let status = tokio::task::spawn_blocking(move || {
            UreqHttpClient::new()
                .execute_streaming(get(url))
                .expect("403 must arrive as a response, not an error")
                .status_code
        })
        .await
        .unwrap();
        assert_eq!(status, 403);
    }

    /// Uploads classify `is_media_auth_error(status)` off the response too.
    #[test]
    fn execute_upload_surfaces_non_2xx_status_instead_of_erroring() {
        let url = spawn_status_server(403, "Forbidden");
        let payload = vec![7u8; 128];
        let resp = UreqHttpClient::new()
            .execute_upload(
                HttpRequest::post(url),
                Box::new(std::io::Cursor::new(payload.clone())),
                payload.len() as u64,
            )
            .expect("403 must arrive as a response, not an error");
        assert_eq!(resp.status_code, 403);
    }

    /// Knowing the status is not enough if reading the body then throws it away.
    /// A 403 whose error page overruns a tightened `max_body_bytes` must still
    /// arrive as a 403 — otherwise the media-conn refresh is unreachable again,
    /// by a different route.
    #[tokio::test(flavor = "current_thread")]
    async fn over_cap_error_body_does_not_cost_the_status() {
        const CAP: u64 = 1024;
        let url = spawn_status_server_with_body(403, "Forbidden", vec![b'x'; 4 * 1024 * 1024]);
        let resp = UreqHttpClient::new()
            .with_max_body_bytes(CAP)
            .execute(get(url))
            .await
            .expect("an over-cap error page must not erase the status it came with");
        assert_eq!(resp.status_code, 403);
        assert!(
            resp.body.len() as u64 <= CAP,
            "the diagnostic body must stay bounded, got {} bytes",
            resp.body.len()
        );
    }

    /// The mirror case, and the reason the truncation is not unconditional: a
    /// 2xx body IS the payload, so an over-cap read there must stay an error
    /// rather than hand back a silently truncated media file.
    #[tokio::test(flavor = "current_thread")]
    async fn over_cap_success_body_is_still_an_error() {
        let url = spawn_status_server_with_body(200, "OK", vec![b'x'; 4 * 1024 * 1024]);
        UreqHttpClient::new()
            .with_max_body_bytes(1024)
            .execute(get(url))
            .await
            .expect_err("a truncated 2xx payload must never look like a complete one");
    }

    /// A caller-supplied agent carries ureq's own defaults, so the status
    /// contract has to be enforced per request rather than on our agent.
    #[tokio::test(flavor = "current_thread")]
    async fn custom_agent_also_surfaces_non_2xx_status() {
        let url = spawn_status_server(403, "Forbidden");
        let agent: ureq::Agent = ureq::config::Config::builder().build().into();
        let resp = UreqHttpClient::with_agent(agent)
            .execute(get(url))
            .await
            .expect("403 must arrive as a response even with a custom agent");
        assert_eq!(resp.status_code, 403);
    }

    /// How long the gate below waits for its peers before giving up. Long
    /// enough that a loaded runner never trips it, short enough that the whole
    /// failure still lands inside nextest's 60s slow warning.
    const GATE_DEADLINE: Duration = Duration::from_secs(20);

    /// A [`std::sync::Barrier`] that gives up instead of waiting forever.
    ///
    /// `Barrier::wait` is the natural fit — release only once `n` callers have
    /// arrived — but a barrier that is one caller short blocks every thread on
    /// it for good. That turns the regression this fixture exists to catch into
    /// a hung CI job rather than a verdict: nextest's default profile
    /// deliberately warns on a slow test without killing it
    /// (`.config/nextest.toml`), so nothing upstream would cut the wait short.
    ///
    /// So the release is sticky and has a deadline. Sticky because a serialized
    /// client arrives one request at a time: without it, each of the `n`
    /// stragglers would serve its own full deadline and the failure would take
    /// `n` times longer than the diagnosis needs. Whoever trips the deadline
    /// records it, and the test asserts on that — a named failure instead of a
    /// wait with no end.
    #[derive(Default)]
    struct Gate {
        state: std::sync::Mutex<GateState>,
        released: std::sync::Condvar,
    }

    #[derive(Default)]
    struct GateState {
        arrived: usize,
        open: bool,
        starved: bool,
    }

    impl Gate {
        fn wait(&self, n: usize, deadline: Duration) {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.arrived += 1;
            if state.arrived >= n || state.open {
                state.open = true;
                self.released.notify_all();
                return;
            }
            let (mut state, timeout) = self
                .released
                .wait_timeout_while(state, deadline, |state| !state.open)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if timeout.timed_out() {
                state.starved = true;
                state.open = true;
                self.released.notify_all();
            }
        }

        fn starved(&self) -> bool {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .starved
        }
    }

    /// The escape hatch itself: a peer that never arrives ends the wait at the
    /// deadline and records it, which is what turns the regression below into a
    /// failure instead of a hang. Worth its own test because nothing else
    /// exercises it — the concurrency test only ever takes the happy path.
    #[test]
    fn the_gate_gives_up_instead_of_waiting_forever() {
        let gate = Gate::default();
        gate.wait(2, Duration::from_millis(50));
        assert!(
            gate.starved(),
            "a peer that never arrives must end the wait"
        );
    }

    /// And the other side of it: real peers release the gate without tripping
    /// the deadline, so the assertion above cannot pass vacuously.
    #[test]
    fn the_gate_releases_once_its_peers_arrive() {
        let gate = Arc::new(Gate::default());
        let peer = Arc::clone(&gate);
        let joined = thread::spawn(move || peer.wait(2, GATE_DEADLINE));
        gate.wait(2, GATE_DEADLINE);
        joined.join().expect("peer thread");

        assert!(
            !gate.starved(),
            "both arrived, so nothing should have starved"
        );
    }

    /// Answers nothing until `n` requests have arrived, so the test can only
    /// pass if all `n` were in flight at the same time.
    fn spawn_barrier_server(n: usize) -> (String, Arc<Gate>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap();
        let gate = Arc::new(Gate::default());
        let server_gate = Arc::clone(&gate);
        thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let gate = Arc::clone(&server_gate);
                thread::spawn(move || {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    loop {
                        match stream.read(&mut tmp) {
                            Ok(0) | Err(_) => return,
                            Ok(k) => buf.extend_from_slice(&tmp[..k]),
                        }
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    gate.wait(n, GATE_DEADLINE);
                    // Answered even when the gate timed out, so the client side
                    // finishes and the assertion — not the wait — is what fails.
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                });
            }
        });
        (format!("http://{addr}"), gate)
    }

    /// One client shared by a fleet must not become a fleet-wide lock.
    ///
    /// `BotBuilder::with_http_client_arc` invites exactly that sharing, so what
    /// `ureq::Agent` does with concurrent callers is part of this crate's
    /// contract rather than an implementation detail: it holds the pool lock
    /// across checkout only, never across the request. The barrier server is
    /// what makes a regression fail rather than merely run slower — if the
    /// agent ever serialized, request 1 would block forever waiting for a
    /// response the server only sends once request N has arrived.
    ///
    /// `N` is deliberately far above the agent's 3-connection idle pool: that
    /// cap bounds what is *retained* between requests, and reading it as a
    /// concurrency limit is the mistake this pins down. It is also the figure
    /// `BotBuilder::with_http_client_arc` quotes, so the doc there is only ever
    /// claiming what this test actually holds — raise one and raise the other.
    #[tokio::test(flavor = "current_thread")]
    async fn a_shared_client_runs_concurrent_requests_concurrently() {
        const N: usize = 64;
        let (url, gate) = spawn_barrier_server(N);
        let client = Arc::new(UreqHttpClient::new());

        let mut handles = Vec::with_capacity(N);
        for _ in 0..N {
            let client = Arc::clone(&client);
            let url = url.clone();
            handles.push(tokio::spawn(async move { client.execute(get(url)).await }));
        }
        for handle in handles {
            let response = handle
                .await
                .expect("request task")
                .expect("every request should reach the fixture");
            assert_eq!(response.status_code, 200);
        }

        assert!(
            !gate.starved(),
            "the gate timed out: fewer than {N} requests were ever in flight at once, \
             so the shared agent serialized them"
        );
    }

    #[test]
    fn upload_streaming_rejects_non_post() {
        let client = UreqHttpClient::new();
        let err = client.execute_upload(
            HttpRequest::get("http://127.0.0.1:0/never"),
            Box::new(std::io::Cursor::new(vec![1u8, 2, 3])),
            3,
        );
        assert!(err.is_err(), "only POST is allowed for upload streaming");
    }

    #[cfg(any(feature = "ring", feature = "aws-lc-rs"))]
    #[test]
    fn default_agent_uses_selected_provider_without_installing_it() {
        let client = UreqHttpClient::new();
        let provider = client
            .agent
            .config()
            .tls_config()
            .unversioned_rustls_crypto_provider()
            .as_ref()
            .unwrap();
        assert!(Arc::ptr_eq(provider, &BUILT_IN_PROVIDER));
        let expected = if cfg!(feature = "aws-lc-rs") {
            "AwsLcRs"
        } else {
            "Ring"
        };
        assert_eq!(format!("{:?}", provider.key_provider), expected);
        assert!(CryptoProvider::get_default().is_none());
    }
}
