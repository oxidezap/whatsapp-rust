use base64::Engine;
use serde::Deserialize;
use wacore::download::{FileEncSha256, FileSha256, MediaKey, MediaType};
use wacore::net::WHATSAPP_WEB_ORIGIN;
use wacore::sync_marker::MaybeSend;
use wacore::types::byte_roles::StreamingSidecar;

use crate::client::Client;
use crate::http::{HttpRequest, HttpResponse, HttpStatusError};
use crate::mediaconn::{
    MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS, is_media_auth_error, is_media_throttle_status,
};

/// Failure to encrypt or upload media.
#[derive(thiserror::Error)]
pub enum ClientUploadError {
    #[error("{0}")]
    Profile(#[from] MediaProfileError),
    #[error("{0}")]
    Encryption(#[from] wacore::upload::MediaEncryptionError),
    #[error("{0}")]
    Session(#[from] crate::request::IqError),
    #[error("{0}")]
    Http(#[from] crate::http::HttpError),
    #[error("{0}")]
    SourceIo(#[from] std::io::Error),
    #[error("{0}")]
    Response(#[from] serde_json::Error),
    #[error("upload failed with status {}", .0.status)]
    Status(#[source] HttpStatusError),
    #[error("No media hosts")]
    NoHosts,
    #[error("Failed to upload to all available media hosts")]
    AllHostsFailed,
}

impl std::fmt::Debug for ClientUploadError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ClientUploadError")
            .field(&crate::download::MediaErrorDiagnostic(self))
            .finish()
    }
}

/// Files >= 5 MiB check for existing/partial upload before sending.
/// Matches WA Web's `_checkIfAlreadyUploaded` flow.
const RESUMABLE_UPLOAD_THRESHOLD: usize = 5 * 1024 * 1024;

/// Result of checking if an upload already exists on the server.
enum UploadExistsResult {
    /// Upload is complete — server already has the file.
    Complete { url: String, direct_path: String },
    /// Upload is partially done — resume from this byte offset.
    Resume { byte_offset: u64 },
    /// No previous upload found — start from scratch.
    NotFound,
}

/// Server response for upload progress check (`?resume=1`).
#[derive(Deserialize)]
struct UploadProgressResponse {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    direct_path: Option<String>,
    /// "complete" or a byte offset as string.
    #[serde(default)]
    resume: Option<String>,
}

/// Parse an upload progress response into an `UploadExistsResult`.
fn parse_upload_progress(resp: &HttpResponse, total_size: u64) -> UploadExistsResult {
    if resp.status_code >= 400 {
        return UploadExistsResult::NotFound;
    }
    let Ok(progress) = serde_json::from_slice::<UploadProgressResponse>(&resp.body) else {
        return UploadExistsResult::NotFound;
    };
    match progress.resume.as_deref() {
        Some("complete") => {
            if let (Some(url), Some(direct_path)) = (progress.url, progress.direct_path) {
                UploadExistsResult::Complete { url, direct_path }
            } else {
                UploadExistsResult::NotFound
            }
        }
        Some(offset_str) => match offset_str.parse::<u64>() {
            Ok(offset) if offset > 0 && offset < total_size => UploadExistsResult::Resume {
                byte_offset: offset,
            },
            _ => UploadExistsResult::NotFound,
        },
        _ => UploadExistsResult::NotFound,
    }
}

/// URL + headers only; the body is supplied by `send_body`, so one retry/resume
/// loop serves both the buffered and streaming paths.
fn build_upload_request(
    hostname: &str,
    upload_path: &str,
    auth: &str,
    token: &str,
    file_offset: Option<u64>,
) -> HttpRequest {
    let mut url = format!("https://{hostname}{upload_path}/{token}?auth={auth}&token={token}");
    if let Some(offset) = file_offset {
        url.push_str("&file_offset=");
        url.push_str(itoa::Buffer::new().format(offset));
    }

    HttpRequest::post(url)
        .with_header("Content-Type", "application/octet-stream")
        .with_header("Origin", WHATSAPP_WEB_ORIGIN)
}

fn build_resume_check_request(
    hostname: &str,
    upload_path: &str,
    auth: &str,
    token: &str,
) -> HttpRequest {
    let url = format!("https://{hostname}{upload_path}/{token}?auth={auth}&token={token}&resume=1");
    HttpRequest::post(url).with_header("Origin", WHATSAPP_WEB_ORIGIN)
}

fn upload_error_from_response(response: HttpResponse) -> ClientUploadError {
    let status = response.status_code;
    // The status goes in as a typed node: the host-rotation loop below reads
    // it via `is_media_auth_error`, and the caller that ends up with
    // `last_error` needs the same answer by type, not by parsing text. The
    // response body is not retained: it is CDN-controlled text, and the
    // status is the fact a caller acts on.
    ClientUploadError::Status(HttpStatusError { status })
}

/// A typed throttle failure anywhere in the chain: the `Status` node from a
/// response, or the `HttpStatusError` an adapter boxed into its `Http`
/// error. Transport and source-IO failures carry no such node, so they keep
/// failing over and never read as a status by their message text.
fn is_throttle_error(error: &ClientUploadError) -> bool {
    crate::error::ErrorChainExt::http_status(error).is_some_and(is_media_throttle_status)
}

/// Crypto metadata needed to finalize an upload, independent of how the
/// encrypted body is transmitted (buffered or streamed).
struct UploadCrypto {
    media_key: MediaKey,
    file_sha256: FileSha256,
    file_enc_sha256: FileEncSha256,
    streaming_sidecar: Option<StreamingSidecar>,
}

impl UploadCrypto {
    fn response(
        &self,
        url: String,
        direct_path: String,
        file_length: u64,
        media_key_timestamp: i64,
    ) -> UploadResponse {
        UploadResponse {
            url,
            direct_path,
            media_key: self.media_key,
            file_enc_sha256: self.file_enc_sha256,
            file_sha256: self.file_sha256,
            file_length,
            media_key_timestamp,
            streaming_sidecar: self.streaming_sidecar.clone(),
        }
    }
}

/// Boxed future for the dyn-driven retry loop below. `Send` keeps the upload
/// futures spawnable on native; on wasm the `HttpClient` futures are `?Send`
/// (single-threaded runtime), so the bound is dropped there.
#[cfg(not(target_arch = "wasm32"))]
type BoxFut<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;
#[cfg(target_arch = "wasm32")]
type BoxFut<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + 'a>>;

// Only auto traits can join a `dyn Fn` bound, so the wasm variants must spell
// out the whole alias instead of borrowing `MaybeSend`.
#[cfg(not(target_arch = "wasm32"))]
mod dyn_callbacks {
    use super::*;
    pub(super) type GetMediaConnDyn<'a> = dyn FnMut(bool) -> BoxFut<'a, Result<crate::mediaconn::MediaConn, ClientUploadError>>
        + Send
        + 'a;
    pub(super) type InvalidateMediaConnDyn<'a> = dyn FnMut() -> BoxFut<'a, ()> + Send + 'a;
    pub(super) type ExecuteRequestDyn<'a> =
        dyn FnMut(HttpRequest) -> BoxFut<'a, Result<HttpResponse, ClientUploadError>> + Send + 'a;
    pub(super) type SendBodyDyn<'a> = dyn FnMut(HttpRequest, u64, u64) -> BoxFut<'a, Result<HttpResponse, ClientUploadError>>
        + Send
        + 'a;
}
#[cfg(target_arch = "wasm32")]
mod dyn_callbacks {
    use super::*;
    pub(super) type GetMediaConnDyn<'a> =
        dyn FnMut(bool) -> BoxFut<'a, Result<crate::mediaconn::MediaConn, ClientUploadError>> + 'a;
    pub(super) type InvalidateMediaConnDyn<'a> = dyn FnMut() -> BoxFut<'a, ()> + 'a;
    pub(super) type ExecuteRequestDyn<'a> =
        dyn FnMut(HttpRequest) -> BoxFut<'a, Result<HttpResponse, ClientUploadError>> + 'a;
    pub(super) type SendBodyDyn<'a> = dyn FnMut(HttpRequest, u64, u64) -> BoxFut<'a, Result<HttpResponse, ClientUploadError>>
        + 'a;
}
use dyn_callbacks::*;

/// Drives host failover, auth refresh, and resumable upload. `file_length` is the
/// plaintext size (for the response); `ciphertext_len` is the encrypted blob size
/// (for the resume threshold/offsets). `send_body` transmits the body from a given
/// offset; `execute_request` serves the body-less resume check.
///
/// Thin adapter: boxes the per-call futures so the large driver body
/// instantiates once instead of per closure combination.
#[allow(clippy::too_many_arguments)]
async fn upload_media_with_retry<GMC, GMCFut, IMC, IMCFut, EXR, EXRFut, SB, SBFut>(
    crypto: UploadCrypto,
    media_type: MediaType,
    file_length: u64,
    ciphertext_len: u64,
    media_key_timestamp: i64,
    mut get_media_conn: GMC,
    mut invalidate_media_conn: IMC,
    mut execute_request: EXR,
    mut send_body: SB,
    media_profile: Option<wacore::download::MobileMediaHttpProfile>,
) -> Result<UploadResponse, ClientUploadError>
where
    GMC: FnMut(bool) -> GMCFut + MaybeSend,
    GMCFut: Future<Output = Result<crate::mediaconn::MediaConn, ClientUploadError>> + MaybeSend,
    IMC: FnMut() -> IMCFut + MaybeSend,
    IMCFut: Future<Output = ()> + MaybeSend,
    EXR: FnMut(HttpRequest) -> EXRFut + MaybeSend,
    EXRFut: Future<Output = Result<HttpResponse, ClientUploadError>> + MaybeSend,
    SB: FnMut(HttpRequest, u64, u64) -> SBFut + MaybeSend,
    SBFut: Future<Output = Result<HttpResponse, ClientUploadError>> + MaybeSend,
{
    upload_media_with_retry_dyn(
        crypto,
        media_type,
        file_length,
        ciphertext_len,
        media_key_timestamp,
        &mut |force| Box::pin(get_media_conn(force)),
        &mut || Box::pin(invalidate_media_conn()),
        &mut |request| Box::pin(execute_request(request)),
        &mut |request, offset, remaining| Box::pin(send_body(request, offset, remaining)),
        media_profile,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn upload_media_with_retry_dyn<'a>(
    crypto: UploadCrypto,
    media_type: MediaType,
    file_length: u64,
    ciphertext_len: u64,
    media_key_timestamp: i64,
    get_media_conn: &mut GetMediaConnDyn<'a>,
    invalidate_media_conn: &mut InvalidateMediaConnDyn<'a>,
    execute_request: &mut ExecuteRequestDyn<'a>,
    send_body: &mut SendBodyDyn<'a>,
    media_profile: Option<wacore::download::MobileMediaHttpProfile>,
) -> Result<UploadResponse, ClientUploadError> {
    let token =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(crypto.file_enc_sha256.as_bytes());
    let upload_path = media_profile
        .as_ref()
        .map(|p| p.upload_path(media_type))
        .unwrap_or_else(|| media_type.upload_path());
    let mut force_refresh = false;
    let mut last_error: Option<ClientUploadError> = None;

    for attempt in 0..=MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS {
        let media_conn = get_media_conn(force_refresh).await?;
        if media_conn.hosts.is_empty() {
            return Err(ClientUploadError::NoHosts);
        }

        let mut retry_with_fresh_auth = false;

        for host in &media_conn.hosts {
            let mut offset: u64 = 0;
            let mut file_offset: Option<u64> = None;

            // For large files, check whether the upload already exists or can be
            // resumed. Matches WA Web's _checkIfAlreadyUploaded flow.
            if ciphertext_len >= RESUMABLE_UPLOAD_THRESHOLD as u64 {
                let check_req = build_resume_check_request(
                    &host.hostname,
                    upload_path,
                    &media_conn.auth,
                    &token,
                );
                let check_req = match &media_profile {
                    Some(p) => p.apply(check_req),
                    None => check_req,
                };
                match execute_request(check_req).await {
                    Ok(check_resp) if is_media_throttle_status(check_resp.status_code) => {
                        // The check is a POST too: after a throttle answer,
                        // sending the body would only spend another request
                        // against the same refusal.
                        return Err(upload_error_from_response(check_resp));
                    }
                    Err(err) if is_throttle_error(&err) => return Err(err),
                    Ok(check_resp) => match parse_upload_progress(&check_resp, ciphertext_len) {
                        UploadExistsResult::Complete { url, direct_path } => {
                            return Ok(crypto.response(
                                url,
                                direct_path,
                                file_length,
                                media_key_timestamp,
                            ));
                        }
                        UploadExistsResult::Resume { byte_offset } => {
                            if byte_offset >= ciphertext_len {
                                log::warn!(
                                    "Server resume offset {byte_offset} exceeds data length {ciphertext_len}; uploading from start"
                                );
                            } else {
                                log::info!(
                                    "Resuming upload from byte {byte_offset}/{ciphertext_len}"
                                );
                                offset = byte_offset;
                                file_offset = Some(byte_offset);
                            }
                        }
                        UploadExistsResult::NotFound => {}
                    },
                    Err(_) => {}
                }
                // Non-fatal otherwise: a failed check proceeds with a full upload.
            }

            let request = build_upload_request(
                &host.hostname,
                upload_path,
                &media_conn.auth,
                &token,
                file_offset,
            );

            let request = match &media_profile {
                Some(p) => p.apply(request),
                None => request,
            };
            let response = match send_body(request, offset, ciphertext_len - offset).await {
                Ok(response) => response,
                Err(err) if is_throttle_error(&err) => return Err(err),
                Err(err) => {
                    last_error = Some(err);
                    continue;
                }
            };

            if response.status_code < 400 {
                match RawUploadResponse::parse(&response.body) {
                    Ok(raw) => {
                        return Ok(crypto.response(
                            raw.url,
                            raw.direct_path,
                            file_length,
                            media_key_timestamp,
                        ));
                    }
                    // An answer that does not say where the file went is this
                    // host failing, like a 5xx. Redirects land here too, since
                    // the HTTP clients return them instead of following.
                    Err(err) => {
                        last_error = Some(if response.status_code >= 300 {
                            upload_error_from_response(response)
                        } else {
                            err.into()
                        });
                        continue;
                    }
                }
            }

            let status_code = response.status_code;
            let err = upload_error_from_response(response);

            if is_media_throttle_status(status_code) {
                return Err(err);
            }

            if is_media_auth_error(status_code) {
                if attempt == 0 {
                    invalidate_media_conn().await;
                    force_refresh = true;
                    retry_with_fresh_auth = true;
                    break;
                }

                return Err(err);
            }

            last_error = Some(err);
        }

        if !retry_with_fresh_auth {
            break;
        }
    }

    Err(last_error.unwrap_or(ClientUploadError::AllHostsFailed))
}

#[derive(Clone)]
#[non_exhaustive]
pub struct UploadResponse {
    pub url: String,
    pub direct_path: String,
    pub media_key: MediaKey,
    pub file_enc_sha256: FileEncSha256,
    pub file_sha256: FileSha256,
    pub file_length: u64,
    /// Unix timestamp (seconds) when the media key was generated.
    pub media_key_timestamp: i64,
    /// Per-64-KiB HMAC table for progressive playback/seek (audio/video only);
    /// pass to `AudioMessage`/`VideoMessage.streaming_sidecar`.
    pub streaming_sidecar: Option<StreamingSidecar>,
}

impl std::fmt::Debug for UploadResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadResponse")
            .field("url", &"<redacted>")
            .field("direct_path", &"<redacted>")
            .field("media_key", &"<redacted>")
            .field("file_enc_sha256", &self.file_enc_sha256)
            .field("file_sha256", &self.file_sha256)
            .field("file_length", &self.file_length)
            .field("media_key_timestamp", &self.media_key_timestamp)
            .field(
                "streaming_sidecar_len",
                &self.streaming_sidecar.as_ref().map(|sidecar| sidecar.len()),
            )
            .finish()
    }
}

impl From<UploadResponse> for wacore::sticker_pack::MediaUploadInfo {
    fn from(r: UploadResponse) -> Self {
        Self::new(
            r.direct_path,
            r.media_key,
            r.file_sha256,
            r.file_enc_sha256,
            r.file_length,
            r.media_key_timestamp,
        )
    }
}

#[derive(Deserialize)]
struct RawUploadResponse {
    url: String,
    direct_path: String,
}

impl RawUploadResponse {
    /// An empty path is as useless as a missing one. An empty `url` is fine:
    /// the file is fetched by its path.
    fn parse(body: &[u8]) -> serde_json::Result<Self> {
        let raw: Self = serde_json::from_slice(body)?;
        if raw.direct_path.is_empty() {
            return Err(serde::de::Error::custom("upload answer without a location"));
        }
        Ok(raw)
    }
}

#[non_exhaustive]
#[derive(Default, Clone)]
pub struct UploadOptions {
    /// Reuse an existing media key instead of generating a fresh one.
    pub media_key: Option<MediaKey>,
    /// Override streaming-sidecar generation; `None` selects it by media type
    /// (audio/video only).
    pub streaming_sidecar: Option<bool>,
}

impl std::fmt::Debug for UploadOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadOptions")
            .field("media_key", &self.media_key.as_ref().map(|_| "<redacted>"))
            .field("streaming_sidecar", &self.streaming_sidecar)
            .finish()
    }
}

fn cancelled_io_error() -> std::io::Error {
    std::io::Error::other("media upload cancelled")
}

/// Stops before the next read once the `upload_stream` future holding the
/// strong source `Arc` is gone. `reader_from` returns an owned reader, so
/// dropping the temporary upgrade before HTTP is sound. One extra boxed
/// allocation per attempt. Wasm skips this because blocking runs inline.
#[cfg(not(target_arch = "wasm32"))]
struct WeakSourceReader<S> {
    inner: Box<dyn std::io::Read + Send>,
    source: std::sync::Weak<S>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<S> std::io::Read for WeakSourceReader<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.source.strong_count() == 0 {
            return Err(cancelled_io_error());
        }
        self.inner.read(buf)
    }
}

impl UploadOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_media_key(mut self, key: MediaKey) -> Self {
        self.media_key = Some(key);
        self
    }

    pub fn with_streaming_sidecar(mut self, enabled: bool) -> Self {
        self.streaming_sidecar = Some(enabled);
        self
    }
}

impl Client {
    /// Encrypts and uploads media to WhatsApp's CDN.
    ///
    /// Only needed for new or modified media. To forward existing media unchanged,
    /// reuse the original message's CDN fields directly, no round-trip required.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.media.upload", level = "debug", skip_all, fields(kind = ?media_type, len = data.len())))]
    pub async fn upload(
        &self,
        data: Vec<u8>,
        media_type: MediaType,
        options: UploadOptions,
    ) -> Result<UploadResponse, ClientUploadError> {
        async {
            let media_profile = self.mobile_media_http_profile()?;
            let file_length = data.len() as u64;
            let media_key = options.media_key;
            let sidecar = options.streaming_sidecar;
            let enc = wacore::runtime::blocking(&*self.runtime, move || {
                wacore::upload::encrypt_media_owned(data, media_type, media_key.as_ref(), sidecar)
            })
            .await?;

            let ciphertext_len = enc.data_to_upload.len() as u64;
            let crypto = UploadCrypto {
                media_key: enc.media_key,
                file_sha256: enc.file_sha256,
                file_enc_sha256: enc.file_enc_sha256,
                streaming_sidecar: enc.streaming_sidecar,
            };
            // Bytes so each retry/resume attempt slices with a refcount bump instead of
            // copying the whole (multi-MB) ciphertext per attempt.
            let ciphertext = bytes::Bytes::from(enc.data_to_upload);

            upload_media_with_retry(
                crypto,
                media_type,
                file_length,
                ciphertext_len,
                self.runtime.wall_time_secs(),
                |force| async move { self.refresh_media_conn(force).await.map_err(Into::into) },
                || async { self.invalidate_media_conn().await },
                |request| async move {
                    Ok::<_, ClientUploadError>(self.http_client.execute(request).await?)
                },
                |request, offset, _remaining| {
                    let body = ciphertext.slice(offset as usize..);
                    async move {
                        Ok::<_, ClientUploadError>(
                            self.http_client.execute(request.with_body(body)).await?,
                        )
                    }
                },
                media_profile,
            )
            .await
        }
        .await
        .inspect_err(|_error| {
            #[cfg(feature = "tracing")]
            tracing::error!(
                error = ?crate::download::MediaErrorDiagnostic(_error),
                "media upload failed"
            );
        })
    }

    /// Uploads already-encrypted media streamed from `source`, keeping memory
    /// constant regardless of file size. Encrypt the plaintext first with
    /// [`wacore::upload::encrypt_media_streaming`] (or `..._with_key`) into the
    /// storage of your choice, then pass that storage as `source` plus the
    /// returned [`wacore::upload::EncryptedMediaInfo`]. The caller owns where the
    /// ciphertext lives (temp file, memory, …); this method never touches disk.
    /// Dropping the returned future stops the attempt before the next read and
    /// before a queued attempt opens the source. A read already in progress
    /// still finishes and feeds its chunk to the socket.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.media.upload_stream", level = "debug", skip_all, fields(kind = ?media_type)))]
    pub async fn upload_stream<S>(
        &self,
        source: S,
        info: wacore::upload::EncryptedMediaInfo,
        media_type: MediaType,
    ) -> Result<UploadResponse, ClientUploadError>
    where
        S: wacore::upload::UploadSource + 'static,
    {
        async {
            let media_profile = self.mobile_media_http_profile()?;
            let file_length = info.file_length;
            let ciphertext_len = source.len();
            let crypto = UploadCrypto {
                media_key: info.media_key,
                file_sha256: info.file_sha256,
                file_enc_sha256: info.file_enc_sha256,
                streaming_sidecar: info.streaming_sidecar,
            };
            let source = std::sync::Arc::new(source);

            upload_media_with_retry(
                crypto,
                media_type,
                file_length,
                ciphertext_len,
                self.runtime.wall_time_secs(),
                |force| async move { self.refresh_media_conn(force).await.map_err(Into::into) },
                || async { self.invalidate_media_conn().await },
                |request| async move {
                    Ok::<_, ClientUploadError>(self.http_client.execute(request).await?)
                },
                |request, offset, remaining| {
                    let weak_source = std::sync::Arc::downgrade(&source);
                    let http = self.http_client.clone();
                    async move {
                        // reader_from may open/seek a file, so run it in the blocking
                        // task with execute_upload, not on the async worker.
                        wacore::runtime::blocking(&*self.runtime, move || {
                            let Some(source) = weak_source.upgrade() else {
                                return Err(ClientUploadError::SourceIo(cancelled_io_error()));
                            };
                            let reader = source.reader_from(offset)?;
                            drop(source);
                            if weak_source.strong_count() == 0 {
                                return Err(ClientUploadError::SourceIo(cancelled_io_error()));
                            }
                            #[cfg(not(target_arch = "wasm32"))]
                            let body: wacore::net::UploadBody = Box::new(WeakSourceReader {
                                inner: reader,
                                source: weak_source,
                            });
                            #[cfg(target_arch = "wasm32")]
                            let body: wacore::net::UploadBody = reader;
                            Ok::<_, ClientUploadError>(
                                http.execute_upload(request, body, remaining)?,
                            )
                        })
                        .await
                    }
                },
                media_profile,
            )
            .await
        }
        .await
        .inspect_err(|_error| {
            #[cfg(feature = "tracing")]
            tracing::error!(
                error = ?crate::download::MediaErrorDiagnostic(_error),
                "media upload failed"
            );
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn upload_response_debug_redacts_media_secrets() {
        let response = UploadResponse {
            url: "https://cdn.example.com/file?auth=synthetic-url-secret".into(),
            direct_path: "/file?sig=synthetic-path-secret".into(),
            media_key: MediaKey::from_bytes([179; 32]),
            file_enc_sha256: FileEncSha256::from_bytes([1; 32]),
            file_sha256: FileSha256::from_bytes([2; 32]),
            file_length: 12345,
            media_key_timestamp: 6789,
            streaming_sidecar: Some(StreamingSidecar::from_vec(vec![17; 10])),
        };
        for rendered in [format!("{response:?}"), format!("{response:#?}")] {
            assert!(!rendered.contains("synthetic-"), "{rendered}");
            assert!(!rendered.contains("179"), "{rendered}");
            assert!(rendered.contains("12345"), "{rendered}");
            assert!(rendered.contains("6789"), "{rendered}");
        }
        let converted: wacore::sticker_pack::MediaUploadInfo = response.into();
        assert_eq!(converted.media_key, MediaKey::from_bytes([179; 32]));
        assert_eq!(converted.file_length, 12345);
    }

    use super::*;
    use crate::mediaconn::{MediaConn, MediaConnHost};
    use async_lock::Mutex;
    use std::sync::Arc;
    #[cfg(not(target_arch = "wasm32"))]
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[cfg(not(target_arch = "wasm32"))]
    use wacore::runtime::Runtime;
    use wacore::time::Instant;

    fn media_conn(auth: &str, hosts: &[&str]) -> MediaConn {
        MediaConn {
            auth: auth.to_string(),
            ttl: 60,
            auth_ttl: None,
            hosts: hosts
                .iter()
                .map(|hostname| MediaConnHost::new((*hostname).to_string()))
                .collect(),
            fetched_at: Instant::now(),
        }
    }

    fn crypto_from(enc: &wacore::upload::EncryptedMedia) -> UploadCrypto {
        UploadCrypto {
            media_key: enc.media_key,
            file_sha256: enc.file_sha256,
            file_enc_sha256: enc.file_enc_sha256,
            streaming_sidecar: enc.streaming_sidecar.clone(),
        }
    }

    fn ok_json(url: &str, direct_path: &str) -> HttpResponse {
        HttpResponse::new(
            200,
            format!(r#"{{"url":"{url}","direct_path":"{direct_path}"}}"#).into_bytes(),
        )
    }

    /// Resume check is skipped below the 5 MiB threshold, so a check call here
    /// would be a logic error.
    async fn unreachable_check(_req: HttpRequest) -> Result<HttpResponse, ClientUploadError> {
        panic!("resume check must not run below the resumable threshold")
    }

    #[tokio::test]
    async fn upload_retries_with_forced_media_conn_refresh_after_auth_error() {
        let enc = wacore::upload::encrypt_media(b"retry me", MediaType::Image)
            .expect("encryption should succeed");
        let len = enc.data_to_upload.len() as u64;
        let first_conn = media_conn("stale-auth", &["cdn1.example.com"]);
        let refreshed_conn = media_conn("fresh-auth", &["cdn2.example.com"]);
        let refresh_calls = Arc::new(Mutex::new(Vec::new()));
        let invalidations = Arc::new(Mutex::new(0usize));
        let seen_urls = Arc::new(Mutex::new(Vec::new()));

        let result = upload_media_with_retry(
            crypto_from(&enc),
            MediaType::Image,
            8,
            len,
            0,
            {
                let refresh_calls = Arc::clone(&refresh_calls);
                move |force| {
                    let refresh_calls = Arc::clone(&refresh_calls);
                    let first_conn = first_conn.clone();
                    let refreshed_conn = refreshed_conn.clone();
                    async move {
                        refresh_calls.lock().await.push(force);
                        Ok(if force { refreshed_conn } else { first_conn })
                    }
                }
            },
            {
                let invalidations = Arc::clone(&invalidations);
                move || {
                    let invalidations = Arc::clone(&invalidations);
                    async move {
                        *invalidations.lock().await += 1;
                    }
                }
            },
            unreachable_check,
            {
                let seen_urls = Arc::clone(&seen_urls);
                move |request: HttpRequest, _offset, _remaining| {
                    let seen_urls = Arc::clone(&seen_urls);
                    async move {
                        seen_urls.lock().await.push(request.url.clone());
                        if request.url.contains("stale-auth") {
                            Ok(HttpResponse::new(401, b"expired".to_vec()))
                        } else {
                            Ok(ok_json(
                                "https://cdn2.example.com/file",
                                "/v/t62.7118-24/123",
                            ))
                        }
                    }
                }
            },
            None,
        )
        .await
        .expect("upload should succeed after refreshing media auth");

        assert_eq!(*refresh_calls.lock().await, vec![false, true]);
        assert_eq!(*invalidations.lock().await, 1);

        let seen_urls = seen_urls.lock().await.clone();
        assert_eq!(seen_urls.len(), 2);
        assert!(seen_urls[0].contains("cdn1.example.com"));
        assert!(seen_urls[0].contains("auth=stale-auth"));
        assert!(seen_urls[1].contains("cdn2.example.com"));
        assert!(seen_urls[1].contains("auth=fresh-auth"));
        assert_eq!(result.direct_path, "/v/t62.7118-24/123");
        assert_eq!(result.url, "https://cdn2.example.com/file");
        assert_eq!(result.media_key_timestamp, 0);
    }

    #[tokio::test]
    async fn upload_fails_over_to_next_host_after_non_auth_error() {
        let enc = wacore::upload::encrypt_media(b"retry host", MediaType::Image)
            .expect("encryption should succeed");
        let len = enc.data_to_upload.len() as u64;
        let conn = media_conn("shared-auth", &["cdn1.example.com", "cdn2.example.com"]);
        let seen_urls = Arc::new(Mutex::new(Vec::new()));

        let result = upload_media_with_retry(
            crypto_from(&enc),
            MediaType::Image,
            10,
            len,
            0,
            move |_force| {
                let conn = conn.clone();
                async move { Ok(conn) }
            },
            || async {},
            unreachable_check,
            {
                let seen_urls = Arc::clone(&seen_urls);
                move |request: HttpRequest, _offset, _remaining| {
                    let seen_urls = Arc::clone(&seen_urls);
                    async move {
                        seen_urls.lock().await.push(request.url.clone());
                        if request.url.contains("cdn1.example.com") {
                            Ok(HttpResponse::new(500, b"try another host".to_vec()))
                        } else {
                            Ok(ok_json(
                                "https://cdn2.example.com/file",
                                "/v/t62.7118-24/456",
                            ))
                        }
                    }
                }
            },
            None,
        )
        .await
        .expect("upload should succeed on the second host");

        let seen_urls = seen_urls.lock().await.clone();
        assert_eq!(seen_urls.len(), 2);
        assert!(seen_urls[0].contains("cdn1.example.com"));
        assert!(seen_urls[1].contains("cdn2.example.com"));
        assert_eq!(result.direct_path, "/v/t62.7118-24/456");
        assert_eq!(result.media_key_timestamp, 0);
    }

    /// Uploads to two hosts that answer `first` and `second`. Returns the result
    /// and the number of hosts tried.
    async fn upload_with_answers(
        first: HttpResponse,
        second: HttpResponse,
    ) -> (Result<UploadResponse, ClientUploadError>, usize) {
        let enc = wacore::upload::encrypt_media(b"unusable answer", MediaType::Image)
            .expect("encryption should succeed");
        let len = enc.data_to_upload.len() as u64;
        let conn = media_conn("shared-auth", &["cdn1.example.com", "cdn2.example.com"]);
        let mut hosts_tried = 0;

        let result = upload_media_with_retry(
            crypto_from(&enc),
            MediaType::Image,
            15,
            len,
            0,
            move |_force| {
                let conn = conn.clone();
                async move { Ok(conn) }
            },
            || async {},
            unreachable_check,
            |request: HttpRequest, _offset, _remaining| {
                hosts_tried += 1;
                let response = if request.url.contains("cdn2.example.com") {
                    second.clone()
                } else {
                    first.clone()
                };
                async move { Ok(response) }
            },
            None,
        )
        .await;
        (result, hosts_tried)
    }

    #[tokio::test]
    async fn upload_fails_over_after_an_answer_without_a_location() {
        for (status, body) in [
            (200, &b"<html>captive portal</html>"[..]),
            (200, b""),
            (200, b"{}"),
            (200, br#"{"url":"","direct_path":""}"#),
            (
                200,
                br#"{"url":"https://cdn1.example.com/file","direct_path":""}"#,
            ),
            (302, b""),
        ] {
            let (result, hosts_tried) = upload_with_answers(
                HttpResponse::new(status, body.to_vec()),
                ok_json("https://cdn2.example.com/file", "/sent"),
            )
            .await;
            let response = result.unwrap_or_else(|e| panic!("{status} {body:?}: {e:?}"));
            assert_eq!(response.direct_path, "/sent");
            assert_eq!(hosts_tried, 2);
        }
    }

    #[tokio::test]
    async fn an_upload_answer_needs_only_its_path() {
        let unused = || ok_json("https://cdn2.example.com/file", "/second");
        let (result, hosts_tried) = upload_with_answers(ok_json("", "/first"), unused()).await;
        let response = result.expect("the first host stored the file");
        assert_eq!(response.direct_path, "/first");
        assert_eq!(hosts_tried, 1);
    }

    /// Once no host is left, the caller still learns what the last one did.
    #[tokio::test]
    async fn unusable_upload_answers_keep_their_cause() {
        use crate::error::ErrorChainExt;

        let garbage = || HttpResponse::new(200, b"not json".to_vec());
        let redirect = || HttpResponse::new(302, Vec::new());

        let (result, hosts_tried) = upload_with_answers(redirect(), garbage()).await;
        assert_eq!(hosts_tried, 2);
        assert!(matches!(result, Err(ClientUploadError::Response(_))));

        let (result, hosts_tried) = upload_with_answers(garbage(), redirect()).await;
        assert_eq!(hosts_tried, 2);
        let error = result.expect_err("a redirect is not a stored file");
        assert_eq!(error.http_status(), Some(302));
    }

    /// Regression (#1193): upload put the host's status only into a formatted
    /// message, so a caller that ran out of hosts got "Upload failed 507 …" as
    /// text and no way to tell a throttle from a broken upstream by type.
    ///
    /// Termination matters here: a 507 ends the upload at the first host, so
    /// that refusal is the error that reaches the caller. The failover tests
    /// above only cover the ones it recovers from.
    #[tokio::test]
    async fn the_upload_status_survives_to_the_public_error() {
        use crate::error::ErrorChainExt;

        let enc = wacore::upload::encrypt_media(b"nowhere to go", MediaType::Image)
            .expect("encryption should succeed");
        let len = enc.data_to_upload.len() as u64;
        let conn = media_conn("shared-auth", &["cdn1.example.com", "cdn2.example.com"]);

        let err = upload_media_with_retry(
            crypto_from(&enc),
            MediaType::Image,
            10,
            len,
            0,
            move |_force| {
                let conn = conn.clone();
                async move { Ok(conn) }
            },
            || async {},
            unreachable_check,
            move |_request: HttpRequest, _offset, _remaining| async move {
                Ok(HttpResponse::new(507, b"insufficient storage".to_vec()))
            },
            None,
        )
        .await
        .expect_err("every host refusing must fail the upload");

        let cause: &(dyn std::error::Error + 'static) = &err;
        assert_eq!(
            cause.http_status(),
            Some(507),
            "the consumer must recover the host's status by type, got: {err:?}"
        );
        assert!(
            format!("{err}").contains("507"),
            "the message should still name the status, got: {err}"
        );
    }

    #[test]
    fn invalid_utf8_upload_body_preserves_http_status() {
        use crate::error::ErrorChainExt;

        let error = upload_error_from_response(HttpResponse::new(507, vec![0xff]));
        let cause: &(dyn std::error::Error + 'static) = &error;
        assert_eq!(cause.http_status(), Some(507));
        assert_eq!(error.to_string(), "upload failed with status 507");
    }

    /// An adapter that surfaces a received status as a typed error instead
    /// of a response, converted the way the real closures convert it.
    fn throttle_adapter_error(status: u16) -> ClientUploadError {
        crate::http::HttpError::adapter(HttpStatusError { status }).into()
    }

    // A throttle status is terminal: WA Web asks one host, then surfaces the
    // error. Trying the next host spends another request against the same
    // throttle. The typed status must survive on the public error, whether
    // the adapter returned it as a response or as a typed adapter error.
    #[tokio::test]
    async fn upload_throttle_status_tries_only_one_host() {
        use crate::error::ErrorChainExt;

        for (status, via_adapter_error) in [(429u16, false), (507, false), (429, true), (507, true)]
        {
            let enc = wacore::upload::encrypt_media(b"throttled", MediaType::Image)
                .expect("encryption should succeed");
            let len = enc.data_to_upload.len() as u64;
            let conn = media_conn("shared-auth", &["cdn1.example.com", "cdn2.example.com"]);
            let seen_urls = Arc::new(Mutex::new(Vec::new()));
            let err = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                upload_media_with_retry(
                    crypto_from(&enc),
                    MediaType::Image,
                    9,
                    len,
                    0,
                    move |_force| {
                        let conn = conn.clone();
                        async move { Ok(conn) }
                    },
                    || async {},
                    unreachable_check,
                    {
                        let seen_urls = Arc::clone(&seen_urls);
                        move |request: HttpRequest, _offset, _remaining| {
                            let seen_urls = Arc::clone(&seen_urls);
                            async move {
                                seen_urls.lock().await.push(request.url.clone());
                                if via_adapter_error {
                                    Err(throttle_adapter_error(status))
                                } else {
                                    Ok(HttpResponse::new(status, b"slow down".to_vec()))
                                }
                            }
                        }
                    },
                    None,
                ),
            )
            .await
            .expect("upload must finish promptly")
            .unwrap_err();
            let seen = seen_urls.lock().await.clone();
            assert_eq!(
                seen.len(),
                1,
                "status {status} via_adapter_error={via_adapter_error} must not fail over: {seen:?}"
            );
            assert!(seen[0].contains("cdn1.example.com"));
            let cause: &(dyn std::error::Error + 'static) = &err;
            assert_eq!(cause.http_status(), Some(status));
            if via_adapter_error {
                assert!(
                    matches!(err, ClientUploadError::Http(_)),
                    "the adapter error must reach the caller untouched: {err:?}"
                );
            }
        }
    }

    // The resume check is a POST too. After a throttle answer to it, sending
    // the body (here or on the next host) would spend another request against
    // the same throttle, so the check itself ends the upload.
    #[tokio::test]
    async fn upload_resume_check_throttle_status_skips_body_upload() {
        use crate::error::ErrorChainExt;

        for (status, via_adapter_error) in [(429u16, false), (507, false), (429, true), (507, true)]
        {
            let total: u64 = 6 * 1024 * 1024;
            let conn = media_conn("auth", &["cdn1.example.com", "cdn2.example.com"]);
            let seen = Arc::new(Mutex::new(Vec::new()));
            let crypto = UploadCrypto {
                media_key: MediaKey::from_bytes([0u8; 32]),
                file_sha256: FileSha256::from_bytes([0u8; 32]),
                file_enc_sha256: FileEncSha256::from_bytes([9u8; 32]),
                streaming_sidecar: None,
            };
            let err = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                upload_media_with_retry(
                    crypto,
                    MediaType::Video,
                    total,
                    total,
                    0,
                    move |_force| {
                        let conn = conn.clone();
                        async move { Ok(conn) }
                    },
                    || async {},
                    {
                        let seen = Arc::clone(&seen);
                        move |request: HttpRequest| {
                            let seen = Arc::clone(&seen);
                            async move {
                                seen.lock().await.push(format!("check:{}", request.url));
                                if via_adapter_error {
                                    Err(throttle_adapter_error(status))
                                } else {
                                    Ok(HttpResponse::new(status, b"slow down".to_vec()))
                                }
                            }
                        }
                    },
                    {
                        let seen = Arc::clone(&seen);
                        move |request: HttpRequest, _offset, _remaining| {
                            let seen = Arc::clone(&seen);
                            async move {
                                seen.lock().await.push(format!("body:{}", request.url));
                                Ok(HttpResponse::new(status, b"slow down".to_vec()))
                            }
                        }
                    },
                    None,
                ),
            )
            .await
            .expect("upload must finish promptly")
            .unwrap_err();
            let seen = seen.lock().await.clone();
            assert_eq!(
                seen.len(),
                1,
                "status {status} via_adapter_error={via_adapter_error} on the resume check must end the upload: {seen:?}"
            );
            assert!(seen[0].starts_with("check:"), "requests seen: {seen:?}");
            assert!(seen[0].contains("resume=1"), "requests seen: {seen:?}");
            let cause: &(dyn std::error::Error + 'static) = &err;
            assert_eq!(cause.http_status(), Some(status));
            if via_adapter_error {
                assert!(
                    matches!(err, ClientUploadError::Http(_)),
                    "the adapter error must reach the caller untouched: {err:?}"
                );
            }
        }
    }

    // Positive control: a transient answer to the resume check still falls
    // through to a full upload on the same host.
    #[tokio::test]
    async fn upload_resume_check_transient_status_still_sends_body_on_same_host() {
        let total: u64 = 6 * 1024 * 1024;
        let conn = media_conn("auth", &["cdn1.example.com", "cdn2.example.com"]);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let crypto = UploadCrypto {
            media_key: MediaKey::from_bytes([0u8; 32]),
            file_sha256: FileSha256::from_bytes([0u8; 32]),
            file_enc_sha256: FileEncSha256::from_bytes([9u8; 32]),
            streaming_sidecar: None,
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            upload_media_with_retry(
                crypto,
                MediaType::Video,
                total,
                total,
                0,
                move |_force| {
                    let conn = conn.clone();
                    async move { Ok(conn) }
                },
                || async {},
                {
                    let seen = Arc::clone(&seen);
                    move |request: HttpRequest| {
                        let seen = Arc::clone(&seen);
                        async move {
                            seen.lock().await.push(format!("check:{}", request.url));
                            Ok(HttpResponse::new(500, b"try again".to_vec()))
                        }
                    }
                },
                {
                    let seen = Arc::clone(&seen);
                    move |request: HttpRequest, _offset, _remaining| {
                        let seen = Arc::clone(&seen);
                        async move {
                            seen.lock().await.push(format!("body:{}", request.url));
                            Ok(ok_json("https://cdn1.example.com/f", "/dp"))
                        }
                    }
                },
                None,
            ),
        )
        .await
        .expect("upload must finish promptly")
        .expect("a transient resume-check answer must fall through to the body upload");
        assert_eq!(result.direct_path, "/dp");
        let seen = seen.lock().await.clone();
        assert_eq!(seen.len(), 2, "requests seen: {seen:?}");
        assert!(seen[0].starts_with("check:"), "requests seen: {seen:?}");
        assert!(seen[1].starts_with("body:"), "requests seen: {seen:?}");
        assert!(
            seen[1].contains("cdn1.example.com"),
            "requests seen: {seen:?}"
        );
    }

    /// Above the threshold, a server `resume=<offset>` must drive `send_body` to
    /// upload only the tail (`file_offset` in the URL, `remaining = len - offset`).
    #[tokio::test]
    async fn resumable_upload_sends_tail_from_offset() {
        let total: u64 = 6 * 1024 * 1024;
        let offset: u64 = 1024 * 1024;
        let conn = media_conn("auth", &["cdn1.example.com"]);
        let captured: Arc<Mutex<Option<(String, u64, u64)>>> = Arc::new(Mutex::new(None));

        let crypto = UploadCrypto {
            media_key: MediaKey::from_bytes([0u8; 32]),
            file_sha256: FileSha256::from_bytes([0u8; 32]),
            file_enc_sha256: FileEncSha256::from_bytes([9u8; 32]),
            streaming_sidecar: Some(StreamingSidecar::from_vec(vec![1, 2, 3])),
        };

        let result = upload_media_with_retry(
            crypto,
            MediaType::Video,
            total,
            total,
            0,
            move |_force| {
                let conn = conn.clone();
                async move { Ok(conn) }
            },
            || async {},
            move |_req| async move {
                Ok(HttpResponse::new(
                    200,
                    format!(r#"{{"resume":"{offset}"}}"#).into_bytes(),
                ))
            },
            {
                let captured = Arc::clone(&captured);
                move |request: HttpRequest, off, remaining| {
                    let captured = Arc::clone(&captured);
                    async move {
                        *captured.lock().await = Some((request.url.clone(), off, remaining));
                        Ok(ok_json("https://cdn1.example.com/f", "/dp"))
                    }
                }
            },
            None,
        )
        .await
        .expect("resumable upload should succeed");

        let (url, sent_offset, remaining) = captured.lock().await.clone().unwrap();
        assert_eq!(sent_offset, offset);
        assert_eq!(remaining, total - offset);
        assert!(url.contains(&format!("file_offset={offset}")), "url: {url}");
        // Sidecar must survive into the response.
        assert_eq!(
            result
                .streaming_sidecar
                .as_ref()
                .map(|sidecar| sidecar.as_slice()),
            Some(&[1u8, 2, 3][..])
        );
    }

    /// `UploadSource` over `Arc<[u8]>` must report the length and re-read the
    /// tail from any offset, repeatably.
    #[test]
    fn arc_upload_source_reads_from_offset_repeatably() {
        use std::io::Read;
        use wacore::upload::UploadSource;

        let bytes: Arc<[u8]> = (0u8..200).collect::<Vec<_>>().into();
        assert_eq!(UploadSource::len(&bytes), 200);

        let read_at = |offset: u64| {
            let mut r = bytes.reader_from(offset).unwrap();
            let mut out = Vec::new();
            r.read_to_end(&mut out).unwrap();
            out
        };

        assert_eq!(read_at(0), (0u8..200).collect::<Vec<_>>());
        assert_eq!(read_at(50), (50u8..200).collect::<Vec<_>>());
        // Independent, repeatable readers (host failover / auth refresh).
        assert_eq!(read_at(50), read_at(50));
        assert_eq!(read_at(200), Vec::<u8>::new());
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn stream_info(len: u64) -> wacore::upload::EncryptedMediaInfo {
        wacore::upload::EncryptedMediaInfo {
            media_key: MediaKey::from_bytes([0u8; 32]),
            file_sha256: FileSha256::from_bytes([0u8; 32]),
            file_enc_sha256: FileEncSha256::from_bytes([9u8; 32]),
            file_length: len,
            streaming_sidecar: None,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    enum GateBehavior {
        Gate {
            entered: async_channel::Sender<()>,
            // The mutex only lets the adapter stay Sync. The receiver is taken
            // out before the wait, so no lock is held during I/O.
            release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            completed: async_channel::Sender<Result<(), std::io::ErrorKind>>,
        },
        Failover,
    }

    /// Test HTTP adapter over the real upload body. The gate variant proves
    /// cancellation at the second read. The failover variant reads each body
    /// in full and fails only the request whose URL names the first host.
    /// Completion in the gate variant signals only after the body is dropped.
    #[cfg(not(target_arch = "wasm32"))]
    struct GateHttp {
        behavior: GateBehavior,
        attempts: AtomicUsize,
        copied: AtomicUsize,
        hosts: std::sync::Mutex<Vec<String>>,
        bodies: std::sync::Mutex<Vec<Vec<u8>>>,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl GateHttp {
        fn new(behavior: GateBehavior) -> Arc<Self> {
            Arc::new(Self {
                behavior,
                attempts: AtomicUsize::new(0),
                copied: AtomicUsize::new(0),
                hosts: std::sync::Mutex::new(Vec::new()),
                bodies: std::sync::Mutex::new(Vec::new()),
            })
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[async_trait::async_trait]
    impl wacore::net::HttpClient for GateHttp {
        async fn execute(
            &self,
            _request: HttpRequest,
        ) -> Result<HttpResponse, crate::http::HttpError> {
            panic!("buffered execute is not part of this fixture");
        }

        fn supports_upload_streaming(&self) -> bool {
            true
        }

        fn execute_upload(
            &self,
            request: HttpRequest,
            mut body: wacore::net::UploadBody,
            _content_length: u64,
        ) -> Result<HttpResponse, crate::http::HttpError> {
            use std::io::Read;
            let attempt = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
            self.hosts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(request.url.clone());
            if attempt == 1
                && let GateBehavior::Gate {
                    entered,
                    release,
                    completed,
                } = &self.behavior
            {
                let mut first = [0u8; 8];
                let n = body.read(&mut first)?;
                self.copied.fetch_add(n, Ordering::SeqCst);
                let _ = entered.try_send(());
                let release = release
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(rx) = release
                    && rx.recv_timeout(std::time::Duration::from_secs(10)).is_err()
                {
                    drop(body);
                    let _ = completed.try_send(Err(std::io::ErrorKind::TimedOut));
                    return Err(std::io::Error::other("fixture gate timed out").into());
                }
                let mut rest = [0u8; 64];
                let second = body.read(&mut rest);
                let payload = match &second {
                    Ok(n) => {
                        self.copied.fetch_add(*n, Ordering::SeqCst);
                        Ok(())
                    }
                    Err(error) => Err(error.kind()),
                };
                drop(body);
                let _ = completed.try_send(payload);
                second?;
                return Ok(ok_json("https://cdn.example.com/sent", "/sent"));
            }
            let mut data = Vec::new();
            body.read_to_end(&mut data)?;
            self.copied.fetch_add(data.len(), Ordering::SeqCst);
            self.bodies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(data);
            drop(body);
            if matches!(self.behavior, GateBehavior::Failover)
                && request.url.contains("cdn1.example.com")
            {
                return Err(std::io::Error::other("fixture http failure").into());
            }
            Ok(ok_json("https://cdn.example.com/sent", "/sent"))
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn dropping_upload_stream_cancels_the_body_read() {
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (completed_tx, completed_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        let http = GateHttp::new(GateBehavior::Gate {
            entered: entered_tx,
            release: std::sync::Mutex::new(Some(release_rx)),
            completed: completed_tx,
        });
        let client =
            crate::test_utils::create_test_client_with_http("upload-stream-gate", http.clone())
                .await;
        *client.media_conn.write().await = Some(media_conn("auth", &["cdn.example.com"]));
        let source: Arc<[u8]> = vec![7u8; 26].into();
        let data_weak = Arc::downgrade(&source);

        let mut attempt = Box::pin(client.upload_stream(source, stream_info(26), MediaType::Image));
        assert!(futures::poll!(attempt.as_mut()).is_pending());
        tokio::time::timeout(std::time::Duration::from_secs(10), entered_rx.recv())
            .await
            .expect("first read should reach the gate")
            .unwrap();
        drop(attempt);
        release_tx.send(()).unwrap();
        let second = tokio::time::timeout(std::time::Duration::from_secs(10), completed_rx.recv())
            .await
            .expect("adapter should finish after release")
            .unwrap();

        assert_eq!(second, Err(std::io::ErrorKind::Other));
        assert_eq!(
            http.attempts.load(Ordering::SeqCst),
            1,
            "no retry after drop"
        );
        assert_eq!(
            http.copied.load(Ordering::SeqCst),
            8,
            "only the gated chunk arrived"
        );
        assert!(
            data_weak.upgrade().is_none(),
            "source data must be released"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn upload_stream_fails_over_after_first_host_transport_error() {
        let http = GateHttp::new(GateBehavior::Failover);
        let client =
            crate::test_utils::create_test_client_with_http("upload-stream-failover", http.clone())
                .await;
        *client.media_conn.write().await = Some(media_conn(
            "auth",
            &["cdn1.example.com", "cdn2.example.com"],
        ));
        let fixture = vec![7u8; 26];
        let source: Arc<[u8]> = fixture.clone().into();

        let result = client
            .upload_stream(source, stream_info(26), MediaType::Image)
            .await
            .expect("the second host should accept the upload");

        assert_eq!(result.direct_path, "/sent");
        assert_eq!(http.attempts.load(Ordering::SeqCst), 2);
        let hosts = http
            .hosts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(hosts.len(), 2, "hosts seen: {hosts:?}");
        assert!(
            hosts[0].contains("cdn1.example.com") && hosts[1].contains("cdn2.example.com"),
            "hosts seen: {hosts:?}"
        );
        let bodies = http
            .bodies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(bodies, vec![fixture.clone(), fixture]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    type BlockingJob = Box<dyn FnOnce() + Send>;

    /// Delegates to the Tokio runtime except for the first blocking job
    /// submitted while the capture slot is populated. That job is handed to
    /// the test instead of running, so the test can drop the caller first.
    #[cfg(not(target_arch = "wasm32"))]
    struct QueuedRuntime {
        slot: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<BlockingJob>>>,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl Runtime for QueuedRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(
            &self,
            future: wacore::runtime::BoxFuture<'static, ()>,
        ) -> wacore::runtime::AbortHandle {
            crate::TokioRuntime.spawn(future)
        }

        fn sleep(&self, duration: std::time::Duration) -> wacore::runtime::BoxFuture<'static, ()> {
            crate::TokioRuntime.sleep(duration)
        }

        fn spawn_blocking(&self, job: BlockingJob) -> wacore::runtime::BoxFuture<'static, ()> {
            let captured = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            match captured {
                Some(tx) => {
                    let _ = tx.send(job);
                    Box::pin(futures::future::pending())
                }
                None => crate::TokioRuntime.spawn_blocking(job),
            }
        }

        fn yield_now(&self) -> Option<wacore::runtime::BoxFuture<'static, ()>> {
            crate::TokioRuntime.yield_now()
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    struct CountingSource {
        inner: Arc<[u8]>,
        opens: Arc<AtomicUsize>,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl wacore::upload::UploadSource for CountingSource {
        fn len(&self) -> u64 {
            wacore::upload::UploadSource::len(&self.inner)
        }

        fn reader_from(&self, offset: u64) -> std::io::Result<Box<dyn std::io::Read + Send>> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            wacore::upload::UploadSource::reader_from(&self.inner, offset)
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn dropping_upload_before_blocking_job_runs_never_opens_the_source() {
        let (job_tx, mut job_rx) = tokio::sync::oneshot::channel::<BlockingJob>();
        let runtime = Arc::new(QueuedRuntime {
            slot: std::sync::Mutex::new(None),
        });
        let http = GateHttp::new(GateBehavior::Failover);
        let client = crate::test_utils::create_test_client_with_config_and_runtime(
            "upload-stream-queued",
            http.clone(),
            crate::cache_config::CacheConfig::default(),
            runtime.clone(),
        )
        .await;
        *client.media_conn.write().await = Some(media_conn("auth", &["cdn.example.com"]));
        let opens = Arc::new(AtomicUsize::new(0));
        let source = CountingSource {
            inner: vec![7u8; 26].into(),
            opens: Arc::clone(&opens),
        };

        *runtime
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(job_tx);
        let mut attempt = Box::pin(client.upload_stream(source, stream_info(26), MediaType::Image));
        assert!(futures::poll!(attempt.as_mut()).is_pending());
        let job = job_rx
            .try_recv()
            .expect("upload should submit its blocking job on first poll");
        drop(attempt);
        job();
        assert_eq!(opens.load(Ordering::SeqCst), 0, "source must never open");
        assert_eq!(
            http.attempts.load(Ordering::SeqCst),
            0,
            "HTTP must never run"
        );
    }
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum MediaProfileError {
    #[cfg(feature = "mobile-core")]
    #[error("{0}")]
    InvalidSession(#[from] wacore::mobile::MobileSessionError),
    #[error("mobile media requires an explicit HTTP/routing profile")]
    MissingProfile,
    #[error("mobile media requires a configured mobile session")]
    MissingSession,
}

impl std::fmt::Debug for MediaProfileError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl Client {
    pub(crate) fn mobile_media_http_profile(
        &self,
    ) -> Result<Option<wacore::download::MobileMediaHttpProfile>, MediaProfileError> {
        #[cfg(feature = "mobile-core")]
        if let Some(session) = &self.mobile_session {
            session.validate_device(&self.persistence_manager.get_device_snapshot())?;
            return session
                .media_http_profile()
                .cloned()
                .map(Some)
                .ok_or(MediaProfileError::MissingProfile);
        }
        if self
            .persistence_manager
            .get_device_snapshot()
            .mobile_session
            .is_some()
        {
            return Err(MediaProfileError::MissingSession);
        }
        Ok(None)
    }
    pub(crate) fn media_http_client(
        &self,
    ) -> Result<crate::http::AnyHttpClient, MediaProfileError> {
        Ok(match self.mobile_media_http_profile()? {
            Some(profile) => self.http_client.clone().profiled(profile),
            None => self.http_client.clone(),
        })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod mobile_media_http_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wacore::download::MobileMediaHttpProfile;
    use wacore::net::{HttpClient, StreamingHttpResponse, UploadBody};

    struct CaptureHttp {
        requests: Mutex<Vec<HttpRequest>>,
        download: Vec<u8>,
        streaming: bool,
    }
    impl CaptureHttp {
        fn capture(&self, request: HttpRequest) -> HttpResponse {
            let resume = request.url.contains("resume=1");
            self.requests.lock().unwrap().push(request);
            if resume {
                HttpResponse::new(200, br#"{"resume":"7"}"#.to_vec())
            } else {
                HttpResponse::new(
                    200,
                    br#"{"url":"https://cdn.invalid/file","direct_path":"/mms/sticker/file"}"#
                        .to_vec(),
                )
            }
        }
    }
    #[async_trait::async_trait]
    impl HttpClient for CaptureHttp {
        async fn execute(
            &self,
            request: HttpRequest,
        ) -> Result<HttpResponse, crate::http::HttpError> {
            if request.method == "GET" {
                self.requests.lock().unwrap().push(request);
                Ok(HttpResponse::new(200, self.download.clone()))
            } else {
                Ok(self.capture(request))
            }
        }
        fn supports_streaming(&self) -> bool {
            self.streaming
        }
        fn execute_streaming(
            &self,
            request: HttpRequest,
        ) -> Result<StreamingHttpResponse, crate::http::HttpError> {
            self.requests.lock().unwrap().push(request);
            Ok(StreamingHttpResponse::new(
                200,
                Box::new(std::io::Cursor::new(self.download.clone())),
            ))
        }
        fn supports_upload_streaming(&self) -> bool {
            true
        }
        fn execute_upload(
            &self,
            request: HttpRequest,
            mut body: UploadBody,
            length: u64,
        ) -> Result<HttpResponse, crate::http::HttpError> {
            let copied = std::io::copy(&mut body, &mut std::io::sink())?;
            assert_eq!(copied, length);
            Ok(self.capture(request))
        }
    }
    fn assert_mobile_headers(request: &HttpRequest, origin: Option<&str>) {
        assert_eq!(
            request.headers.get("User-Agent").map(String::as_str),
            Some("WhatsApp/synthetic-mobile A")
        );
        assert_eq!(request.headers.get("Origin").map(String::as_str), origin);
        assert!(!request.headers.contains_key("origin"));
    }
    #[tokio::test]
    async fn mobile_buffered_and_streamed_upload_resume_use_profile_headers_and_routes() {
        for streaming in [false, true] {
            for origin in [None, Some("https://adapted.invalid")] {
                let http = Arc::new(CaptureHttp {
                    requests: Mutex::new(Vec::new()),
                    download: Vec::new(),
                    streaming: true,
                });
                let data = Arc::new(vec![19; RESUMABLE_UPLOAD_THRESHOLD + 32]);
                let profile = MobileMediaHttpProfile::new(
                    "WhatsApp/synthetic-mobile A".into(),
                    origin.map(str::to_owned),
                    vec![(MediaType::Sticker, "/mms/sticker".into())],
                )
                .unwrap();
                let result = upload_media_with_retry(
                    UploadCrypto {
                        media_key: MediaKey::from_bytes([1; 32]),
                        file_sha256: FileSha256::from_bytes([2; 32]),
                        file_enc_sha256: FileEncSha256::from_bytes([3; 32]),
                        streaming_sidecar: None,
                    },
                    MediaType::Sticker,
                    data.len() as u64,
                    data.len() as u64,
                    1,
                    |_| async {
                        Ok(crate::mediaconn::MediaConn {
                            auth: "synthetic".into(),
                            ttl: 60,
                            auth_ttl: None,
                            hosts: vec![crate::mediaconn::MediaConnHost::new("cdn.invalid".into())],
                            fetched_at: wacore::time::Instant::now(),
                        })
                    },
                    || async {},
                    {
                        let http = http.clone();
                        move |request| {
                            let http = http.clone();
                            async move { Ok::<_, ClientUploadError>(http.execute(request).await?) }
                        }
                    },
                    {
                        let http = http.clone();
                        let data = data.clone();
                        move |request, offset, remaining| {
                            let http = http.clone();
                            let bytes = data[offset as usize..].to_vec();
                            async move {
                                assert_eq!(bytes.len() as u64, remaining);
                                if streaming {
                                    Ok::<_, ClientUploadError>(http.execute_upload(
                                        request,
                                        Box::new(std::io::Cursor::new(bytes)),
                                        remaining,
                                    )?)
                                } else {
                                    Ok::<_, ClientUploadError>(
                                        http.execute(request.with_body(bytes)).await?,
                                    )
                                }
                            }
                        }
                    },
                    Some(profile),
                )
                .await
                .unwrap();
                assert_eq!(result.direct_path, "/mms/sticker/file");
                let requests = http.requests.lock().unwrap();
                assert_eq!(requests.len(), 2);
                assert!(requests[0].url.contains("/mms/sticker/"));
                assert!(requests[0].url.contains("resume=1"));
                assert!(requests[1].url.contains("file_offset=7"));
                for request in requests.iter() {
                    assert_mobile_headers(request, origin);
                }
            }
        }
    }
    #[tokio::test]
    async fn mobile_download_profile_reaches_buffered_and_streamed_http_without_rewriting_url() {
        let profile =
            MobileMediaHttpProfile::native_mms("WhatsApp/synthetic-mobile A".into()).unwrap();
        let raw = Arc::new(CaptureHttp {
            requests: Mutex::new(Vec::new()),
            download: b"synthetic".to_vec(),
            streaming: true,
        });
        let http = crate::http::AnyHttpClient::erased(raw.clone()).profiled(profile);
        let url = "https://cdn.invalid/mms/sticker/exact?sig=synthetic";
        let response = http.execute(HttpRequest::get(url)).await.unwrap();
        assert_eq!(response.body, b"synthetic");
        let mut response = http.execute_streaming(HttpRequest::get(url)).unwrap();
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut response.body, &mut bytes).unwrap();
        assert_eq!(bytes, b"synthetic");
        assert!(http.supports_streaming());
        assert!(http.supports_upload_streaming());
        for request in raw.requests.lock().unwrap().iter() {
            assert_eq!(request.url, url);
            assert_mobile_headers(request, None);
        }
    }
    #[test]
    fn web_http_profile_is_the_original_adapter_and_request_defaults_stay_exact() {
        let raw: Arc<dyn HttpClient> = Arc::new(CaptureHttp {
            requests: Mutex::new(Vec::new()),
            download: Vec::new(),
            streaming: true,
        });
        let http = crate::http::AnyHttpClient::erased(raw.clone());
        assert!(
            matches!(&http, crate::http::AnyHttpClient::Erased(inner) if Arc::ptr_eq(&raw, inner)),
            "no profile must keep the original adapter allocation"
        );
        let upload = build_upload_request("cdn.invalid", "/mms/image", "auth", "token", None);
        assert_eq!(
            upload.headers.get("Origin").map(String::as_str),
            Some(WHATSAPP_WEB_ORIGIN)
        );
        assert!(!upload.headers.contains_key("User-Agent"));
    }
    #[tokio::test]
    async fn profiled_download_uses_real_decryption_and_preserves_host_validation() {
        for streaming in [false, true] {
            let plaintext = b"mobile CDN fixture with real media integrity";
            let encrypted = wacore::upload::encrypt_media_with_key(
                plaintext,
                MediaType::Sticker,
                Some(&MediaKey::from_bytes([73; 32])),
            )
            .unwrap();
            let params = crate::download::DownloadParams::encrypted(
                "/mms/sticker/exact",
                encrypted.media_key.as_bytes(),
                encrypted.file_sha256.as_bytes(),
                encrypted.file_enc_sha256.as_bytes(),
                plaintext.len() as u64,
                MediaType::Sticker,
            )
            .unwrap();
            let raw = Arc::new(CaptureHttp {
                requests: Mutex::new(Vec::new()),
                download: encrypted.data_to_upload,
                streaming,
            });
            let downloader = crate::download::MediaDownloader::new(
                raw.clone(),
                Arc::new(crate::TokioRuntime),
                wacore::download::MediaRoute::new(vec![wacore::download::MediaHost::new(
                    "cdn.invalid",
                )]),
            )
            .with_mobile_http_profile(
                MobileMediaHttpProfile::native_mms("WhatsApp/synthetic-mobile A".into()).unwrap(),
            );
            let bytes = downloader
                .download(&params, Default::default())
                .await
                .unwrap();
            assert_eq!(bytes, plaintext);
            {
                let requests = raw.requests.lock().unwrap();
                assert_eq!(requests.len(), 1);
                assert!(
                    requests[0]
                        .url
                        .starts_with("https://cdn.invalid/mms/sticker/exact?")
                );
                assert_mobile_headers(&requests[0], None);
            }
            let mut unsafe_static = waproto::whatsapp::message::ImageMessage::default();
            unsafe_static.static_url = Some("https://untrusted.invalid/image".into());
            unsafe_static.file_sha256 = Some(vec![0; 32]);
            assert!(
                downloader
                    .download(&unsafe_static, Default::default())
                    .await
                    .is_err()
            );
            assert_eq!(raw.requests.lock().unwrap().len(), 1);
        }
    }
}
