use std::sync::Arc;

use wacore::download::MobileMediaHttpProfile;
use wacore::net::{
    AsyncStreamingHttpResponse, StreamingHttpResponse, StreamingRequestPermit, UploadBody,
};
use wacore::runtime::BoxFuture;
use wacore::stats::HttpResourceReport;

pub use wacore::net::{HttpClient, HttpError, HttpRequest, HttpResponse};

/// An HTTP exchange that completed, carrying the status the client refused it
/// on.
///
/// Attached as the `source` of the errors the media paths return, so a consumer
/// recovers the status by type — [`ErrorChainExt::http_status`] — instead of
/// parsing a message. The same role
/// [`wacore::request::ServerErrorCode`] plays for IQ rejections, and embedded
/// as a typed source of the operation error.
///
/// Deliberately a different question from an IQ `code`. A CDN refusing a byte
/// range and the chat server refusing a stanza are different layers with
/// different remedies, so one accessor answering for both would tell a consumer
/// the number but not which thing to retry. [`ErrorChainExt`] keeps them apart
/// for the reason it already keeps `MexError`'s GraphQL code out of
/// `server_rejection` — see the [module docs](crate::error).
///
/// [`ErrorChainExt`]: crate::error::ErrorChainExt
/// [`ErrorChainExt::http_status`]: crate::error::ErrorChainExt::http_status
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("HTTP status {status}")]
pub struct HttpStatusError {
    /// The status the server answered with.
    pub status: u16,
}

pub(crate) const HTTP_STATUS_OK: u16 = 200;
pub(crate) const HTTP_STATUS_REDIRECTION_START: u16 = 300;
pub(crate) const HTTP_STATUS_UNAUTHORIZED: u16 = 401;
pub(crate) const HTTP_STATUS_FORBIDDEN: u16 = 403;
pub(crate) const HTTP_STATUS_NOT_FOUND: u16 = 404;
pub(crate) const HTTP_STATUS_GONE: u16 = 410;
pub(crate) const HTTP_STATUS_TOO_MANY_REQUESTS: u16 = 429;
pub(crate) const HTTP_STATUS_INSUFFICIENT_STORAGE: u16 = 507;

#[cfg(feature = "ureq-client")]
pub use whatsapp_rust_ureq_http_client::{UreqHttpClient, UreqLinkPreviewFetcher};

/// A media HTTP client with a mobile profile applied to every request.
///
/// Produced by [`AnyHttpClient::profiled`]; the profile rewrites `User-Agent`
/// and `Origin` on each request and forwards every capability query and
/// exchange to the inner client unchanged.
#[derive(Clone)]
pub struct ProfiledHttpClient {
    pub(crate) inner: AnyHttpClient,
    pub(crate) profile: MobileMediaHttpProfile,
}

impl std::fmt::Debug for ProfiledHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProfiledHttpClient")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

/// Closed dispatch over the HTTP clients this crate stores.
///
/// The [`HttpClient`] trait remains the consumer boundary: a host supplies any
/// implementation and the builder erases it into [`AnyHttpClient::Erased`],
/// which keeps paying the vtable and the `async_trait` future box by design.
/// The ureq adapter this crate ships by default gets a typed variant instead,
/// dispatched by match with no vtable hop and no boxed future, and the mobile
/// media profile wraps either arm behind one erased wrapper (see the
/// [`AnyHttpClient::Profiled`] variant). Internal callers use the
/// inherent methods, which mirror the trait one for one; the trait impl below
/// forwards to them, so an `AnyHttpClient` can still cross an erased boundary
/// (for example `Arc<dyn HttpClient>`) at the cost of that one box.
///
/// This enum lives in the SDK crate, not wacore, because its typed variant
/// names the ureq adapter: wacore defines the trait and must stay free of any
/// concrete HTTP implementation.
///
/// Cloning is shallow for every arm: each arm bumps an `Arc` and allocates
/// nothing, including on the per-attempt clone into a streaming download job.
/// The ureq arm holds an `Arc` rather than a value so the enum stays
/// pointer-sized; dispatch dereferences it to the concrete adapter with no
/// vtable.
#[derive(Clone)]
pub enum AnyHttpClient {
    /// The bundled ureq adapter, dispatched without a vtable.
    #[cfg(feature = "ureq-client")]
    Ureq(Arc<UreqHttpClient>),
    /// A consumer-supplied client behind the [`HttpClient`] trait object.
    Erased(Arc<dyn HttpClient>),
    /// Any arm with a mobile media profile applied to every request. Holds
    /// the [`ProfiledHttpClient`] wrapper erased, so the legacy accessor can
    /// hand this arm out as-is in every feature configuration; dispatch on
    /// mobile-profiled paths pays the trait hop, unprofiled paths never do.
    Profiled(Arc<dyn HttpClient>),
}

impl std::fmt::Debug for AnyHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(feature = "ureq-client")]
            Self::Ureq(_) => f.write_str("AnyHttpClient::Ureq"),
            Self::Erased(_) => f.write_str("AnyHttpClient::Erased"),
            Self::Profiled(_) => f.write_str("AnyHttpClient::Profiled"),
        }
    }
}

impl AnyHttpClient {
    /// Erase a consumer-supplied client into the closed dispatch. This is the
    /// arm [`ClientBuilder::with_http_client`](crate::ClientBuilder::with_http_client)
    /// and `with_http_client_arc` select.
    pub fn erased(client: Arc<dyn HttpClient>) -> Self {
        Self::Erased(client)
    }

    /// Hold the bundled ureq adapter on the typed arm.
    #[cfg(feature = "ureq-client")]
    pub fn ureq(client: UreqHttpClient) -> Self {
        Self::Ureq(Arc::new(client))
    }

    /// Apply a mobile media profile to every request this client sends.
    /// Wrapping an already profiled client stacks profiles, innermost last,
    /// matching the decorator this replaces.
    pub fn profiled(self, profile: MobileMediaHttpProfile) -> Self {
        Self::Profiled(Arc::new(ProfiledHttpClient {
            inner: self,
            profile,
        }))
    }

    /// The erased Arc inside this client, for the accessor that predates the
    /// typed arms. Only compiled without `ureq-client`, where no direct arm
    /// exists and Client stores no separate erased handle.
    #[cfg(not(feature = "ureq-client"))]
    pub(crate) fn erased_arc(&self) -> &Arc<dyn HttpClient> {
        match self {
            Self::Erased(client) => client,
            Self::Profiled(client) => client,
        }
    }

    /// Executes a given HTTP request and returns the response, non-2xx included.
    pub async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        match self {
            #[cfg(feature = "ureq-client")]
            Self::Ureq(client) => client.execute_typed(request).await,
            Self::Erased(client) => client.execute(request).await,
            // The wrapper applies the profile itself; this arm is the one
            // place internal dispatch pays a trait hop, on mobile-profiled
            // paths only.
            Self::Profiled(client) => client.execute(request).await,
        }
    }

    /// Whether this client supports synchronous streaming downloads.
    pub fn supports_streaming(&self) -> bool {
        match self {
            #[cfg(feature = "ureq-client")]
            Self::Ureq(client) => client.supports_streaming(),
            Self::Erased(client) => client.supports_streaming(),
            Self::Profiled(client) => client.supports_streaming(),
        }
    }

    /// Optional asynchronous resource admission before streaming I/O.
    pub fn streaming_admission(
        &self,
    ) -> Option<BoxFuture<'_, Result<StreamingRequestPermit, HttpError>>> {
        match self {
            #[cfg(feature = "ureq-client")]
            Self::Ureq(client) => client.streaming_admission(),
            Self::Erased(client) => client.streaming_admission(),
            Self::Profiled(client) => client.streaming_admission(),
        }
    }

    /// Synchronous streaming variant. Must be called from a blocking context.
    pub fn execute_streaming(
        &self,
        request: HttpRequest,
    ) -> Result<StreamingHttpResponse, HttpError> {
        match self {
            #[cfg(feature = "ureq-client")]
            Self::Ureq(client) => client.execute_streaming(request),
            Self::Erased(client) => client.execute_streaming(request),
            Self::Profiled(client) => client.execute_streaming(request),
        }
    }

    /// Whether this client provides a pull-based asynchronous response body.
    pub fn supports_async_streaming(&self) -> bool {
        match self {
            #[cfg(feature = "ureq-client")]
            Self::Ureq(client) => client.supports_async_streaming(),
            Self::Erased(client) => client.supports_async_streaming(),
            Self::Profiled(client) => client.supports_async_streaming(),
        }
    }

    /// Start a streaming download without occupying a blocking worker.
    pub fn execute_async_streaming(
        &self,
        request: HttpRequest,
    ) -> Option<BoxFuture<'_, Result<AsyncStreamingHttpResponse, HttpError>>> {
        match self {
            #[cfg(feature = "ureq-client")]
            Self::Ureq(client) => client.execute_async_streaming(request),
            Self::Erased(client) => client.execute_async_streaming(request),
            Self::Profiled(client) => client.execute_async_streaming(request),
        }
    }

    /// Whether this client can stream a request body from a reader (upload).
    pub fn supports_upload_streaming(&self) -> bool {
        match self {
            #[cfg(feature = "ureq-client")]
            Self::Ureq(client) => client.supports_upload_streaming(),
            Self::Erased(client) => client.supports_upload_streaming(),
            Self::Profiled(client) => client.supports_upload_streaming(),
        }
    }

    /// Synchronous streaming upload. Must be called from a blocking context.
    pub fn execute_upload(
        &self,
        request: HttpRequest,
        body: UploadBody,
        content_length: u64,
    ) -> Result<HttpResponse, HttpError> {
        match self {
            #[cfg(feature = "ureq-client")]
            Self::Ureq(client) => client.execute_upload(request, body, content_length),
            Self::Erased(client) => client.execute_upload(request, body, content_length),
            Self::Profiled(client) => client.execute_upload(request, body, content_length),
        }
    }

    /// Best-effort per-session footprint of the held client.
    pub fn resource_report(&self) -> Option<HttpResourceReport> {
        match self {
            #[cfg(feature = "ureq-client")]
            Self::Ureq(client) => client.resource_report(),
            Self::Erased(client) => client.resource_report(),
            Self::Profiled(client) => client.resource_report(),
        }
    }
}

impl From<Arc<dyn HttpClient>> for AnyHttpClient {
    fn from(client: Arc<dyn HttpClient>) -> Self {
        Self::Erased(client)
    }
}

#[cfg(feature = "ureq-client")]
impl From<UreqHttpClient> for AnyHttpClient {
    fn from(client: UreqHttpClient) -> Self {
        Self::Ureq(Arc::new(client))
    }
}

/// The erased boundary, forwarded to the inherent dispatch above. Crossing it
/// costs the trait object's vtable hop and one boxed future for `execute`;
/// internal callers use the inherent methods and pay neither.
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl HttpClient for AnyHttpClient {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        AnyHttpClient::execute(self, request).await
    }

    fn supports_streaming(&self) -> bool {
        AnyHttpClient::supports_streaming(self)
    }

    fn streaming_admission(
        &self,
    ) -> Option<BoxFuture<'_, Result<StreamingRequestPermit, HttpError>>> {
        AnyHttpClient::streaming_admission(self)
    }

    fn execute_streaming(&self, request: HttpRequest) -> Result<StreamingHttpResponse, HttpError> {
        AnyHttpClient::execute_streaming(self, request)
    }

    fn supports_async_streaming(&self) -> bool {
        AnyHttpClient::supports_async_streaming(self)
    }

    fn execute_async_streaming(
        &self,
        request: HttpRequest,
    ) -> Option<BoxFuture<'_, Result<AsyncStreamingHttpResponse, HttpError>>> {
        AnyHttpClient::execute_async_streaming(self, request)
    }

    fn supports_upload_streaming(&self) -> bool {
        AnyHttpClient::supports_upload_streaming(self)
    }

    fn execute_upload(
        &self,
        request: HttpRequest,
        body: UploadBody,
        content_length: u64,
    ) -> Result<HttpResponse, HttpError> {
        AnyHttpClient::execute_upload(self, request, body, content_length)
    }

    fn resource_report(&self) -> Option<HttpResourceReport> {
        AnyHttpClient::resource_report(self)
    }
}

/// The profile application behind the erased arm: applies the profile to
/// every request, then dispatches on the inner client's inherent methods.
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl HttpClient for ProfiledHttpClient {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.inner.execute(self.profile.apply(request)).await
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }

    fn streaming_admission(
        &self,
    ) -> Option<BoxFuture<'_, Result<StreamingRequestPermit, HttpError>>> {
        self.inner.streaming_admission()
    }

    fn execute_streaming(&self, request: HttpRequest) -> Result<StreamingHttpResponse, HttpError> {
        self.inner.execute_streaming(self.profile.apply(request))
    }

    fn supports_async_streaming(&self) -> bool {
        self.inner.supports_async_streaming()
    }

    fn execute_async_streaming(
        &self,
        request: HttpRequest,
    ) -> Option<BoxFuture<'_, Result<AsyncStreamingHttpResponse, HttpError>>> {
        self.inner
            .execute_async_streaming(self.profile.apply(request))
    }

    fn supports_upload_streaming(&self) -> bool {
        self.inner.supports_upload_streaming()
    }

    fn execute_upload(
        &self,
        request: HttpRequest,
        body: UploadBody,
        content_length: u64,
    ) -> Result<HttpResponse, HttpError> {
        self.inner
            .execute_upload(self.profile.apply(request), body, content_length)
    }

    fn resource_report(&self) -> Option<HttpResourceReport> {
        self.inner.resource_report()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;
    use std::sync::Mutex;

    struct CaptureHttp {
        requests: Mutex<Vec<HttpRequest>>,
        streaming: bool,
        async_streaming: bool,
    }

    impl CaptureHttp {
        fn new(streaming: bool, async_streaming: bool) -> Arc<Self> {
            Arc::new(Self {
                requests: Mutex::new(Vec::new()),
                streaming,
                async_streaming,
            })
        }

        fn record(&self, request: HttpRequest) -> HttpRequest {
            self.requests.lock().unwrap().push(request.clone());
            request
        }
    }

    #[async_trait::async_trait]
    impl HttpClient for CaptureHttp {
        async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
            self.record(request);
            Ok(HttpResponse::new(200, b"buffered".to_vec()))
        }

        fn supports_streaming(&self) -> bool {
            self.streaming
        }

        fn execute_streaming(
            &self,
            request: HttpRequest,
        ) -> Result<StreamingHttpResponse, HttpError> {
            self.record(request);
            Ok(StreamingHttpResponse::new(
                200,
                Box::new(std::io::Cursor::new(b"streamed".to_vec())),
            ))
        }

        fn supports_async_streaming(&self) -> bool {
            self.async_streaming
        }

        fn execute_async_streaming(
            &self,
            request: HttpRequest,
        ) -> Option<BoxFuture<'_, Result<AsyncStreamingHttpResponse, HttpError>>> {
            if !self.async_streaming {
                return None;
            }
            self.record(request);
            Some(Box::pin(async {
                Ok(AsyncStreamingHttpResponse::new(
                    200,
                    Box::pin(futures::io::Cursor::new(b"async-streamed".to_vec())),
                ))
            }))
        }

        fn supports_upload_streaming(&self) -> bool {
            self.streaming
        }

        fn execute_upload(
            &self,
            request: HttpRequest,
            _body: UploadBody,
            _content_length: u64,
        ) -> Result<HttpResponse, HttpError> {
            self.record(request);
            Ok(HttpResponse::new(200, b"uploaded".to_vec()))
        }

        fn resource_report(&self) -> Option<HttpResourceReport> {
            Some(HttpResourceReport {
                pool_connections: Some(7),
                pool_buffer_bytes: Some(8),
                inflight_bytes: Some(9),
            })
        }
    }

    fn get(url: &str) -> HttpRequest {
        HttpRequest::get(url)
    }

    #[test]
    fn any_http_client_layout_is_pinned() {
        // Every Client and MediaDownloader carries one inline. The ureq arm
        // is an Arc behind the same dispatch as the erased arm, so the enum
        // is one fat pointer plus discriminant; a by-value arm measured 72
        // bytes and was rejected for exactly this pin.
        #[cfg(feature = "ureq-client")]
        assert_eq!(
            size_of::<AnyHttpClient>(),
            24,
            "AnyHttpClient layout changed"
        );
        #[cfg(not(feature = "ureq-client"))]
        assert!(
            size_of::<AnyHttpClient>() <= 24,
            "AnyHttpClient layout changed: {} bytes",
            size_of::<AnyHttpClient>()
        );
    }

    #[tokio::test]
    async fn erased_arm_dispatches_every_method_to_the_inner_client_repeatedly() {
        let capture = CaptureHttp::new(true, true);
        let client = AnyHttpClient::erased(capture.clone());
        assert!(matches!(client, AnyHttpClient::Erased(_)));
        for _ in 0..3 {
            assert!(client.supports_streaming());
            assert!(client.supports_async_streaming());
            assert!(client.supports_upload_streaming());
            assert_eq!(
                client.resource_report().and_then(|r| r.pool_connections),
                Some(7)
            );
            let response = client.execute(get("https://cdn.invalid/a")).await.unwrap();
            assert_eq!(response.body, b"buffered");
            let mut streamed = client
                .execute_streaming(get("https://cdn.invalid/b"))
                .unwrap();
            let mut body = Vec::new();
            streamed.body.read_to_end(&mut body).unwrap();
            assert_eq!(body, b"streamed");
            let uploaded = client
                .execute_upload(
                    HttpRequest::post("https://cdn.invalid/c"),
                    Box::new(std::io::Cursor::new(Vec::new())),
                    0,
                )
                .unwrap();
            assert_eq!(uploaded.body, b"uploaded");
        }
        assert_eq!(capture.requests.lock().unwrap().len(), 9);
    }

    #[tokio::test]
    async fn profiled_arm_applies_the_profile_and_forwards_capabilities() {
        let capture = CaptureHttp::new(true, false);
        let profile =
            MobileMediaHttpProfile::native_mms("WhatsApp/synthetic-mobile A".into()).unwrap();
        let client = AnyHttpClient::erased(capture.clone()).profiled(profile);
        for _ in 0..2 {
            assert!(client.supports_streaming());
            assert!(!client.supports_async_streaming());
            assert!(
                client
                    .execute_async_streaming(get("https://cdn.invalid/a"))
                    .is_none()
            );
            let response = client.execute(get("https://cdn.invalid/a")).await.unwrap();
            assert_eq!(response.status_code, 200);
            let mut streamed = client
                .execute_streaming(get("https://cdn.invalid/a"))
                .unwrap();
            let mut body = Vec::new();
            streamed.body.read_to_end(&mut body).unwrap();
            assert_eq!(body, b"streamed");
        }
        // The erased view of a profiled client applies the same profile.
        let dyn_client: Arc<dyn HttpClient> = Arc::new(client.clone());
        dyn_client
            .execute(get("https://cdn.invalid/a"))
            .await
            .unwrap();
        let requests = capture.requests.lock().unwrap();
        assert_eq!(requests.len(), 5);
        for request in requests.iter() {
            assert_eq!(
                request.headers.get("User-Agent").map(String::as_str),
                Some("WhatsApp/synthetic-mobile A")
            );
            assert!(!request.headers.contains_key("Origin"));
            assert_eq!(request.url, "https://cdn.invalid/a");
        }
    }

    #[tokio::test]
    async fn any_http_client_crosses_the_erased_boundary_through_the_trait_impl() {
        let capture = CaptureHttp::new(false, false);
        let client: Arc<dyn HttpClient> = Arc::new(AnyHttpClient::erased(capture));
        let response = client.execute(get("https://cdn.invalid/a")).await.unwrap();
        assert_eq!(response.body, b"buffered");
        assert!(!client.supports_streaming());
    }

    #[cfg(feature = "ureq-client")]
    #[tokio::test]
    async fn ureq_arm_dispatches_typed_and_rejects_unsupported_methods_without_network() {
        let client = AnyHttpClient::ureq(UreqHttpClient::new());
        assert!(client.supports_streaming());
        assert!(client.supports_upload_streaming());
        assert!(!client.supports_async_streaming());
        for _ in 0..3 {
            let mut request = get("https://cdn.invalid/a");
            request.method = "PUT".to_string();
            let error = client.execute(request).await.unwrap_err();
            assert!(
                error.to_string().contains("Unsupported HTTP method"),
                "got: {error}"
            );
            assert!(!error.is_timeout());
        }
    }
}
