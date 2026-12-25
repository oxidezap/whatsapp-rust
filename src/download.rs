use crate::client::Client;
use crate::http::{
    AnyHttpClient, HTTP_STATUS_GONE, HTTP_STATUS_NOT_FOUND, HTTP_STATUS_OK,
    HTTP_STATUS_REDIRECTION_START, HTTP_STATUS_UNAUTHORIZED, HttpClient, HttpStatusError,
};
use crate::mediaconn::{
    MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS, MediaConn, is_media_auth_error, is_media_throttle_status,
};
#[cfg(test)]
use anyhow::Result;
use smallvec::SmallVec;
use std::sync::Arc;
use wacore::error::BoxedErrorSource;
use wacore::runtime::Runtime;
use wacore::sync_marker::MaybeSend;

mod budget;
pub(crate) mod memory;
use budget::{BudgetPolicyCause, DownloadBudget};
pub use budget::{DownloadLimits, DownloadPolicyError, MediaByteDomain};
use memory::MemoryWriter;

pub use wacore::download::{
    DEFAULT_MEDIA_HOSTS, DownloadPreparationError, DownloadUtils, DownloadWriter, Downloadable,
    FileEncSha256, FileSha256, MediaDecryption, MediaDecryptionError, MediaHost, MediaKey,
    MediaRoute, MediaType,
};

/// Cap on the speculative capacity chosen from the declared plaintext length.
/// The buffer stays empty until the first output write, then reserves fallibly.
/// Larger bodies grow on demand.
const DOWNLOAD_PREALLOC_CAP: u64 = 64 * 1024 * 1024;

impl From<&MediaConn> for MediaRoute {
    fn from(conn: &MediaConn) -> Self {
        MediaRoute::new(
            conn.hosts
                .iter()
                .map(|h| MediaHost::new(h.hostname.clone()))
                .collect(),
        )
    }
}

/// Validated, owned CDN metadata for re-downloading media without its message.
///
/// Use [`Self::encrypted`] or [`Self::plaintext`]. Both copy their input slices
/// and validate them before returning. Fields are private so callers cannot
/// invalidate those guarantees; [`Downloadable`] supplies read-only access.
pub struct DownloadParams {
    direct_path: String,
    media_key: Option<MediaKey>,
    file_sha256: FileSha256,
    file_enc_sha256: Option<FileEncSha256>,
    file_length: u64,
    media_type: MediaType,
    require_encrypted_hash: bool,
}

impl DownloadParams {
    /// Encrypted metadata with a 32-byte key and two SHA-256 digests.
    /// Explicitly plaintext media types are rejected locally.
    pub fn encrypted(
        direct_path: impl Into<String>,
        media_key: &[u8],
        file_sha256: &[u8],
        file_enc_sha256: &[u8],
        file_length: u64,
        media_type: MediaType,
    ) -> Result<Self, DownloadPreparationError> {
        if !media_type.is_encrypted() {
            return Err(DownloadPreparationError::RequiresPlaintext);
        }
        let media_key = MediaKey::try_from(media_key)
            .map_err(|_| DownloadPreparationError::InvalidMediaKeyLength)?;
        let file_sha256 = FileSha256::try_from(file_sha256)
            .map_err(|_| DownloadPreparationError::InvalidPlaintextHashLength)?;
        let file_enc_sha256 = FileEncSha256::try_from(file_enc_sha256)
            .map_err(|_| DownloadPreparationError::InvalidEncryptedHashLength)?;
        Ok(Self {
            direct_path: direct_path.into(),
            media_key: Some(media_key),
            file_sha256,
            file_enc_sha256: Some(file_enc_sha256),
            file_length,
            media_type,
            require_encrypted_hash: true,
        })
    }

    /// Encrypted metadata for a re-uploaded media object whose `direct_path`
    /// came from a media retry response (`Client::media_reupload`).
    ///
    /// A phone re-upload may produce different ciphertext bytes than the
    /// original upload, invalidating the message's original `file_enc_sha256`.
    /// This skips the ciphertext-hash query token and digest check while still
    /// authenticating the payload with the media-key HMAC and verifying the
    /// plaintext `file_sha256`.
    pub fn reupload(
        direct_path: impl Into<String>,
        media_key: &[u8],
        file_sha256: &[u8],
        file_length: u64,
        media_type: MediaType,
    ) -> Result<Self, DownloadPreparationError> {
        if !media_type.is_encrypted() {
            return Err(DownloadPreparationError::RequiresPlaintext);
        }
        let media_key = MediaKey::try_from(media_key)
            .map_err(|_| DownloadPreparationError::InvalidMediaKeyLength)?;
        let file_sha256 = FileSha256::try_from(file_sha256)
            .map_err(|_| DownloadPreparationError::InvalidPlaintextHashLength)?;
        Ok(Self {
            direct_path: direct_path.into(),
            media_key: Some(media_key),
            file_sha256,
            file_enc_sha256: None,
            file_length,
            media_type,
            require_encrypted_hash: false,
        })
    }

    /// Plaintext metadata with a SHA-256 digest and no cryptographic key.
    /// Ordinary image/video types can describe newsletter media; MusicArtwork
    /// requires encryption, while NewsletterMusicArtwork is plaintext.
    pub fn plaintext(
        direct_path: impl Into<String>,
        file_sha256: &[u8],
        file_length: u64,
        media_type: MediaType,
    ) -> Result<Self, DownloadPreparationError> {
        if media_type == MediaType::MusicArtwork {
            return Err(DownloadPreparationError::RequiresEncryption);
        }
        let file_sha256 = FileSha256::try_from(file_sha256)
            .map_err(|_| DownloadPreparationError::InvalidPlaintextHashLength)?;
        Ok(Self {
            direct_path: direct_path.into(),
            media_key: None,
            file_sha256,
            file_enc_sha256: None,
            file_length,
            media_type,
            require_encrypted_hash: true,
        })
    }
}

impl Downloadable for DownloadParams {
    fn direct_path(&self) -> Option<&str> {
        Some(&self.direct_path)
    }
    fn media_key(&self) -> Option<&[u8]> {
        self.media_key.as_ref().map(|key| key.as_bytes().as_slice())
    }
    fn file_enc_sha256(&self) -> Option<&[u8]> {
        self.file_enc_sha256
            .as_ref()
            .map(|hash| hash.as_bytes().as_slice())
    }
    fn file_sha256(&self) -> Option<&[u8]> {
        Some(self.file_sha256.as_bytes().as_slice())
    }
    fn file_length(&self) -> Option<u64> {
        Some(self.file_length)
    }
    fn app_info(&self) -> MediaType {
        self.media_type
    }
    fn requires_encrypted_hash(&self) -> bool {
        self.require_encrypted_hash
    }
}

/// Keep integrity metadata beside the public request, without changing the
/// fields consumers construct or match in MediaDecryption / DownloadRequest.
/// Valid hashes fit inline; malformed lengths remain intact for validation.
/// One pointer keeps retry futures from embedding the digest pair in each phase.
#[derive(Default)]
struct ExpectedMediaHashes {
    budget: Option<DownloadBudget>,
    integrity: Option<Box<MediaIntegrityHashes>>,
}

struct MediaIntegrityHashes {
    encrypted: Option<SmallVec<[u8; 32]>>,
    plaintext: Option<SmallVec<[u8; 32]>>,
}

impl ExpectedMediaHashes {
    fn from_downloadable(downloadable: &dyn Downloadable) -> Self {
        if downloadable.is_encrypted() {
            let integrity = MediaIntegrityHashes {
                encrypted: downloadable.file_enc_sha256().map(SmallVec::from_slice),
                plaintext: downloadable.file_sha256().map(SmallVec::from_slice),
            };
            let integrity = (integrity.encrypted.is_some() || integrity.plaintext.is_some())
                .then(|| Box::new(integrity));
            Self {
                budget: None,
                integrity,
            }
        } else {
            Self::default()
        }
    }

    fn encrypted(&self) -> Option<&[u8]> {
        self.integrity
            .as_ref()
            .and_then(|hashes| hashes.encrypted.as_deref())
    }

    fn plaintext(&self) -> Option<&[u8]> {
        self.integrity
            .as_ref()
            .and_then(|hashes| hashes.plaintext.as_deref())
    }
}

/// A specific cause retained across media host retries.
#[derive(thiserror::Error)]
pub enum DownloadCause {
    #[error("{0}")]
    Policy(#[from] DownloadPolicyError),
    #[error("download failed with status {}", .0.status)]
    Status(#[source] HttpStatusError),
    #[error("{0}")]
    Http(#[from] crate::http::HttpError),
    #[error("{0}")]
    Decryption(#[from] MediaDecryptionError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Preparation(#[from] DownloadPreparationError),
    #[error("{0}")]
    Profile(#[from] crate::upload::MediaProfileError),
    #[error("{0}")]
    Session(#[from] crate::request::IqError),
    #[error("Failed to download from all available media hosts")]
    NoHosts,
    #[error("the refreshed media route names no hosts after CDN rejection")]
    NoHostsAfterRefresh(#[source] BoxedErrorSource<DownloadCause>),
    #[error("{0}")]
    Cleanup(#[source] BoxedErrorSource<ClientDownloadError>),
}

impl std::fmt::Debug for DownloadCause {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Failure to retrieve or decode a sticker pack from the CDN.
#[derive(thiserror::Error)]
pub enum FetchStickerPackError {
    #[error("{0}")]
    Profile(#[from] crate::upload::MediaProfileError),
    #[error("sticker pack request failed: {0}")]
    Http(#[from] crate::http::HttpError),
    #[error("sticker pack endpoint returned status {}", .0.status)]
    Status(#[source] HttpStatusError),
    #[error("{0}")]
    Parse(#[from] wacore::sticker_pack::StickerPackError),
}

impl std::fmt::Debug for FetchStickerPackError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Why a media download failed, for callers that have no session to refresh.
///
/// [`Client`] downloads return [`ClientDownloadError`], which also represents
/// session acquisition/refresh failures. This downloader never asks for a session.
///
/// `Display` and `Debug` omit opaque cause text, which may contain signed URLs.
/// Inspect [`std::error::Error::source`] explicitly to recover the original cause.
#[derive(thiserror::Error)]
pub enum MediaDownloadError {
    /// The application byte policy cannot be satisfied. No host retry is attempted.
    #[error("{0}")]
    ResourcePolicy(#[from] DownloadPolicyError),
    /// The CDN rejected the reference itself (401/403/404/410). The direct path
    /// or its token is expired or revoked; another host cannot serve it either.
    #[error("the CDN rejected the media reference: {:?}", MediaErrorDiagnostic(.0.as_ref()))]
    ReferenceRejected(#[source] BoxedErrorSource<DownloadCause>),
    /// Every host in the route failed for a reason other than the reference:
    /// transport failure, unexpected status, or a body that failed to verify.
    #[error("every media host failed: {:?}", MediaErrorDiagnostic(.0.as_ref()))]
    HostsUnreachable(#[source] BoxedErrorSource<DownloadCause>),
    /// The local destination could not be truncated, written or rewound.
    /// This is terminal: switching CDN hosts cannot repair the sink.
    #[error("local media writer failed: {:?}", MediaErrorDiagnostic(.0.as_ref()))]
    WriterIo(#[source] BoxedErrorSource<DownloadCause>),
    /// The route named no hosts, so nothing was ever contacted.
    #[error("the media route names no hosts")]
    NoHosts,
    /// No host was contacted: the reference could not be turned into a
    /// request, or a media session was needed to obtain one. The fix is the
    /// metadata or the session, not the network.
    #[error("could not prepare the media reference: {:?}", MediaErrorDiagnostic(.0.as_ref()))]
    Preparation(#[source] BoxedErrorSource<DownloadCause>),
    /// A forced refresh after rejection yielded no hosts.
    #[error("the refreshed media route names no hosts after CDN rejection: {:?}", MediaErrorDiagnostic(.0.as_ref()))]
    NoHostsAfterRefresh(#[source] BoxedErrorSource<DownloadCause>),
    /// Cleanup failed; `failure` preserves the original classification and source
    /// chain, while `cleanup` explains why the sink may retain unverified bytes.
    #[error("{failure}; failed to clear the writer: {:?}", .cleanup.kind())]
    WriterCleanup {
        #[source]
        failure: BoxedErrorSource<MediaDownloadError>,
        cleanup: std::io::Error,
    },
}

/// Final failure of a [`Client`] download, after any applicable refresh and host
/// failover. Local sink failures stop immediately. Unlike [`MediaDownloadError`],
/// this includes the session operation needed to obtain a CDN route.
///
/// Like [`MediaDownloadError`], both diagnostic formats redact opaque causes;
/// the original errors remain accessible through the standard source chain.
#[derive(thiserror::Error)]
pub enum ClientDownloadError {
    /// The application byte policy cannot be satisfied. No host retry is attempted.
    #[error("{0}")]
    ResourcePolicy(#[from] DownloadPolicyError),
    /// The reference is still rejected after any applicable refresh. Static
    /// URLs have no refreshable route, so their first rejection is final.
    #[error("the CDN rejected the media reference: {:?}", MediaErrorDiagnostic(.0.as_ref()))]
    ReferenceRejected(#[source] BoxedErrorSource<DownloadCause>),
    /// Every host failed (transport, status, or integrity); the last cause is
    /// retained, including its HTTP status or decryption error when available.
    #[error("every media host failed: {:?}", MediaErrorDiagnostic(.0.as_ref()))]
    HostsUnreachable(#[source] BoxedErrorSource<DownloadCause>),
    /// The local destination could not be truncated, written or rewound.
    /// No further host or media-session refresh is attempted for this failure.
    #[error("local media writer failed: {:?}", MediaErrorDiagnostic(.0.as_ref()))]
    WriterIo(#[source] BoxedErrorSource<DownloadCause>),
    /// The obtained route has no hosts. No HTTP request was executed.
    #[error("the media route names no hosts")]
    NoHosts,
    /// A forced refresh after rejection yielded no hosts. The prior rejection
    /// remains the source: unlike `NoHosts`, an HTTP exchange already occurred.
    #[error("the refreshed media route names no hosts after CDN rejection: {:?}", MediaErrorDiagnostic(.0.as_ref()))]
    NoHostsAfterRefresh(#[source] BoxedErrorSource<DownloadCause>),
    /// Metadata could not be turned into a request.
    #[error("could not prepare the media reference: {:?}", MediaErrorDiagnostic(.0.as_ref()))]
    Preparation(#[source] BoxedErrorSource<DownloadCause>),
    /// Failed to obtain a session route, or refresh it after a CDN rejection.
    /// The IQ error retains rejection metadata, timeout and transport causes.
    #[error("failed to obtain media session (forced refresh: {force_refresh}): {:?}", MediaErrorDiagnostic(.source))]
    MediaSession {
        force_refresh: bool,
        #[source]
        source: crate::request::IqError,
    },
    /// Failure cleanup was attempted but failed. Follow `failure` (also the
    /// standard source chain) for the download cause, and inspect `cleanup` for
    /// the sink error. The destination must not be treated as verified media.
    #[error("{failure}; failed to clear the writer: {:?}", .cleanup.kind())]
    WriterCleanup {
        #[source]
        failure: BoxedErrorSource<ClientDownloadError>,
        cleanup: std::io::Error,
    },
}

// Opaque adapter errors may repeat signed URLs in any source or context. Keep
// those causes intact for callers, but only format typed facts in diagnostics.
pub(crate) struct MediaErrorDiagnostic<'a>(pub &'a (dyn std::error::Error + 'static));

impl std::fmt::Debug for MediaErrorDiagnostic<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::error::ErrorChainExt;
        use crate::request::IqError;
        let io_kind = ErrorChainExt::sources(self.0)
            .find_map(|e| e.downcast_ref::<std::io::Error>())
            .map(std::io::Error::kind);
        let media_validation =
            ErrorChainExt::sources(self.0).any(|e| e.is::<MediaDecryptionError>());
        let iq_kind = ErrorChainExt::sources(self.0)
            .find_map(|e| e.downcast_ref::<IqError>())
            .map(|e| match e {
                IqError::Timeout => "timeout",
                IqError::NotConnected => "not_connected",
                IqError::Socket(_) => "socket",
                IqError::EncryptSend(_) => "encrypt_send",
                IqError::ClientState(_) => "client_state",
                IqError::Disconnected(_) => "disconnected",
                IqError::ServerError { .. } => "server_rejection",
                IqError::UnexpectedResponseType { .. } => "unexpected_response_type",
                IqError::InternalChannelClosed => "channel_closed",
                IqError::Unclassified(_) => "unclassified",
                IqError::DuplicateRequestId(_) => "duplicate_request_id",
                IqError::EncodeError(_) => "encode",
                IqError::ParseError(_) => "parse",
            });
        let iq_code = self.0.server_rejection().map(|rejection| rejection.code);
        let preparation = ErrorChainExt::sources(self.0)
            .find_map(|e| e.downcast_ref::<DownloadPreparationError>());
        f.debug_struct("MediaFailure")
            .field("preparation", &preparation)
            .field("iq_kind", &iq_kind)
            .field("iq_code", &iq_code)
            .field("http_status", &self.0.http_status())
            .field("io_kind", &io_kind)
            .field("media_validation", &media_validation)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for MediaDownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ResourcePolicy(e) => f.debug_tuple("ResourcePolicy").field(e).finish(),
            Self::ReferenceRejected(e) => f
                .debug_tuple("ReferenceRejected")
                .field(&MediaErrorDiagnostic(e.as_ref()))
                .finish(),
            Self::HostsUnreachable(e) => f
                .debug_tuple("HostsUnreachable")
                .field(&MediaErrorDiagnostic(e.as_ref()))
                .finish(),
            Self::WriterIo(e) => f
                .debug_tuple("WriterIo")
                .field(&MediaErrorDiagnostic(e.as_ref()))
                .finish(),
            Self::Preparation(e) => f
                .debug_tuple("Preparation")
                .field(&MediaErrorDiagnostic(e.as_ref()))
                .finish(),
            Self::NoHostsAfterRefresh(e) => f
                .debug_tuple("NoHostsAfterRefresh")
                .field(&MediaErrorDiagnostic(e.as_ref()))
                .finish(),
            Self::NoHosts => f.write_str("NoHosts"),
            Self::WriterCleanup { failure, cleanup } => f
                .debug_struct("WriterCleanup")
                .field("failure", failure)
                .field("cleanup_kind", &cleanup.kind())
                .finish(),
        }
    }
}

impl std::fmt::Debug for ClientDownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ResourcePolicy(e) => f.debug_tuple("ResourcePolicy").field(e).finish(),
            Self::ReferenceRejected(e) => f
                .debug_tuple("ReferenceRejected")
                .field(&MediaErrorDiagnostic(e.as_ref()))
                .finish(),
            Self::HostsUnreachable(e) => f
                .debug_tuple("HostsUnreachable")
                .field(&MediaErrorDiagnostic(e.as_ref()))
                .finish(),
            Self::WriterIo(e) => f
                .debug_tuple("WriterIo")
                .field(&MediaErrorDiagnostic(e.as_ref()))
                .finish(),
            Self::NoHostsAfterRefresh(e) => f
                .debug_tuple("NoHostsAfterRefresh")
                .field(&MediaErrorDiagnostic(e.as_ref()))
                .finish(),
            Self::Preparation(e) => f
                .debug_tuple("Preparation")
                .field(&MediaErrorDiagnostic(e.as_ref()))
                .finish(),
            Self::NoHosts => f.write_str("NoHosts"),
            Self::MediaSession {
                force_refresh,
                source,
            } => f
                .debug_struct("MediaSession")
                .field("force_refresh", force_refresh)
                .field("source", &MediaErrorDiagnostic(source))
                .finish(),
            Self::WriterCleanup { failure, cleanup } => f
                .debug_struct("WriterCleanup")
                .field("failure", failure)
                .field("cleanup_kind", &cleanup.kind())
                .finish(),
        }
    }
}

impl From<DownloadRequestError> for ClientDownloadError {
    fn from(err: DownloadRequestError) -> Self {
        match err {
            DownloadRequestError::ResourcePolicy(e) => Self::ResourcePolicy(e),
            DownloadRequestError::Auth(e) | DownloadRequestError::NotFound(e) => {
                Self::ReferenceRejected(e.into())
            }
            DownloadRequestError::HostsUnreachable(e) => Self::HostsUnreachable(e.into()),
            DownloadRequestError::WriterIo(e) => Self::WriterIo(e.into()),
            DownloadRequestError::Prepare(e) => Self::Preparation(e.into()),
            DownloadRequestError::NoHosts => Self::NoHosts,
            DownloadRequestError::NoHostsAfterRefresh(e) => Self::NoHostsAfterRefresh(e.into()),
            DownloadRequestError::Session {
                force_refresh,
                source,
            } => Self::MediaSession {
                force_refresh,
                source,
            },
            DownloadRequestError::Cleanup { failure, cleanup } => Self::WriterCleanup {
                failure: BoxedErrorSource::new((*failure).into()),
                cleanup,
            },
        }
    }
}

impl From<DownloadRequestError> for MediaDownloadError {
    fn from(err: DownloadRequestError) -> Self {
        match err {
            DownloadRequestError::ResourcePolicy(e) => Self::ResourcePolicy(e),
            DownloadRequestError::Auth(e) | DownloadRequestError::NotFound(e) => {
                Self::ReferenceRejected(e.into())
            }
            DownloadRequestError::HostsUnreachable(e) => Self::HostsUnreachable(e.into()),
            DownloadRequestError::WriterIo(e) => Self::WriterIo(e.into()),
            DownloadRequestError::Prepare(e) => Self::Preparation(e.into()),
            DownloadRequestError::NoHosts => Self::NoHosts,
            DownloadRequestError::Session { source, .. } => {
                Self::Preparation(BoxedErrorSource::new(DownloadCause::Session(source)))
            }
            DownloadRequestError::NoHostsAfterRefresh(e) => Self::NoHostsAfterRefresh(e.into()),
            DownloadRequestError::Cleanup { failure, cleanup } => Self::WriterCleanup {
                failure: BoxedErrorSource::new((*failure).into()),
                cleanup,
            },
        }
    }
}

#[derive(Debug)]
enum DownloadRequestError {
    ResourcePolicy(DownloadPolicyError),
    Auth(Box<DownloadCause>),
    /// 404/410: the media reference expired or was not found.
    NotFound(Box<DownloadCause>),
    HostsUnreachable(Box<DownloadCause>),
    WriterIo(Box<DownloadCause>),
    /// The request list could not be built, so no host was ever contacted and
    /// no host ever could be: the reference itself is incomplete.
    Prepare(Box<DownloadCause>),
    /// No request was ever executed: the route carried no hosts.
    NoHosts,
    NoHostsAfterRefresh(Box<DownloadCause>),
    Session {
        force_refresh: bool,
        source: crate::request::IqError,
    },
    Cleanup {
        failure: Box<DownloadRequestError>,
        cleanup: std::io::Error,
    },
}

impl DownloadRequestError {
    fn auth(status_code: u16) -> Self {
        Self::Auth(Self::refused(status_code))
    }

    fn not_found(status_code: u16) -> Self {
        Self::NotFound(Self::refused(status_code))
    }

    /// A status with no dedicated arm here. Still carries the status: the
    /// caller decides what to do next, and the retry loop stops at once for
    /// a throttle status (429, 507) instead of asking the next host.
    fn refused_status(status_code: u16) -> Self {
        Self::HostsUnreachable(Self::refused(status_code))
    }

    /// The status becomes a typed node in the chain so
    /// [`ErrorChainExt::http_status`] can recover it instead of a consumer
    /// parsing message text.
    ///
    /// [`ErrorChainExt::http_status`]: crate::error::ErrorChainExt::http_status
    fn refused(status_code: u16) -> Box<DownloadCause> {
        Box::new(DownloadCause::Status(HttpStatusError {
            status: status_code,
        }))
    }

    /// For failures with no HTTP status at all — a socket that never connected,
    /// a body that would not decrypt. `http_status()` reports `None` for these,
    /// which is how a caller tells our bug from the CDN's.
    fn hosts_unreachable(err: impl Into<DownloadCause>) -> Self {
        Self::HostsUnreachable(Box::new(err.into()))
    }

    fn prepare(err: impl Into<DownloadCause>) -> Self {
        Self::Prepare(Box::new(err.into()))
    }

    fn writer_io(error: std::io::Error) -> Self {
        Self::WriterIo(Box::new(DownloadCause::Io(error)))
    }

    fn streamed(error: MediaDecryptionError) -> Self {
        match error {
            MediaDecryptionError::Io(error) => Self::streamed_io(error),
            error => Self::hosts_unreachable(error),
        }
    }

    fn streamed_io(error: std::io::Error) -> Self {
        use crate::error::ErrorChainExt;

        if let Some(policy) = error.sources().find_map(|cause| {
            cause
                .downcast_ref::<memory::MemoryPolicyCause>()
                .or_else(|| {
                    cause
                        .downcast_ref::<std::io::Error>()?
                        .get_ref()?
                        .downcast_ref::<memory::MemoryPolicyCause>()
                })
        }) {
            return Self::ResourcePolicy(policy.0);
        }
        let tagged = error
            .get_ref()
            .is_some_and(|cause| cause.is::<WriterIoCause>());
        if !tagged {
            if let Some(policy) = error.sources().find_map(|e| {
                e.downcast_ref::<BudgetPolicyCause>().or_else(|| {
                    e.downcast_ref::<std::io::Error>()?
                        .get_ref()?
                        .downcast_ref::<BudgetPolicyCause>()
                })
            }) {
                return Self::ResourcePolicy(policy.0);
            }
            return Self::hosts_unreachable(error);
        }
        // Strip the private origin tag: direct downcasts must expose the same
        // original OS code and message as buffered writer failures.
        let kind = error.kind();
        match error
            .into_inner()
            .map(|inner| inner.downcast::<WriterIoCause>())
        {
            Some(Ok(cause)) => Self::writer_io(cause.0),
            // Defensive fallbacks retain available causes without a
            // panic; the immutable tag check above excludes them.
            Some(Err(cause)) => Self::writer_io(std::io::Error::new(kind, cause)),
            None => Self::writer_io(kind.into()),
        }
    }

    fn is_auth(&self) -> bool {
        matches!(self, Self::Auth(_))
    }

    fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_))
    }

    /// Throttle statuses arrive as `HostsUnreachable` from `validate_download_status`,
    /// the only constructor that wraps a status without a dedicated arm.
    /// They are terminal for the retry loops: the next host would only
    /// repeat the same refusal.
    fn is_throttle(&self) -> bool {
        matches!(self, Self::HostsUnreachable(err)
            if crate::error::ErrorChainExt::http_status(err.as_ref())
                .is_some_and(is_media_throttle_status))
    }

    /// A download's signed reference can expire independently of upload auth.
    /// WA Web treats 403/404/410 as terminal download errors; refreshing hosts
    /// cannot re-sign that reference. Retain our bounded 401 recovery only.
    fn should_refresh_route(&self) -> bool {
        matches!(self, Self::Auth(error) if crate::error::ErrorChainExt::http_status(error.as_ref())
            == Some(HTTP_STATUS_UNAUTHORIZED))
    }

    fn no_hosts(previous_rejection: Option<Box<DownloadCause>>) -> Self {
        match previous_rejection {
            Some(cause) => Self::NoHostsAfterRefresh(cause),
            None => Self::NoHosts,
        }
    }

    fn into_cause(self) -> Box<DownloadCause> {
        match self {
            Self::ResourcePolicy(e) => Box::new(DownloadCause::Policy(e)),
            Self::Auth(err)
            | Self::NotFound(err)
            | Self::HostsUnreachable(err)
            | Self::WriterIo(err)
            | Self::Prepare(err) => err,
            Self::NoHosts => Box::new(DownloadCause::NoHosts),
            Self::Session { source, .. } => Box::new(DownloadCause::Session(source)),
            Self::NoHostsAfterRefresh(e) => Box::new(DownloadCause::NoHostsAfterRefresh(e.into())),
            Self::Cleanup { failure, cleanup } => Box::new(DownloadCause::Cleanup(
                BoxedErrorSource::new(ClientDownloadError::WriterCleanup {
                    failure: BoxedErrorSource::new((*failure).into()),
                    cleanup,
                }),
            )),
        }
    }
}

fn validate_download_status(status_code: u16) -> Result<(), DownloadRequestError> {
    if status_code < HTTP_STATUS_REDIRECTION_START {
        return Ok(());
    }

    let error = if is_media_auth_error(status_code) {
        DownloadRequestError::auth(status_code)
    } else if matches!(status_code, HTTP_STATUS_NOT_FOUND | HTTP_STATUS_GONE) {
        DownloadRequestError::not_found(status_code)
    } else {
        DownloadRequestError::refused_status(status_code)
    };
    Err(error)
}

#[cfg(test)]
fn decrypt_or_validate_buffered_body(
    body: &mut Vec<u8>,
    decryption: &MediaDecryption,
    hashes: &ExpectedMediaHashes,
) -> Result<(), DownloadRequestError> {
    decrypt_or_validate_buffered_body_with_provider(None, body, decryption, hashes)
}

fn decrypt_or_validate_buffered_body_with_provider(
    provider: Option<&dyn wacore::libsignal::crypto::SymmetricCryptoProvider>,
    body: &mut Vec<u8>,
    decryption: &MediaDecryption,
    hashes: &ExpectedMediaHashes,
) -> Result<(), DownloadRequestError> {
    match decryption {
        MediaDecryption::Encrypted {
            media_key,
            media_type,
        } => if let Some(provider) = provider {
            DownloadUtils::verify_and_decrypt_in_place_with_hashes_and_provider(
                provider,
                body,
                media_key,
                *media_type,
                hashes.encrypted(),
                hashes.plaintext(),
            )
        } else {
            DownloadUtils::verify_and_decrypt_in_place_with_hashes(
                body,
                media_key,
                *media_type,
                hashes.encrypted(),
                hashes.plaintext(),
            )
        }
        .map_err(DownloadRequestError::hosts_unreachable),
        MediaDecryption::Plaintext { file_sha256 } => {
            DownloadUtils::validate_plaintext_sha256(body, file_sha256)
                .map_err(DownloadRequestError::hosts_unreachable)
        }
    }
}

/// Auth-refresh + host-failover retry loop that returns the decrypted bytes.
/// Unlike [`download_to_writer_with_retry`] each attempt gets a FRESH buffer
/// (the executor allocates its own), so a failed host that wrote a longer body
/// (e.g. a CDN error page that decrypts to more bytes before its MAC fails)
/// can't leave a stale tail behind a shorter successful retry.
///
/// `max_refresh_attempts` is 0 for a caller with no media conn to refresh: the
/// URLs it would re-derive are the ones that just failed.
async fn download_media_with_retry<
    PrepareRequests,
    PrepareRequestsFut,
    InvalidateMediaConn,
    InvalidateMediaConnFut,
    ExecuteRequest,
    ExecuteRequestFut,
>(
    max_refresh_attempts: usize,
    mut prepare_requests: PrepareRequests,
    mut invalidate_media_conn: InvalidateMediaConn,
    mut execute_request: ExecuteRequest,
) -> Result<Vec<u8>, DownloadRequestError>
where
    PrepareRequests: FnMut(bool) -> PrepareRequestsFut,
    PrepareRequestsFut:
        Future<Output = Result<Vec<wacore::download::DownloadRequest>, DownloadRequestError>>,
    InvalidateMediaConn: FnMut() -> InvalidateMediaConnFut,
    InvalidateMediaConnFut: Future<Output = ()>,
    ExecuteRequest: FnMut(wacore::download::DownloadRequest) -> ExecuteRequestFut,
    ExecuteRequestFut: Future<Output = Result<Vec<u8>, DownloadRequestError>>,
{
    let mut force_refresh = false;
    let mut last_err: Option<Box<DownloadCause>> = None;
    let mut last_rejection = None;

    for attempt in 0..=max_refresh_attempts {
        let requests = prepare_requests(force_refresh).await?;
        if requests.is_empty() {
            return Err(DownloadRequestError::no_hosts(last_rejection));
        }
        let mut retry_with_fresh_route = false;

        for request in requests {
            match execute_request(request.clone()).await {
                Ok(data) => return Ok(data),
                Err(
                    err @ (DownloadRequestError::WriterIo(_)
                    | DownloadRequestError::ResourcePolicy(_)),
                ) => return Err(err),
                Err(err) if err.should_refresh_route() && attempt < max_refresh_attempts => {
                    // An empty refreshed route is not the same as never making
                    // a request: retain the rejection that triggered this refresh.
                    last_rejection = Some(err.into_cause());
                    invalidate_media_conn().await;
                    force_refresh = true;
                    retry_with_fresh_route = true;
                    break;
                }
                Err(err) if err.is_auth() || err.is_not_found() || err.is_throttle() => {
                    return Err(err);
                }
                Err(err) => {
                    let err = err.into_cause();
                    // Transport error text can include the signed URL too.
                    // Preserve the cause for callers without printing it here.
                    log_download_retry(&request, &err);
                    last_err = Some(err);
                }
            }
        }

        if !retry_with_fresh_route {
            break;
        }
    }

    match last_err {
        Some(err) => Err(DownloadRequestError::HostsUnreachable(err)),
        None => Err(DownloadRequestError::NoHosts),
    }
}

// Keep the storage choice out of the download future. The idle sync worker
// retains the history download future inline through process_sync_task.
trait StoreBufferedBody<W> {
    const ASYNC_SINK: bool = false;

    fn store(
        writer: &mut W,
        body: Vec<u8>,
        wire_len: usize,
        budget: &DownloadBudget,
    ) -> Result<(), DownloadRequestError>;
}

struct WriteBufferedBody;

impl<W: DownloadWriter> StoreBufferedBody<W> for WriteBufferedBody {
    fn store(
        writer: &mut W,
        body: Vec<u8>,
        _: usize,
        budget: &DownloadBudget,
    ) -> Result<(), DownloadRequestError> {
        use std::io::Write;

        budget
            .writer(WriterIoOrigin(writer))
            .write_all(&body)
            .map_err(DownloadRequestError::streamed_io)
    }
}

struct AdoptBufferedBody;

impl StoreBufferedBody<MemoryWriter> for AdoptBufferedBody {
    const ASYNC_SINK: bool = true;

    fn store(
        writer: &mut MemoryWriter,
        body: Vec<u8>,
        wire_len: usize,
        budget: &DownloadBudget,
    ) -> Result<(), DownloadRequestError> {
        budget
            .check_cancelled()
            .map_err(DownloadRequestError::ResourcePolicy)?;
        writer
            .adopt_buffered_body(body, wire_len)
            .map_err(DownloadRequestError::ResourcePolicy)
    }
}

enum WriterAttempt<W, T> {
    Verified(T),
    Failed(W, DownloadRequestError),
}

impl<W> From<(W, Result<(), DownloadRequestError>)> for WriterAttempt<W, W> {
    fn from((writer, result): (W, Result<(), DownloadRequestError>)) -> Self {
        match result {
            Ok(()) => Self::Verified(writer),
            Err(error) => Self::Failed(writer, error),
        }
    }
}

impl<W> WriterAttempt<W, W> {
    fn into_parts(self) -> (W, Result<(), DownloadRequestError>) {
        match self {
            Self::Verified(writer) => (writer, Ok(())),
            Self::Failed(writer, error) => (writer, Err(error)),
        }
    }
}

async fn download_to_writer_with_retry<
    W,
    T,
    Attempt,
    PrepareRequests,
    PrepareRequestsFut,
    InvalidateMediaConn,
    InvalidateMediaConnFut,
    ExecuteRequest,
    ExecuteRequestFut,
>(
    max_refresh_attempts: usize,
    runtime: &Arc<dyn Runtime>,
    mut writer: W,
    mut prepare_requests: PrepareRequests,
    mut invalidate_media_conn: InvalidateMediaConn,
    mut execute_request: ExecuteRequest,
) -> Result<T, DownloadRequestError>
where
    W: DownloadWriter + MaybeSend + 'static,
    PrepareRequests: FnMut(bool) -> PrepareRequestsFut,
    PrepareRequestsFut:
        Future<Output = Result<Vec<wacore::download::DownloadRequest>, DownloadRequestError>>,
    InvalidateMediaConn: FnMut() -> InvalidateMediaConnFut,
    InvalidateMediaConnFut: Future<Output = ()>,
    ExecuteRequest: FnMut(wacore::download::DownloadRequest, W) -> ExecuteRequestFut,
    ExecuteRequestFut: Future<Output = Result<Attempt, Box<DownloadCause>>>,
    Attempt: Into<WriterAttempt<W, T>>,
{
    let mut force_refresh = false;
    let mut last_err: Option<Box<DownloadCause>> = None;
    let mut last_rejection = None;

    for attempt in 0..=max_refresh_attempts {
        let requests = match prepare_requests(force_refresh).await {
            Ok(requests) => requests,
            Err(err) => {
                return Err(discard_failed_write(runtime, writer, err).await);
            }
        };
        if requests.is_empty() {
            let failure = DownloadRequestError::no_hosts(last_rejection);
            return Err(discard_failed_write(runtime, writer, failure).await);
        }
        let mut retry_with_fresh_route = false;

        for request in requests {
            let (next_writer, error) = match execute_request(request.clone(), writer).await {
                Ok(outcome) => match outcome.into() {
                    WriterAttempt::Verified(output) => return Ok(output),
                    WriterAttempt::Failed(writer, error) => (writer, error),
                },
                // The writer went into the failed executor and did not come back,
                // so there is nothing left here to clean up.
                Err(err) => return Err(DownloadRequestError::HostsUnreachable(err)),
            };
            writer = next_writer;

            match error {
                err @ (DownloadRequestError::WriterIo(_)
                | DownloadRequestError::ResourcePolicy(_)) => {
                    return Err(discard_failed_write(runtime, writer, err).await);
                }
                err if err.should_refresh_route() && attempt < max_refresh_attempts => {
                    last_rejection = Some(err.into_cause());
                    invalidate_media_conn().await;
                    force_refresh = true;
                    retry_with_fresh_route = true;
                    break;
                }
                err if err.is_auth() || err.is_not_found() || err.is_throttle() => {
                    return Err(discard_failed_write(runtime, writer, err).await);
                }
                err => {
                    let err = err.into_cause();
                    log_download_retry(&request, &err);
                    last_err = Some(err);
                }
            }
        }

        if !retry_with_fresh_route {
            break;
        }
    }

    let failure = match last_err {
        Some(err) => DownloadRequestError::HostsUnreachable(err),
        None => DownloadRequestError::NoHosts,
    };
    Err(discard_failed_write(runtime, writer, failure).await)
}

/// Fetch one prepared request into memory, decrypting as it goes when the HTTP
/// client can stream and reusing the buffered response allocation when it can't.
async fn execute_request_into_memory(
    http_client: &AnyHttpClient,
    runtime: &Arc<dyn Runtime>,
    request: &wacore::download::DownloadRequest,
    hashes: ExpectedMediaHashes,
    capacity: usize,
) -> Result<Vec<u8>, DownloadRequestError> {
    let mut hashes = hashes;
    let cancellation = hashes
        .budget
        .is_none()
        .then(|| DownloadBudget::cancellable(DownloadLimits::default()));
    let _cancel = CancelDownloadOnDrop(cancellation.clone());
    if let Some(budget) = cancellation {
        hashes.budget = Some(budget);
    }
    if http_client.supports_async_streaming()
        && matches!(request.decryption, MediaDecryption::Encrypted { .. })
    {
        let writer = MemoryWriter::new(capacity, None);
        return match streaming_download_and_decrypt_mapped::<_, _, _, AdoptBufferedBody>(
            http_client,
            runtime,
            request,
            hashes,
            writer,
            |writer| writer.into_parts().0,
        )
        .await
        {
            Ok(WriterAttempt::Verified(data)) => Ok(data),
            Ok(WriterAttempt::Failed(_, error)) => Err(error),
            Err(error) => Err(DownloadRequestError::HostsUnreachable(error)),
        };
    }
    if http_client.supports_streaming() {
        let writer = MemoryWriter::new(capacity, None);
        match streaming_download_and_decrypt(http_client, runtime, request, hashes, writer).await {
            Ok((writer, Ok(()))) => Ok(writer.into_parts().0),
            Ok((_, Err(e))) => Err(e),
            Err(e) => Err(DownloadRequestError::HostsUnreachable(e)),
        }
    } else if hashes
        .budget
        .as_ref()
        .is_some_and(DownloadBudget::is_bounded)
    {
        Err(DownloadRequestError::ResourcePolicy(
            DownloadPolicyError::StreamingRequired,
        ))
    } else {
        buffered_download_to_vec(http_client, runtime, request, hashes).await
    }
}

/// Speculative capacity for one download attempt, from the declared plaintext
/// length.
fn download_capacity(downloadable: &dyn Downloadable) -> usize {
    downloadable
        .file_length()
        .unwrap_or(0)
        .min(DOWNLOAD_PREALLOC_CAP) as usize
}

struct CancelDownloadOnDrop(Option<DownloadBudget>);

impl CancelDownloadOnDrop {
    fn for_memory(
        http: &AnyHttpClient,
        downloadable: &dyn Downloadable,
        limits: DownloadLimits,
    ) -> Result<Self, DownloadPolicyError> {
        if !limits.is_bounded() {
            return Ok(Self(None));
        }
        if !http.supports_streaming()
            && !(downloadable.is_encrypted() && http.supports_async_streaming())
        {
            return Err(DownloadPolicyError::StreamingRequired);
        }
        Ok(Self(Some(DownloadBudget::new(limits))))
    }

    fn for_attempt(&self, downloadable: &dyn Downloadable) -> ExpectedMediaHashes {
        ExpectedMediaHashes {
            budget: self.0.clone(),
            ..ExpectedMediaHashes::from_downloadable(downloadable)
        }
    }
}

impl Drop for CancelDownloadOnDrop {
    fn drop(&mut self) {
        if let Some(budget) = &self.0 {
            budget.cancel();
        }
    }
}

/// Downloads media from the CDN with no connected [`Client`] behind it.
///
/// Everything a download needs beyond the CDN hosts already lives in the
/// [`Downloadable`] itself, and the hosts are injected here rather than fetched,
/// so persisted references stay usable after the session is gone. A live client
/// keeps asking the server for its hosts; this is the path for callers that have
/// no session to ask with.
pub struct MediaDownloader {
    http_client: AnyHttpClient,
    runtime: Arc<dyn Runtime>,
    route: MediaRoute,
}

/// The refresh budget for a caller with no media conn behind it. Its
/// counterpart is [`MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS`], which the `Client`
/// paths pass.
const NO_MEDIA_CONN_REFRESH: usize = 0;

fn client_refresh_budget(downloadable: &dyn Downloadable) -> usize {
    // Rebuilding a static URL cannot change it; refreshing a session would be
    // wasted work and can mask the CDN rejection with a disconnected-IQ error.
    if downloadable.static_url().is_some() {
        NO_MEDIA_CONN_REFRESH
    } else {
        MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS
    }
}

impl MediaDownloader {
    /// Erase a consumer-supplied client into the closed dispatch. Prefer
    /// [`Self::new_typed`] when the caller already holds an
    /// [`AnyHttpClient`], for example cloned from
    /// [`Client::typed_http_client`](crate::Client::typed_http_client).
    pub fn new(
        http_client: Arc<dyn HttpClient>,
        runtime: Arc<dyn Runtime>,
        route: MediaRoute,
    ) -> Self {
        Self::new_typed(AnyHttpClient::erased(http_client), runtime, route)
    }

    /// [`Self::new`] over [`MediaRoute::default_hosts`].
    pub fn with_default_hosts(http_client: Arc<dyn HttpClient>, runtime: Arc<dyn Runtime>) -> Self {
        Self::new(http_client, runtime, MediaRoute::default_hosts())
    }

    /// [`Self::new_typed`] over [`MediaRoute::default_hosts`].
    pub fn with_default_hosts_typed(http_client: AnyHttpClient, runtime: Arc<dyn Runtime>) -> Self {
        Self::new_typed(http_client, runtime, MediaRoute::default_hosts())
    }

    /// Build over an already-closed-dispatch client, preserving its arm.
    pub fn new_typed(
        http_client: AnyHttpClient,
        runtime: Arc<dyn Runtime>,
        route: MediaRoute,
    ) -> Self {
        Self {
            http_client,
            runtime,
            route,
        }
    }

    /// Apply an explicit mobile profile for session-independent CDN downloads.
    pub fn with_mobile_http_profile(
        mut self,
        profile: wacore::download::MobileMediaHttpProfile,
    ) -> Self {
        self.http_client = self.http_client.clone().profiled(profile);
        self
    }

    pub fn route(&self) -> &MediaRoute {
        &self.route
    }

    /// Mirrors [`Client::download`], minus the media-conn refresh: there is no
    /// session to refresh hosts from, so a rejected reference is terminal.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.media.download_via_route",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub async fn download(
        &self,
        downloadable: &dyn Downloadable,
        limits: DownloadLimits,
    ) -> Result<Vec<u8>, MediaDownloadError> {
        let download = &CancelDownloadOnDrop::for_memory(&self.http_client, downloadable, limits)?;

        let capacity = limits.plaintext_capacity(download_capacity(downloadable) as u64) as usize;
        download_media_with_retry(
            NO_MEDIA_CONN_REFRESH,
            |_force| async {
                DownloadUtils::prepare_download_requests(downloadable, &self.route)
                    .map_err(DownloadRequestError::prepare)
            },
            || async {},
            |request| async move {
                execute_request_into_memory(
                    &self.http_client,
                    &self.runtime,
                    &request,
                    download.for_attempt(downloadable),
                    capacity,
                )
                .await
            },
        )
        .await
        .map_err(MediaDownloadError::from)
    }

    /// Mirrors [`Client::download_to_writer`], including authenticated success
    /// and best-effort failure cleanup. A failed cleanup is reported separately.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.media.download_via_route_to_writer",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    ///
    /// Writers must be `Send` on native targets, where processing runs on the
    /// blocking pool. On wasm32, local writers are processed inline.
    pub async fn download_to_writer<W: DownloadWriter + MaybeSend + 'static>(
        &self,
        downloadable: &dyn Downloadable,
        writer: W,
        limits: DownloadLimits,
    ) -> Result<W, MediaDownloadError> {
        if limits.is_bounded() && !self.http_client.supports_streaming() {
            return Err(discard_failed_write(
                &self.runtime,
                writer,
                DownloadRequestError::ResourcePolicy(DownloadPolicyError::StreamingRequired),
            )
            .await
            .into());
        }
        let download = &CancelDownloadOnDrop(Some(DownloadBudget::cancellable(limits)));

        download_to_writer_with_retry(
            NO_MEDIA_CONN_REFRESH,
            &self.runtime,
            writer,
            |_force| async {
                DownloadUtils::prepare_download_requests(downloadable, &self.route)
                    .map_err(DownloadRequestError::prepare)
            },
            || async {},
            |request, writer| async move {
                streaming_download_and_decrypt(
                    &self.http_client,
                    &self.runtime,
                    &request,
                    download.for_attempt(downloadable),
                    writer,
                )
                .await
            },
        )
        .await
        .map_err(MediaDownloadError::from)
    }
}

impl Client {
    /// Downloads and decrypts media from WhatsApp's CDN into memory.
    ///
    /// The canonical buffered entry for both message types and [`DownloadParams`].
    /// Pass `Default::default()` for the default transfer behavior, or
    /// [`DownloadLimits::new`] for application byte budgets on this download.
    /// Returns a [`ClientDownloadError`] only after applicable refresh/failover;
    /// static URLs need no session and cannot benefit from refreshing one.
    ///
    /// Only needed when you need the plaintext bytes (processing, transcoding,
    /// re-upload). To forward existing media unchanged, reuse the original
    /// message's CDN fields directly, no round-trip required.
    pub async fn download(
        &self,
        downloadable: &dyn Downloadable,
        limits: DownloadLimits,
    ) -> Result<Vec<u8>, ClientDownloadError> {
        self.download_with_runtime(downloadable, limits, &self.runtime)
            .await
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.media.download", level = "debug", skip_all, err(Debug))
    )]
    pub(crate) async fn download_with_runtime(
        &self,
        downloadable: &dyn Downloadable,
        limits: DownloadLimits,
        runtime: &Arc<dyn Runtime>,
    ) -> Result<Vec<u8>, ClientDownloadError> {
        let media_http = self.media_http_client().map_err(|error| {
            ClientDownloadError::Preparation(BoxedErrorSource::new(error.into()))
        })?;
        let media_http = &media_http;
        let download = &CancelDownloadOnDrop::for_memory(&self.http_client, downloadable, limits)?;

        // Each attempt owns a fresh buffer, so failed hosts cannot leave a stale
        // tail behind a shorter retry. Streaming clients decrypt directly into a
        // pre-sized output. Buffered clients already paid for a complete response
        // Vec, so authenticate and decrypt that allocation in place instead of
        // keeping a second file-sized output alive beside it.
        let capacity = limits.plaintext_capacity(download_capacity(downloadable) as u64) as usize;
        download_media_with_retry(
            client_refresh_budget(downloadable),
            |force| self.prepare_requests(downloadable, force),
            || async { self.invalidate_media_conn().await },
            |request| async move {
                execute_request_into_memory(
                    media_http,
                    runtime,
                    &request,
                    download.for_attempt(downloadable),
                    capacity,
                )
                .await
            },
        )
        .await
        .map_err(ClientDownloadError::from)
    }

    /// Fetch a first-party sticker pack's metadata and sticker list from the CDN.
    ///
    /// Each returned [`wacore::sticker_pack::StickerPackItem`] is [`Downloadable`],
    /// so individual stickers can be fetched with [`Self::download`]. The locale
    /// only affects localized pack names; `"en"` mirrors whatsmeow's default.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.media.fetch_sticker_pack", level = "debug", skip_all,)
    )]
    pub async fn fetch_sticker_pack(
        &self,
        pack_id: &str,
        locale: &str,
    ) -> Result<wacore::sticker_pack::StickerPack, FetchStickerPackError> {
        async {
            let url = wacore::sticker_pack::sticker_pack_data_url(pack_id, locale);
            let response = self
                .media_http_client()?
                .execute(crate::http::HttpRequest::get(&url))
                .await?;
            if response.status_code != HTTP_STATUS_OK {
                let status = response.status_code;
                return Err(FetchStickerPackError::Status(HttpStatusError { status }));
            }
            Ok(wacore::sticker_pack::parse_sticker_pack_response(
                &response.body,
            )?)
        }
        .await
        .inspect_err(|_error| {
            #[cfg(feature = "tracing")]
            tracing::error!(
                error = ?MediaErrorDiagnostic(_error),
                "sticker pack fetch failed"
            );
        })
    }

    async fn prepare_requests(
        &self,
        downloadable: &dyn Downloadable,
        force_refresh: bool,
    ) -> Result<Vec<wacore::download::DownloadRequest>, DownloadRequestError> {
        DownloadUtils::validate_download_metadata(downloadable)
            .map_err(DownloadRequestError::prepare)?;
        // A static URL is fetched verbatim, so the media-conn IQ would be a round
        // trip whose answer is discarded before a byte of it is read.
        let session_error = |source| DownloadRequestError::Session {
            force_refresh,
            source,
        };
        if downloadable.static_url().is_some() {
            return DownloadUtils::prepare_download_requests_with_hosts(
                downloadable,
                &self.additional_static_media_hosts,
            )
            .map_err(DownloadRequestError::prepare);
        }
        let route = if !force_refresh
            && let Some(route) = self.cached_download_route().await.map_err(session_error)?
        {
            route
        } else {
            // Only a miss/forced retry allocates the larger refresh future.
            MediaRoute::from(
                &Box::pin(self.refresh_media_conn(force_refresh))
                    .await
                    .map_err(session_error)?,
            )
        };
        DownloadUtils::prepare_download_requests(downloadable, &route)
            .map_err(DownloadRequestError::prepare)
    }

    /// Downloads authenticated media into a truncatable writer. The canonical
    /// writer entry for both message types and [`DownloadParams`]. Pass parameters
    /// directly as `client.download_to_writer(&params, writer, limits).await`.
    /// The [`DownloadLimits`] contract also applies to writer downloads.
    ///
    /// With a streaming HTTP adapter, download, decryption and writes happen in
    /// a single blocking task. Without streaming, the HTTP response is buffered
    /// before in-place decryption and writing. Success rewinds to position 0.
    ///
    /// On success the writer holds exactly the decrypted media and nothing else.
    /// Every attempt starts by emptying it, so neither content the caller left
    /// behind nor a host that streamed out plaintext before failing its MAC can
    /// survive into the result. Providing that is what [`DownloadWriter`] is for,
    /// and why this does not take a plain `Write + Seek`.
    ///
    /// On failure the writer is emptied too, on a best-effort basis: a sink that
    /// refuses to empty produces [`ClientDownloadError::WriterCleanup`], retaining
    /// both errors. Cancellation or an executor panic cannot guarantee cleanup
    /// or a returned error. A separately retained handle may then expose
    /// unverified bytes; do not publish/read the sink before successful completion.
    ///
    /// Streaming uses bounded read/crypto state (~40KB, excluding the sink).
    /// A non-streaming adapter necessarily buffers the full response.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.media.download_to_writer",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    ///
    /// Writers must be `Send` on native targets, where processing runs on the
    /// blocking pool. On wasm32, local writers are processed inline.
    pub async fn download_to_writer<W: DownloadWriter + MaybeSend + 'static>(
        &self,
        downloadable: &dyn Downloadable,
        writer: W,
        limits: DownloadLimits,
    ) -> Result<W, ClientDownloadError> {
        if limits.is_bounded() && !self.http_client.supports_streaming() {
            return Err(discard_failed_write(
                &self.runtime,
                writer,
                DownloadRequestError::ResourcePolicy(DownloadPolicyError::StreamingRequired),
            )
            .await
            .into());
        }
        self.download_to_writer_with_budget::<W, WriteBufferedBody>(
            downloadable,
            writer,
            DownloadBudget::cancellable(limits),
        )
        .await
    }

    pub(crate) fn prepare_memory_download(
        &self,
        downloadable: &dyn Downloadable,
        memory: memory::MemoryBudget,
    ) -> Result<MemoryWriter, ClientDownloadError> {
        Ok(MemoryWriter::bounded(
            downloadable.file_length().unwrap_or(0),
            memory,
        )?)
    }

    pub(crate) async fn download_prepared_memory(
        &self,
        downloadable: &dyn Downloadable,
        mut writer: MemoryWriter,
    ) -> Result<bytes::Bytes, ClientDownloadError> {
        if self.http_client.supports_streaming() {
            writer.preallocate_large()?;
        }
        self.download_to_writer_with_budget::<_, AdoptBufferedBody>(
            downloadable,
            writer,
            DownloadBudget::cancellable(DownloadLimits::default()),
        )
        .await
        // Publish the shared owner on the caller, after the blocking download
        // has completed. The writer still carries its allocation reservation.
        .map(MemoryWriter::into_bytes)
    }

    async fn download_to_writer_with_budget<W, StoreBody>(
        &self,
        downloadable: &dyn Downloadable,
        writer: W,
        budget: DownloadBudget,
    ) -> Result<W, ClientDownloadError>
    where
        W: DownloadWriter + MaybeSend + 'static,
        StoreBody: StoreBufferedBody<W>,
    {
        let media_http = match self.media_http_client() {
            Ok(http) => http,
            Err(error) => {
                return Err(discard_failed_write(
                    &self.runtime,
                    writer,
                    DownloadRequestError::Prepare(Box::new(error.into())),
                )
                .await
                .into());
            }
        };
        let media_http = &media_http;
        let download = &CancelDownloadOnDrop(Some(budget));

        download_to_writer_with_retry(
            client_refresh_budget(downloadable),
            &self.runtime,
            writer,
            |force| self.prepare_requests(downloadable, force),
            || async { self.invalidate_media_conn().await },
            |request, writer| async move {
                streaming_download_and_decrypt_mapped::<_, _, _, StoreBody>(
                    media_http,
                    &self.runtime,
                    &request,
                    download.for_attempt(downloadable),
                    writer,
                    std::convert::identity,
                )
                .await
            },
        )
        .await
        .map_err(ClientDownloadError::from)
    }
}

// Crypto helpers use one I/O error variant for both reader and writer failures. Mark
// only the sink boundary so a network read error (even the same ErrorKind) is
// never mistaken for a local destination failure. The original I/O error is
// retained as a source; bytes are forwarded without buffering or copying.
#[derive(Debug, thiserror::Error)]
#[error("writer I/O failed: {0}")]
struct WriterIoCause(#[source] std::io::Error);

struct WriterIoOrigin<'a, W>(&'a mut W);

fn tag_writer_io(error: std::io::Error) -> std::io::Error {
    std::io::Error::new(error.kind(), WriterIoCause(error))
}

impl<W: std::io::Write> std::io::Write for WriterIoOrigin<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self.0.write(bytes) {
            Ok(0) if !bytes.is_empty() => Err(tag_writer_io(std::io::ErrorKind::WriteZero.into())),
            result => result.map_err(tag_writer_io),
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.0.write_all(bytes).map_err(tag_writer_io)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush().map_err(tag_writer_io)
    }
}

/// Empty a writer and rewind it, so whatever is written next is all it holds.
///
/// Emptying rather than only rewinding is what makes the length of a finished
/// attempt knowable. It also keeps the guarantee independent of how the sink
/// treats position: a [`std::fs::File`] opened for appending ignores seeks and
/// writes at the end, so only a sink whose end has been brought back to zero
/// puts an append-mode write where the media belongs.
fn clear_writer<W: DownloadWriter>(writer: &mut W) -> std::io::Result<()> {
    writer.truncate(0)?;
    writer.rewind()?;
    Ok(())
}

/// Rewind a verified attempt for the caller to read back.
///
/// No truncation here: the attempt began on a sink [`clear_writer`] had emptied,
/// so the bytes it wrote are the only bytes present. That is what lets a host
/// which streamed out plaintext before failing its MAC be replaced by a shorter
/// one without leaving a tail behind the media.
fn finish_verified_write<W: DownloadWriter>(writer: &mut W) -> Result<(), DownloadRequestError> {
    writer.rewind().map_err(DownloadRequestError::writer_io)
}

/// Empty a writer whose download is not coming back.
///
/// Runs on the blocking pool because it can reach a filesystem — or a
/// third-party [`DownloadWriter`] — and this is the async retry future, which
/// shares its runtime with the read loop.
///
/// Retain both failures if cleanup itself is rejected by the sink. The original
/// classification remains available instead of being overwritten by an I/O error.
async fn discard_failed_write<W: DownloadWriter + MaybeSend + 'static>(
    runtime: &Arc<dyn Runtime>,
    mut writer: W,
    failure: DownloadRequestError,
) -> DownloadRequestError {
    match wacore::runtime::blocking(&**runtime, move || clear_writer(&mut writer)).await {
        Ok(()) => failure,
        Err(cleanup) => DownloadRequestError::Cleanup {
            failure: Box::new(failure),
            cleanup,
        },
    }
}

/// Download + decrypt to a writer. Uses streaming when available,
/// falls back to buffered otherwise. Returns writer for retry.
async fn streaming_download_and_decrypt<W: DownloadWriter + MaybeSend + 'static>(
    http_client: &AnyHttpClient,
    runtime: &Arc<dyn Runtime>,
    request: &wacore::download::DownloadRequest,
    hashes: ExpectedMediaHashes,
    writer: W,
) -> Result<(W, Result<(), DownloadRequestError>), Box<DownloadCause>> {
    streaming_download_and_decrypt_mapped::<_, _, _, WriteBufferedBody>(
        http_client,
        runtime,
        request,
        hashes,
        writer,
        std::convert::identity,
    )
    .await
    .map(WriterAttempt::into_parts)
}

async fn streaming_download_and_decrypt_mapped<W, T, Finish, StoreBody>(
    http_client: &AnyHttpClient,
    runtime: &Arc<dyn Runtime>,
    request: &wacore::download::DownloadRequest,
    hashes: ExpectedMediaHashes,
    writer: W,
    finish: Finish,
) -> Result<WriterAttempt<W, T>, Box<DownloadCause>>
where
    W: DownloadWriter + MaybeSend + 'static,
    T: MaybeSend + 'static,
    Finish: FnOnce(W) -> T + MaybeSend + 'static,
    StoreBody: StoreBufferedBody<W>,
{
    let async_capable = StoreBody::ASYNC_SINK
        && http_client.supports_async_streaming()
        && matches!(request.decryption, MediaDecryption::Encrypted { .. });
    let sync_capable = http_client.supports_streaming();
    let admission = match (async_capable || sync_capable)
        .then(|| http_client.streaming_admission())
        .flatten()
    {
        Some(admission) => {
            if let Some(budget) = &hashes.budget
                && let Err(error) = budget.check_cancelled()
            {
                return Ok(WriterAttempt::Failed(
                    writer,
                    DownloadRequestError::ResourcePolicy(error),
                ));
            }
            match admission.await {
                Ok(permit) => Some(permit),
                Err(error) => {
                    return Ok(WriterAttempt::Failed(
                        writer,
                        DownloadRequestError::hosts_unreachable(error),
                    ));
                }
            }
        }
        None => None,
    };
    if async_capable
        && let MediaDecryption::Encrypted {
            media_key,
            media_type,
        } = &request.decryption
        && let Some(response) =
            http_client.execute_async_streaming(crate::http::HttpRequest::get(request.url.clone()))
    {
        return Ok(Box::pin(async_streamed_download(
            &**runtime,
            admission,
            response,
            (media_key, *media_type),
            hashes,
            writer,
            finish,
        ))
        .await);
    }

    if !sync_capable {
        drop(admission);
        if hashes
            .budget
            .as_ref()
            .is_some_and(DownloadBudget::is_bounded)
        {
            return Ok(WriterAttempt::Failed(
                writer,
                DownloadRequestError::ResourcePolicy(DownloadPolicyError::StreamingRequired),
            ));
        }
        return buffered_download_and_decrypt::<_, _, _, StoreBody>(
            http_client,
            runtime,
            request,
            hashes,
            writer,
            finish,
        )
        .await;
    }

    let http_client = http_client.clone();
    let url = request.url.clone();
    let decryption = request.decryption.clone();

    Ok(wacore::runtime::blocking(
        &**runtime,
        streamed_download_job(
            admission,
            http_client,
            url,
            decryption,
            hashes,
            writer,
            finish,
        ),
    )
    .await)
}

async fn async_streamed_download<W, T>(
    runtime: &dyn Runtime,
    _admission: Option<wacore::net::StreamingRequestPermit>,
    response: wacore::runtime::BoxFuture<
        '_,
        Result<wacore::net::AsyncStreamingHttpResponse, wacore::net::HttpError>,
    >,
    (media_key, media_type): (&[u8], MediaType),
    mut hashes: ExpectedMediaHashes,
    writer: W,
    finish: impl FnOnce(W) -> T,
) -> WriterAttempt<W, T>
where
    W: DownloadWriter + MaybeSend + 'static,
{
    let mut current_writer = Some(writer);
    let result = async {
        let budget = hashes
            .budget
            .clone()
            .unwrap_or_else(|| DownloadBudget::new(DownloadLimits::unlimited()));
        budget
            .check_cancelled()
            .map_err(DownloadRequestError::ResourcePolicy)?;
        clear_writer(current_writer.as_mut().expect("media writer"))
            .map_err(DownloadRequestError::writer_io)?;
        let response = response
            .await
            .map_err(DownloadRequestError::hosts_unreachable)?;
        validate_download_status(response.status_code)?;
        use futures::io::AsyncReadExt;

        let mut reader = budget.async_reader(response.body);
        let mut decryptor = Box::new(
            wacore::download::MediaDecryptStream::new(
                media_key,
                media_type,
                hashes.encrypted().is_some(),
                hashes.plaintext().is_some(),
            )
            .map_err(DownloadRequestError::streamed)?,
        );
        const DECRYPT_BATCH_BYTES: usize = 128 * 1024;
        let mut ciphertext = vec![0; DECRYPT_BATCH_BYTES];
        loop {
            let mut filled = 0;
            while filled < ciphertext.len() {
                let read = reader
                    .read(&mut ciphertext[filled..])
                    .await
                    .map_err(DownloadRequestError::streamed_io)?;
                if read == 0 {
                    break;
                }
                filled += read;
            }
            let expected = (filled < ciphertext.len()).then(|| std::mem::take(&mut hashes));
            let budget_for_job = budget.clone();
            let mut writer = current_writer.take().expect("media writer");
            let (next_decryptor, next_ciphertext, writer, result) =
                wacore::runtime::blocking(runtime, move || {
                    let (next, result) = {
                        let mut sink = budget_for_job.writer(WriterIoOrigin(&mut writer));
                        let pushed = decryptor.push(&ciphertext[..filled], &mut sink);
                        match expected {
                            Some(hashes) => (
                                None,
                                pushed.and_then(|()| {
                                    decryptor
                                        .finish(hashes.encrypted(), hashes.plaintext(), &mut sink)
                                        .map(|_| ())
                                }),
                            ),
                            None => (Some(decryptor), pushed),
                        }
                    };
                    (next, ciphertext, writer, result)
                })
                .await;
            current_writer = Some(writer);
            result.map_err(DownloadRequestError::streamed)?;
            let Some(next_decryptor) = next_decryptor else {
                break;
            };
            decryptor = next_decryptor;
            ciphertext = next_ciphertext;
            #[cfg(target_arch = "wasm32")]
            if let Some(yield_now) = runtime.yield_now() {
                yield_now.await;
            }
        }
        budget
            .check_cancelled()
            .map_err(DownloadRequestError::ResourcePolicy)?;
        finish_verified_write(current_writer.as_mut().expect("media writer"))
    }
    .await;
    let writer = current_writer.expect("media writer");
    match result {
        Ok(()) => WriterAttempt::Verified(finish(writer)),
        Err(error) => WriterAttempt::Failed(writer, error),
    }
}

fn streamed_download_job<W, T, Finish>(
    admission: Option<wacore::net::StreamingRequestPermit>,
    http_client: AnyHttpClient,
    url: String,
    decryption: MediaDecryption,
    hashes: ExpectedMediaHashes,
    writer: W,
    finish: Finish,
) -> impl FnOnce() -> WriterAttempt<W, T> + MaybeSend + 'static
where
    W: DownloadWriter + MaybeSend + 'static,
    T: MaybeSend + 'static,
    Finish: FnOnce(W) -> T + MaybeSend + 'static,
{
    move || {
        let _admission = admission;
        let mut writer = writer;

        let result = (|| -> Result<(), DownloadRequestError> {
            if let Some(budget) = &hashes.budget {
                budget
                    .check_cancelled()
                    .map_err(DownloadRequestError::ResourcePolicy)?;
            }
            // Clearing has two I/O boundaries; cancellation during truncate must
            // stop before seek, even when the blocking operation itself succeeds.
            writer
                .truncate(0)
                .map_err(DownloadRequestError::writer_io)?;
            if let Some(budget) = &hashes.budget {
                budget
                    .check_cancelled()
                    .map_err(DownloadRequestError::ResourcePolicy)?;
            }
            writer.rewind().map_err(DownloadRequestError::writer_io)?;
            if let Some(budget) = &hashes.budget {
                budget
                    .check_cancelled()
                    .map_err(DownloadRequestError::ResourcePolicy)?;
            }
            let http_request = crate::http::HttpRequest::get(url);
            let resp = http_client
                .execute_streaming(http_request)
                .map_err(DownloadRequestError::hosts_unreachable)?;

            validate_download_status(resp.status_code)?;

            let budget = hashes
                .budget
                .clone()
                .unwrap_or_else(|| DownloadBudget::new(DownloadLimits::unlimited()));
            let reader = budget.reader(resp.body);
            let mut limited_writer = budget.writer(WriterIoOrigin(&mut writer));
            match &decryption {
                MediaDecryption::Encrypted {
                    media_key,
                    media_type,
                } => {
                    DownloadUtils::decrypt_stream_to_writer_with_hashes(
                        reader,
                        media_key,
                        *media_type,
                        hashes.encrypted(),
                        hashes.plaintext(),
                        &mut limited_writer,
                    )
                    .map_err(DownloadRequestError::streamed)?;
                }
                MediaDecryption::Plaintext { file_sha256 } => {
                    DownloadUtils::copy_and_validate_plaintext_to_writer(
                        reader,
                        file_sha256,
                        &mut limited_writer,
                    )
                    .map_err(DownloadRequestError::streamed)?;
                }
            }
            drop(limited_writer);
            budget
                .check_cancelled()
                .map_err(DownloadRequestError::ResourcePolicy)?;
            finish_verified_write(&mut writer)
        })();

        match result {
            Ok(()) => WriterAttempt::Verified(finish(writer)),
            Err(error) => WriterAttempt::Failed(writer, error),
        }
    }
}

/// Buffered fallback when streaming is not available.
async fn buffered_download_and_decrypt<W, T, Finish, StoreBody>(
    http_client: &AnyHttpClient,
    runtime: &Arc<dyn Runtime>,
    request: &wacore::download::DownloadRequest,
    hashes: ExpectedMediaHashes,
    writer: W,
    finish: Finish,
) -> Result<WriterAttempt<W, T>, Box<DownloadCause>>
where
    W: DownloadWriter + MaybeSend + 'static,
    T: MaybeSend + 'static,
    Finish: FnOnce(W) -> T + MaybeSend + 'static,
    StoreBody: StoreBufferedBody<W>,
{
    if let Some(budget) = &hashes.budget
        && let Err(error) = budget.check_cancelled()
    {
        return Ok(WriterAttempt::Failed(
            writer,
            DownloadRequestError::ResourcePolicy(error),
        ));
    }
    let mut body = match buffered_download_body(http_client, request).await {
        Ok(body) => body,
        Err(err) => return Ok(WriterAttempt::Failed(writer, err)),
    };
    let decryption = request.decryption.clone();

    // Keep authentication/decryption and writer I/O in one blocking task so
    // non-streaming writer downloads pay for a single executor round-trip.
    let crypto_provider = runtime.crypto_provider();
    Ok(wacore::runtime::blocking(&**runtime, move || {
        let mut writer = writer;
        let result = (|| {
            let budget = hashes
                .budget
                .clone()
                .unwrap_or_else(|| DownloadBudget::new(DownloadLimits::unlimited()));
            budget
                .check_cancelled()
                .map_err(DownloadRequestError::ResourcePolicy)?;
            let wire_len = body.len();
            decrypt_or_validate_buffered_body_with_provider(
                crypto_provider.as_deref(),
                &mut body,
                &decryption,
                &hashes,
            )?;
            clear_writer(&mut writer).map_err(DownloadRequestError::writer_io)?;
            StoreBody::store(&mut writer, body, wire_len, &budget)?;
            budget
                .check_cancelled()
                .map_err(DownloadRequestError::ResourcePolicy)?;
            finish_verified_write(&mut writer)
        })();

        match result {
            Ok(()) => WriterAttempt::Verified(finish(writer)),
            Err(error) => WriterAttempt::Failed(writer, error),
        }
    })
    .await)
}

// Log only typed classifications: backend error strings may contain signed URLs.
fn log_download_retry(request: &wacore::download::DownloadRequest, error: &DownloadCause) {
    use crate::error::ErrorChainExt;
    let io_kind = error
        .sources()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind);
    let media_validation = error
        .sources()
        .any(|cause| cause.is::<MediaDecryptionError>());
    log::warn!(
        "Failed to download {request:?} (HTTP status {:?}, I/O kind {io_kind:?}, media validation failure {media_validation}). Trying next host.",
        error.http_status()
    );
}

async fn buffered_download_body(
    http_client: &AnyHttpClient,
    request: &wacore::download::DownloadRequest,
) -> Result<Vec<u8>, DownloadRequestError> {
    let http_request = crate::http::HttpRequest::get(request.url.clone());
    let response = http_client
        .execute(http_request)
        .await
        .map_err(DownloadRequestError::hosts_unreachable)?;
    validate_download_status(response.status_code)?;
    Ok(response.body)
}

/// Execute a non-streaming HTTP download and reuse the response allocation
/// for the final plaintext. This is especially important on WASM, where the
/// JS `Uint8Array` must already be copied into linear memory at the FFI edge.
async fn buffered_download_to_vec(
    http_client: &AnyHttpClient,
    runtime: &Arc<dyn Runtime>,
    request: &wacore::download::DownloadRequest,
    hashes: ExpectedMediaHashes,
) -> Result<Vec<u8>, DownloadRequestError> {
    let mut body = buffered_download_body(http_client, request).await?;
    let decryption = request.decryption.clone();
    let crypto_provider = runtime.crypto_provider();
    wacore::runtime::blocking(&**runtime, move || {
        if let Some(budget) = &hashes.budget {
            budget
                .check_cancelled()
                .map_err(DownloadRequestError::ResourcePolicy)?;
        }
        decrypt_or_validate_buffered_body_with_provider(
            crypto_provider.as_deref(),
            &mut body,
            &decryption,
            &hashes,
        )?;
        if let Some(budget) = &hashes.budget {
            budget
                .check_cancelled()
                .map_err(DownloadRequestError::ResourcePolicy)?;
        }
        Ok(body)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorChainExt;
    use crate::mediaconn::{MediaConn, MediaConnHost};
    use async_lock::Mutex;
    use std::io::{Cursor, Seek, SeekFrom, Write};
    use std::sync::Arc;
    use wacore::time::Instant;
    use waproto::whatsapp as wa;

    fn find_cause<E: std::error::Error + 'static>(cause: &DownloadCause) -> Option<&E> {
        cause
            .sources()
            .find_map(|source| source.downcast_ref::<E>())
    }

    #[tokio::test]
    async fn static_media_preparation_borrows_configured_host_storage() {
        use futures::FutureExt;

        async fn client(hosts: Vec<MediaHost>, http: Arc<RoutedHttpClient>) -> Arc<Client> {
            crate::ClientBuilder::new()
                .with_runtime(crate::TokioRuntime)
                .with_persistence_manager(Arc::new(
                    crate::store::persistence_manager::PersistenceManager::new(
                        crate::test_utils::create_test_backend().await,
                    )
                    .await
                    .unwrap(),
                ))
                .with_transport_factory(crate::transport::mock::MockTransportFactory::new())
                .with_http_client_arc(http)
                .with_options(crate::ClientOptions {
                    additional_static_media_hosts: hosts,
                    ..Default::default()
                })
                .build()
                .await
                .unwrap()
                .into_client()
        }
        let http = RoutedHttpClient::new(Vec::new(), (200, Vec::new()));
        let host = || MediaHost::new("127.0.0.1:8443");
        let one = client(vec![host()], http.clone()).await;
        let mut hosts = vec![host()];
        hosts.extend((0..100).map(|i| MediaHost::new(format!("unused-{i}.example"))));
        let many = client(hosts, http.clone()).await;
        let mut image = wa::message::ImageMessage::default();
        image.static_url = Some("https://127.0.0.1:8443/fixture".into());
        image.file_sha256 = Some(vec![0; 32]);
        let sample = |client: &Client| {
            crate::test_alloc::heap_sample(|| {
                client
                    .prepare_requests(&image, false)
                    .now_or_never()
                    .expect("static preparation needs no I/O")
                    .unwrap()
            })
        };
        let (one_heap, one_requests) = sample(&one);
        let (many_heap, many_requests) = sample(&many);
        assert_eq!(one_requests[0].url, image.static_url.as_deref().unwrap());
        assert_eq!(many_requests[0].url, one_requests[0].url);
        assert_eq!(
            one_heap.allocations, many_heap.allocations,
            "unused policy hosts must not be cloned during preparation"
        );
        assert_eq!(one_heap.peak, many_heap.peak);
        assert_eq!(one_heap.retained, many_heap.retained);
        assert!(http.urls().is_empty());
        one.signal_shutdown_sync();
        many.signal_shutdown_sync();
    }

    #[cfg(feature = "tracing")]
    mod diagnostics {
        use super::*;
        use std::error::Error;
        use tracing::instrument::WithSubscriber;

        const TOKEN: &str = "synthetic-auth-token-do-not-log";
        const CONTEXT: &str = "synthetic-backend-context-do-not-log";

        #[derive(Debug)]
        struct BackendFailure {
            url: String,
            status: HttpStatusError,
        }
        impl std::fmt::Display for BackendFailure {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "transport rejected signed URL {}", self.url)
            }
        }
        impl Error for BackendFailure {
            fn source(&self) -> Option<&(dyn Error + 'static)> {
                Some(&self.status)
            }
        }

        struct FailingHttp;
        impl FailingHttp {
            fn error(url: String) -> anyhow::Error {
                anyhow::Error::new(BackendFailure {
                    url: format!("{url}&auth={TOKEN}"),
                    status: HttpStatusError { status: 503 },
                })
                .context(CONTEXT)
            }
        }
        #[async_trait::async_trait]
        impl HttpClient for FailingHttp {
            async fn execute(
                &self,
                request: crate::http::HttpRequest,
            ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
                Err(crate::http::HttpError::from_boxed(
                    Self::error(request.url).into_boxed_dyn_error(),
                ))
            }
            fn execute_upload(
                &self,
                request: crate::http::HttpRequest,
                _body: Box<dyn std::io::Read + Send>,
                _len: u64,
            ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
                Err(crate::http::HttpError::from_boxed(
                    Self::error(request.url).into_boxed_dyn_error(),
                ))
            }
        }

        #[derive(Clone, Default)]
        struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        async fn capture_failure<E: Error + 'static>(future: impl Future<Output = E>, span: &str) {
            let capture = Capture::default();
            let writer = capture.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .without_time()
                .with_max_level(tracing::Level::TRACE)
                .with_writer(move || writer.clone())
                .finish();
            let error = future.with_subscriber(subscriber).await;
            assert_eq!(error.http_status(), Some(503));
            let backend = error
                .sources()
                .find_map(|e| e.downcast_ref::<BackendFailure>())
                .unwrap();
            assert!(backend.url.contains(TOKEN));
            let output = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            assert!(output.contains(span), "missing span: {output}");
            assert!(output.contains("503"), "missing HTTP status: {output}");
            for secret in [TOKEN, CONTEXT, "https://", "auth="] {
                assert!(!output.contains(secret), "leaked {secret}: {output}");
            }
        }

        #[tokio::test]
        async fn public_media_entries_redact_tracing_and_preserve_sources() {
            let client = crate::test_utils::create_test_client_with_http(
                "media-diagnostics",
                Arc::new(FailingHttp),
            )
            .await;
            *client.media_conn.write().await = Some(media_conn(TOKEN, &["cdn.example.com"]));
            let route = MediaDownloader::new(
                Arc::new(FailingHttp),
                Arc::new(crate::TokioRuntime),
                MediaRoute::from(&media_conn(TOKEN, &["cdn.example.com"])),
            );
            let (mut params, _) = encrypted_params(b"diagnostic media");
            params.direct_path = format!("/media?signature={TOKEN}");
            capture_failure(
                async {
                    route
                        .download(&params, Default::default())
                        .await
                        .unwrap_err()
                },
                "wa.media.download_via_route",
            )
            .await;
            capture_failure(
                async {
                    route
                        .download_to_writer(&params, Cursor::new(Vec::new()), Default::default())
                        .await
                        .unwrap_err()
                },
                "wa.media.download_via_route_to_writer",
            )
            .await;
            capture_failure(
                async {
                    client
                        .download(&params, Default::default())
                        .await
                        .unwrap_err()
                },
                "wa.media.download",
            )
            .await;
            capture_failure(
                async {
                    client
                        .download_to_writer(&params, Cursor::new(Vec::new()), Default::default())
                        .await
                        .unwrap_err()
                },
                "wa.media.download_to_writer",
            )
            .await;
            capture_failure(
                async {
                    client
                        .upload(
                            b"media".to_vec(),
                            MediaType::Image,
                            crate::upload::UploadOptions::default(),
                        )
                        .await
                        .unwrap_err()
                },
                "wa.media.upload",
            )
            .await;
            let mut encrypted = Vec::new();
            let info = wacore::upload::encrypt_media_streaming(
                &mut Cursor::new(b"media"),
                &mut encrypted,
                MediaType::Image,
            )
            .unwrap();
            capture_failure(
                async {
                    client
                        .upload_stream(bytes::Bytes::from(encrypted), info, MediaType::Image)
                        .await
                        .unwrap_err()
                },
                "wa.media.upload_stream",
            )
            .await;
            capture_failure(
                async { client.fetch_sticker_pack("test", "en").await.unwrap_err() },
                "wa.media.fetch_sticker_pack",
            )
            .await;
        }

        #[test]
        fn download_error_debug_redacts_nested_causes_and_cleanup() {
            let cause = || {
                Box::new(DownloadCause::Http(crate::http::HttpError::from_boxed(
                    FailingHttp::error(format!("https://cdn.example.com/?auth={TOKEN}"))
                        .into_boxed_dyn_error(),
                )))
            };
            let cleanup = || std::io::Error::other(CONTEXT);
            let errors: Vec<Box<dyn Error>> = vec![
                Box::new(MediaDownloadError::ReferenceRejected(cause().into())),
                Box::new(MediaDownloadError::HostsUnreachable(cause().into())),
                Box::new(MediaDownloadError::WriterIo(cause().into())),
                Box::new(MediaDownloadError::Preparation(cause().into())),
                Box::new(MediaDownloadError::WriterCleanup {
                    failure: BoxedErrorSource::new(MediaDownloadError::HostsUnreachable(
                        cause().into(),
                    )),
                    cleanup: cleanup(),
                }),
                Box::new(ClientDownloadError::ReferenceRejected(cause().into())),
                Box::new(ClientDownloadError::HostsUnreachable(cause().into())),
                Box::new(ClientDownloadError::WriterIo(cause().into())),
                Box::new(ClientDownloadError::NoHostsAfterRefresh(cause().into())),
                Box::new(ClientDownloadError::Preparation(cause().into())),
                Box::new(ClientDownloadError::MediaSession {
                    force_refresh: true,
                    source: crate::request::IqError::ParseError(
                        FailingHttp::error(format!("https://cdn.example.com/?auth={TOKEN}"))
                            .into_boxed_dyn_error(),
                    ),
                }),
                Box::new(ClientDownloadError::WriterCleanup {
                    failure: BoxedErrorSource::new(ClientDownloadError::HostsUnreachable(
                        cause().into(),
                    )),
                    cleanup: cleanup(),
                }),
            ];
            for error in errors {
                for rendered in [
                    format!("{error}"),
                    format!("{error:?}"),
                    format!("{error:#?}"),
                ] {
                    assert!(rendered.contains("503"), "{rendered}");
                    assert!(!rendered.contains(TOKEN), "{rendered}");
                    assert!(!rendered.contains(CONTEXT), "{rendered}");
                }
                assert!(ErrorChainExt::sources(error.as_ref()).any(|e| e.is::<BackendFailure>()));
            }
        }
    }

    struct PlaintextDownloadable {
        direct_path: String,
        file_sha256: FileSha256,
    }

    impl Downloadable for PlaintextDownloadable {
        fn direct_path(&self) -> Option<&str> {
            Some(&self.direct_path)
        }

        fn media_key(&self) -> Option<&[u8]> {
            None
        }

        fn file_enc_sha256(&self) -> Option<&[u8]> {
            None
        }

        fn file_sha256(&self) -> Option<&[u8]> {
            Some(self.file_sha256.as_bytes())
        }

        fn file_length(&self) -> Option<u64> {
            None
        }

        fn app_info(&self) -> MediaType {
            MediaType::Image
        }
    }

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

    fn plaintext_sha256(data: &[u8]) -> FileSha256 {
        wacore::upload::encrypt_media(data, MediaType::Image)
            .expect("hash derivation should succeed")
            .file_sha256
    }

    /// Answers a single request with `status` and `body`, then closes. Stands in
    /// for one CDN host.
    #[cfg(feature = "ureq-client")]
    fn spawn_cdn_server(status: u16, reason: &'static str, body: Vec<u8>) -> String {
        use std::io::Read;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut tmp) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            }
            let header = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
        });
        format!("http://{addr}")
    }

    #[cfg(feature = "ureq-client")]
    #[tokio::test]
    async fn media_server_receives_existing_query_and_separate_token() {
        use std::io::Read;
        use std::net::TcpListener;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut received = Vec::new();
            let mut buf = [0; 1024];
            while !received.windows(4).any(|w| w == b"\r\n\r\n") {
                let count = stream.read(&mut buf).unwrap();
                assert_ne!(count, 0);
                received.extend_from_slice(&buf[..count]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            String::from_utf8(received).unwrap()
        });
        let media = PlaintextDownloadable {
            direct_path: "/mms/a%2Fb?x=one%26two&plus=%2B#fragment".into(),
            file_sha256: FileSha256::from_bytes([3; 32]),
        };
        let mut requests = DownloadUtils::prepare_download_requests(
            &media,
            &MediaRoute::new(vec![MediaHost::new(address.to_string())]),
        )
        .unwrap();
        let mut request = requests.remove(0);
        // The loopback fixture serves HTTP; keep the generated authority, path
        // and query unchanged. Production route construction still requires HTTPS.
        request.url = request.url.replacen("https://", "http://", 1);
        let client = ureq_client().await;
        assert_eq!(
            buffered_download_body(&client.http_client, &request)
                .await
                .unwrap(),
            b"ok"
        );
        let received = server.join().unwrap();
        let target = received
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap();
        let uri: http::Uri = target.parse().unwrap();
        assert_eq!(uri.path(), "/mms/a%2Fb");
        let query = uri.query().unwrap();
        let fields = query.split('&').collect::<Vec<_>>();
        assert_eq!(&fields[..2], &["x=one%26two", "plus=%2B"]);
        assert_eq!(fields.len(), 3);
        assert!(fields[2].starts_with("token="));
        assert!(!target.contains('#'));
    }

    #[cfg(feature = "ureq-client")]
    fn spawn_cdn_status_server(status: u16, reason: &'static str) -> String {
        spawn_cdn_server(status, reason, b"denied".to_vec())
    }

    #[cfg(feature = "ureq-client")]
    fn plaintext_request(url: String) -> wacore::download::DownloadRequest {
        wacore::download::DownloadRequest {
            url,
            decryption: MediaDecryption::Plaintext {
                file_sha256: FileSha256::from_bytes([0u8; 32]),
            },
        }
    }

    #[cfg(feature = "ureq-client")]
    async fn ureq_client() -> Arc<Client> {
        crate::test_utils::create_test_client_with_http(
            "cdn-status",
            Arc::new(whatsapp_rust_ureq_http_client::UreqHttpClient::new()),
        )
        .await
    }

    // Regression (#1185): `validate_download_status` was unit-tested while being
    // unreachable — the HTTP client turned every non-2xx into a transport error,
    // so a stale-auth 403 classified as `Other` and the whole host list was
    // retried with the same dead token instead of refreshing the media conn.
    // These two drive the real HTTP client against a real socket, so nothing
    // between the CDN status and the classifier is stubbed out.
    #[cfg(feature = "ureq-client")]
    #[tokio::test]
    async fn cdn_auth_status_reaches_the_classifier_on_the_streaming_path() {
        for status in [401u16, 403] {
            let url = spawn_cdn_status_server(status, "Forbidden");
            let client = ureq_client().await;
            let (_writer, result) = streaming_download_and_decrypt(
                &client.http_client,
                &client.runtime,
                &plaintext_request(url),
                ExpectedMediaHashes::default(),
                Cursor::new(Vec::new()),
            )
            .await
            .expect("the request itself completes; the status is the failure");
            let err = result.expect_err("a non-2xx CDN response must fail the download");
            assert!(
                err.is_auth(),
                "{status} must retain its auth classification, got {err:?}"
            );
        }
    }

    #[cfg(feature = "ureq-client")]
    #[tokio::test]
    async fn cdn_expired_status_reaches_the_classifier_on_the_buffered_path() {
        for status in [404u16, 410] {
            let url = spawn_cdn_status_server(status, "Gone");
            let client = ureq_client().await;
            let err = buffered_download_body(&client.http_client, &plaintext_request(url))
                .await
                .expect_err("a non-2xx CDN response must fail the download");
            assert!(
                err.is_not_found(),
                "{status} must classify as an expired reference, got {err:?}"
            );
        }
    }

    /// The chain the two tests above only prove one link of: a real CDN 401 must
    /// reach `invalidate_media_conn()` and let the forced-refresh attempt
    /// succeed. Before the fix the 401 arrived as an opaque transport error, so
    /// this loop rotated hosts on the same dead auth token and never refreshed.
    #[cfg(feature = "ureq-client")]
    #[tokio::test]
    async fn stale_auth_401_invalidates_the_media_conn_and_the_retry_recovers() {
        let body = b"download me".to_vec();
        let file_sha256 = plaintext_sha256(&body);
        let stale_host = spawn_cdn_status_server(401, "Unauthorized");
        let fresh_host = spawn_cdn_server(200, "OK", body.clone());
        let client = ureq_client().await;
        let invalidations = Arc::new(Mutex::new(0usize));
        let attempts = Arc::new(Mutex::new(Vec::new()));

        let downloaded = download_media_with_retry(
            MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
            {
                let attempts = Arc::clone(&attempts);
                move |force| {
                    let attempts = Arc::clone(&attempts);
                    let url = if force {
                        fresh_host.clone()
                    } else {
                        stale_host.clone()
                    };
                    let file_sha256 = file_sha256.clone();
                    async move {
                        attempts.lock().await.push(force);
                        Ok(vec![wacore::download::DownloadRequest {
                            url,
                            decryption: MediaDecryption::Plaintext { file_sha256 },
                        }])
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
            // Mirrors `Client::download`'s executor: streaming into a fresh buffer.
            |request| {
                let client = Arc::clone(&client);
                async move {
                    match streaming_download_and_decrypt(
                        &client.http_client,
                        &client.runtime,
                        &request,
                        ExpectedMediaHashes::default(),
                        Cursor::new(Vec::new()),
                    )
                    .await
                    {
                        Ok((writer, Ok(()))) => Ok(writer.into_inner()),
                        Ok((_, Err(e))) => Err(e),
                        Err(e) => Err(DownloadRequestError::HostsUnreachable(e)),
                    }
                }
            },
        )
        .await
        .expect("the forced-refresh retry must recover the download");

        assert_eq!(downloaded, body);
        assert_eq!(
            *invalidations.lock().await,
            1,
            "a 401 must invalidate the cached media conn"
        );
        assert_eq!(
            *attempts.lock().await,
            vec![false, true],
            "the second attempt must ask for a refreshed media conn"
        );
    }

    /// Regression (#1193): the retry loop classified the CDN status correctly
    /// and then dropped the classification on the way out — the conversion
    /// unwrapped every variant to the same bare message, so a consumer of the
    /// public path could only recover the status by parsing `Display`.
    ///
    /// Driven through the real loop against a real socket rather than by
    /// building the error here: #1185 was a classifier that was unit-tested
    /// while unreachable, and a test that constructs its own error would repeat
    /// exactly that mistake.
    #[cfg(feature = "ureq-client")]
    #[tokio::test]
    async fn the_cdn_status_survives_to_the_public_error() {
        // One per branch of `validate_download_status`, since each built its
        // error by a different route: auth, not-found, and the `Other` arm that
        // the loop does not act on but a caller still has to tell apart.
        for (status, reason) in [
            (403u16, "Forbidden"),
            (410, "Gone"),
            (429, "Too Many Requests"),
        ] {
            // These refusals are terminal: no refreshed route is requested.
            let first = spawn_cdn_status_server(status, reason);
            let client = ureq_client().await;

            // Use the same final conversion as Client::download, retaining
            // both its domain classification and the original HTTP status.
            let err = download_media_with_retry(
                MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
                move |force| {
                    assert!(!force, "a terminal CDN refusal must not refresh hosts");
                    let url = first.clone();
                    async move { Ok(vec![plaintext_request(url)]) }
                },
                || async {},
                |request| {
                    let client = Arc::clone(&client);
                    async move {
                        match streaming_download_and_decrypt(
                            &client.http_client,
                            &client.runtime,
                            &request,
                            ExpectedMediaHashes::default(),
                            Cursor::new(Vec::new()),
                        )
                        .await
                        {
                            Ok((writer, Ok(()))) => Ok(writer.into_inner()),
                            Ok((_, Err(e))) => Err(e),
                            Err(e) => Err(DownloadRequestError::HostsUnreachable(e)),
                        }
                    }
                },
            )
            .await
            .map_err(ClientDownloadError::from)
            .expect_err("a non-2xx CDN response must fail the download");

            let cause: &(dyn std::error::Error + 'static) = &err;
            assert_eq!(
                cause.http_status(),
                Some(status),
                "the consumer must recover {status} by type, got: {err:?}"
            );
            // The status stayed in the message too, so nothing that logs the
            // error today reads differently.
            assert!(
                format!("{err}").contains(&status.to_string()),
                "the message should still name the status, got: {err}"
            );
        }
    }

    /// A failure with no HTTP status must not acquire one. That is the
    /// difference between "the CDN says this is gone" and "we broke", and a
    /// caller passing a status upstream needs it to be the CDN's.
    #[cfg(feature = "ureq-client")]
    #[tokio::test]
    async fn a_failure_with_no_exchange_reports_no_status() {
        let client = ureq_client().await;
        // Nothing is listening, so the exchange never completes.
        let request = plaintext_request("http://127.0.0.1:1".to_string());

        let err = download_media_with_retry(
            MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
            move |_force| {
                let request = request.clone();
                async move { Ok(vec![request]) }
            },
            || async {},
            |request| {
                let client = Arc::clone(&client);
                async move {
                    match streaming_download_and_decrypt(
                        &client.http_client,
                        &client.runtime,
                        &request,
                        ExpectedMediaHashes::default(),
                        Cursor::new(Vec::new()),
                    )
                    .await
                    {
                        Ok((writer, Ok(()))) => Ok(writer.into_inner()),
                        Ok((_, Err(e))) => Err(e),
                        Err(e) => Err(DownloadRequestError::HostsUnreachable(e)),
                    }
                }
            },
        )
        .await
        .map_err(ClientDownloadError::from)
        .expect_err("a refused connection must fail the download");

        let cause: &(dyn std::error::Error + 'static) = &err;
        assert_eq!(
            cause.http_status(),
            None,
            "a transport failure must not be laundered into an upstream status, got: {err:?}"
        );
    }

    #[test]
    fn buffered_body_is_decrypted_in_its_own_allocation() {
        // Every buffered download funnels through this helper, so a copy here
        // would mean holding two full copies of a multi-megabyte file at once.
        let plaintext = vec![0x5Eu8; 512 * 1024];
        let enc = wacore::upload::encrypt_media(&plaintext, MediaType::Video)
            .expect("encryption should succeed");
        let mut body = enc.data_to_upload;
        let allocation = body.as_ptr();
        let capacity = body.capacity();

        decrypt_or_validate_buffered_body(
            &mut body,
            &MediaDecryption::Encrypted {
                media_key: enc.media_key.as_bytes().to_vec(),
                media_type: MediaType::Video,
            },
            &ExpectedMediaHashes {
                budget: None,
                integrity: Some(Box::new(MediaIntegrityHashes {
                    encrypted: Some(SmallVec::from_slice(enc.file_enc_sha256.as_bytes())),
                    plaintext: Some(SmallVec::from_slice(enc.file_sha256.as_bytes())),
                })),
            },
        )
        .expect("decryption should succeed");

        assert_eq!(body, plaintext);
        assert_eq!(body.as_ptr(), allocation, "allocation must be reused");
        assert_eq!(body.capacity(), capacity, "capacity must be reused");
    }

    #[test]
    fn download_statuses_have_one_shared_classification() {
        use crate::http::{HTTP_STATUS_FORBIDDEN, HTTP_STATUS_UNAUTHORIZED};

        assert!(validate_download_status(HTTP_STATUS_OK).is_ok());
        assert!(matches!(
            validate_download_status(HTTP_STATUS_UNAUTHORIZED),
            Err(DownloadRequestError::Auth(_))
        ));
        assert!(matches!(
            validate_download_status(HTTP_STATUS_FORBIDDEN),
            Err(DownloadRequestError::Auth(_))
        ));
        assert!(matches!(
            validate_download_status(HTTP_STATUS_NOT_FOUND),
            Err(DownloadRequestError::NotFound(_))
        ));
        assert!(matches!(
            validate_download_status(HTTP_STATUS_GONE),
            Err(DownloadRequestError::NotFound(_))
        ));
        assert!(matches!(
            validate_download_status(HTTP_STATUS_REDIRECTION_START),
            Err(DownloadRequestError::HostsUnreachable(_))
        ));
        for status in [429, 507] {
            let error = validate_download_status(status).unwrap_err();
            assert!(error.is_throttle(), "status {status} must be terminal");
            assert_eq!(error.into_cause().http_status(), Some(status));
        }
        assert!(
            !validate_download_status(500).unwrap_err().is_throttle(),
            "a transient status must still fail over"
        );
    }

    #[test]
    fn process_downloaded_media_ok() {
        let data = b"Hello media test";
        let enc = wacore::upload::encrypt_media(data, MediaType::Image)
            .expect("encryption should succeed");
        let mut cursor = Cursor::new(Vec::<u8>::new());
        let plaintext = DownloadUtils::verify_and_decrypt(
            &enc.data_to_upload,
            enc.media_key.as_bytes(),
            MediaType::Image,
        )
        .expect("decryption should succeed");
        cursor.write_all(&plaintext).expect("write should succeed");
        assert_eq!(cursor.into_inner(), data);
    }

    #[test]
    fn process_downloaded_media_bad_mac() {
        let data = b"Tamper";
        let mut enc = wacore::upload::encrypt_media(data, MediaType::Image)
            .expect("encryption should succeed");
        let last = enc.data_to_upload.len() - 1;
        enc.data_to_upload[last] ^= 0x01;

        let err = DownloadUtils::verify_and_decrypt(
            &enc.data_to_upload,
            enc.media_key.as_bytes(),
            MediaType::Image,
        )
        .unwrap_err();

        assert!(
            matches!(&err, MediaDecryptionError::InvalidMac),
            "Expected InvalidMac, got: {}",
            err
        );
    }

    // `download()` uses `download_media_with_retry` (fresh buffer per attempt);
    // cover its auth-refresh + host-failover retry behavior directly.
    #[tokio::test]
    async fn download_retries_with_forced_media_conn_refresh_after_auth_error() {
        let body = b"download me".to_vec();
        let downloadable = PlaintextDownloadable {
            direct_path: "/v/t62.7118-24/123".to_string(),
            file_sha256: plaintext_sha256(&body),
        };
        let first_conn = media_conn("stale-auth", &["cdn1.example.com"]);
        let refreshed_conn = media_conn("fresh-auth", &["cdn2.example.com"]);
        let refresh_calls = Arc::new(Mutex::new(Vec::new()));
        let invalidations = Arc::new(Mutex::new(0usize));
        let seen_urls = Arc::new(Mutex::new(Vec::new()));

        let downloaded = download_media_with_retry(
            MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
            {
                let refresh_calls = Arc::clone(&refresh_calls);
                let downloadable = &downloadable;
                move |force| {
                    let refresh_calls = Arc::clone(&refresh_calls);
                    let first_conn = first_conn.clone();
                    let refreshed_conn = refreshed_conn.clone();
                    async move {
                        refresh_calls.lock().await.push(force);
                        let media_conn = if force { refreshed_conn } else { first_conn };
                        DownloadUtils::prepare_download_requests(
                            downloadable,
                            &MediaRoute::from(&media_conn),
                        )
                        .map_err(DownloadRequestError::prepare)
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
            {
                let seen_urls = Arc::clone(&seen_urls);
                let body = body.clone();
                move |request| {
                    let seen_urls = Arc::clone(&seen_urls);
                    let body = body.clone();
                    let url = request.url.clone();
                    async move {
                        seen_urls.lock().await.push(url.clone());
                        if url.contains("cdn1.example.com") {
                            Err(DownloadRequestError::auth(401))
                        } else {
                            Ok(body)
                        }
                    }
                }
            },
        )
        .await
        .expect("download should succeed after refreshing media hosts");

        assert_eq!(downloaded, body);
        assert_eq!(*refresh_calls.lock().await, vec![false, true]);
        assert_eq!(*invalidations.lock().await, 1);

        let seen_urls = seen_urls.lock().await.clone();
        assert_eq!(seen_urls.len(), 2);
        assert!(seen_urls[0].contains("cdn1.example.com"));
        assert!(seen_urls.iter().all(|url| !url.contains("auth=")));
        assert!(seen_urls[1].contains("cdn2.example.com"));
    }

    // A generic (non-auth, non-404) error on one host must fall through to the
    // next host within the SAME attempt — no media-conn refresh — and succeed.
    #[tokio::test]
    async fn download_fails_over_to_next_host_without_refresh() {
        let body = b"failover me".to_vec();
        let downloadable = PlaintextDownloadable {
            direct_path: "/v/t62.7118-24/failover".to_string(),
            file_sha256: plaintext_sha256(&body),
        };
        let conn = media_conn(
            "auth-tok",
            &["bad-host.example.com", "good-host.example.com"],
        );
        let refresh_calls = Arc::new(Mutex::new(Vec::new()));
        let invalidations = Arc::new(Mutex::new(0usize));
        let seen_urls = Arc::new(Mutex::new(Vec::new()));

        let downloaded = download_media_with_retry(
            MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
            {
                let refresh_calls = Arc::clone(&refresh_calls);
                let downloadable = &downloadable;
                let conn = conn.clone();
                move |force| {
                    let refresh_calls = Arc::clone(&refresh_calls);
                    let conn = conn.clone();
                    async move {
                        refresh_calls.lock().await.push(force);
                        DownloadUtils::prepare_download_requests(
                            downloadable,
                            &MediaRoute::from(&conn),
                        )
                        .map_err(DownloadRequestError::prepare)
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
            {
                let seen_urls = Arc::clone(&seen_urls);
                let body = body.clone();
                move |request| {
                    let seen_urls = Arc::clone(&seen_urls);
                    let body = body.clone();
                    let url = request.url.clone();
                    async move {
                        seen_urls.lock().await.push(url.clone());
                        if url.contains("bad-host") {
                            Err(DownloadRequestError::hosts_unreachable(
                                std::io::Error::other("connection reset"),
                            ))
                        } else {
                            Ok(body)
                        }
                    }
                }
            },
        )
        .await
        .expect("download should fail over to the healthy host");

        assert_eq!(downloaded, body);
        // Single attempt, no refresh: a generic error doesn't invalidate the media conn.
        assert_eq!(*refresh_calls.lock().await, vec![false]);
        assert_eq!(*invalidations.lock().await, 0);
        let seen_urls = seen_urls.lock().await.clone();
        assert_eq!(seen_urls.len(), 2);
        assert!(seen_urls[0].contains("bad-host"));
        assert!(seen_urls[1].contains("good-host"));
    }

    // When every host fails with a generic error, the accumulated `last_err`
    // is surfaced (not the fallback "all hosts" message) and no refresh happens.
    #[tokio::test]
    async fn download_propagates_last_error_when_all_hosts_fail() {
        let body = b"never arrives".to_vec();
        let downloadable = PlaintextDownloadable {
            direct_path: "/v/t62.7118-24/allfail".to_string(),
            file_sha256: plaintext_sha256(&body),
        };
        let conn = media_conn("auth-tok", &["host-a.example.com", "host-b.example.com"]);
        let invalidations = Arc::new(Mutex::new(0usize));
        let seen_urls = Arc::new(Mutex::new(Vec::new()));

        let err = download_media_with_retry(
            MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
            {
                let downloadable = &downloadable;
                let conn = conn.clone();
                move |_force| {
                    let conn = conn.clone();
                    async move {
                        DownloadUtils::prepare_download_requests(
                            downloadable,
                            &MediaRoute::from(&conn),
                        )
                        .map_err(DownloadRequestError::prepare)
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
            {
                let seen_urls = Arc::clone(&seen_urls);
                move |request| {
                    let seen_urls = Arc::clone(&seen_urls);
                    let url = request.url.clone();
                    async move {
                        seen_urls.lock().await.push(url.clone());
                        Err::<Vec<u8>, _>(DownloadRequestError::hosts_unreachable(
                            std::io::Error::other(format!("host {url} down")),
                        ))
                    }
                }
            },
        )
        .await
        .expect_err("all hosts failing must surface an error")
        .into_cause();

        assert!(
            err.to_string().contains("down"),
            "expected the propagated last_err, got: {err}"
        );
        assert_eq!(*invalidations.lock().await, 0);
        assert_eq!(seen_urls.lock().await.len(), 2);
    }

    #[tokio::test]
    async fn download_to_writer_retries_with_forced_media_conn_refresh_after_auth_error() {
        let body = b"stream me".to_vec();
        let downloadable = PlaintextDownloadable {
            direct_path: "/v/t62.7118-24/stream".to_string(),
            file_sha256: plaintext_sha256(&body),
        };
        let first_conn = media_conn("stale-auth", &["cdn1.example.com"]);
        let refreshed_conn = media_conn("fresh-auth", &["cdn2.example.com"]);
        let refresh_calls = Arc::new(Mutex::new(Vec::new()));
        let invalidations = Arc::new(Mutex::new(0usize));
        let seen_urls = Arc::new(Mutex::new(Vec::new()));

        let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
        let writer = download_to_writer_with_retry(
            MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
            &runtime,
            Cursor::new(Vec::<u8>::new()),
            {
                let refresh_calls = Arc::clone(&refresh_calls);
                let downloadable = &downloadable;
                move |force| {
                    let refresh_calls = Arc::clone(&refresh_calls);
                    let first_conn = first_conn.clone();
                    let refreshed_conn = refreshed_conn.clone();
                    async move {
                        refresh_calls.lock().await.push(force);
                        let media_conn = if force { refreshed_conn } else { first_conn };
                        DownloadUtils::prepare_download_requests(
                            downloadable,
                            &MediaRoute::from(&media_conn),
                        )
                        .map_err(DownloadRequestError::prepare)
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
            {
                let seen_urls = Arc::clone(&seen_urls);
                let body = body.clone();
                move |request, mut writer| {
                    let seen_urls = Arc::clone(&seen_urls);
                    let body = body.clone();
                    let url = request.url.clone();
                    async move {
                        seen_urls.lock().await.push(url.clone());
                        writer
                            .seek(SeekFrom::Start(0))
                            .map_err(|error| Box::new(DownloadCause::Io(error)))?;
                        if url.contains("cdn1.example.com") {
                            Ok((writer, Err(DownloadRequestError::auth(401))))
                        } else {
                            writer
                                .write_all(&body)
                                .map_err(|error| Box::new(DownloadCause::Io(error)))?;
                            writer
                                .seek(SeekFrom::Start(0))
                                .map_err(|error| Box::new(DownloadCause::Io(error)))?;
                            Ok((writer, Ok(())))
                        }
                    }
                }
            },
        )
        .await
        .expect("streaming download should succeed after refreshing media hosts");

        assert_eq!(writer.into_inner(), body);
        assert_eq!(*refresh_calls.lock().await, vec![false, true]);
        assert_eq!(*invalidations.lock().await, 1);

        let seen_urls = seen_urls.lock().await.clone();
        assert_eq!(seen_urls.len(), 2);
        assert!(seen_urls[0].contains("cdn1.example.com"));
        assert!(seen_urls.iter().all(|url| !url.contains("auth=")));
        assert!(seen_urls[1].contains("cdn2.example.com"));
    }

    // ── Session-less downloads ──────────────────────────────────────────────

    /// Answers by first substring match on the requested URL, recording every
    /// URL it was asked for so host order and retry count are observable.
    struct RoutedHttpClient {
        routes: Vec<(&'static str, u16, Vec<u8>)>,
        fallback: (u16, Vec<u8>),
        streaming: bool,
        // std, not async: `execute_streaming` is a blocking call.
        seen_urls: std::sync::Mutex<Vec<String>>,
    }

    impl RoutedHttpClient {
        fn new(routes: Vec<(&'static str, u16, Vec<u8>)>, fallback: (u16, Vec<u8>)) -> Arc<Self> {
            Arc::new(Self {
                routes,
                fallback,
                streaming: false,
                seen_urls: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn streaming(
            routes: Vec<(&'static str, u16, Vec<u8>)>,
            fallback: (u16, Vec<u8>),
        ) -> Arc<Self> {
            Arc::new(Self {
                routes,
                fallback,
                streaming: true,
                seen_urls: std::sync::Mutex::new(Vec::new()),
            })
        }
    }

    impl RoutedHttpClient {
        fn record(&self, url: &str) {
            self.seen_urls
                .lock()
                .expect("test mutex is never poisoned")
                .push(url.to_string());
        }

        fn urls(&self) -> Vec<String> {
            self.seen_urls
                .lock()
                .expect("test mutex is never poisoned")
                .clone()
        }

        fn respond(&self, url: &str) -> (u16, Vec<u8>) {
            self.routes
                .iter()
                .find(|(needle, _, _)| url.contains(needle))
                .map(|(_, status, body)| (*status, body.clone()))
                .unwrap_or_else(|| self.fallback.clone())
        }
    }

    #[async_trait::async_trait]
    impl HttpClient for RoutedHttpClient {
        async fn execute(
            &self,
            request: crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            self.record(&request.url);
            let (status_code, body) = self.respond(&request.url);
            Ok(crate::http::HttpResponse::new(status_code, body))
        }

        // Implemented so `download_to_writer` exercises the streaming branch
        // rather than silently falling back to the buffered one.
        fn supports_streaming(&self) -> bool {
            self.streaming
        }

        fn execute_streaming(
            &self,
            request: crate::http::HttpRequest,
        ) -> Result<wacore::net::StreamingHttpResponse, crate::http::HttpError> {
            self.record(&request.url);
            let (status_code, body) = self.respond(&request.url);
            Ok(wacore::net::StreamingHttpResponse::new(
                status_code,
                Box::new(Cursor::new(body)),
            ))
        }
    }

    // Exercise the trait defaults used by browser adapters as well as an
    // adapter that explicitly reports its streaming capability.
    struct BufferedOnlyHttp(Arc<RoutedHttpClient>);

    #[async_trait::async_trait]
    impl HttpClient for BufferedOnlyHttp {
        async fn execute(
            &self,
            request: crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            self.0.execute(request).await
        }
    }

    fn downloader(http: Arc<RoutedHttpClient>, hosts: &[&str]) -> MediaDownloader {
        MediaDownloader::new(
            http,
            Arc::new(crate::TokioRuntime),
            MediaRoute::new(hosts.iter().copied().map(MediaHost::new).collect()),
        )
    }

    #[tokio::test]
    async fn static_media_configuration_is_per_client_and_rejects_before_http() {
        let mut image = wa::message::ImageMessage::default();
        image.static_url = Some("https://127.0.0.1:8443/fixture".into());
        image.file_sha256 = Some(vec![0; 32]);
        let http = RoutedHttpClient::new(Vec::new(), (200, Vec::new()));
        let strict =
            crate::test_utils::create_test_client_with_http("strict-origin", http.clone()).await;
        assert!(strict.prepare_requests(&image, false).await.is_err());
        assert!(http.urls().is_empty());

        let options = crate::ClientOptions {
            additional_static_media_hosts: vec![MediaHost::new("127.0.0.1:8443")],
            ..Default::default()
        };
        let configured = crate::client::ClientBuilder::new()
            .with_runtime(crate::TokioRuntime)
            .with_persistence_manager(Arc::new(
                crate::store::persistence_manager::PersistenceManager::new(
                    crate::test_utils::create_test_backend().await,
                )
                .await
                .unwrap(),
            ))
            .with_transport_factory(crate::transport::mock::MockTransportFactory::new())
            .with_http_client_arc(http.clone())
            .with_options(options)
            .build()
            .await
            .unwrap()
            .into_client();
        let requests = configured.prepare_requests(&image, false).await.unwrap();
        assert_eq!(requests[0].url, image.static_url.as_deref().unwrap());
        image.static_url = Some("https://127.0.0.1:8444/fixture".into());
        assert!(configured.prepare_requests(&image, false).await.is_err());
        image.static_url = Some("http://127.0.0.1:8443/fixture".into());
        assert!(configured.prepare_requests(&image, false).await.is_err());
        assert!(http.urls().is_empty());
        strict.signal_shutdown_sync();
        configured.signal_shutdown_sync();
    }

    fn encrypted_params(data: &[u8]) -> (DownloadParams, Vec<u8>) {
        let enc = wacore::upload::encrypt_media(data, MediaType::Image)
            .expect("encryption should succeed");
        let params = DownloadParams::encrypted(
            "/v/t62.7118-24/no-session",
            enc.media_key.as_bytes(),
            enc.file_sha256.as_bytes(),
            enc.file_enc_sha256.as_bytes(),
            data.len() as u64,
            MediaType::Image,
        )
        .unwrap();
        (params, enc.data_to_upload)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn buffered_media_uses_its_runtime_provider_and_authenticates_before_decrypt() {
        use crate::test_utils::crypto::CountingCrypto;
        use std::sync::atomic::Ordering;
        use wacore::runtime::CryptoRuntime;
        let provider = Arc::new(CountingCrypto::default());
        let other = Arc::new(CountingCrypto::default());
        let runtime: Arc<dyn Runtime> = Arc::new(CryptoRuntime::new(
            Arc::new(crate::TokioRuntime),
            provider.clone(),
        ));
        let _other_runtime = CryptoRuntime::new(Arc::new(crate::TokioRuntime), other.clone());
        let original = vec![9; 32 * 1024 + 13];
        let (params, mut encrypted) = encrypted_params(&original);
        let downloader = |body| {
            MediaDownloader::new(
                RoutedHttpClient::new(Vec::new(), (200, body)),
                runtime.clone(),
                MediaRoute::new(vec![MediaHost::new("synthetic.example")]),
            )
        };
        let plain = downloader(encrypted.clone())
            .download(&params, Default::default())
            .await
            .unwrap();
        assert_eq!(plain, original);
        assert_eq!(provider.decrypts.load(Ordering::Relaxed), 1);
        assert_eq!(provider.macs.load(Ordering::Relaxed), 1);
        assert_eq!(other.decrypts.load(Ordering::Relaxed), 0);
        provider.fail_mac.store(true, Ordering::Relaxed);
        assert!(
            downloader(encrypted.clone())
                .download(&params, Default::default())
                .await
                .is_err()
        );
        assert_eq!(provider.decrypts.load(Ordering::Relaxed), 1);
        provider.fail_mac.store(false, Ordering::Relaxed);
        *encrypted.last_mut().unwrap() ^= 1;
        assert!(
            downloader(encrypted)
                .download(&params, Default::default())
                .await
                .is_err()
        );
        assert_eq!(
            provider.decrypts.load(Ordering::Relaxed),
            1,
            "invalid MAC must not invoke CBC"
        );
        assert_eq!(provider.macs.load(Ordering::Relaxed), 3);
    }

    struct CountRuntime {
        inner: crate::TokioRuntime,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Runtime for CountRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(
            &self,
            future: wacore::runtime::BoxFuture<'static, ()>,
        ) -> wacore::runtime::AbortHandle {
            self.inner.spawn(future)
        }
        fn sleep(&self, duration: std::time::Duration) -> wacore::runtime::BoxFuture<'static, ()> {
            self.inner.sleep(duration)
        }
        fn spawn_blocking(
            &self,
            work: Box<dyn FnOnce() + Send + 'static>,
        ) -> wacore::runtime::BoxFuture<'static, ()> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.spawn_blocking(work)
        }
        fn yield_now(&self) -> Option<wacore::runtime::BoxFuture<'static, ()>> {
            self.inner.yield_now()
        }
    }

    struct AsyncBodyHttp {
        body: std::sync::Mutex<Option<wacore::net::AsyncHttpBody>>,
        admission: Option<Arc<tokio::sync::Mutex<()>>>,
    }

    impl AsyncBodyHttp {
        fn new(body: wacore::net::AsyncHttpBody) -> Self {
            Self {
                body: std::sync::Mutex::new(Some(body)),
                admission: None,
            }
        }
    }

    #[async_trait::async_trait]
    impl HttpClient for AsyncBodyHttp {
        async fn execute(
            &self,
            _: crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            panic!("unexpected buffered fallback")
        }

        fn supports_async_streaming(&self) -> bool {
            true
        }

        fn execute_async_streaming(
            &self,
            _: crate::http::HttpRequest,
        ) -> Option<
            wacore::runtime::BoxFuture<
                '_,
                Result<wacore::net::AsyncStreamingHttpResponse, crate::http::HttpError>,
            >,
        > {
            let body = self.body.lock().unwrap().take().unwrap();
            Some(Box::pin(async move {
                Ok(wacore::net::AsyncStreamingHttpResponse::new(200, body))
            }))
        }
        fn streaming_admission(
            &self,
        ) -> Option<
            wacore::runtime::BoxFuture<
                '_,
                Result<wacore::net::StreamingRequestPermit, crate::http::HttpError>,
            >,
        > {
            self.admission.as_ref().map(|gate| {
                Box::pin(async move {
                    Ok(Box::new(gate.clone().lock_owned().await)
                        as wacore::net::StreamingRequestPermit)
                }) as wacore::runtime::BoxFuture<'_, _>
            })
        }
    }

    #[tokio::test]
    async fn public_bounded_download_accepts_async_only_http_client() {
        let plaintext = vec![0x42; 300_017];
        let (params, encrypted) = encrypted_params(&plaintext);
        let limits = DownloadLimits::new(encrypted.len() as u64, plaintext.len() as u64);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = Arc::new(CountRuntime {
            inner: crate::TokioRuntime,
            calls: calls.clone(),
        });
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let permit = gate.clone().lock_owned().await;
        let mut http = AsyncBodyHttp::new(Box::pin(futures::io::Cursor::new(encrypted)));
        http.admission = Some(gate);
        let http = Arc::new(http);
        let downloader = MediaDownloader::with_default_hosts(http.clone(), runtime);

        let mut download = std::pin::pin!(downloader.download(&params, limits));
        assert!(futures::poll!(download.as_mut()).is_pending());
        assert!(http.body.lock().unwrap().is_some());
        drop(permit);
        assert_eq!(download.await.unwrap(), plaintext);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn async_memory_download_writes_verified_tail_on_blocking_worker() {
        use std::io::{Seek, SeekFrom, Write};

        #[derive(Default)]
        struct ThreadCheckedWriter {
            cursor: Cursor<Vec<u8>>,
            last_write: Option<std::thread::ThreadId>,
        }

        impl Write for ThreadCheckedWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.last_write = Some(std::thread::current().id());
                self.cursor.write(bytes)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                self.cursor.flush()
            }
        }

        impl Seek for ThreadCheckedWriter {
            fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
                self.cursor.seek(position)
            }
        }

        impl DownloadWriter for ThreadCheckedWriter {
            fn truncate(&mut self, len: u64) -> std::io::Result<()> {
                self.cursor.truncate(len)
            }
        }

        let caller = std::thread::current().id();
        let plaintext = vec![0x37; 300_017];
        let (params, encrypted) = encrypted_params(&plaintext);
        let response = Box::pin(async move {
            Ok(wacore::net::AsyncStreamingHttpResponse::new(
                200,
                Box::pin(futures::io::Cursor::new(encrypted)),
            ))
        });
        let result = async_streamed_download(
            &crate::TokioRuntime,
            None,
            response,
            (params.media_key().unwrap(), params.app_info()),
            ExpectedMediaHashes::from_downloadable(&params),
            ThreadCheckedWriter::default(),
            std::convert::identity,
        )
        .await;

        let WriterAttempt::Verified(writer) = result else {
            panic!("valid media must be verified");
        };
        assert_eq!(writer.cursor.into_inner(), plaintext);
        assert_ne!(writer.last_write.unwrap(), caller);
    }

    #[tokio::test]
    async fn async_memory_download_distinguishes_exact_wire_limit_from_overflow() {
        let plaintext = b"synthetic media";
        let (params, encrypted) = encrypted_params(plaintext);
        let request =
            DownloadUtils::prepare_download_requests(&params, &MediaRoute::default_hosts())
                .unwrap()
                .remove(0);
        let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
        for overflow in [false, true] {
            let mut body = encrypted.clone();
            if overflow {
                body.push(0);
            }
            let http = AnyHttpClient::erased(Arc::new(AsyncBodyHttp::new(Box::pin(
                futures::io::Cursor::new(body),
            ))));
            let result = streaming_download_and_decrypt_mapped::<_, _, _, AdoptBufferedBody>(
                &http,
                &runtime,
                &request,
                ExpectedMediaHashes {
                    budget: Some(DownloadBudget::cancellable(DownloadLimits::new(
                        encrypted.len() as u64,
                        plaintext.len() as u64,
                    ))),
                    ..ExpectedMediaHashes::from_downloadable(&params)
                },
                MemoryWriter::new(0, None),
                |writer| writer.into_parts().0,
            )
            .await
            .unwrap();
            match (overflow, result) {
                (false, WriterAttempt::Verified(data)) => assert_eq!(data, plaintext),
                (
                    true,
                    WriterAttempt::Failed(
                        _,
                        DownloadRequestError::ResourcePolicy(DownloadPolicyError::LimitExceeded {
                            domain: MediaByteDomain::Wire,
                            ..
                        }),
                    ),
                ) => {}
                _ => panic!("unexpected async download outcome"),
            }
        }
    }

    #[tokio::test]
    async fn async_memory_download_drops_waiting_body_on_cancellation() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct WaitingBody(Arc<AtomicBool>);

        impl futures::io::AsyncRead for WaitingBody {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &mut [u8],
            ) -> std::task::Poll<std::io::Result<usize>> {
                std::task::Poll::Pending
            }
        }

        impl Drop for WaitingBody {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        let released = Arc::new(AtomicBool::new(false));
        let http = AnyHttpClient::erased(Arc::new(AsyncBodyHttp::new(Box::pin(WaitingBody(
            released.clone(),
        )))));
        let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
        let (params, _) = encrypted_params(b"synthetic media");
        let request =
            DownloadUtils::prepare_download_requests(&params, &MediaRoute::default_hosts())
                .unwrap()
                .remove(0);
        let mut attempt = Box::pin(streaming_download_and_decrypt_mapped::<
            _,
            _,
            _,
            AdoptBufferedBody,
        >(
            &http,
            &runtime,
            &request,
            ExpectedMediaHashes::from_downloadable(&params),
            MemoryWriter::new(0, None),
            std::convert::identity,
        ));
        assert!(futures::poll!(attempt.as_mut()).is_pending());
        assert!(!released.load(Ordering::Acquire));
        drop(attempt);
        assert!(released.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn async_memory_download_authenticates_fragmented_loopback_body() {
        loopback_media_download(false).await;
    }

    #[tokio::test]
    async fn async_memory_download_closes_loopback_socket_on_cancellation() {
        loopback_media_download(true).await;
    }

    async fn loopback_media_download(cancel: bool) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        struct LoopbackHttp(std::net::SocketAddr, Arc<tokio::sync::Notify>);
        struct LoopbackBody(tokio::net::TcpStream, Arc<tokio::sync::Notify>);

        impl futures::io::AsyncRead for LoopbackBody {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                cx: &mut std::task::Context<'_>,
                buf: &mut [u8],
            ) -> std::task::Poll<std::io::Result<usize>> {
                use std::task::{Poll, ready};
                let this = self.get_mut();
                this.1.notify_one();
                let mut read = tokio::io::ReadBuf::new(buf);
                ready!(tokio::io::AsyncRead::poll_read(
                    std::pin::Pin::new(&mut this.0),
                    cx,
                    &mut read,
                ))?;
                Poll::Ready(Ok(read.filled().len()))
            }
        }

        #[async_trait::async_trait]
        impl HttpClient for LoopbackHttp {
            async fn execute(
                &self,
                _: crate::http::HttpRequest,
            ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
                panic!("unexpected buffered fallback")
            }

            fn supports_async_streaming(&self) -> bool {
                true
            }

            fn execute_async_streaming(
                &self,
                _: crate::http::HttpRequest,
            ) -> Option<
                wacore::runtime::BoxFuture<
                    '_,
                    Result<wacore::net::AsyncStreamingHttpResponse, crate::http::HttpError>,
                >,
            > {
                Some(Box::pin(async {
                    let mut stream = tokio::net::TcpStream::connect(self.0).await?;
                    stream
                        .write_all(b"GET /media HTTP/1.1\r\nHost: localhost\r\n\r\n")
                        .await?;
                    let mut header = Vec::new();
                    while !header.ends_with(b"\r\n\r\n") {
                        if header.len() >= 256 {
                            return Err(std::io::Error::other("unexpected fixture response").into());
                        }
                        header.push(stream.read_u8().await?);
                    }
                    if !header.starts_with(b"HTTP/1.1 200 OK\r\n") {
                        return Err(std::io::Error::other("expected HTTP 200").into());
                    }
                    Ok(wacore::net::AsyncStreamingHttpResponse::new(
                        200,
                        Box::pin(LoopbackBody(stream, self.1.clone())),
                    ))
                }))
            }
        }

        let plaintext = vec![0x42; 20_000];
        let (params, ciphertext) = encrypted_params(&plaintext);
        let wire_len = ciphertext.len() as u64;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(request.len() < 256);
                request.push(stream.read_u8().await.unwrap());
            }
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {wire_len}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            if cancel {
                let mut byte = [0; 1];
                let n =
                    tokio::time::timeout(std::time::Duration::from_secs(5), stream.read(&mut byte))
                        .await
                        .expect("client closed its waiting socket")
                        .unwrap();
                assert_eq!(n, 0);
                return;
            }
            for chunk in ciphertext.chunks(127) {
                stream.write_all(chunk).await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        let request =
            DownloadUtils::prepare_download_requests(&params, &MediaRoute::default_hosts())
                .unwrap()
                .remove(0);
        let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
        let reading = Arc::new(tokio::sync::Notify::new());
        let http = AnyHttpClient::erased(Arc::new(LoopbackHttp(address, reading.clone())));
        let mut attempt = Box::pin(streaming_download_and_decrypt_mapped::<
            _,
            _,
            _,
            AdoptBufferedBody,
        >(
            &http,
            &runtime,
            &request,
            ExpectedMediaHashes {
                budget: Some(DownloadBudget::cancellable(DownloadLimits::new(
                    wire_len,
                    plaintext.len() as u64,
                ))),
                ..ExpectedMediaHashes::from_downloadable(&params)
            },
            MemoryWriter::new(0, None),
            |writer| writer.into_parts().0,
        ));
        let timeout = std::time::Duration::from_secs(5);
        if cancel {
            tokio::time::timeout(timeout, async {
                tokio::select! {
                    _ = attempt.as_mut() => panic!("response should still be waiting for data"),
                    _ = reading.notified() => {}
                }
            })
            .await
            .unwrap();
            drop(attempt);
        } else {
            let result = tokio::time::timeout(timeout, attempt)
                .await
                .unwrap()
                .unwrap();
            let WriterAttempt::Verified(actual) = result else {
                panic!("expected verified media");
            };
            assert_eq!(actual, plaintext);
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn bounded_downloads_count_actual_bytes_and_stop_host_failover() {
        let data = vec![0x53; 24 * 1024 + 13];
        let (mut params, encrypted) = encrypted_params(&data);
        for declared in [0, 1, u64::MAX] {
            params.file_length = declared;
            for (wire, plain, domain) in [
                (
                    encrypted.len() as u64 - 1,
                    data.len() as u64,
                    MediaByteDomain::Wire,
                ),
                (
                    encrypted.len() as u64,
                    data.len() as u64 - 1,
                    MediaByteDomain::Plaintext,
                ),
            ] {
                let http = RoutedHttpClient::streaming(Vec::new(), (200, encrypted.clone()));
                let dl = downloader(http.clone(), &["first.example", "second.example"]);
                let error = dl
                    .download(&params, DownloadLimits::new(wire, plain))
                    .await
                    .unwrap_err();
                assert!(
                    matches!(error, MediaDownloadError::ResourcePolicy(DownloadPolicyError::LimitExceeded { domain: actual, .. }) if actual == domain)
                );
                assert_eq!(http.urls().len(), 1);
            }
            let http = RoutedHttpClient::streaming(Vec::new(), (200, encrypted.clone()));
            let dl = downloader(http, &["cdn.example"]);
            let out = dl
                .download(
                    &params,
                    DownloadLimits::new(encrypted.len() as u64, data.len() as u64),
                )
                .await
                .unwrap();
            assert_eq!(out, data);
        }
    }

    #[tokio::test]
    async fn wire_budget_also_bounds_speculative_output_capacity() {
        use sha2::{Digest, Sha256};
        let data = b"small media";
        let params =
            DownloadParams::plaintext("/small", &Sha256::digest(data), u64::MAX, MediaType::Image)
                .unwrap();
        let http = RoutedHttpClient::streaming(Vec::new(), (200, data.to_vec()));
        let dl = downloader(http, &["cdn.example"]);
        let output = dl
            .download(&params, DownloadLimits::new(data.len() as u64, u64::MAX))
            .await
            .unwrap();
        assert_eq!(output, data);
        assert!(
            output.capacity() <= data.len(),
            "a bogus declared size must not reserve more output than the wire budget can produce"
        );
    }

    #[tokio::test]
    async fn unbounded_download_releases_speculative_capacity_beyond_the_body() {
        use sha2::{Digest, Sha256};
        let data = b"small media";
        let params = DownloadParams::plaintext(
            "/small",
            &Sha256::digest(data),
            4 * 1024 * 1024,
            MediaType::Image,
        )
        .unwrap();
        let http = RoutedHttpClient::streaming(Vec::new(), (200, data.to_vec()));
        let dl = downloader(http, &["cdn.example"]);
        let output = dl
            .download(&params, DownloadLimits::default())
            .await
            .unwrap();
        assert_eq!(output, data);
        assert!(
            output.capacity() < 64 * 1024,
            "a bogus declared size must not stay reserved in the returned buffer, capacity={}",
            output.capacity()
        );
    }

    #[tokio::test]
    async fn prepared_buffered_download_reuses_admissible_body_capacity() {
        struct OwnedBody(Mutex<Option<Vec<u8>>>);

        #[async_trait::async_trait]
        impl HttpClient for OwnedBody {
            async fn execute(
                &self,
                _: crate::http::HttpRequest,
            ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
                Ok(crate::http::HttpResponse::new(
                    200,
                    self.0.lock().await.take().expect("single buffered request"),
                ))
            }
        }

        let data = vec![42; 96 * 1024];
        let (params, encrypted) = encrypted_params(&data);
        let wire_len = encrypted.len();
        for (capacity, limit, reuses) in [
            (wire_len, wire_len, true),
            (wire_len, data.len(), false),
            (wire_len * 2, wire_len * 2, false),
        ] {
            let mut body = Vec::with_capacity(capacity);
            body.extend_from_slice(&encrypted);
            let body_ptr = body.as_ptr() as usize;
            let http = Arc::new(OwnedBody(Mutex::new(Some(body))));
            let client =
                crate::test_utils::create_test_client_with_http("prepared-owned-body", http).await;
            *client.media_conn.write().await = Some(media_conn("auth", &["cdn.example"]));
            let memory = memory::MemoryBudget::new(limit);
            let writer = client
                .prepare_memory_download(&params, memory.clone())
                .unwrap();
            let output = client
                .download_prepared_memory(&params, writer)
                .await
                .unwrap();
            assert_eq!(output.as_ref(), data);
            assert_eq!(output.as_ptr() as usize == body_ptr, reuses);
            let retained = output.slice(..1);
            drop(output);
            assert_eq!(memory.used(), if reuses { capacity } else { data.len() });
            drop(retained);
            assert_eq!(memory.used(), 0);
        }
    }

    #[tokio::test]
    async fn prepared_memory_downloads_support_both_http_contracts() {
        let data = b"synthetic app-state blob";
        let (mut params, encrypted) = encrypted_params(data);
        for streaming in [false, true] {
            for declared in [0, 1, data.len() as u64] {
                params.file_length = declared;
                let http = if streaming {
                    RoutedHttpClient::streaming(Vec::new(), (200, encrypted.clone()))
                } else {
                    RoutedHttpClient::new(Vec::new(), (200, encrypted.clone()))
                };
                let adapter: Arc<dyn HttpClient> = if streaming {
                    http.clone()
                } else {
                    Arc::new(BufferedOnlyHttp(http.clone()))
                };
                let client =
                    crate::test_utils::create_test_client_with_http("prepared-memory", adapter)
                        .await;
                *client.media_conn.write().await = Some(media_conn("auth", &["cdn.example"]));
                let memory = memory::MemoryBudget::new(data.len());
                let writer = client
                    .prepare_memory_download(&params, memory.clone())
                    .unwrap();
                let out = client
                    .download_prepared_memory(&params, writer)
                    .await
                    .unwrap();
                assert_eq!(out.as_ref(), data);
                assert_eq!(http.urls().len(), 1);
                assert_eq!(memory.used(), data.len());
                let retained = out.slice(1..2);
                drop(out);
                assert_eq!(memory.used(), data.len());
                drop(retained);
                assert_eq!(memory.used(), 0);
            }
        }
    }

    #[tokio::test]
    async fn prepared_memory_downloads_preserve_quota_failures() {
        let data = b"synthetic quota boundary";
        let (mut params, encrypted) = encrypted_params(data);
        for streaming in [false, true] {
            let http = if streaming {
                RoutedHttpClient::streaming(Vec::new(), (200, encrypted.clone()))
            } else {
                RoutedHttpClient::new(Vec::new(), (200, encrypted.clone()))
            };
            let client = crate::test_utils::create_test_client_with_http(
                "prepared-memory-quota",
                http.clone(),
            )
            .await;
            *client.media_conn.write().await =
                Some(media_conn("auth", &["first.example", "second.example"]));
            let memory = memory::MemoryBudget::new(data.len() - 1);
            params.file_length = data.len() as u64;
            assert!(matches!(
                client.prepare_memory_download(&params, memory.clone()),
                Err(ClientDownloadError::ResourcePolicy(
                    DownloadPolicyError::MemoryBudgetExceeded { .. }
                ))
            ));
            assert!(http.urls().is_empty());
            assert_eq!(memory.used(), 0);
            params.file_length = 0;
            let writer = client
                .prepare_memory_download(&params, memory.clone())
                .unwrap();
            let error = client
                .download_prepared_memory(&params, writer)
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                ClientDownloadError::ResourcePolicy(
                    DownloadPolicyError::MemoryBudgetExceeded { .. }
                )
            ));
            assert_eq!(
                http.urls().len(),
                1,
                "quota failure must not retry another host"
            );
            assert_eq!(memory.used(), 0);
        }
    }

    #[tokio::test]
    async fn prepared_memory_downloads_retry_and_release_failed_attempts() {
        let data = b"synthetic authenticated body";
        let (params, encrypted) = encrypted_params(data);
        let mut corrupt = encrypted.clone();
        corrupt[0] ^= 1;
        for streaming in [false, true] {
            for (status, body) in [(200, corrupt.clone()), (503, Vec::new())] {
                for recover in [false, true] {
                    let routes = vec![("first.example", status, body.clone())];
                    let fallback = if recover {
                        (200, encrypted.clone())
                    } else {
                        (status, body.clone())
                    };
                    let http = if streaming {
                        RoutedHttpClient::streaming(routes, fallback)
                    } else {
                        RoutedHttpClient::new(routes, fallback)
                    };
                    let client = crate::test_utils::create_test_client_with_http(
                        "prepared-memory-retry",
                        http.clone(),
                    )
                    .await;
                    *client.media_conn.write().await =
                        Some(media_conn("auth", &["first.example", "second.example"]));
                    let memory = memory::MemoryBudget::new(data.len());
                    let writer = client
                        .prepare_memory_download(&params, memory.clone())
                        .unwrap();
                    let result = client.download_prepared_memory(&params, writer).await;
                    if recover {
                        assert_eq!(result.unwrap().as_ref(), data);
                    } else {
                        let error = result.unwrap_err();
                        assert!(matches!(error, ClientDownloadError::HostsUnreachable(_)));
                        assert_eq!(error.http_status(), (status == 503).then_some(503));
                    }
                    assert_eq!(http.urls().len(), 2);
                    assert_eq!(memory.used(), 0);
                }
            }
        }
    }

    #[tokio::test]
    async fn prepared_memory_download_releases_quota_after_buffered_transport_failure() {
        let (params, _) = encrypted_params(b"synthetic transport failure");
        let client =
            crate::test_utils::create_test_client_with_failing_http("prepared-transport").await;
        *client.media_conn.write().await = Some(media_conn("auth", &["cdn.example"]));
        let memory = memory::MemoryBudget::new(64);
        let writer = client
            .prepare_memory_download(&params, memory.clone())
            .unwrap();
        let error = client
            .download_prepared_memory(&params, writer)
            .await
            .unwrap_err();
        assert!(matches!(error, ClientDownloadError::HostsUnreachable(_)));
        assert_eq!(error.http_status(), None);
        assert_eq!(memory.used(), 0);
    }

    #[tokio::test]
    async fn cancellation_only_buffered_download_stops_before_http() {
        let (params, encrypted) = encrypted_params(b"cancelled");
        let http = RoutedHttpClient::new(Vec::new(), (200, encrypted));
        let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
        let adapter = AnyHttpClient::erased(http.clone());
        let budget = DownloadBudget::cancellable(DownloadLimits::default());
        budget.cancel();
        let request = plaintext_request("https://cdn.example/cancelled".into());
        let (_, result) = streaming_download_and_decrypt(
            &adapter,
            &runtime,
            &request,
            ExpectedMediaHashes {
                budget: Some(budget),
                ..ExpectedMediaHashes::from_downloadable(&params)
            },
            Cursor::new(Vec::new()),
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(DownloadRequestError::ResourcePolicy(
                DownloadPolicyError::Cancelled
            ))
        ));
        assert!(http.urls().is_empty());
    }

    #[tokio::test]
    async fn cancellation_during_buffered_http_prevents_output_publication() {
        struct CancelResponse(DownloadBudget);
        #[async_trait::async_trait]
        impl HttpClient for CancelResponse {
            async fn execute(
                &self,
                _: crate::http::HttpRequest,
            ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
                self.0.cancel();
                Ok(crate::http::HttpResponse::new(200, b"download me".to_vec()))
            }
        }
        let budget = DownloadBudget::cancellable(DownloadLimits::default());
        let adapter = AnyHttpClient::erased(Arc::new(CancelResponse(budget.clone())));
        let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
        let request = plaintext_request("https://cdn.example/cancelled".into());
        let (writer, result) = streaming_download_and_decrypt(
            &adapter,
            &runtime,
            &request,
            ExpectedMediaHashes {
                budget: Some(budget),
                ..Default::default()
            },
            Cursor::new(Vec::new()),
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(DownloadRequestError::ResourcePolicy(
                DownloadPolicyError::Cancelled
            ))
        ));
        assert!(writer.into_inner().is_empty());
    }

    #[tokio::test]
    async fn bounded_buffered_adapter_is_rejected_before_http() {
        let (params, encrypted) = encrypted_params(b"bounded");
        let http = RoutedHttpClient::new(Vec::new(), (200, encrypted));
        let dl = downloader(http.clone(), &["cdn.example"]);
        assert!(matches!(
            dl.download(&params, DownloadLimits::new(100, 100)).await,
            Err(MediaDownloadError::ResourcePolicy(
                DownloadPolicyError::StreamingRequired
            ))
        ));
        assert!(http.urls().is_empty());
        let mut sink = SharedWriter::new();
        sink.write_all(b"stale output").unwrap();
        let error = dl
            .download_to_writer(&params, sink.clone(), DownloadLimits::new(100, 100))
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            MediaDownloadError::ResourcePolicy(DownloadPolicyError::StreamingRequired)
        ));
        assert!(sink.contents().is_empty());
        assert!(http.urls().is_empty());
    }

    #[tokio::test]
    async fn bounded_writer_failure_cleans_unverified_output() {
        let data = vec![8; 24 * 1024];
        let (params, encrypted) = encrypted_params(&data);
        let http = RoutedHttpClient::streaming(Vec::new(), (200, encrypted.clone()));
        let dl = downloader(http.clone(), &["first.example", "second.example"]);
        let sink = SharedWriter::new();
        let error = dl
            .download_to_writer(
                &params,
                sink.clone(),
                DownloadLimits::new(encrypted.len() as u64, 8192),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            MediaDownloadError::ResourcePolicy(DownloadPolicyError::LimitExceeded {
                domain: MediaByteDomain::Plaintext,
                ..
            })
        ));
        assert!(sink.contents().is_empty());
        assert_eq!(http.urls().len(), 1);
    }

    #[tokio::test]
    async fn bounded_plaintext_and_absent_lengths_still_verify_integrity() {
        use sha2::{Digest, Sha256};
        let data = b"synthetic plaintext";
        let params =
            DownloadParams::plaintext("/plain", &Sha256::digest(data), 0, MediaType::Image)
                .unwrap();
        let http = RoutedHttpClient::streaming(Vec::new(), (200, data.to_vec()));
        let dl = downloader(http, &["cdn.example"]);
        let out = dl
            .download_to_writer(
                &params,
                Cursor::new(vec![9; 100]),
                DownloadLimits::new(data.len() as u64, data.len() as u64),
            )
            .await
            .unwrap();
        assert_eq!(out.into_inner(), data);

        let encrypted = wacore::upload::encrypt_media(data, MediaType::MusicArtwork).unwrap();
        let mut metadata = wa::EmbeddedMusic::default();
        metadata.artwork_direct_path = Some("/artwork".into());
        metadata.artwork_media_key = Some(encrypted.media_key.as_bytes().to_vec());
        metadata.artwork_sha256 = Some(encrypted.file_sha256.as_bytes().to_vec());
        metadata.artwork_enc_sha256 = Some(encrypted.file_enc_sha256.as_bytes().to_vec());
        assert_eq!(metadata.file_length(), None);
        let limits = DownloadLimits::new(encrypted.data_to_upload.len() as u64, data.len() as u64);
        let http = RoutedHttpClient::streaming(Vec::new(), (200, encrypted.data_to_upload.clone()));
        let dl = downloader(http, &["cdn.example"]);
        assert_eq!(dl.download(&metadata, limits).await.unwrap(), data);
        metadata.artwork_sha256.as_mut().unwrap()[0] ^= 1;
        let error = dl.download(&metadata, limits).await.unwrap_err();
        assert!(error.sources().any(|cause| matches!(
            cause.downcast_ref::<MediaDecryptionError>(),
            Some(MediaDecryptionError::PlaintextSha256Mismatch)
        )));
    }

    #[tokio::test]
    async fn failed_attempts_cannot_reset_the_wire_budget() {
        let data = vec![3; 8192];
        let (params, encrypted) = encrypted_params(&data);
        let mut damaged = encrypted.clone();
        *damaged.last_mut().unwrap() ^= 1;
        let http = RoutedHttpClient::streaming(
            vec![("first.example", 200, damaged)],
            (200, encrypted.clone()),
        );
        let dl = downloader(http.clone(), &["first.example", "second.example"]);
        let error = dl
            .download(
                &params,
                DownloadLimits::new(encrypted.len() as u64, u64::MAX),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            MediaDownloadError::ResourcePolicy(DownloadPolicyError::LimitExceeded {
                domain: MediaByteDomain::Wire,
                ..
            })
        ));
        assert_eq!(http.urls().len(), 2);
    }

    #[tokio::test]
    async fn adapter_policy_errors_keep_transport_origin_and_host_failover() {
        use std::io::Read;
        struct AdapterReader;
        impl Read for AdapterReader {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other(DownloadPolicyError::LimitExceeded {
                    domain: MediaByteDomain::Wire,
                    limit: 1,
                }))
            }
        }
        struct AdapterHttp {
            body: Vec<u8>,
            calls: std::sync::Mutex<usize>,
            recover: bool,
        }
        #[async_trait::async_trait]
        impl HttpClient for AdapterHttp {
            async fn execute(
                &self,
                _: crate::http::HttpRequest,
            ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
                unreachable!("streaming fixture")
            }
            fn supports_streaming(&self) -> bool {
                true
            }
            fn execute_streaming(
                &self,
                _: crate::http::HttpRequest,
            ) -> Result<wacore::net::StreamingHttpResponse, crate::http::HttpError> {
                let mut calls = self.calls.lock().unwrap();
                *calls += 1;
                let reader: Box<dyn Read + Send> = if *calls > 1 && self.recover {
                    Box::new(Cursor::new(self.body.clone()))
                } else {
                    Box::new(AdapterReader)
                };
                Ok(wacore::net::StreamingHttpResponse::new(200, reader))
            }
        }
        for limits in [DownloadLimits::default(), DownloadLimits::new(100, 100)] {
            for recover in [false, true] {
                let data = b"adapter retry";
                let (params, encrypted) = encrypted_params(data);
                let http = Arc::new(AdapterHttp {
                    body: encrypted,
                    calls: std::sync::Mutex::new(0),
                    recover,
                });
                let dl = MediaDownloader::new(
                    http.clone(),
                    Arc::new(crate::TokioRuntime),
                    MediaRoute::new(vec![
                        MediaHost::new("first.example"),
                        MediaHost::new("second.example"),
                    ]),
                );
                let result = dl.download(&params, limits).await;
                if recover {
                    assert_eq!(result.unwrap(), data);
                } else {
                    assert!(matches!(
                        result,
                        Err(MediaDownloadError::HostsUnreachable(_))
                    ));
                }
                assert_eq!(*http.calls.lock().unwrap(), 2);
            }
        }
    }

    #[tokio::test]
    async fn zero_progress_writer_is_terminal_and_keeps_write_zero_cause() {
        #[derive(Debug)]
        struct NoProgress(SharedWriter);
        impl Write for NoProgress {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Ok(0)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl Seek for NoProgress {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.0.seek(pos)
            }
        }
        impl DownloadWriter for NoProgress {
            fn truncate(&mut self, len: u64) -> std::io::Result<()> {
                self.0.truncate(len)
            }
        }
        for limits in [DownloadLimits::default(), DownloadLimits::new(100, 100)] {
            let (params, encrypted) = encrypted_params(b"zero progress");
            let http = RoutedHttpClient::streaming(Vec::new(), (200, encrypted));
            let dl = downloader(http.clone(), &["first.example", "second.example"]);
            let error = dl
                .download_to_writer(&params, NoProgress(SharedWriter::new()), limits)
                .await
                .unwrap_err();
            let MediaDownloadError::WriterIo(source) = error else {
                panic!("zero progress must remain a local sink failure");
            };
            assert_eq!(
                find_cause::<std::io::Error>(&source).unwrap().kind(),
                std::io::ErrorKind::WriteZero
            );
            assert_eq!(
                http.urls().len(),
                1,
                "a sink failure must not retry another host"
            );
        }
    }

    #[test]
    fn sink_policy_error_still_has_writer_origin() {
        struct PolicySink;
        impl Write for PolicySink {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other(DownloadPolicyError::Cancelled))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let error = WriterIoOrigin(&mut PolicySink)
            .write_all(b"media")
            .unwrap_err();
        let DownloadRequestError::WriterIo(source) = DownloadRequestError::streamed_io(error)
        else {
            panic!("a sink's policy error must remain a writer failure");
        };
        assert_eq!(
            find_cause::<std::io::Error>(&source)
                .unwrap()
                .get_ref()
                .unwrap()
                .downcast_ref::<DownloadPolicyError>(),
            Some(&DownloadPolicyError::Cancelled)
        );
    }

    #[tokio::test]
    async fn mapped_download_finalizes_only_verified_output_on_the_worker() {
        #[derive(Clone, Copy)]
        enum Case {
            Valid,
            BadMac,
            BadEncryptedHash,
            BadPlaintextHash,
        }

        let caller = std::thread::current().id();
        for streaming in [false, true] {
            for case in [
                Case::Valid,
                Case::BadMac,
                Case::BadEncryptedHash,
                Case::BadPlaintextHash,
            ] {
                let plaintext = vec![0x59; 20_000];
                let (mut params, mut body) = encrypted_params(&plaintext);
                match case {
                    Case::Valid => {}
                    Case::BadMac => body[8192] ^= 1,
                    Case::BadEncryptedHash => {
                        params.file_enc_sha256 = params.file_enc_sha256.map(|hash| {
                            let mut bytes = *hash.as_bytes();
                            bytes[0] ^= 1;
                            FileEncSha256::from_bytes(bytes)
                        })
                    }
                    Case::BadPlaintextHash => {
                        let mut bytes = *params.file_sha256.as_bytes();
                        bytes[0] ^= 1;
                        params.file_sha256 = FileSha256::from_bytes(bytes);
                    }
                }
                let request =
                    DownloadUtils::prepare_download_requests(&params, &MediaRoute::default_hosts())
                        .unwrap()
                        .remove(0);
                let http = AnyHttpClient::erased(if streaming {
                    RoutedHttpClient::streaming(Vec::new(), (200, body))
                } else {
                    RoutedHttpClient::new(Vec::new(), (200, body))
                });
                let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
                let finished = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let observed = finished.clone();
                let attempt = streaming_download_and_decrypt_mapped::<_, _, _, WriteBufferedBody>(
                    &http,
                    &runtime,
                    &request,
                    ExpectedMediaHashes::from_downloadable(&params),
                    Cursor::new(Vec::new()),
                    move |writer| {
                        observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        (writer.into_inner(), std::thread::current().id())
                    },
                )
                .await
                .unwrap();
                match (case, attempt) {
                    (Case::Valid, WriterAttempt::Verified((bytes, worker))) => {
                        assert_eq!(bytes, plaintext);
                        assert_ne!(worker, caller);
                        assert_eq!(finished.load(std::sync::atomic::Ordering::SeqCst), 1);
                    }
                    (case, WriterAttempt::Failed(_, error)) => {
                        assert_eq!(finished.load(std::sync::atomic::Ordering::SeqCst), 0);
                        let error = error.into_cause();
                        assert!(matches!(
                            (case, find_cause::<MediaDecryptionError>(&error)),
                            (Case::BadMac, Some(MediaDecryptionError::InvalidMac))
                                | (
                                    Case::BadEncryptedHash,
                                    Some(MediaDecryptionError::EncryptedSha256Mismatch)
                                )
                                | (
                                    Case::BadPlaintextHash,
                                    Some(MediaDecryptionError::PlaintextSha256Mismatch)
                                )
                        ));
                    }
                    _ => panic!("unverified output was finalized"),
                }
            }
        }
    }

    #[tokio::test]
    async fn failed_final_rewind_never_finalizes_output() {
        struct RejectFinalRewind {
            inner: Cursor<Vec<u8>>,
            seeks: usize,
        }
        impl Write for RejectFinalRewind {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.inner.write(bytes)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.inner.flush()
            }
        }
        impl Seek for RejectFinalRewind {
            fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
                self.seeks += 1;
                if self.seeks == 2 {
                    return Err(std::io::Error::other("synthetic final rewind failure"));
                }
                self.inner.seek(position)
            }
        }
        impl DownloadWriter for RejectFinalRewind {
            fn truncate(&mut self, len: u64) -> std::io::Result<()> {
                self.inner.truncate(len)
            }
        }
        for streaming in [false, true] {
            let (params, body) = encrypted_params(b"verified but not finalized");
            let request =
                DownloadUtils::prepare_download_requests(&params, &MediaRoute::default_hosts())
                    .unwrap()
                    .remove(0);
            let http = AnyHttpClient::erased(if streaming {
                RoutedHttpClient::streaming(Vec::new(), (200, body))
            } else {
                RoutedHttpClient::new(Vec::new(), (200, body))
            });
            let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
            let attempt = streaming_download_and_decrypt_mapped::<_, _, _, WriteBufferedBody>(
                &http,
                &runtime,
                &request,
                ExpectedMediaHashes::from_downloadable(&params),
                RejectFinalRewind {
                    inner: Cursor::new(Vec::new()),
                    seeks: 0,
                },
                |_| panic!("a failed rewind must not finalize output"),
            )
            .await
            .unwrap();
            let WriterAttempt::Failed(_, DownloadRequestError::WriterIo(error)) = attempt else {
                panic!("final rewind failure lost its writer classification");
            };
            assert_eq!(
                find_cause::<std::io::Error>(&error).unwrap().kind(),
                std::io::ErrorKind::Other
            );
        }
    }

    #[tokio::test]
    async fn cancellation_during_writer_io_stops_at_next_boundary() {
        struct CancelOnWrite {
            sink: SharedWriter,
            budget: DownloadBudget,
            seeks: usize,
            cancel_on_truncate: bool,
        }
        impl Write for CancelOnWrite {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                let result = self.sink.write(bytes);
                if !self.cancel_on_truncate {
                    self.budget.cancel();
                }
                result
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.sink.flush()
            }
        }
        impl Seek for CancelOnWrite {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.seeks += 1;
                self.sink.seek(pos)
            }
        }
        impl DownloadWriter for CancelOnWrite {
            fn truncate(&mut self, len: u64) -> std::io::Result<()> {
                let result = self.sink.truncate(len);
                if self.cancel_on_truncate {
                    self.budget.cancel();
                }
                result
            }
        }
        for cancel_on_truncate in [true, false] {
            let (params, encrypted) = encrypted_params(b"final chunk");
            let request =
                DownloadUtils::prepare_download_requests(&params, &MediaRoute::default_hosts())
                    .unwrap()
                    .remove(0);
            let http = RoutedHttpClient::streaming(Vec::new(), (200, encrypted));
            let http_client = AnyHttpClient::erased(http.clone());
            let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
            let budget = DownloadBudget::new(DownloadLimits::new(100, 100));
            let writer = CancelOnWrite {
                sink: SharedWriter::new(),
                budget: budget.clone(),
                seeks: 0,
                cancel_on_truncate,
            };
            let (writer, result) = streaming_download_and_decrypt(
                &http_client,
                &runtime,
                &request,
                ExpectedMediaHashes {
                    budget: Some(budget),
                    ..ExpectedMediaHashes::from_downloadable(&params)
                },
                writer,
            )
            .await
            .unwrap();
            assert!(matches!(
                result,
                Err(DownloadRequestError::ResourcePolicy(
                    DownloadPolicyError::Cancelled
                ))
            ));
            let expected = usize::from(!cancel_on_truncate);
            assert_eq!(
                writer.seeks, expected,
                "no seek may start after cancellation"
            );
            assert_eq!(
                http.urls().len(),
                expected,
                "cancellation during clearing must prevent HTTP"
            );
        }
    }

    #[tokio::test]
    async fn cancelled_queued_download_preserves_sink_and_does_not_start_http() {
        let (params, encrypted) = encrypted_params(b"cancelled before start");
        let request =
            DownloadUtils::prepare_download_requests(&params, &MediaRoute::default_hosts())
                .unwrap()
                .remove(0);
        let http = RoutedHttpClient::streaming(Vec::new(), (200, encrypted));
        let http_client = AnyHttpClient::erased(http.clone());
        let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
        let budget = DownloadBudget::new(DownloadLimits::new(100, 100));
        budget.cancel();
        let mut writer = SharedWriter::new();
        writer.write_all(b"original output").unwrap();
        let (writer, result) = streaming_download_and_decrypt(
            &http_client,
            &runtime,
            &request,
            ExpectedMediaHashes {
                budget: Some(budget),
                ..ExpectedMediaHashes::from_downloadable(&params)
            },
            writer,
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(DownloadRequestError::ResourcePolicy(
                DownloadPolicyError::Cancelled
            ))
        ));
        assert_eq!(writer.contents(), b"original output");
        assert!(http.urls().is_empty());
    }

    struct GatedBody {
        bytes: Cursor<Vec<u8>>,
        reads: usize,
        reads_total: Arc<std::sync::atomic::AtomicUsize>,
        consumed: Arc<std::sync::atomic::AtomicUsize>,
        started: std::sync::mpsc::Sender<()>,
        resume: std::sync::mpsc::Receiver<()>,
        finished: std::sync::mpsc::Sender<()>,
    }

    impl std::io::Read for GatedBody {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            self.reads_total
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.reads == 2 {
                let _ = self.started.send(());
                self.resume
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .expect("test must release the gated read");
            }
            let n = self.bytes.read(out)?;
            self.consumed
                .fetch_add(n, std::sync::atomic::Ordering::SeqCst);
            Ok(n)
        }
    }

    impl Drop for GatedBody {
        fn drop(&mut self) {
            let _ = self.finished.send(());
        }
    }

    struct GatedHttp {
        body: std::sync::Mutex<Option<GatedBody>>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl HttpClient for GatedHttp {
        async fn execute(
            &self,
            _: crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            unreachable!("gated downloads must stream")
        }

        fn supports_streaming(&self) -> bool {
            true
        }

        fn execute_streaming(
            &self,
            _: crate::http::HttpRequest,
        ) -> Result<wacore::net::StreamingHttpResponse, crate::http::HttpError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match self.body.lock().unwrap().take() {
                Some(body) => Ok(wacore::net::StreamingHttpResponse::new(200, Box::new(body))),
                None => Ok(wacore::net::StreamingHttpResponse::new(
                    500,
                    Box::new(Cursor::new(Vec::new())),
                )),
            }
        }
    }

    async fn run_gated_writer_download(
        use_client: bool,
        limits: DownloadLimits,
        drop_future: bool,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;

        let plaintext = vec![7u8; 32 * 1024];
        let (params, encrypted) = encrypted_params(&plaintext);
        let wire_len = encrypted.len();
        let (started_tx, started_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let consumed = Arc::new(AtomicUsize::new(0));
        let reads_total = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let http = Arc::new(GatedHttp {
            body: std::sync::Mutex::new(Some(GatedBody {
                bytes: Cursor::new(encrypted),
                reads: 0,
                reads_total: reads_total.clone(),
                consumed: consumed.clone(),
                started: started_tx,
                resume: resume_rx,
                finished: finished_tx,
            })),
            calls: calls.clone(),
        });
        let sink = SharedWriter::new();
        let writer = sink.clone();
        let hosts = ["first.example.com", "second.example.com"];
        let task = if use_client {
            let client = crate::test_utils::create_test_client_with_http(
                "gated-writer-download",
                http.clone(),
            )
            .await;
            *client.media_conn.write().await = Some(media_conn("auth", &hosts));
            tokio::spawn(async move {
                client
                    .download_to_writer(&params, writer, limits)
                    .await
                    .map_err(|error| format!("{error:?}"))
            })
        } else {
            let dl = MediaDownloader::new(
                http,
                Arc::new(crate::TokioRuntime),
                MediaRoute::new(hosts.iter().copied().map(MediaHost::new).collect()),
            );
            tokio::spawn(async move {
                dl.download_to_writer(&params, writer, limits)
                    .await
                    .map_err(|error| format!("{error:?}"))
            })
        };
        tokio::task::spawn_blocking(move || {
            started_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
        })
        .await
        .unwrap();
        let before = sink.contents();
        assert!(
            !before.is_empty() && before.len() < plaintext.len(),
            "first chunk reaches the unverified sink before the gate"
        );
        let completed = if drop_future {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            resume_tx.send(()).unwrap();
            None
        } else {
            resume_tx.send(()).unwrap();
            Some(task.await.unwrap().unwrap())
        };
        tokio::task::spawn_blocking(move || {
            finished_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "exactly one attempt");
        if drop_future {
            assert_eq!(
                reads_total.load(Ordering::SeqCst),
                2,
                "the blocked read returns and no third read executes"
            );
            assert_eq!(
                sink.contents(),
                before,
                "no chunk is published after the future is dropped"
            );
            assert!(
                consumed.load(Ordering::SeqCst) < wire_len,
                "the full body is not read after the future is dropped"
            );
        } else {
            let writer = completed.unwrap();
            assert_eq!(writer.contents(), plaintext);
            assert_eq!(consumed.load(Ordering::SeqCst), wire_len);
        }
    }

    #[tokio::test]
    async fn dropping_writer_future_stops_writes_after_blocked_read_returns() {
        for (use_client, bounded) in [(false, true), (false, false), (true, true), (true, false)] {
            let limits = if bounded {
                DownloadLimits::new(65536, 65536)
            } else {
                DownloadLimits::default()
            };
            run_gated_writer_download(use_client, limits, true).await;
        }
    }

    #[tokio::test]
    async fn writer_downloads_complete_after_gated_read_releases() {
        for (use_client, bounded) in [(false, true), (false, false), (true, true), (true, false)] {
            let limits = if bounded {
                DownloadLimits::new(65536, 65536)
            } else {
                DownloadLimits::default()
            };
            run_gated_writer_download(use_client, limits, false).await;
        }

        let plaintext = b"buffered unlimited payload";
        for use_client in [false, true] {
            let (params, encrypted) = encrypted_params(plaintext);
            let http = RoutedHttpClient::new(Vec::new(), (200, encrypted));
            let writer = if use_client {
                let client = crate::test_utils::create_test_client_with_http(
                    "buffered-writer",
                    http.clone(),
                )
                .await;
                *client.media_conn.write().await = Some(media_conn("auth", &["cdn.example.com"]));
                client
                    .download_to_writer(&params, Cursor::new(Vec::new()), Default::default())
                    .await
                    .unwrap()
            } else {
                downloader(http, &["cdn.example.com"])
                    .download_to_writer(&params, Cursor::new(Vec::new()), Default::default())
                    .await
                    .unwrap()
            };
            assert_eq!(writer.into_inner(), plaintext);
        }
    }

    async fn reject_declared_hash_mismatch(streaming: bool, to_writer: bool) {
        // More than one streaming buffer, plus a partial final AES block.
        let original = vec![0x36; 32 * 1024 + 13];
        for corrupt_encrypted_hash in [true, false] {
            for malformed_length in [false, true] {
                // Malformed lengths only exist on the wire form; the owned
                // DownloadParams container cannot represent them.
                let enc = wacore::upload::encrypt_media(&original, MediaType::Image).unwrap();
                let encrypted = enc.data_to_upload;
                let mut params = {
                    let mut proto_fixture = wa::message::ImageMessage::default();
                    proto_fixture.direct_path = Some("/v/t62.7118-24/hash-check".into());
                    proto_fixture.media_key = Some(enc.media_key.as_bytes().to_vec());
                    proto_fixture.file_sha256 = Some(enc.file_sha256.as_bytes().to_vec());
                    proto_fixture.file_enc_sha256 = Some(enc.file_enc_sha256.as_bytes().to_vec());
                    proto_fixture
                };
                let hash = if corrupt_encrypted_hash {
                    params.file_enc_sha256.as_mut().unwrap()
                } else {
                    params.file_sha256.as_mut().unwrap()
                };
                if malformed_length {
                    hash.clear();
                } else {
                    hash[0] ^= 1;
                }
                let http = if streaming {
                    RoutedHttpClient::streaming(Vec::new(), (200, encrypted))
                } else {
                    RoutedHttpClient::new(Vec::new(), (200, encrypted))
                };
                let dl = downloader(http.clone(), &["cdn.example.com"]);
                let error = if to_writer {
                    let sink = SharedWriter::new();
                    sink.with(|w| w.write_all(b"old destination contents").unwrap());
                    let result = dl
                        .download_to_writer(&params, sink.clone(), Default::default())
                        .await;
                    assert!(
                        result.is_err(),
                        "valid HMAC must not excuse a declared hash mismatch: streaming={streaming}, encrypted_hash={corrupt_encrypted_hash}, malformed={malformed_length}"
                    );
                    assert!(
                        sink.contents().is_empty(),
                        "failed output must be discarded"
                    );
                    result.unwrap_err()
                } else {
                    dl.download(&params, Default::default())
                        .await
                        .expect_err("valid HMAC must not excuse a declared hash mismatch")
                };
                if malformed_length {
                    assert!(matches!(error, MediaDownloadError::Preparation(_)));
                    assert!(http.urls().is_empty());
                } else {
                    assert!(matches!(error, MediaDownloadError::HostsUnreachable(_)));
                }
            }
        }
    }

    #[tokio::test]
    async fn encrypted_hashes_are_checked_for_buffered_memory_downloads() {
        reject_declared_hash_mismatch(false, false).await;
    }

    #[tokio::test]
    async fn encrypted_hashes_are_checked_for_streaming_memory_downloads() {
        reject_declared_hash_mismatch(true, false).await;
    }

    #[tokio::test]
    async fn encrypted_hashes_are_checked_for_buffered_writer_downloads() {
        reject_declared_hash_mismatch(false, true).await;
    }

    #[tokio::test]
    async fn encrypted_hashes_are_checked_for_streaming_writer_downloads() {
        reject_declared_hash_mismatch(true, true).await;
    }

    #[tokio::test]
    async fn client_downloads_check_declared_hashes_too() {
        for streaming in [false, true] {
            for to_writer in [false, true] {
                for corrupt_encrypted_hash in [false, true] {
                    let enc = wacore::upload::encrypt_media(
                        &vec![0x58; 32 * 1024 + 13],
                        MediaType::Image,
                    )
                    .unwrap();
                    let mut message = {
                        let mut proto_fixture = waproto::whatsapp::message::ImageMessage::default();
                        proto_fixture.media_key = Some(enc.media_key.as_bytes().to_vec());
                        proto_fixture.file_enc_sha256 =
                            Some(enc.file_enc_sha256.as_bytes().to_vec());
                        proto_fixture.file_sha256 = Some(enc.file_sha256.as_bytes().to_vec());
                        proto_fixture.static_url =
                            Some("https://mmg.whatsapp.net/p1-fixture".to_owned());
                        proto_fixture
                    };
                    if corrupt_encrypted_hash {
                        message.file_enc_sha256.as_mut().unwrap()[0] ^= 1;
                    } else {
                        message.file_sha256.as_mut().unwrap()[0] ^= 1;
                    }
                    let http = if streaming {
                        RoutedHttpClient::streaming(Vec::new(), (200, enc.data_to_upload))
                    } else {
                        RoutedHttpClient::new(Vec::new(), (200, enc.data_to_upload))
                    };
                    let client =
                        crate::test_utils::create_test_client_with_http("p1-hashes", http).await;
                    let error = if to_writer {
                        let sink = SharedWriter::new();
                        let error = client
                            .download_to_writer(&message, sink.clone(), Default::default())
                            .await
                            .unwrap_err();
                        assert!(sink.contents().is_empty());
                        error
                    } else {
                        let result = client.download(&message, Default::default()).await;
                        assert!(result.is_err());
                        result.unwrap_err()
                    };
                    let ClientDownloadError::HostsUnreachable(cause) = error else {
                        panic!("expected final host failure, got {error:?}");
                    };
                    assert!(matches!(
                        (
                            corrupt_encrypted_hash,
                            find_cause::<MediaDecryptionError>(&cause)
                        ),
                        (true, Some(MediaDecryptionError::EncryptedSha256Mismatch))
                            | (false, Some(MediaDecryptionError::PlaintextSha256Mismatch))
                    ));
                }
            }
        }
    }

    #[tokio::test]
    async fn encrypted_hash_mismatch_can_recover_on_another_host() {
        let original = b"the requested file";
        for streaming in [false, true] {
            for to_writer in [false, true] {
                let (params, good) = encrypted_params(original);
                let media_key = params.media_key.unwrap();
                // A different object under the same key still has a valid MAC.
                // Its presence on one host does not prove every host is wrong.
                let wrong = wacore::upload::encrypt_media_with_key(
                    &vec![0x47; 32 * 1024 + 13],
                    MediaType::Image,
                    Some(&media_key),
                )
                .unwrap()
                .data_to_upload;
                let routes = vec![("bad-host", 200, wrong), ("good-host", 200, good)];
                let http = if streaming {
                    RoutedHttpClient::streaming(routes, (500, Vec::new()))
                } else {
                    RoutedHttpClient::new(routes, (500, Vec::new()))
                };
                let dl = downloader(
                    http.clone(),
                    &["bad-host.example.com", "good-host.example.com"],
                );
                let actual = if to_writer {
                    dl.download_to_writer(&params, Cursor::new(Vec::new()), Default::default())
                        .await
                        .unwrap()
                        .into_inner()
                } else {
                    dl.download(&params, Default::default()).await.unwrap()
                };
                assert_eq!(
                    actual, original,
                    "only the body matching the declared hashes may succeed"
                );
                assert_eq!(http.urls().len(), 2);
            }
        }
    }

    /// A body encrypted under `media_key` that decrypts to `plaintext` and only
    /// then fails its MAC — the shape a CDN error page takes on the wire once the
    /// reference's key is applied to it.
    fn forged_body(plaintext: &[u8], media_key: &MediaKey) -> Vec<u8> {
        let mut body =
            wacore::upload::encrypt_media_with_key(plaintext, MediaType::Image, Some(media_key))
                .expect("encryption should succeed")
                .data_to_upload;
        let last = body.len() - 1;
        body[last] ^= 1;
        body
    }

    /// Media is authenticated by one MAC over the whole ciphertext, so a failing
    /// host streams plaintext into the writer and only then turns out to be
    /// forged. If the retry that replaces it writes fewer bytes, whatever the
    /// first host left past that point must not survive into a successful
    /// download. Regression test for #1196.
    #[tokio::test]
    async fn a_failed_host_leaves_no_tail_behind_a_shorter_successful_retry() {
        let media_key = MediaKey::from_bytes([0x5b; 32]);
        let original = b"short but verified".to_vec();
        let good =
            wacore::upload::encrypt_media_with_key(&original, MediaType::Image, Some(&media_key))
                .expect("encryption should succeed");
        let params = DownloadParams::encrypted(
            "/v/t62.7118-24/tail",
            good.media_key.as_bytes(),
            good.file_sha256.as_bytes(),
            good.file_enc_sha256.as_bytes(),
            original.len() as u64,
            MediaType::Image,
        )
        .unwrap();

        // Far longer than the real media, and longer than one 8KB decrypt chunk,
        // so the plaintext is already in the writer when the MAC check fails.
        let forged = forged_body(&vec![0xAA; 64 * 1024], &media_key);
        assert!(forged.len() > good.data_to_upload.len() * 10);

        for streaming in [true, false] {
            let routes = vec![
                ("forging-host", 200, forged.clone()),
                ("honest-host", 200, good.data_to_upload.clone()),
            ];
            let http = if streaming {
                RoutedHttpClient::streaming(routes, (500, Vec::new()))
            } else {
                RoutedHttpClient::new(routes, (500, Vec::new()))
            };

            let writer = downloader(
                http.clone(),
                &["forging-host.example.com", "honest-host.example.com"],
            )
            .download_to_writer(&params, Cursor::new(Vec::new()), Default::default())
            .await
            .expect("the honest host must still satisfy the download");

            assert_eq!(
                http.urls().len(),
                2,
                "the forged host must have been tried first (streaming={streaming})"
            );
            assert_eq!(
                writer.into_inner(),
                original,
                "the forged host's plaintext must not survive past the media (streaming={streaming})"
            );
        }
    }

    /// The same guarantee from the other direction: content the caller left in
    /// the writer is not part of the media either.
    #[tokio::test]
    async fn a_writer_that_arrives_with_content_still_ends_up_holding_only_the_media() {
        let original = b"exactly this".to_vec();
        let (params, encrypted) = encrypted_params(&original);
        let http = RoutedHttpClient::streaming(Vec::new(), (200, encrypted));

        let writer = downloader(http, &["cdn.example.com"])
            .download_to_writer(&params, Cursor::new(vec![0xFF; 4096]), Default::default())
            .await
            .expect("download should succeed");

        assert_eq!(writer.into_inner(), original);
    }

    /// A file opened for appending writes at the end no matter where it was
    /// seeked, so rewinding alone would leave the media behind whatever the file
    /// already held. Emptying the sink is what puts an append-mode write at the
    /// start, and a real `File` is the only way to prove it — `Cursor` honours
    /// seeks and cannot express the mode.
    #[tokio::test]
    async fn an_append_mode_file_still_ends_up_holding_only_the_media() {
        let original = b"appended, yet exact".to_vec();
        let (params, encrypted) = encrypted_params(&original);

        let path = std::env::temp_dir().join(format!(
            "wa-rust-append-{}-{:?}.bin",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, b"stale bytes the caller left behind")
            .expect("fixture write should succeed");
        #[cfg(not(windows))]
        let file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("append open should succeed");
        #[cfg(windows)]
        let file = std::fs::OpenOptions::new()
            .append(true)
            .write(true)
            .open(&path)
            .expect("append open should succeed");

        let http = RoutedHttpClient::streaming(Vec::new(), (200, encrypted));
        downloader(http, &["cdn.example.com"])
            .download_to_writer(&params, file, Default::default())
            .await
            .expect("download should succeed");

        let written = std::fs::read(&path).expect("read back should succeed");
        let _ = std::fs::remove_file(&path);
        assert_eq!(written, original);
    }

    /// A [`DownloadWriter`] whose bytes outlive it.
    ///
    /// `download_to_writer` takes its writer by value and only hands it back on
    /// success, so a failed download's writer is otherwise unobservable. Being a
    /// third-party implementation, this also pins that the trait can be
    /// implemented from outside the crate.
    #[derive(Clone, Debug)]
    struct SharedWriter(Arc<std::sync::Mutex<Cursor<Vec<u8>>>>);

    impl SharedWriter {
        fn new() -> Self {
            Self(Arc::new(std::sync::Mutex::new(Cursor::new(Vec::new()))))
        }

        fn contents(&self) -> Vec<u8> {
            self.with(|inner| inner.get_ref().clone())
        }

        fn with<T>(&self, f: impl FnOnce(&mut Cursor<Vec<u8>>) -> T) -> T {
            f(&mut self.0.lock().expect("test mutex is never poisoned"))
        }
    }

    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.with(|inner| inner.write(buf))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.with(|inner| inner.flush())
        }
    }

    impl Seek for SharedWriter {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.with(|inner| inner.seek(pos))
        }
    }

    impl DownloadWriter for SharedWriter {
        fn truncate(&mut self, len: u64) -> std::io::Result<()> {
            self.with(|inner| inner.truncate(len))
        }
    }

    /// A download that never succeeds must not leave a half-written body behind
    /// for a caller to mistake for media.
    #[tokio::test]
    async fn a_download_that_fails_everywhere_empties_the_writer() {
        let media_key = MediaKey::from_bytes([0x77; 32]);
        let reference = encrypted_params(b"unused").0;
        let params = DownloadParams::encrypted(
            "/v/t62.7118-24/doomed",
            media_key.as_bytes(),
            reference.file_sha256.as_bytes(),
            reference
                .file_enc_sha256
                .as_ref()
                .map(|hash| hash.as_bytes().as_slice())
                .unwrap_or_default(),
            12,
            MediaType::Image,
        )
        .unwrap();
        let forged = forged_body(&vec![0x11; 32 * 1024], &media_key);
        let http = RoutedHttpClient::streaming(vec![("only-host", 200, forged)], (500, Vec::new()));

        let sink = SharedWriter::new();
        let err = downloader(http, &["only-host.example.com"])
            .download_to_writer(&params, sink.clone(), Default::default())
            .await
            .expect_err("a forged body must not be reported as a download");

        assert!(matches!(err, MediaDownloadError::HostsUnreachable(_)));
        assert!(
            sink.contents().is_empty(),
            "a failed download must not leave plaintext behind"
        );
    }

    #[tokio::test]
    async fn media_downloader_fetches_without_a_session_or_auth() {
        let original = b"media that outlived its session".to_vec();
        let (params, encrypted) = encrypted_params(&original);
        let http = RoutedHttpClient::new(
            vec![("good-host", 200, encrypted)],
            (500, b"server error".to_vec()),
        );

        let downloaded = downloader(
            http.clone(),
            &["bad-host.example.com", "good-host.example.com"],
        )
        .download(&params, Default::default())
        .await
        .expect("an injected host list is all a download needs");

        assert_eq!(downloaded, original);
        let seen = http.urls();
        assert_eq!(seen.len(), 2, "the failing host must fail over to the next");
        assert!(
            seen[0].starts_with("https://bad-host.example.com/v/t62.7118-24/no-session?token=")
        );
        assert!(
            seen[1].starts_with("https://good-host.example.com/v/t62.7118-24/no-session?token=")
        );
        assert!(seen.iter().all(|url| !url.contains("auth=")));
    }

    #[tokio::test]
    async fn media_downloader_streams_to_a_writer_without_a_session() {
        let original = b"streamed without a session".to_vec();
        let (params, encrypted) = encrypted_params(&original);
        let http = RoutedHttpClient::streaming(Vec::new(), (200, encrypted.clone()));
        assert!(
            http.supports_streaming(),
            "this must not fall back to buffered"
        );

        let writer = downloader(http, &["cdn.example.com"])
            .download_to_writer(&params, Cursor::new(Vec::new()), Default::default())
            .await
            .expect("the streaming path must work without a session too");
        assert_eq!(writer.into_inner(), original);

        // Same request over a client without streaming, to keep the buffered
        // fallback covered as well.
        let buffered = RoutedHttpClient::new(Vec::new(), (200, encrypted));
        let writer = downloader(buffered, &["cdn.example.com"])
            .download_to_writer(&params, Cursor::new(Vec::new()), Default::default())
            .await
            .expect("the buffered fallback must work too");
        assert_eq!(writer.into_inner(), original);
    }

    // A reference too incomplete to build a URL from never contacts a host, so
    // it must not be reported as though every host had failed.
    #[tokio::test]
    async fn preparation_diagnostics_preserve_safe_reasons_without_reference_text() {
        use wacore::download::DownloadPreparationError;
        for (path, host, expected) in [
            (
                "/file?auth=synthetic-secret",
                "cdn.example.com",
                DownloadPreparationError::MissingEncryptedHash,
            ),
            (
                "/file",
                "cdn.example.com/synthetic-secret",
                DownloadPreparationError::InvalidRouteHost,
            ),
            (
                "https://other.example/file?auth=synthetic-secret",
                "cdn.example.com",
                DownloadPreparationError::OriginChanged,
            ),
        ] {
            let (mut params, _) = encrypted_params(b"not fetched");
            params.direct_path = path.into();
            if expected == DownloadPreparationError::MissingEncryptedHash {
                params.file_enc_sha256 = None;
            }
            let http = RoutedHttpClient::new(Vec::new(), (200, Vec::new()));
            let error = downloader(http.clone(), &[host])
                .download(&params, Default::default())
                .await
                .unwrap_err();
            assert_eq!(
                ErrorChainExt::sources(&error)
                    .find_map(|e| e.downcast_ref::<DownloadPreparationError>()),
                Some(&expected)
            );
            for rendered in [format!("{error}"), format!("{error:?}")] {
                assert!(rendered.contains(&format!("{expected:?}")), "{rendered}");
                assert!(!rendered.contains("synthetic-secret"), "{rendered}");
            }
            assert!(http.urls().is_empty());
        }
    }

    #[tokio::test]
    async fn media_downloader_separates_an_unbuildable_reference_from_a_dead_host() {
        let params = DownloadParams {
            direct_path: "/v/t62.7118-24/incomplete".to_string(),
            media_key: Some(MediaKey::from_bytes([1u8; 32])),
            file_sha256: FileSha256::from_bytes([2u8; 32]),
            file_enc_sha256: None,
            file_length: 16,
            media_type: MediaType::Image,
            require_encrypted_hash: true,
        };
        let http = RoutedHttpClient::new(Vec::new(), (200, Vec::new()));

        let err = downloader(http.clone(), &["cdn1.example.com", "cdn2.example.com"])
            .download(&params, Default::default())
            .await
            .expect_err("an incomplete reference cannot succeed");

        assert!(
            matches!(err, MediaDownloadError::Preparation(_)),
            "a reference that cannot build a URL is not a host failure, got {err:?}"
        );
        assert!(
            ErrorChainExt::sources(&err)
                .skip(1)
                .any(|cause| cause.to_string().contains("Missing file_enc_sha256")),
            "the cause must survive the classification, got: {err}"
        );
        assert!(http.urls().is_empty());
    }

    #[tokio::test]
    async fn media_downloader_separates_an_expired_reference_from_a_dead_host() {
        let (params, _) = encrypted_params(b"gone");

        let expired = RoutedHttpClient::new(Vec::new(), (410, b"gone".to_vec()));
        let err = downloader(expired.clone(), &["cdn1.example.com", "cdn2.example.com"])
            .download(&params, Default::default())
            .await
            .expect_err("an expired reference must not read as success");
        assert!(
            matches!(err, MediaDownloadError::ReferenceRejected(_)),
            "expected a rejected reference, got {err:?}"
        );
        assert_eq!(
            expired.urls().len(),
            1,
            "no host rotation and no refresh: nothing here can re-sign the reference"
        );

        let dead = RoutedHttpClient::new(Vec::new(), (500, b"boom".to_vec()));
        let err = downloader(dead.clone(), &["cdn1.example.com", "cdn2.example.com"])
            .download(&params, Default::default())
            .await
            .expect_err("every host failing must not read as success");
        assert!(
            matches!(err, MediaDownloadError::HostsUnreachable(_)),
            "expected unreachable hosts, got {err:?}"
        );
        assert_eq!(dead.urls().len(), 2, "every host is tried");
    }

    #[tokio::test]
    async fn media_downloader_defaults_to_the_known_cdn_hosts() {
        let downloader = MediaDownloader::with_default_hosts(
            RoutedHttpClient::new(Vec::new(), (200, Vec::new())),
            Arc::new(crate::TokioRuntime),
        );
        assert_eq!(
            downloader
                .route()
                .hosts
                .iter()
                .map(|h| h.hostname.as_str())
                .collect::<Vec<_>>(),
            DEFAULT_MEDIA_HOSTS.to_vec(),
        );
    }

    #[tokio::test]
    async fn media_downloader_without_hosts_reports_it() {
        let (params, _) = encrypted_params(b"nowhere to go");
        let http = RoutedHttpClient::new(Vec::new(), (200, Vec::new()));

        let err = downloader(http.clone(), &[])
            .download(&params, Default::default())
            .await
            .expect_err("an empty route cannot succeed");

        assert!(
            matches!(err, MediaDownloadError::NoHosts),
            "expected NoHosts, got {err:?}"
        );
        assert!(http.urls().is_empty());
    }

    #[test]
    fn integrity_metadata_uses_one_allocation_per_attempt() {
        let (params, _) = encrypted_params(b"synthetic integrity metadata");
        let allocations =
            crate::test_alloc::min_allocs(1, || ExpectedMediaHashes::from_downloadable(&params));
        assert_eq!(allocations, 1);
    }

    #[test]
    fn inline_integrity_metadata_preserves_malformed_hashes_for_rejection() {
        for encrypted_domain in [false, true] {
            for len in [0, 1, 31, 32, 33, 129] {
                let plaintext = b"synthetic integrity metadata";
                let (params, mut body) = encrypted_params(plaintext);
                let request =
                    DownloadUtils::prepare_download_requests(&params, &MediaRoute::default_hosts())
                        .unwrap()
                        .remove(0);
                // Malformed lengths only exist on the wire form; the owned
                // DownloadParams container cannot represent them.
                let mut params = {
                    let mut proto_fixture = wa::message::ImageMessage::default();
                    proto_fixture.direct_path = Some(params.direct_path.clone());
                    proto_fixture.media_key = params.media_key.map(|key| key.as_bytes().to_vec());
                    proto_fixture.file_sha256 = Some(params.file_sha256.as_bytes().to_vec());
                    proto_fixture.file_enc_sha256 =
                        params.file_enc_sha256.map(|hash| hash.as_bytes().to_vec());
                    proto_fixture
                };
                let expected = if encrypted_domain {
                    params.file_enc_sha256.as_mut().unwrap()
                } else {
                    params.file_sha256.as_mut().unwrap()
                };
                expected.resize(len, 0);
                let hashes = ExpectedMediaHashes::from_downloadable(&params);
                let result =
                    decrypt_or_validate_buffered_body(&mut body, &request.decryption, &hashes);
                if len == 32 {
                    result.unwrap();
                    assert_eq!(body, plaintext);
                } else {
                    let DownloadRequestError::HostsUnreachable(error) = result.unwrap_err() else {
                        panic!("malformed integrity metadata must fail validation");
                    };
                    assert!(matches!(
                        (encrypted_domain, find_cause::<MediaDecryptionError>(&error)),
                        (true, Some(MediaDecryptionError::EncryptedSha256Mismatch))
                            | (false, Some(MediaDecryptionError::PlaintextSha256Mismatch))
                    ));
                }
            }
        }
    }

    #[tokio::test]
    async fn metadata_validation_precedes_media_connection_lookup() {
        let client =
            crate::test_utils::create_test_client_with_name("invalid_metadata_no_iq").await;
        for static_url in [None, Some("https://cdn.example/static".to_owned())] {
            for encrypted_hash in [false, true] {
                let mut message = {
                    let mut proto_fixture = wa::message::ImageMessage::default();
                    proto_fixture.direct_path = Some("/file".into());
                    proto_fixture.static_url = static_url.clone();
                    proto_fixture.media_key = Some(vec![1; 32]);
                    proto_fixture.file_sha256 = Some(vec![2; 32]);
                    proto_fixture.file_enc_sha256 = Some(vec![3; 32]);
                    proto_fixture
                };
                let expected = if encrypted_hash {
                    message.file_enc_sha256 = Some(vec![3; 31]);
                    DownloadPreparationError::InvalidEncryptedHashLength
                } else {
                    message.file_sha256 = Some(Vec::new());
                    DownloadPreparationError::InvalidPlaintextHashLength
                };
                let error = client.prepare_requests(&message, false).await.unwrap_err();
                let DownloadRequestError::Prepare(source) = error else {
                    panic!("metadata validation must precede the offline IQ path: {error:?}");
                };
                assert_eq!(
                    find_cause::<DownloadPreparationError>(&source),
                    Some(&expected)
                );
            }
        }
        // Missing optional hashes and a non-32-byte raw transport key remain
        // valid for the static-URL path; the owned container has stricter keys.
        let optional = {
            let mut proto_fixture = wa::message::ImageMessage::default();
            proto_fixture.static_url =
                Some("https://mmg.whatsapp.net/static?signature=unchanged#part".into());
            proto_fixture.media_key = Some(vec![1; 16]);
            proto_fixture
        };
        let requests = client.prepare_requests(&optional, false).await.unwrap();
        assert_eq!(requests[0].url, optional.static_url.as_deref().unwrap());
    }

    // Regression: a `static_url` download used to fetch a media conn over the
    // wire and then throw it away, which also made the download impossible
    // offline. A disconnected client makes the discarded IQ observable.
    #[tokio::test]
    async fn static_url_download_asks_for_no_media_conn() {
        let client = crate::test_utils::create_test_client_with_name("static_url_no_iq").await;

        let with_static_url = {
            let mut proto_fixture = wa::message::ImageMessage::default();
            proto_fixture.static_url = Some("https://static.whatsapp.net/media/abc123".to_string());
            proto_fixture.direct_path = Some("/v/t62.7118-24/unused".to_string());
            proto_fixture.file_sha256 = Some(vec![7u8; 32]);
            proto_fixture
        };
        let requests = client
            .prepare_requests(&with_static_url, false)
            .await
            .expect("a static URL needs no hosts, so it must not need a session");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url, "https://static.whatsapp.net/media/abc123");

        // The same client still asks the server for hosts when there is no
        // static URL, which is what makes the assertion above meaningful.
        let without_static_url = {
            let mut proto_fixture = wa::message::ImageMessage::default();
            proto_fixture.direct_path = Some("/v/t62.7118-24/needs-hosts".to_string());
            proto_fixture.file_sha256 = Some(vec![7u8; 32]);
            proto_fixture
        };
        let err = client
            .prepare_requests(&without_static_url, false)
            .await
            .expect_err("host construction still needs a media conn");
        assert!(matches!(
            err,
            DownloadRequestError::Session {
                force_refresh: false,
                source: crate::request::IqError::NotConnected,
            }
        ));
    }

    #[tokio::test]
    async fn client_params_and_messages_share_routes_and_outputs() {
        let original = b"one canonical route";
        let (params, encrypted) = encrypted_params(original);
        let message = {
            let mut proto_fixture = wa::message::ImageMessage::default();
            proto_fixture.direct_path = Some(params.direct_path.clone());
            proto_fixture.media_key = params.media_key.map(|key| key.as_bytes().to_vec());
            proto_fixture.file_sha256 = Some(params.file_sha256.as_bytes().to_vec());
            proto_fixture.file_enc_sha256 =
                params.file_enc_sha256.map(|hash| hash.as_bytes().to_vec());
            proto_fixture.file_length = Some(params.file_length);
            proto_fixture
        };
        for streaming in [false, true] {
            let http = if streaming {
                RoutedHttpClient::streaming(Vec::new(), (200, encrypted.clone()))
            } else {
                RoutedHttpClient::new(Vec::new(), (200, encrypted.clone()))
            };
            let client =
                crate::test_utils::create_test_client_with_http("download-params", http.clone())
                    .await;
            *client.media_conn.write().await = Some(media_conn("auth", &["cdn.example.com"]));
            assert_eq!(
                client.download(&params, Default::default()).await.unwrap(),
                original
            );
            assert_eq!(
                client.download(&message, Default::default()).await.unwrap(),
                original
            );
            assert_eq!(
                client
                    .download_to_writer(&params, Cursor::new(vec![0xFF; 1024]), Default::default())
                    .await
                    .unwrap()
                    .into_inner(),
                original
            );
            assert_eq!(
                client
                    .download_to_writer(&message, Cursor::new(Vec::new()), Default::default())
                    .await
                    .unwrap()
                    .into_inner(),
                original
            );
            let urls = http.urls();
            assert_eq!(urls.len(), 4);
            assert!(urls.iter().all(|url| url == &urls[0]));
            assert!(!urls[0].contains("auth="));
        }
    }

    #[tokio::test]
    async fn client_static_rejection_is_final_without_invalidating_a_session() {
        let message = {
            let mut proto_fixture = wa::message::ImageMessage::default();
            proto_fixture.static_url = Some("https://mmg.whatsapp.net/static".into());
            proto_fixture.file_sha256 = Some(vec![0; 32]);
            proto_fixture
        };
        for streaming in [false, true] {
            let http = if streaming {
                RoutedHttpClient::streaming(Vec::new(), (403, Vec::new()))
            } else {
                RoutedHttpClient::new(Vec::new(), (403, Vec::new()))
            };
            let client =
                crate::test_utils::create_test_client_with_http("download-static", http.clone())
                    .await;
            *client.media_conn.write().await =
                Some(media_conn("untouched", &["unused.example.com"]));
            let errors = [
                client
                    .download(&message, Default::default())
                    .await
                    .unwrap_err(),
                client
                    .download_to_writer(&message, Cursor::new(Vec::new()), Default::default())
                    .await
                    .unwrap_err(),
            ];
            for error in errors {
                assert!(matches!(error, ClientDownloadError::ReferenceRejected(_)));
                let cause: &(dyn std::error::Error + 'static) = &error;
                assert_eq!(cause.http_status(), Some(403));
            }
            assert_eq!(http.urls(), vec![message.static_url.clone().unwrap(); 2]);
            assert_eq!(
                client.media_conn.read().await.as_ref().unwrap().auth,
                "untouched"
            );
        }
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn missing_mobile_media_profile_clears_the_supplied_writer() {
        let client = crate::test_utils::primary_startup_client().await;
        let params = encrypted_params(b"unrequested").0;
        let sink = SharedWriter::new();
        sink.with(|writer| writer.write_all(b"old contents").unwrap());
        let error = client
            .download_to_writer(&params, sink.clone(), Default::default())
            .await
            .unwrap_err();
        assert!(matches!(error, ClientDownloadError::Preparation(_)));
        assert!(sink.contents().is_empty());

        sink.with(|writer| writer.write_all(b"retained contents").unwrap());
        let error = client
            .download_to_writer(
                &params,
                CleanupRefusingWriter {
                    sink: sink.clone(),
                    cleared: true,
                },
                Default::default(),
            )
            .await
            .unwrap_err();
        let ClientDownloadError::WriterCleanup { failure, cleanup } = error else {
            panic!("profile preparation must preserve cleanup failure: {error:?}");
        };
        assert!(matches!(*failure, ClientDownloadError::Preparation(_)));
        assert_eq!(cleanup.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(sink.contents(), b"retained contents");
    }

    #[tokio::test]
    async fn client_distinguishes_preparation_route_and_session_failures() {
        let (mut params, _) = encrypted_params(b"unrequested");
        let http = RoutedHttpClient::new(Vec::new(), (401, Vec::new()));
        let client =
            crate::test_utils::create_test_client_with_http("download-errors", http.clone()).await;
        for to_writer in [false, true] {
            for case in 0..4 {
                params.file_enc_sha256 = Some(FileEncSha256::from_bytes([1; 32]));
                *client.media_conn.write().await = match case {
                    0 => Some(media_conn("auth", &[])),
                    1 | 3 => Some(media_conn("auth", &["cdn.example.com"])),
                    _ => None,
                };
                if case == 1 {
                    params.file_enc_sha256 = None;
                }
                let sink = SharedWriter::new();
                sink.with(|w| w.write_all(b"old contents").unwrap());
                let error = if to_writer {
                    let result = client
                        .download_to_writer(&params, sink.clone(), Default::default())
                        .await;
                    assert!(sink.contents().is_empty());
                    result.unwrap_err()
                } else {
                    client
                        .download(&params, Default::default())
                        .await
                        .unwrap_err()
                };
                match case {
                    0 => assert!(matches!(error, ClientDownloadError::NoHosts)),
                    1 => assert!(matches!(error, ClientDownloadError::Preparation(_))),
                    2 | 3 => {
                        let ClientDownloadError::MediaSession {
                            force_refresh,
                            source,
                        } = error
                        else {
                            panic!("expected session failure, got {error:?}");
                        };
                        assert_eq!(force_refresh, case == 3);
                        assert!(matches!(source, crate::request::IqError::NotConnected));
                    }
                    _ => unreachable!(),
                }
            }
        }
        // Only the cached rejected route reaches HTTP, once per API. Initial
        // acquisition, malformed metadata and empty routes contact no hosts.
        assert_eq!(http.urls().len(), 2);
    }

    #[tokio::test]
    async fn client_rejection_after_refresh_preserves_final_classification_and_status() {
        let (params, _) = encrypted_params(b"revoked");
        let http = RoutedHttpClient::new(Vec::new(), (401, Vec::new()));
        let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
        let conn = media_conn("fresh-or-stale", &["cdn.example.com"]);
        for to_writer in [false, true] {
            let calls = std::sync::Mutex::new(Vec::new());
            let invalidations = std::sync::atomic::AtomicUsize::new(0);
            let prepare = |force| {
                calls.lock().unwrap().push(force);
                let requests =
                    DownloadUtils::prepare_download_requests(&params, &MediaRoute::from(&conn))
                        .map_err(DownloadRequestError::prepare);
                async move { requests }
            };
            let invalidate = || async {
                invalidations.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            };
            let error = if to_writer {
                download_to_writer_with_retry(
                    MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
                    &runtime,
                    Cursor::new(Vec::new()),
                    prepare,
                    invalidate,
                    |request, writer| {
                        let http = AnyHttpClient::erased(http.clone());
                        let runtime = runtime.clone();
                        async move {
                            streaming_download_and_decrypt(
                                &http,
                                &runtime,
                                &request,
                                ExpectedMediaHashes::default(),
                                writer,
                            )
                            .await
                        }
                    },
                )
                .await
                .unwrap_err()
            } else {
                download_media_with_retry(
                    MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
                    prepare,
                    invalidate,
                    |request| {
                        let http = AnyHttpClient::erased(http.clone());
                        let runtime = runtime.clone();
                        async move {
                            execute_request_into_memory(
                                &http,
                                &runtime,
                                &request,
                                ExpectedMediaHashes::default(),
                                0,
                            )
                            .await
                        }
                    },
                )
                .await
                .unwrap_err()
            };
            let error = ClientDownloadError::from(error);
            assert!(matches!(error, ClientDownloadError::ReferenceRejected(_)));
            let cause: &(dyn std::error::Error + 'static) = &error;
            assert_eq!(cause.http_status(), Some(401));
            assert_eq!(*calls.lock().unwrap(), vec![false, true]);
            assert_eq!(invalidations.load(std::sync::atomic::Ordering::Relaxed), 1);
        }
    }

    #[tokio::test]
    async fn client_empty_refreshed_route_keeps_the_prior_rejection_and_clears_writer() {
        let (params, _) = encrypted_params(b"revoked");
        let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
        let status = 401;
        for streaming in [false, true] {
            for to_writer in [false, true] {
                let http = if streaming {
                    RoutedHttpClient::streaming(Vec::new(), (status, Vec::new()))
                } else {
                    RoutedHttpClient::new(Vec::new(), (status, Vec::new()))
                };
                let calls = std::sync::Mutex::new(Vec::new());
                let prepare = |force| {
                    calls.lock().unwrap().push(force);
                    let hosts = if force {
                        Vec::new()
                    } else {
                        vec![MediaHost::new("cdn.example.com")]
                    };
                    let requests =
                        DownloadUtils::prepare_download_requests(&params, &MediaRoute::new(hosts))
                            .map_err(DownloadRequestError::prepare);
                    async move { requests }
                };
                let sink = SharedWriter::new();
                sink.with(|w| w.write_all(b"old destination").unwrap());
                let error = if to_writer {
                    let result = download_to_writer_with_retry(
                        MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
                        &runtime,
                        sink.clone(),
                        prepare,
                        || async {},
                        |request, writer| {
                            let http = AnyHttpClient::erased(http.clone());
                            let runtime = runtime.clone();
                            async move {
                                streaming_download_and_decrypt(
                                    &http,
                                    &runtime,
                                    &request,
                                    ExpectedMediaHashes::default(),
                                    writer,
                                )
                                .await
                            }
                        },
                    )
                    .await;
                    assert!(sink.contents().is_empty());
                    result.unwrap_err()
                } else {
                    download_media_with_retry(
                        MEDIA_AUTH_REFRESH_RETRY_ATTEMPTS,
                        prepare,
                        || async {},
                        |request| {
                            let http = AnyHttpClient::erased(http.clone());
                            let runtime = runtime.clone();
                            async move {
                                execute_request_into_memory(
                                    &http,
                                    &runtime,
                                    &request,
                                    ExpectedMediaHashes::default(),
                                    0,
                                )
                                .await
                            }
                        },
                    )
                    .await
                    .unwrap_err()
                };
                let error = ClientDownloadError::from(error);
                assert!(matches!(error, ClientDownloadError::NoHostsAfterRefresh(_)));
                assert_eq!(error.http_status(), Some(status));
                assert_eq!(http.urls().len(), 1);
                assert_eq!(*calls.lock().unwrap(), vec![false, true]);
            }
        }
    }

    #[tokio::test]
    async fn client_session_rejection_keeps_iq_metadata_and_source_chain() {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;
        let (client, transport) = create_iq_test_client().await;
        let task = tokio::spawn({
            let client = client.clone();
            async move {
                let (params, _) = encrypted_params(b"never fetched");
                client.download(&params, Default::default()).await
            }
        });
        let sent = decode_sent_iq(&transport, 0).await;
        assert!(sent.get().get_optional_child("media_conn").is_some());
        let node = sent.get().to_owned();
        let id = node.attrs().optional_string("id").unwrap().into_owned();
        let response = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", &id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", "429")
                .attr("text", "rate limited")
                .attr("type", "wait")
                .attr("backoff", "17")
                .build()])
            .build();
        answer_iq(&client, &id, &response).await;
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(matches!(
            error,
            ClientDownloadError::MediaSession {
                force_refresh: false,
                ..
            }
        ));
        let rejection = error.server_rejection().unwrap();
        assert_eq!(rejection.code, 429);
        assert_eq!(rejection.error_type, Some("wait"));
        assert_eq!(rejection.backoff, Some(17));
        for diagnostic in [format!("{error}"), format!("{error:?}")] {
            assert!(diagnostic.contains("server_rejection"), "{diagnostic}");
            assert!(diagnostic.contains("429"), "{diagnostic}");
            assert!(!diagnostic.contains("rate limited"), "{diagnostic}");
        }
        let timeout = ClientDownloadError::MediaSession {
            force_refresh: false,
            source: crate::request::IqError::Timeout,
        };
        let diagnostic = format!("{timeout:?}");
        assert!(diagnostic.contains("timeout"), "{diagnostic}");
        assert!(diagnostic.contains("iq_code: None"), "{diagnostic}");
        let ClientDownloadError::MediaSession {
            source: crate::request::IqError::ServerError { response, .. },
            ..
        } = error
        else {
            panic!("expected IQ rejection source");
        };
        assert_eq!(
            response
                .get()
                .get_optional_child("error")
                .unwrap()
                .attrs()
                .optional_u64("backoff"),
            Some(17)
        );
    }

    #[derive(Clone, Copy, Debug)]
    enum DestinationFault {
        Truncate,
        InitialRewind,
        Write,
        WriteZero,
        FinalRewind,
    }

    #[derive(Debug)]
    struct FaultingDestination {
        sink: SharedWriter,
        fault: DestinationFault,
        refuse_cleanup: bool,
        truncates: usize,
        seeks: usize,
        writes: usize,
    }

    impl Write for FaultingDestination {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            match self.fault {
                DestinationFault::Write if self.writes > 1 => {
                    Err(std::io::Error::from_raw_os_error(28))
                }
                DestinationFault::Write => self.sink.write(&bytes[..bytes.len().min(1)]),
                DestinationFault::WriteZero => Ok(0),
                _ => self.sink.write(bytes),
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.sink.flush()
        }
    }
    impl Seek for FaultingDestination {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.seeks += 1;
            if matches!(self.fault, DestinationFault::InitialRewind) && self.seeks == 1
                || matches!(self.fault, DestinationFault::FinalRewind) && self.seeks == 2
            {
                return Err(std::io::Error::from_raw_os_error(28));
            }
            self.sink.seek(pos)
        }
    }
    impl DownloadWriter for FaultingDestination {
        fn truncate(&mut self, len: u64) -> std::io::Result<()> {
            self.truncates += 1;
            if self.truncates > 1 && self.refuse_cleanup {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "destination refuses cleanup",
                ));
            }
            if matches!(self.fault, DestinationFault::Truncate) && self.truncates == 1 {
                return Err(std::io::Error::from_raw_os_error(28));
            }
            self.sink.truncate(len)
        }
    }

    #[tokio::test]
    async fn local_destination_faults_are_terminal_and_preserve_io_and_cleanup_sources() {
        for streaming in [false, true] {
            for with_client in [false, true] {
                for refuse_cleanup in [false, true] {
                    for fault in [
                        DestinationFault::Truncate,
                        DestinationFault::InitialRewind,
                        DestinationFault::Write,
                        DestinationFault::WriteZero,
                        DestinationFault::FinalRewind,
                    ] {
                        let (params, body) =
                            encrypted_params(b"authenticated destination contents");
                        let http = if streaming {
                            RoutedHttpClient::streaming(Vec::new(), (200, body))
                        } else {
                            RoutedHttpClient::new(Vec::new(), (200, body))
                        };
                        let sink = SharedWriter::new();
                        sink.with(|inner| *inner = Cursor::new(b"old destination".to_vec()));
                        let writer = FaultingDestination {
                            sink: sink.clone(),
                            fault,
                            refuse_cleanup,
                            truncates: 0,
                            seeks: 0,
                            writes: 0,
                        };
                        let error: anyhow::Error = if with_client {
                            let client = crate::test_utils::create_test_client_with_http(
                                "destination-fault",
                                http.clone(),
                            )
                            .await;
                            *client.media_conn.write().await = Some(media_conn(
                                "unchanged",
                                &["first.example.com", "second.example.com"],
                            ));
                            let error = client
                                .download_to_writer(&params, writer, Default::default())
                                .await
                                .unwrap_err();
                            // A sink fault must not invalidate or fetch a media session.
                            assert_eq!(
                                client.media_conn.read().await.as_ref().unwrap().auth,
                                "unchanged"
                            );
                            error.into()
                        } else {
                            downloader(http.clone(), &["first.example.com", "second.example.com"])
                                .download_to_writer(&params, writer, Default::default())
                                .await
                                .unwrap_err()
                                .into()
                        };
                        let (cause, cleanup) = if with_client {
                            match error.downcast_ref::<ClientDownloadError>().unwrap() {
                                ClientDownloadError::WriterIo(cause) => (cause, None),
                                ClientDownloadError::WriterCleanup { failure, cleanup } => {
                                    let ClientDownloadError::WriterIo(cause) = failure.as_ref()
                                    else {
                                        panic!("wrong primary classification: {error:?}");
                                    };
                                    (cause, Some(cleanup))
                                }
                                _ => panic!("wrong local destination classification: {error:?}"),
                            }
                        } else {
                            match error.downcast_ref::<MediaDownloadError>().unwrap() {
                                MediaDownloadError::WriterIo(cause) => (cause, None),
                                MediaDownloadError::WriterCleanup { failure, cleanup } => {
                                    let MediaDownloadError::WriterIo(cause) = failure.as_ref()
                                    else {
                                        panic!("wrong primary classification: {error:?}");
                                    };
                                    (cause, Some(cleanup))
                                }
                                _ => panic!("wrong local destination classification: {error:?}"),
                            }
                        };
                        if matches!(fault, DestinationFault::WriteZero) {
                            assert!(cause.as_ref().sources().any(|source| {
                                source
                                    .downcast_ref::<std::io::Error>()
                                    .is_some_and(|io| io.kind() == std::io::ErrorKind::WriteZero)
                            }));
                        } else {
                            let io = find_cause::<std::io::Error>(cause).unwrap();
                            assert_eq!(io.raw_os_error(), Some(28), "lost original I/O: {error:?}");
                            assert_eq!(
                                io.to_string(),
                                std::io::Error::from_raw_os_error(28).to_string()
                            );
                        }
                        assert_eq!(cleanup.is_some(), refuse_cleanup);
                        if let Some(cleanup) = cleanup {
                            assert_eq!(cleanup.kind(), std::io::ErrorKind::PermissionDenied);
                            assert_eq!(cleanup.to_string(), "destination refuses cleanup");
                        } else {
                            assert!(sink.contents().is_empty());
                            assert_eq!(sink.with(|inner| inner.position()), 0);
                        }
                        let expected_requests = usize::from(
                            !streaming
                                || !matches!(
                                    fault,
                                    DestinationFault::Truncate | DestinationFault::InitialRewind,
                                ),
                        );
                        let urls = http.urls();
                        assert_eq!(
                            urls.len(),
                            expected_requests,
                            "{streaming}/{fault:?}: {urls:?}"
                        );
                        assert!(urls.iter().all(|url| url.contains("first.example.com")));
                    }
                }
            }
        }
    }

    struct FailingNetworkReader;
    impl std::io::Read for FailingNetworkReader {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            // Same OS error as the destination fixture: classify by origin,
            // never ErrorKind or a downcast to arbitrary std::io::Error.
            Err(std::io::Error::from_raw_os_error(28))
        }
    }
    struct ReadFailingHttp {
        inner: Arc<RoutedHttpClient>,
        all_hosts: bool,
    }
    #[async_trait::async_trait]
    impl HttpClient for ReadFailingHttp {
        async fn execute(
            &self,
            request: crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            if self.all_hosts || request.url.contains("first.example.com") {
                self.inner.record(&request.url);
                return Err(crate::http::HttpError::adapter(
                    std::io::Error::from_raw_os_error(28),
                ));
            }
            self.inner.execute(request).await
        }
        fn supports_streaming(&self) -> bool {
            self.inner.supports_streaming()
        }
        fn execute_streaming(
            &self,
            request: crate::http::HttpRequest,
        ) -> Result<wacore::net::StreamingHttpResponse, crate::http::HttpError> {
            if self.all_hosts || request.url.contains("first.example.com") {
                self.inner.record(&request.url);
                return Ok(wacore::net::StreamingHttpResponse::new(
                    200,
                    Box::new(FailingNetworkReader),
                ));
            }
            self.inner.execute_streaming(request)
        }
    }

    #[tokio::test]
    async fn http_read_io_still_fails_over_and_is_not_a_local_writer_failure() {
        for streaming in [false, true] {
            for to_writer in [false, true] {
                for all_hosts in [false, true] {
                    let original = b"network failover remains authenticated";
                    let (params, body) = encrypted_params(original);
                    let inner = if streaming {
                        RoutedHttpClient::streaming(Vec::new(), (200, body))
                    } else {
                        RoutedHttpClient::new(Vec::new(), (200, body))
                    };
                    let client = crate::test_utils::create_test_client_with_http(
                        "network-read-fault",
                        Arc::new(ReadFailingHttp {
                            inner: inner.clone(),
                            all_hosts,
                        }),
                    )
                    .await;
                    *client.media_conn.write().await = Some(media_conn(
                        "unchanged",
                        &["first.example.com", "second.example.com"],
                    ));
                    let result = if to_writer {
                        client
                            .download_to_writer(
                                &params,
                                Cursor::new(Vec::new()),
                                Default::default(),
                            )
                            .await
                            .map(Cursor::into_inner)
                    } else {
                        client.download(&params, Default::default()).await
                    };
                    if all_hosts {
                        let error = result.unwrap_err();
                        let ClientDownloadError::HostsUnreachable(cause) = error else {
                            panic!("network failure mislabeled: {error:?}");
                        };
                        assert_eq!(
                            find_cause::<std::io::Error>(&cause).unwrap().raw_os_error(),
                            Some(28)
                        );
                    } else {
                        assert_eq!(result.unwrap(), original);
                    }
                    assert_eq!(inner.urls().len(), 2);
                    assert_eq!(
                        client.media_conn.read().await.as_ref().unwrap().auth,
                        "unchanged"
                    );
                }
            }
        }
    }

    /// Allows the initial emptying, then refuses failure cleanup. Its separately
    /// held handle makes the retained unverified bytes observable to the test.
    #[derive(Debug)]
    struct CleanupRefusingWriter {
        sink: SharedWriter,
        cleared: bool,
    }

    impl Write for CleanupRefusingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.sink.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.sink.flush()
        }
    }
    impl Seek for CleanupRefusingWriter {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.sink.seek(pos)
        }
    }
    impl DownloadWriter for CleanupRefusingWriter {
        fn truncate(&mut self, len: u64) -> std::io::Result<()> {
            if self.cleared {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "fixture refuses cleanup",
                ));
            }
            self.cleared = true;
            self.sink.truncate(len)
        }
    }

    fn assert_mac_cause(cause: &DownloadCause) {
        assert!(matches!(
            find_cause::<MediaDecryptionError>(cause),
            Some(MediaDecryptionError::InvalidMac)
        ));
        assert_eq!(cause.sources().count(), 2);
        let diagnostic = format!("{:?}", MediaErrorDiagnostic(cause));
        assert!(
            diagnostic.contains("media_validation: true"),
            "{diagnostic}"
        );
    }

    #[tokio::test]
    async fn mac_cause_survives_cleanup_for_both_http_modes() {
        async fn check<W: DownloadWriter + MaybeSend + 'static>(
            streaming: bool,
            cleanup_fails: bool,
            writer: W,
            sink: SharedWriter,
        ) {
            let key = MediaKey::from_bytes([0x79; 32]);
            let body = forged_body(&vec![0x11; 32 * 1024], &key);
            let http = AnyHttpClient::erased(if streaming {
                RoutedHttpClient::streaming(Vec::new(), (200, body))
            } else {
                RoutedHttpClient::new(Vec::new(), (200, body))
            });
            let runtime: Arc<dyn Runtime> = Arc::new(crate::TokioRuntime);
            let request = wacore::download::DownloadRequest {
                url: "https://cdn.example.com/forged".into(),
                decryption: MediaDecryption::Encrypted {
                    media_key: key.as_bytes().to_vec(),
                    media_type: MediaType::Image,
                },
            };
            let (writer, result) = streaming_download_and_decrypt(
                &http,
                &runtime,
                &request,
                ExpectedMediaHashes::default(),
                writer,
            )
            .await
            .unwrap();
            let error = result.unwrap_err();
            let DownloadRequestError::HostsUnreachable(cause) = &error else {
                panic!("unexpected executor failure {error:?}")
            };
            assert_mac_cause(cause);
            let error = discard_failed_write(&runtime, writer, error).await;
            let failure = if cleanup_fails {
                let DownloadRequestError::Cleanup { failure, cleanup } = error else {
                    panic!("expected cleanup failure, got {error:?}");
                };
                assert_eq!(cleanup.kind(), std::io::ErrorKind::PermissionDenied);
                assert!(!sink.contents().is_empty());
                *failure
            } else {
                assert!(sink.contents().is_empty());
                error
            };
            let DownloadRequestError::HostsUnreachable(cause) = failure else {
                panic!("cleanup changed the integrity classification: {failure:?}");
            };
            assert_mac_cause(&cause);
        }
        for streaming in [true, false] {
            let sink = SharedWriter::new();
            sink.with(|w| w.write_all(b"old destination").unwrap());
            check(streaming, false, sink.clone(), sink).await;
            let sink = SharedWriter::new();
            sink.with(|w| w.write_all(b"old destination").unwrap());
            let writer = CleanupRefusingWriter {
                sink: sink.clone(),
                cleared: !streaming,
            };
            check(streaming, true, writer, sink).await;
        }
    }

    #[tokio::test]
    async fn cleanup_failure_preserves_both_causes_and_never_claims_empty_output() {
        let key = MediaKey::from_bytes([0x79; 32]);
        let (mut params, _) = encrypted_params(b"unused");
        params.media_key = Some(key);
        let body = forged_body(&vec![0x11; 32 * 1024], &key);
        for with_client in [false, true] {
            let http = RoutedHttpClient::streaming(Vec::new(), (200, body.clone()));
            let sink = SharedWriter::new();
            let writer = CleanupRefusingWriter {
                sink: sink.clone(),
                cleared: false,
            };
            if with_client {
                let client =
                    crate::test_utils::create_test_client_with_http("download-cleanup", http).await;
                *client.media_conn.write().await = Some(media_conn("auth", &["cdn.example.com"]));
                let error = client
                    .download_to_writer(&params, writer, Default::default())
                    .await
                    .unwrap_err();
                let ClientDownloadError::WriterCleanup { failure, cleanup } = error else {
                    panic!("expected cleanup failure, got {error:?}")
                };
                let ClientDownloadError::HostsUnreachable(cause) = failure.as_ref() else {
                    panic!("cleanup replaced the download cause: {failure:?}");
                };
                assert_mac_cause(cause.as_ref());
                assert_eq!(cleanup.kind(), std::io::ErrorKind::PermissionDenied);
            } else {
                let error = downloader(http, &["cdn.example.com"])
                    .download_to_writer(&params, writer, Default::default())
                    .await
                    .unwrap_err();
                let MediaDownloadError::WriterCleanup { failure, cleanup } = error else {
                    panic!("expected cleanup failure, got {error:?}")
                };
                let MediaDownloadError::HostsUnreachable(cause) = failure.as_ref() else {
                    panic!("cleanup replaced the download cause: {failure:?}");
                };
                assert_mac_cause(cause.as_ref());
                assert_eq!(cleanup.kind(), std::io::ErrorKind::PermissionDenied);
            }
            assert!(
                !sink.contents().is_empty(),
                "a refused cleanup really can leave unverified plaintext"
            );
        }
    }

    /// HTTP client that records the requested URL and returns a canned response.
    struct CannedHttpClient {
        status: u16,
        body: Vec<u8>,
        seen_url: Mutex<Option<String>>,
    }

    #[async_trait::async_trait]
    impl HttpClient for CannedHttpClient {
        async fn execute(
            &self,
            request: crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            *self.seen_url.lock().await = Some(request.url);
            Ok(crate::http::HttpResponse::new(
                self.status,
                self.body.clone(),
            ))
        }
    }

    #[tokio::test]
    async fn fetch_sticker_pack_hits_cdn_and_parses() {
        use base64::engine::{Engine, general_purpose::STANDARD};
        let body = format!(
            r#"[{{"sticker-pack-id":"P1","name":"Cats","stickers":[
                {{"media-key":"{}","file-hash":"{}","enc-file-hash":"{}","direct-path":"/d","file-size":9}}
            ]}}]"#,
            STANDARD.encode([1u8; 32]),
            STANDARD.encode([2u8; 32]),
            STANDARD.encode([3u8; 32]),
        );
        let http = Arc::new(CannedHttpClient {
            status: 200,
            body: body.into_bytes(),
            seen_url: Mutex::new(None),
        });
        let client =
            crate::test_utils::create_test_client_with_http("sticker_fetch", http.clone()).await;

        let pack = client.fetch_sticker_pack("P1", "en").await.unwrap();
        assert_eq!(pack.sticker_pack_id.as_deref(), Some("P1"));
        assert_eq!(pack.stickers.len(), 1);
        assert_eq!(pack.stickers[0].direct_path(), Some("/d"));

        let url = http.seen_url.lock().await.clone().unwrap();
        assert_eq!(
            url,
            "https://static.whatsapp.net/sticker?lottie=1&cat=sticker_pack_data&id=P1&lg=en"
        );
    }

    #[tokio::test]
    async fn fetch_sticker_pack_errors_on_non_200() {
        let http = Arc::new(CannedHttpClient {
            status: 404,
            body: Vec::new(),
            seen_url: Mutex::new(None),
        });
        let client = crate::test_utils::create_test_client_with_http("sticker_404", http).await;
        let err = client
            .fetch_sticker_pack("P1", "en")
            .await
            .expect_err("a non-200 sticker pack response must fail");
        // Same contract as the media paths: the status is recoverable by type,
        // not only readable in the message.
        let cause: &(dyn std::error::Error + 'static) = &err;
        assert_eq!(cause.http_status(), Some(404), "got: {err:?}");
    }
    struct GatedExpiredHttp {
        inner: Arc<RoutedHttpClient>,
        entered: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
    }

    #[async_trait::async_trait]
    impl HttpClient for GatedExpiredHttp {
        async fn execute(
            &self,
            request: crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            if !request.url.contains("/mms/") {
                self.entered.send(()).await.unwrap();
                self.release.recv().await.unwrap();
            }
            self.inner.execute(request).await
        }

        fn supports_streaming(&self) -> bool {
            self.inner.supports_streaming()
        }

        fn execute_streaming(
            &self,
            request: crate::http::HttpRequest,
        ) -> Result<wacore::net::StreamingHttpResponse, crate::http::HttpError> {
            self.entered.send_blocking(()).unwrap();
            self.release.recv_blocking().unwrap();
            self.inner.execute_streaming(request)
        }
    }

    #[tokio::test]
    async fn expired_download_burst_preserves_upload_connection() {
        for streaming in [false, true] {
            for status in [403, 404, 410] {
                let routes = vec![(
                    "/mms/",
                    200,
                    br#"{"url":"https://cdn.example.com/sent","direct_path":"/sent"}"#.to_vec(),
                )];
                let http = if streaming {
                    RoutedHttpClient::streaming(routes, (status, Vec::new()))
                } else {
                    RoutedHttpClient::new(routes, (status, Vec::new()))
                };
                let (entered, arrivals) = async_channel::unbounded();
                let (release, gate) = async_channel::unbounded();
                let gated = Arc::new(GatedExpiredHttp {
                    inner: http.clone(),
                    entered,
                    release: gate,
                });
                let client =
                    crate::test_utils::create_test_client_with_http("expired-burst", gated).await;
                *client.media_conn.write().await =
                    Some(media_conn("upload-auth", &["cdn.example.com"]));
                let (params, _) = encrypted_params(b"expired sticker");
                let downloads = futures::future::join_all((0..4).map(|i| {
                    let client = &client;
                    let params = &params;
                    async move {
                        if i % 2 == 0 {
                            client
                                .download(params, Default::default())
                                .await
                                .map(|_| ())
                        } else {
                            client
                                .download_to_writer(
                                    params,
                                    Cursor::new(Vec::new()),
                                    Default::default(),
                                )
                                .await
                                .map(|_| ())
                        }
                    }
                }));
                let mut downloads = std::pin::pin!(downloads);
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    for _ in 0..4 {
                        tokio::select! {
                            _ = &mut downloads => panic!("downloads must wait for the CDN gate"),
                            arrival = arrivals.recv() => arrival.unwrap(),
                        }
                    }
                })
                .await
                .expect("all four downloads reached the CDN gate");
                for _ in 0..4 {
                    release.try_send(()).unwrap();
                }
                // Downloads are released together before polling the upload. The
                // baseline clears its auth and tries an IQ on this offline fixture.
                let (errors, upload) = futures::join!(
                    downloads,
                    client.upload(
                        b"send sticker".to_vec(),
                        MediaType::Sticker,
                        crate::upload::UploadOptions::default()
                    )
                );
                for error in errors {
                    let error = error.unwrap_err();
                    let cause: &(dyn std::error::Error + 'static) = &error;
                    assert_eq!(cause.http_status(), Some(status), "{error:?}");
                }
                assert_eq!(
                    upload
                        .expect("expired downloads must not clear upload auth")
                        .direct_path,
                    "/sent"
                );
                assert_eq!(
                    client.media_conn.read().await.as_ref().unwrap().auth,
                    "upload-auth"
                );
                assert_eq!(
                    http.urls().len(),
                    5,
                    "four downloads and one upload, no CDN retry"
                );
            }
        }
    }
    #[tokio::test]
    async fn streaming_admission_waits_before_blocking_and_lives_through_body_drop() {
        use std::io::Read;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::Duration;
        use wacore::net::{StreamingHttpResponse, StreamingRequestPermit};
        use wacore::runtime::BoxFuture;

        struct Permit {
            _guard: async_lock::MutexGuardArc<()>,
            live: Arc<AtomicBool>,
            opened: Arc<AtomicBool>,
            body_dropped: Arc<AtomicBool>,
        }
        impl Drop for Permit {
            fn drop(&mut self) {
                if self.opened.load(Ordering::SeqCst) {
                    assert!(self.body_dropped.load(Ordering::SeqCst));
                }
                self.live.store(false, Ordering::SeqCst);
            }
        }
        struct ReadPause {
            started: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
            resume: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        }
        struct Body {
            bytes: Cursor<Vec<u8>>,
            live: Arc<AtomicBool>,
            dropped: Arc<AtomicBool>,
            pause: Option<Arc<ReadPause>>,
        }
        impl Read for Body {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                assert!(self.live.load(Ordering::SeqCst));
                if let Some(pause) = &self.pause
                    && let Some(started) = pause.started.lock().unwrap().take()
                {
                    started.send(()).unwrap();
                    pause
                        .resume
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                }
                self.bytes.read(out)
            }
        }
        impl Drop for Body {
            fn drop(&mut self) {
                assert!(self.live.load(Ordering::SeqCst));
                self.dropped.store(true, Ordering::SeqCst);
            }
        }
        struct Http {
            pause: Option<Arc<ReadPause>>,
            gate: Arc<Mutex<()>>,
            encrypted: Vec<u8>,
            live: Arc<AtomicBool>,
            opened: Arc<AtomicBool>,
            body_dropped: Arc<AtomicBool>,
        }
        #[async_trait::async_trait]
        impl HttpClient for Http {
            async fn execute(
                &self,
                _: crate::http::HttpRequest,
            ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
                unreachable!("must stream")
            }
            fn supports_streaming(&self) -> bool {
                true
            }
            fn streaming_admission(
                &self,
            ) -> Option<BoxFuture<'_, Result<StreamingRequestPermit, crate::http::HttpError>>>
            {
                Some(Box::pin(async move {
                    let guard = self.gate.lock_arc().await;
                    self.live.store(true, Ordering::SeqCst);
                    Ok(Box::new(Permit {
                        _guard: guard,
                        live: self.live.clone(),
                        opened: self.opened.clone(),
                        body_dropped: self.body_dropped.clone(),
                    }) as StreamingRequestPermit)
                }))
            }
            fn execute_streaming(
                &self,
                _: crate::http::HttpRequest,
            ) -> Result<StreamingHttpResponse, crate::http::HttpError> {
                assert!(self.live.load(Ordering::SeqCst));
                self.opened.store(true, Ordering::SeqCst);
                Ok(StreamingHttpResponse::new(
                    200,
                    Box::new(Body {
                        bytes: Cursor::new(self.encrypted.clone()),
                        live: self.live.clone(),
                        dropped: self.body_dropped.clone(),
                        pause: self.pause.clone(),
                    }),
                ))
            }
        }
        #[derive(Clone, Copy)]
        enum Completion {
            Success,
            CancelQueued,
            CancelActive,
        }
        for completion in [
            Completion::Success,
            Completion::CancelQueued,
            Completion::CancelActive,
        ] {
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (resume_tx, resume_rx) = std::sync::mpsc::channel();
            let pause = matches!(completion, Completion::CancelActive).then(|| {
                Arc::new(ReadPause {
                    started: std::sync::Mutex::new(Some(started_tx)),
                    resume: std::sync::Mutex::new(resume_rx),
                })
            });
            let plaintext = b"admitted streaming body";
            let (params, encrypted) = encrypted_params(plaintext);
            let gate = Arc::new(Mutex::new(()));
            let held = gate.lock_arc().await;
            let calls = Arc::new(AtomicUsize::new(0));
            let live = Arc::new(AtomicBool::new(false));
            let opened = Arc::new(AtomicBool::new(false));
            let body_dropped = Arc::new(AtomicBool::new(false));
            let http = Arc::new(Http {
                pause,
                gate: gate.clone(),
                encrypted,
                live: live.clone(),
                opened: opened.clone(),
                body_dropped: body_dropped.clone(),
            });
            let runtime: Arc<dyn Runtime> = Arc::new(CountRuntime {
                inner: crate::TokioRuntime,
                calls: calls.clone(),
            });
            let downloader = MediaDownloader::with_default_hosts(http, runtime);
            let mut future = Box::pin(downloader.download_to_writer(
                &params,
                Cursor::new(Vec::new()),
                DownloadLimits::new(4096, 4096),
            ));
            assert!(futures::poll!(future.as_mut()).is_pending());
            assert_eq!(
                calls.load(Ordering::SeqCst),
                0,
                "admission must not occupy the worker"
            );
            assert!(!opened.load(Ordering::SeqCst));
            if matches!(completion, Completion::CancelQueued) {
                drop(future);
                drop(held);
                assert!(gate.try_lock_arc().is_some());
                assert_eq!(calls.load(Ordering::SeqCst), 0);
            } else if matches!(completion, Completion::CancelActive) {
                drop(held);
                assert!(futures::poll!(future.as_mut()).is_pending());
                started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                drop(future);
                assert!(live.load(Ordering::SeqCst));
                assert!(
                    gate.try_lock_arc().is_none(),
                    "cancelled caller must not release active I/O's lease"
                );
                resume_tx.send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while gate.try_lock_arc().is_none() {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                assert!(body_dropped.load(Ordering::SeqCst));
                assert!(!live.load(Ordering::SeqCst));
                assert_eq!(calls.load(Ordering::SeqCst), 1);
            } else {
                drop(held);
                let writer = tokio::time::timeout(Duration::from_secs(5), future)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(writer.into_inner(), plaintext);
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                assert!(body_dropped.load(Ordering::SeqCst));
                assert!(!live.load(Ordering::SeqCst));
            }
        }
    }

    #[tokio::test]
    async fn reupload_params_download_without_encrypted_hash_buffered_and_streaming() {
        let plaintext = b"re-uploaded encrypted video bytes".to_vec();
        let media_key = MediaKey::from_bytes([19u8; 32]);
        let enc =
            wacore::upload::encrypt_media_with_key(&plaintext, MediaType::Video, Some(&media_key))
                .unwrap();
        let params = DownloadParams::reupload(
            "/v/t62.7118-24/reupload.enc?ccb=11-4&oh=01_test&oe=65BCEDEA",
            media_key.as_bytes(),
            enc.file_sha256.as_bytes(),
            plaintext.len() as u64,
            MediaType::Video,
        )
        .unwrap();
        let wrong_plain_params = DownloadParams::reupload(
            "/v/t62.7118-24/reupload.enc?ccb=11-4&oh=01_test&oe=65BCEDEA",
            media_key.as_bytes(),
            &[0xEE; 32],
            plaintext.len() as u64,
            MediaType::Video,
        )
        .unwrap();
        let wrong_key_params = DownloadParams::reupload(
            "/v/t62.7118-24/reupload.enc?ccb=11-4&oh=01_test&oe=65BCEDEA",
            &[99u8; 32],
            enc.file_sha256.as_bytes(),
            plaintext.len() as u64,
            MediaType::Video,
        )
        .unwrap();

        for streaming in [false, true] {
            let make_http = || {
                if streaming {
                    RoutedHttpClient::streaming(Vec::new(), (200, enc.data_to_upload.clone()))
                } else {
                    RoutedHttpClient::new(Vec::new(), (200, enc.data_to_upload.clone()))
                }
            };

            let http = make_http();
            let downloaded = downloader(http.clone(), &["cdn.example.com"])
                .download(&params, Default::default())
                .await
                .unwrap();
            assert_eq!(downloaded, plaintext);
            assert_eq!(
                http.urls(),
                vec![
                    "https://cdn.example.com/v/t62.7118-24/reupload.enc?ccb=11-4&oh=01_test&oe=65BCEDEA"
                ]
            );

            let writer = downloader(make_http(), &["cdn.example.com"])
                .download_to_writer(&params, Cursor::new(Vec::new()), Default::default())
                .await
                .unwrap();
            assert_eq!(writer.into_inner(), plaintext);

            // Plaintext SHA-256 and media-key HMAC are still enforced on both buffered and streaming paths.
            for (bad_params, expected_err) in [
                (
                    &wrong_plain_params,
                    MediaDecryptionError::PlaintextSha256Mismatch,
                ),
                (&wrong_key_params, MediaDecryptionError::InvalidMac),
            ] {
                let expected = std::mem::discriminant(&expected_err);
                let err = downloader(make_http(), &["cdn.example.com"])
                    .download(bad_params, Default::default())
                    .await
                    .unwrap_err();
                assert!(
                    ErrorChainExt::sources(&err).any(|e| {
                        e.downcast_ref::<MediaDecryptionError>()
                            .is_some_and(|m| std::mem::discriminant(m) == expected)
                    }),
                    "unexpected error for download (streaming={streaming}): {err:?}"
                );

                let err = downloader(make_http(), &["cdn.example.com"])
                    .download_to_writer(bad_params, Cursor::new(Vec::new()), Default::default())
                    .await
                    .unwrap_err();
                assert!(
                    ErrorChainExt::sources(&err).any(|e| {
                        e.downcast_ref::<MediaDecryptionError>()
                            .is_some_and(|m| std::mem::discriminant(m) == expected)
                    }),
                    "unexpected error for download_to_writer (streaming={streaming}): {err:?}"
                );
            }
        }
    }

    // A throttle status is terminal: WA Web asks one host, then surfaces the
    // error. Trying the next host spends another request against the same
    // throttle. The typed status must survive on the public error.
    #[tokio::test]
    async fn download_throttle_status_tries_only_one_host_in_memory() {
        let plaintext = b"throttled payload";
        let (params, _encrypted) = encrypted_params(plaintext);
        for status in [429, 507] {
            for streaming in [false, true] {
                let http = if streaming {
                    RoutedHttpClient::streaming(Vec::new(), (status, Vec::new()))
                } else {
                    RoutedHttpClient::new(Vec::new(), (status, Vec::new()))
                };
                let dl = downloader(http.clone(), &["cdn1.example.com", "cdn2.example.com"]);
                let err = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    dl.download(&params, Default::default()),
                )
                .await
                .expect("download must finish promptly")
                .unwrap_err();
                let seen = http.urls();
                assert_eq!(
                    seen.len(),
                    1,
                    "status {status} streaming={streaming} must not fail over: {seen:?}"
                );
                assert_eq!(err.http_status(), Some(status));
                assert!(matches!(err, MediaDownloadError::HostsUnreachable(_)));
            }
        }
    }

    #[tokio::test]
    async fn download_throttle_status_tries_only_one_host_to_writer() {
        let plaintext = b"throttled payload";
        let (params, _encrypted) = encrypted_params(plaintext);
        for status in [429, 507] {
            for streaming in [false, true] {
                let http = if streaming {
                    RoutedHttpClient::streaming(Vec::new(), (status, Vec::new()))
                } else {
                    RoutedHttpClient::new(Vec::new(), (status, Vec::new()))
                };
                let dl = downloader(http.clone(), &["cdn1.example.com", "cdn2.example.com"]);
                let err = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    dl.download_to_writer(&params, Cursor::new(Vec::new()), Default::default()),
                )
                .await
                .expect("download_to_writer must finish promptly")
                .unwrap_err();
                let seen = http.urls();
                assert_eq!(
                    seen.len(),
                    1,
                    "status {status} streaming={streaming} must not fail over: {seen:?}"
                );
                assert_eq!(err.http_status(), Some(status));
                assert!(matches!(err, MediaDownloadError::HostsUnreachable(_)));
            }
        }
    }

    // Positive control: a transient status still fails over to the next host.
    #[tokio::test]
    async fn download_transient_status_still_fails_over_in_memory() {
        let plaintext = b"failover payload";
        let (params, encrypted) = encrypted_params(plaintext);
        let http = RoutedHttpClient::new(
            vec![("cdn1.example.com", 500, Vec::new())],
            (200, encrypted),
        );
        let dl = downloader(http.clone(), &["cdn1.example.com", "cdn2.example.com"]);
        let downloaded = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            dl.download(&params, Default::default()),
        )
        .await
        .expect("download must finish promptly")
        .expect("transient failure on the first host must fail over");
        assert_eq!(downloaded, plaintext);
        let seen = http.urls();
        assert_eq!(seen.len(), 2, "expected one request per host: {seen:?}");
        assert!(seen[0].contains("cdn1.example.com"));
        assert!(seen[1].contains("cdn2.example.com"));
    }
}
