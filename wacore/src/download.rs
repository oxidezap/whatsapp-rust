use crate::libsignal::crypto::{
    DecryptionError as AesCbcDecryptionError, Error as CryptoError, aes_256_cbc_decrypt_in_place,
    hmac_sha256_two_part,
};
use base64::Engine as _;
use base64::prelude::*;
use core::mem::{size_of, size_of_val};
use hmac::Hmac;
use hmac::Mac;
use sha2::Sha256;
use thiserror::Error;
use wacore_binary::{Jid, JidExt};
use waproto::whatsapp as wa;
use waproto::whatsapp::ExternalBlobReference;
use waproto::whatsapp::message::HistorySyncNotification;

const MEDIA_MAC_SIZE: usize = 10;
const AES_BLOCK_SIZE: usize = 16;
const SHA256_BLOCK_SIZE: usize = 64;
const STREAM_CHUNK_SIZE: usize = 8 * 1024;
/// Bytes held back from processing while streaming: until the reader hits EOF,
/// the last `MEDIA_MAC_SIZE + AES_BLOCK_SIZE` bytes seen might be the final
/// ciphertext block plus the trailing MAC rather than more ciphertext.
const WITHHELD: usize = MEDIA_MAC_SIZE + AES_BLOCK_SIZE;

macro_rules! media_role32 {
    ($(#[$meta:meta])* $name:ident, debug) => {
        media_role32!(@common $(#[$meta])* $name);
        impl std::fmt::Debug for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter
                    .debug_tuple(stringify!($name))
                    .field(&self.0)
                    .finish()
            }
        }
    };
    ($(#[$meta:meta])* $name:ident, redacted) => {
        media_role32!(@common $(#[$meta])* $name);
        impl std::fmt::Debug for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(concat!(stringify!($name), "([redacted])"))
            }
        }
    };
    (@common $(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq)]
        #[repr(transparent)]
        pub struct $name([u8; 32]);

        const _: () = assert!(size_of::<$name>() == 32);
        const _: () = assert!(core::mem::align_of::<$name>() == 1);

        impl $name {
            pub const fn from_bytes(bytes: [u8; 32]) -> Self {
                Self(bytes)
            }

            pub const fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }

            pub const fn into_bytes(self) -> [u8; 32] {
                self.0
            }
        }

        impl From<[u8; 32]> for $name {
            fn from(bytes: [u8; 32]) -> Self {
                Self(bytes)
            }
        }

        impl TryFrom<&[u8]> for $name {
            type Error = core::array::TryFromSliceError;

            fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
                Ok(Self(bytes.try_into()?))
            }
        }

        impl TryFrom<Vec<u8>> for $name {
            type Error = core::array::TryFromSliceError;

            fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
                Self::try_from(bytes.as_slice())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self([0; 32])
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                // Sequence form, matching the `Vec<u8>` these fields
                // replaced in JSON and positional binary formats alike.
                serde::Serialize::serialize(&self.0[..], serializer)
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let bytes = <Vec<u8> as serde::Deserialize>::deserialize(deserializer)?;
                Self::try_from(bytes).map_err(serde::de::Error::custom)
            }
        }
    };
}

media_role32!(
    /// The 32-byte root secret generated for one media object. HKDF expands
    /// it into [`MediaIv`], [`MediaCipherKey`] and [`MediaMacKey`]; it is
    /// distinct from both derived keys and from the file digests below, which
    /// share its width and travel beside it in upload results.
    ///
    /// This is the generated/owned form. A media key received in a message
    /// stays a raw slice on the download path, where HKDF accepts the wire
    /// bytes as-is. Never log the bytes returned by `as_bytes`.
    MediaKey,
    redacted
);

media_role32!(
    /// SHA-256 of the plaintext media bytes (`file_sha256` on the wire).
    /// Distinct from [`FileEncSha256`]: swapping the two digests compiles
    /// with plain arrays and only fails later as a hash mismatch.
    FileSha256,
    debug
);

media_role32!(
    /// SHA-256 of the encrypted media bytes including the trailing MAC
    /// (`file_enc_sha256` on the wire), also used as the CDN URL token.
    /// Distinct from [`FileSha256`], which covers the plaintext.
    FileEncSha256,
    debug
);

/// IV derived from a media key by HKDF expansion. The three derived keys
/// stay in separate types because the cipher key and the MAC key have the
/// same width, so a tuple swap between them compiled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct MediaIv([u8; 16]);

impl MediaIv {
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    pub const fn into_bytes(self) -> [u8; 16] {
        self.0
    }
}

impl From<[u8; 16]> for MediaIv {
    fn from(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

/// AES-256 cipher key derived from a media key.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct MediaCipherKey([u8; 32]);

impl MediaCipherKey {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Explicit access to key material. Never log the returned bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub const fn into_bytes(self) -> [u8; 32] {
        self.0
    }
}

impl From<[u8; 32]> for MediaCipherKey {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl std::fmt::Debug for MediaCipherKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MediaCipherKey([redacted])")
    }
}

/// HMAC-SHA256 key derived from a media key, used for the trailing MAC and
/// the streaming sidecar.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct MediaMacKey([u8; 32]);

impl MediaMacKey {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Explicit access to key material. Never log the returned bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub const fn into_bytes(self) -> [u8; 32] {
        self.0
    }
}

impl From<[u8; 32]> for MediaMacKey {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl std::fmt::Debug for MediaMacKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MediaMacKey([redacted])")
    }
}

/// The three keys HKDF expands from one media key, in wire order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DerivedMediaKeys {
    pub iv: MediaIv,
    pub cipher_key: MediaCipherKey,
    pub mac_key: MediaMacKey,
}

const _: () = assert!(size_of::<MediaIv>() == 16);
const _: () = assert!(size_of::<MediaCipherKey>() == 32);
const _: () = assert!(size_of::<MediaMacKey>() == 32);
const _: () = assert!(size_of::<DerivedMediaKeys>() == 80);

/// A local reason a media reference could not become a download request.
/// Contains no URL, token or caller-provided text, so diagnostics can retain it.
#[derive(Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum DownloadPreparationError {
    #[error("media_key must contain 32 bytes")]
    InvalidMediaKeyLength,
    #[error("file_sha256 must contain 32 bytes")]
    InvalidPlaintextHashLength,
    #[error("file_enc_sha256 must contain 32 bytes")]
    InvalidEncryptedHashLength,
    #[error("this media type requires plaintext metadata")]
    RequiresPlaintext,
    #[error("this media type requires encrypted metadata")]
    RequiresEncryption,
    #[error("Missing media_key for encrypted media")]
    MissingMediaKey,
    #[error("Missing file_sha256 for unencrypted media")]
    MissingPlaintextHash,
    #[error("Missing file_enc_sha256")]
    MissingEncryptedHash,
    #[error("Missing direct_path")]
    MissingDirectPath,
    #[error("Invalid media route host")]
    InvalidRouteHost,
    #[error("Invalid media route port")]
    InvalidRoutePort,
    #[error("Invalid media direct path")]
    InvalidDirectPath,
    #[error("Invalid media direct path port")]
    InvalidDirectPathPort,
    #[error("Media direct path changes the route origin")]
    OriginChanged,
    #[error("Invalid media query")]
    InvalidQuery,
    #[error("Invalid media download URL")]
    InvalidUrl,
    #[error("Static media URL is outside the permitted HTTPS CDN origins")]
    UntrustedStaticUrl,
}

impl std::fmt::Debug for DownloadPreparationError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(Error)]
#[non_exhaustive]
pub enum MediaDecryptionError {
    #[error("downloaded file is too short to contain MAC")]
    PayloadTooShort,
    #[error("invalid MAC signature")]
    InvalidMac,
    #[error("SHA-256 mismatch for encrypted media bytes")]
    EncryptedSha256Mismatch,
    #[error("SHA-256 mismatch for decrypted media bytes")]
    PlaintextSha256Mismatch,
    #[error("AES-CBC decryption failed")]
    Decryption(#[source] AesCbcDecryptionError),
    #[error("HMAC initialization failed")]
    Mac(#[source] CryptoError),
    #[error("HMAC provider failed")]
    MacProvider(#[source] crate::libsignal::crypto::CryptoProviderError),
    #[error("invalid final media size")]
    InvalidFinalMediaSize,
    #[error("empty plaintext after decrypt")]
    EmptyPlaintext,
    #[error("invalid PKCS7 padding")]
    InvalidPkcs7Padding,
    #[error("bad PKCS7 padding bytes")]
    BadPkcs7PaddingBytes,
    #[error("failed to initialize HMAC")]
    HmacInit,
    #[error("HKDF expand failed: {0}")]
    HkdfExpand(String),
    #[error("HKDF output has unexpected length for {0}")]
    HkdfLength(&'static str),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("SHA-256 mismatch for plaintext media: expected {expected}, got {got}")]
    PlaintextChecksumMismatch { expected: String, got: String },
    #[error("SHA-256 mismatch for plaintext media")]
    PlaintextHashMismatch,
}

impl std::fmt::Debug for MediaDecryptionError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum MobileMediaHttpProfileError {
    #[error("invalid mobile media HTTP profile")]
    InvalidProfile,
    #[error("invalid mobile media Origin")]
    InvalidOrigin,
    #[error("invalid mobile media upload route")]
    InvalidUploadRoute,
}

#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    Image,
    Video,
    Audio,
    Document,
    History,
    AppState,
    Sticker,
    StickerPack,
    StickerPackThumbnail,
    LinkThumbnail,
    /// Product catalog image — unencrypted, uploads to `/product/image`.
    /// WA Web: CreateMediaKeys.js throws for this type (no encryption).
    ProductCatalogImage,
    /// Opt-in group-history bundle shared on direct member adds.
    /// WA Web derives its media keys under the `Group History` HKDF context.
    GroupHistory,
    MusicArtwork,
    NewsletterMusicArtwork,
    /// Voice note: Audio crypto context; Web routes to audio, native profiles may select ptt.
    Ptt,
    /// Animated video: Video crypto context; Web routes to video, native profiles may select gif.
    Gif,
    /// Custom shared-chat-theme wallpaper image. WA Web does not implement
    /// shared themes, so the wire values (`WhatsApp Chat Wallpaper Keys` HKDF
    /// info, `chat-wallpaper-image` MMS type) come from the mobile behavior as
    /// implemented by Baileys forks, not from a WA Web capture.
    ChatWallpaperImage,
}

impl MediaType {
    pub fn app_info(&self) -> &'static str {
        match self {
            MediaType::Image => "WhatsApp Image Keys",
            MediaType::Video | MediaType::Gif => "WhatsApp Video Keys",
            MediaType::Audio | MediaType::Ptt => "WhatsApp Audio Keys",
            MediaType::Document => "WhatsApp Document Keys",
            MediaType::History => "WhatsApp History Keys",
            MediaType::GroupHistory => "Group History",
            MediaType::AppState => "WhatsApp App State Keys",
            MediaType::Sticker => "WhatsApp Image Keys",
            MediaType::StickerPack => "WhatsApp Sticker Pack Keys",
            MediaType::StickerPackThumbnail => "WhatsApp Sticker Pack Thumbnail Keys",
            MediaType::LinkThumbnail => "WhatsApp Link Thumbnail Keys",
            // Unencrypted: app_info unused, but keep a value for the type system.
            MediaType::ProductCatalogImage => "WhatsApp Image Keys",
            MediaType::MusicArtwork | MediaType::NewsletterMusicArtwork => {
                "WhatsApp Music Artwork Keys"
            }
            MediaType::ChatWallpaperImage => "WhatsApp Chat Wallpaper Keys",
        }
    }

    /// Media type string for MMS path construction.
    /// Matches WAWebMmsMediaTypes and ClientFormatHashUrl.js path mapping.
    pub fn mms_type(&self) -> &'static str {
        match self {
            MediaType::Image | MediaType::Sticker => "image",
            MediaType::Video | MediaType::Gif => "video",
            MediaType::Audio | MediaType::Ptt => "audio",
            MediaType::Document => "document",
            MediaType::History => "md-msg-hist",
            MediaType::GroupHistory => "group-history",
            MediaType::AppState => "md-app-state",
            MediaType::StickerPack => "sticker-pack",
            MediaType::StickerPackThumbnail => "thumbnail-sticker-pack",
            MediaType::LinkThumbnail => "thumbnail-link",
            MediaType::ProductCatalogImage => "product-catalog-image",
            MediaType::MusicArtwork => "music-artwork",
            MediaType::NewsletterMusicArtwork => "newsletter-music-artwork",
            MediaType::ChatWallpaperImage => "chat-wallpaper-image",
        }
    }

    /// URL path prefix for upload/download.
    pub fn upload_path(&self) -> &'static str {
        match self {
            MediaType::Image | MediaType::Sticker => "/mms/image",
            MediaType::Video | MediaType::Gif => "/mms/video",
            MediaType::Audio | MediaType::Ptt => "/mms/audio",
            MediaType::Document => "/mms/document",
            MediaType::History => "/mms/md-msg-hist",
            MediaType::GroupHistory => "/mms/group-history",
            MediaType::AppState => "/mms/md-app-state",
            MediaType::StickerPack => "/mms/sticker-pack",
            MediaType::StickerPackThumbnail => "/mms/thumbnail-sticker-pack",
            MediaType::LinkThumbnail => "/mms/thumbnail-link",
            MediaType::ProductCatalogImage => "/product/image",
            MediaType::MusicArtwork => "/mms/music-artwork",
            MediaType::NewsletterMusicArtwork => "/mms/newsletter-music-artwork",
            MediaType::ChatWallpaperImage => "/mms/chat-wallpaper-image",
        }
    }

    /// Whether this media type is encrypted (E2E).
    /// Product catalog images and newsletter artwork are unencrypted.
    pub fn is_encrypted(&self) -> bool {
        !matches!(
            self,
            MediaType::ProductCatalogImage | MediaType::NewsletterMusicArtwork
        )
    }
}

/// Describes how downloaded media bytes should be processed after HTTP fetch.
///
/// Mirrors WhatsApp Web's `isMediaCryptoExpectedForMediaType()` pattern:
/// encrypted (E2EE) media requires AES-256-CBC decryption + HMAC verification,
/// while unencrypted media (newsletters/channels) only needs SHA-256 validation.
#[derive(Clone)]
pub enum MediaDecryption {
    /// E2E encrypted media: decrypt with AES-256-CBC using HKDF-expanded
    /// keys from the media key, then verify HMAC-SHA256 integrity.
    Encrypted {
        media_key: Vec<u8>,
        media_type: MediaType,
    },
    /// Unencrypted media (newsletter/channel): verify SHA-256 hash of
    /// the raw downloaded bytes. No decryption needed.
    Plaintext { file_sha256: FileSha256 },
}

impl std::fmt::Debug for MediaDecryption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Encrypted { media_type, .. } => f
                .debug_struct("Encrypted")
                .field("media_key", &"<redacted>")
                .field("media_type", media_type)
                .finish(),
            Self::Plaintext { file_sha256 } => f
                .debug_struct("Plaintext")
                .field("file_sha256", file_sha256)
                .finish(),
        }
    }
}

/// Media references must be `Send + Sync` on native targets. Browser hosts may
/// implement this trait with local state such as `Rc` on wasm32.
pub trait Downloadable: crate::sync_marker::MaybeSendSync {
    fn direct_path(&self) -> Option<&str>;
    fn media_key(&self) -> Option<&[u8]>;
    fn file_enc_sha256(&self) -> Option<&[u8]>;
    fn file_sha256(&self) -> Option<&[u8]>;
    fn file_length(&self) -> Option<u64>;
    fn app_info(&self) -> MediaType;

    /// Static CDN URL for direct download, bypassing host construction.
    /// Present on some message types (ImageMessage, VideoMessage) when
    /// sent in newsletter/channel chats.
    fn static_url(&self) -> Option<&str> {
        None
    }

    /// Whether this download requires `file_enc_sha256` to build a CDN token
    /// and verify the ciphertext digest.
    ///
    /// Normal message downloads default to `true` so incomplete metadata fails
    /// early with [`DownloadPreparationError::MissingEncryptedHash`]. Media
    /// re-uploads override this to `false` when the re-uploaded ciphertext hash
    /// differs from the original message or is unavailable; authenticity and
    /// plaintext integrity remain enforced via the media-key HMAC and
    /// `file_sha256`.
    fn requires_encrypted_hash(&self) -> bool {
        true
    }

    /// Whether this media requires decryption.
    /// Artwork requires encryption unless its newsletter media type is explicit;
    /// other media follows key presence.
    fn is_encrypted(&self) -> bool {
        match self.app_info() {
            MediaType::MusicArtwork => true,
            MediaType::NewsletterMusicArtwork => false,
            _ => self.media_key().is_some(),
        }
    }
}

macro_rules! impl_downloadable {
    (@common $file_length_field:ident, $media_type:expr) => {
        fn direct_path(&self) -> Option<&str> {
            self.direct_path.as_deref()
        }

        fn media_key(&self) -> Option<&[u8]> {
            self.media_key.as_deref()
        }

        fn file_enc_sha256(&self) -> Option<&[u8]> {
            self.file_enc_sha256.as_deref()
        }

        fn file_sha256(&self) -> Option<&[u8]> {
            self.file_sha256.as_deref()
        }

        fn file_length(&self) -> Option<u64> {
            self.$file_length_field
        }

        fn app_info(&self) -> MediaType {
            $media_type
        }
    };
    ($type:ty, $media_type:expr, $file_length_field:ident) => {
        impl Downloadable for $type {
            impl_downloadable!(@common $file_length_field, $media_type);
        }
    };
    ($type:ty, $media_type:expr, $file_length_field:ident, static_url) => {
        impl Downloadable for $type {
            impl_downloadable!(@common $file_length_field, $media_type);

            fn static_url(&self) -> Option<&str> {
                self.static_url.as_deref()
            }
        }
    };
}

impl_downloadable!(
    wa::message::ImageMessage,
    MediaType::Image,
    file_length,
    static_url
);
impl_downloadable!(
    wa::message::VideoMessage,
    MediaType::Video,
    file_length,
    static_url
);
impl_downloadable!(
    wa::message::DocumentMessage,
    MediaType::Document,
    file_length
);
impl_downloadable!(wa::message::AudioMessage, MediaType::Audio, file_length);
impl_downloadable!(wa::message::StickerMessage, MediaType::Sticker, file_length);
impl_downloadable!(
    wa::message::StickerPackMessage,
    MediaType::StickerPack,
    file_length
);
impl_downloadable!(ExternalBlobReference, MediaType::AppState, file_size_bytes);
impl_downloadable!(HistorySyncNotification, MediaType::History, file_length);

impl Downloadable for wa::EmbeddedMusic {
    fn direct_path(&self) -> Option<&str> {
        self.artwork_direct_path.as_deref()
    }

    fn media_key(&self) -> Option<&[u8]> {
        self.artwork_media_key.as_deref()
    }

    fn file_enc_sha256(&self) -> Option<&[u8]> {
        self.artwork_enc_sha256.as_deref()
    }

    fn file_sha256(&self) -> Option<&[u8]> {
        self.artwork_sha256.as_deref()
    }

    fn file_length(&self) -> Option<u64> {
        None
    }

    fn app_info(&self) -> MediaType {
        MediaType::MusicArtwork
    }
}

/// Artwork is plaintext only when its actual message chat is a newsletter.
#[derive(Debug, Clone, Copy)]
pub struct MusicArtwork<'a> {
    metadata: &'a wa::EmbeddedMusic,
    media_type: MediaType,
}

impl<'a> MusicArtwork<'a> {
    pub fn for_chat(metadata: &'a wa::EmbeddedMusic, chat: &Jid) -> Self {
        Self {
            metadata,
            media_type: if chat.is_newsletter() {
                MediaType::NewsletterMusicArtwork
            } else {
                MediaType::MusicArtwork
            },
        }
    }
}

impl Downloadable for MusicArtwork<'_> {
    fn direct_path(&self) -> Option<&str> {
        self.metadata.direct_path()
    }

    fn media_key(&self) -> Option<&[u8]> {
        self.metadata.media_key()
    }

    fn file_enc_sha256(&self) -> Option<&[u8]> {
        self.metadata.file_enc_sha256()
    }

    fn file_sha256(&self) -> Option<&[u8]> {
        self.metadata.file_sha256()
    }

    fn file_length(&self) -> Option<u64> {
        None
    }

    fn app_info(&self) -> MediaType {
        self.media_type
    }
}

/// A received group-history bundle carries the same download references as
/// other media (direct path, media key, hashes) but no declared plaintext
/// length, so only the capacity hint is absent. This lets the typed download
/// path (`prepare_download_requests` + `MediaDecryption::Encrypted` with
/// `MediaType::GroupHistory`) handle these bytes instead of each caller
/// re-deriving the `Group History` HKDF context and `/mms/group-history`
/// URL shape by hand. Building `messageHistoryBundle` and choosing
/// `historyReceivers` stays with the caller.
impl Downloadable for wa::message::MessageHistoryBundle {
    fn direct_path(&self) -> Option<&str> {
        self.direct_path.as_deref()
    }

    fn media_key(&self) -> Option<&[u8]> {
        self.media_key.as_deref()
    }

    fn file_enc_sha256(&self) -> Option<&[u8]> {
        self.file_enc_sha256.as_deref()
    }

    fn file_sha256(&self) -> Option<&[u8]> {
        self.file_sha256.as_deref()
    }

    fn file_length(&self) -> Option<u64> {
        None
    }

    fn app_info(&self) -> MediaType {
        MediaType::GroupHistory
    }
}

impl Downloadable for wa::message::ChatCustomImageWallpaper {
    fn direct_path(&self) -> Option<&str> {
        self.direct_path.as_deref()
    }
    fn media_key(&self) -> Option<&[u8]> {
        self.media_key.as_deref()
    }
    fn file_enc_sha256(&self) -> Option<&[u8]> {
        self.file_enc_sha256.as_deref()
    }
    fn file_sha256(&self) -> Option<&[u8]> {
        self.file_sha256.as_deref()
    }
    fn file_length(&self) -> Option<u64> {
        None
    }
    fn app_info(&self) -> MediaType {
        MediaType::ChatWallpaperImage
    }
}

#[derive(Clone)]
pub struct DownloadRequest {
    pub url: String,
    pub decryption: MediaDecryption,
}

impl std::fmt::Debug for DownloadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let url = fluent_uri::Uri::parse(self.url.as_str()).ok();
        f.debug_struct("DownloadRequest")
            .field(
                "host",
                &url.as_ref()
                    .and_then(|url| url.authority())
                    .map(|a| a.host()),
            )
            .field("decryption", &self.decryption)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct MediaHost {
    pub hostname: String,
}

impl MediaHost {
    pub fn new(hostname: impl Into<String>) -> Self {
        Self {
            hostname: hostname.into(),
        }
    }
}

/// CDN hosts the official client carries in its binary-protocol token
/// dictionary, primary first. Only a convenience for callers with no session to
/// ask for a route: a live session must still take its hosts from the server,
/// which is what lets a test harness point downloads at itself.
pub const DEFAULT_MEDIA_HOSTS: [&str; 2] = ["mmg.whatsapp.net", "mmg-fallback.whatsapp.net"];

// WA Web 2.3000.1052559453, WAWebMediaUrlAllowlist, bundle a018f64e2c88a443...
// bytes 810279..810903. Unlike its A/B-gated caller, this policy always applies.
// Extra origins come from the explicit route, not the sender's media reference.
fn validate_static_media_url(
    url: &str,
    hosts: &[MediaHost],
) -> Result<(), DownloadPreparationError> {
    use fluent_uri::{Uri, component::Host};
    let parsed = Uri::parse(url).map_err(|_| DownloadPreparationError::UntrustedStaticUrl)?;
    let authority = parsed
        .authority()
        .ok_or(DownloadPreparationError::UntrustedStaticUrl)?;
    let port = authority
        .port_to_u16()
        .map_err(|_| DownloadPreparationError::UntrustedStaticUrl)?
        .unwrap_or(443);
    if !parsed.scheme().as_str().eq_ignore_ascii_case("https")
        || authority.userinfo().is_some()
        || authority.port().is_some_and(|p| p.is_empty())
    {
        return Err(DownloadPreparationError::UntrustedStaticUrl);
    }
    let host = authority.host();
    if match authority.host_parsed() {
        Host::RegName(name) => {
            name.is_empty()
                || !name
                    .as_str()
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        }
        Host::IpvFuture { .. } => true,
        _ => false,
    } {
        return Err(DownloadPreparationError::UntrustedStaticUrl);
    }
    let suffix = "whatsapp.net";
    let is_default_cdn = matches!(authority.host_parsed(), Host::RegName(_))
        && port == 443
        && (host.eq_ignore_ascii_case(suffix)
            || host.len() > suffix.len() + 1
                && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
                && host[host.len() - suffix.len()..].eq_ignore_ascii_case(suffix));
    let is_explicit_origin = hosts.iter().any(|allowed| {
        let Ok(base) = Uri::parse(format!("https://{}/", allowed.hostname)) else {
            return false;
        };
        let Some(origin) = base.authority() else {
            return false;
        };
        origin.userinfo().is_none()
            && !origin.port().is_some_and(|p| p.is_empty())
            && base.path().as_str() == "/"
            && base.query().is_none()
            && base.fragment().is_none()
            && same_media_host(host, origin.host())
            && origin.port_to_u16().is_ok_and(|p| p.unwrap_or(443) == port)
    });
    if !is_default_cdn && !is_explicit_origin {
        return Err(DownloadPreparationError::UntrustedStaticUrl);
    }
    Ok(())
}

/// CDN hosts to try in order. Download authorization comes from the media
/// reference; session upload credentials are not part of a download route.
#[derive(Debug, Clone, Default)]
pub struct MediaRoute {
    pub hosts: Vec<MediaHost>,
}

impl MediaRoute {
    /// Route through server-provided or caller-provided hosts, in failover order.
    pub fn new(hosts: Vec<MediaHost>) -> Self {
        Self { hosts }
    }

    /// [`Self::new`] over [`DEFAULT_MEDIA_HOSTS`].
    pub fn default_hosts() -> Self {
        Self::new(
            DEFAULT_MEDIA_HOSTS
                .iter()
                .copied()
                .map(MediaHost::new)
                .collect(),
        )
    }
}

/// A sink a media download can be streamed into.
///
/// [`Self::truncate`] is the entire reason this is not simply `Write + Seek`.
/// Media carries a single MAC over the whole ciphertext, so
/// [`DownloadUtils::decrypt_stream_to_writer`] has necessarily written plaintext
/// by the time it can tell the payload was forged, and the retry that follows may
/// write fewer bytes than the attempt it replaces. Rewinding alone would then
/// leave verified media followed by a tail of stale bytes from the failed host.
/// `Write + Seek` cannot express the fix: shortening a sink lives on concrete
/// types (`File::set_len`, `Vec::truncate`), not on any std trait.
///
/// Implementations are provided for the sinks a download realistically targets —
/// [`std::fs::File`], an in-memory [`std::io::Cursor`], and the `BufWriter` and
/// `&mut` wrappers around them.
pub trait DownloadWriter: std::io::Write + std::io::Seek {
    /// Shorten the sink to `len` bytes, discarding anything beyond it.
    ///
    /// Only ever called with a length the sink already reaches, so an
    /// implementation never has to decide what extending would mean.
    fn truncate(&mut self, len: u64) -> std::io::Result<()>;
}

impl DownloadWriter for std::fs::File {
    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        match self.set_len(len) {
            Ok(()) => Ok(()),
            #[cfg(windows)]
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                truncate_windows_append_file(self, len).map_err(|_| e)
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(windows)]
fn truncate_windows_append_file(file: &std::fs::File, len: u64) -> std::io::Result<()> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;

    const FILE_WRITE_DATA: u32 = 0x0002;
    const FILE_APPEND_DATA: u32 = 0x0004;
    const FILE_SHARE_READ: u32 = 0x0001;
    const FILE_SHARE_WRITE: u32 = 0x0002;
    const FILE_SHARE_DELETE: u32 = 0x0004;
    const INVALID_HANDLE_VALUE: *mut std::ffi::c_void = -1isize as *mut std::ffi::c_void;

    #[repr(C)]
    struct ObjectBasicInformation {
        attributes: u32,
        granted_access: u32,
        handle_count: u32,
        pointer_count: u32,
        reserved: [u32; 10],
    }

    unsafe extern "system" {
        fn ReOpenFile(
            hOriginalFile: *mut std::ffi::c_void,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            dwFlagsAndAttributes: u32,
        ) -> *mut std::ffi::c_void;
        fn SetFilePointerEx(
            hFile: *mut std::ffi::c_void,
            liDistanceToMove: i64,
            lpNewFilePointer: *mut i64,
            dwMoveMethod: u32,
        ) -> i32;
        fn SetEndOfFile(hFile: *mut std::ffi::c_void) -> i32;
        fn CloseHandle(hObject: *mut std::ffi::c_void) -> i32;
        fn GetFinalPathNameByHandleW(
            hFile: *mut std::ffi::c_void,
            lpszFilePath: *mut u16,
            cchFilePath: u32,
            dwFlags: u32,
        ) -> u32;
        fn GetModuleHandleA(lpModuleName: *const u8) -> *mut std::ffi::c_void;
        fn GetProcAddress(
            hModule: *mut std::ffi::c_void,
            lpProcName: *const u8,
        ) -> *mut std::ffi::c_void;
    }

    let handle = file.as_raw_handle();

    // 1. Verify that the handle is actually append-capable or write-capable.
    // If the caller provided a read-only handle, do not permit destructive truncation.
    unsafe {
        let ntdll = GetModuleHandleA(b"ntdll.dll\0".as_ptr());
        if !ntdll.is_null() {
            let proc = GetProcAddress(ntdll, b"NtQueryObject\0".as_ptr());
            if !proc.is_null() {
                type NtQueryObjectFn = unsafe extern "system" fn(
                    *mut std::ffi::c_void,
                    u32,
                    *mut std::ffi::c_void,
                    u32,
                    *mut u32,
                ) -> i32;
                let nt_query_object: NtQueryObjectFn = std::mem::transmute(proc);
                let mut info = std::mem::MaybeUninit::<ObjectBasicInformation>::uninit();
                let mut ret_len = 0u32;
                let status = nt_query_object(
                    handle as *mut std::ffi::c_void,
                    0, // ObjectBasicInformation
                    info.as_mut_ptr() as *mut std::ffi::c_void,
                    std::mem::size_of::<ObjectBasicInformation>() as u32,
                    &mut ret_len,
                );
                if status >= 0 {
                    let info = info.assume_init();
                    if info.granted_access & (FILE_APPEND_DATA | FILE_WRITE_DATA) == 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "handle is not writable or append-capable",
                        ));
                    }
                }
            }
        }
    }

    // 2. Try ReOpenFile to preserve file identity and prevent path-swap / race conditions.
    unsafe {
        let reopened = ReOpenFile(
            handle as *mut std::ffi::c_void,
            FILE_WRITE_DATA,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            0,
        );
        if !reopened.is_null() && reopened != INVALID_HANDLE_VALUE {
            let mut pos = 0i64;
            let success = SetFilePointerEx(reopened, len as i64, &mut pos, 0 /* FILE_BEGIN */) != 0
                && SetEndOfFile(reopened) != 0;
            let err = if !success {
                Some(std::io::Error::last_os_error())
            } else {
                None
            };
            CloseHandle(reopened);
            if success {
                return Ok(());
            }
            if let Some(err) = err {
                return Err(err);
            }
        }
    }

    // 3. Fallback: resolve path by handle and truncate by reopening.
    let mut buf = vec![0u16; 1024];
    let mut len_copied = unsafe {
        GetFinalPathNameByHandleW(
            handle as *mut std::ffi::c_void,
            buf.as_mut_ptr(),
            buf.len() as u32,
            0,
        )
    };
    if len_copied == 0 {
        return Err(std::io::Error::last_os_error());
    }
    if len_copied as usize > buf.len() {
        buf.resize(len_copied as usize, 0);
        len_copied = unsafe {
            GetFinalPathNameByHandleW(
                handle as *mut std::ffi::c_void,
                buf.as_mut_ptr(),
                buf.len() as u32,
                0,
            )
        };
        if len_copied == 0 || len_copied as usize > buf.len() {
            return Err(std::io::Error::last_os_error());
        }
    }
    let os_str = OsString::from_wide(&buf[..len_copied as usize]);
    let path = std::path::PathBuf::from(os_str);
    let reopen = std::fs::OpenOptions::new().write(true).open(&path)?;
    reopen.set_len(len)?;
    Ok(())
}

/// Saturating rather than fallible: `Vec::truncate` past the end is a no-op, which
/// is exactly the right answer when the length cannot be represented locally.
fn truncate_vec(buf: &mut Vec<u8>, len: u64) {
    buf.truncate(usize::try_from(len).unwrap_or(usize::MAX));
}

impl DownloadWriter for std::io::Cursor<Vec<u8>> {
    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        truncate_vec(self.get_mut(), len);
        Ok(())
    }
}

impl DownloadWriter for std::io::Cursor<&mut Vec<u8>> {
    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        truncate_vec(self.get_mut(), len);
        Ok(())
    }
}

/// Buffered bytes are part of the sink's length, so they have to reach it before
/// it can be measured against `len`.
impl<W: DownloadWriter> DownloadWriter for std::io::BufWriter<W> {
    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        std::io::Write::flush(self)?;
        self.get_mut().truncate(len)
    }
}

impl<W: DownloadWriter + ?Sized> DownloadWriter for &mut W {
    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        (**self).truncate(len)
    }
}

/// Decrypt `buf` — a whole number of AES blocks — in place, advancing the CBC
/// chaining state held by `cbc`.
///
/// In place so a streaming decrypt can hand the writer one contiguous batch
/// instead of a 16-byte array per block; the ciphertext is already MAC'd by the
/// time this overwrites it. Going through the mode rather than block-at-a-time
/// also lets it use the AES backend's parallel-block path, which decrypts
/// several blocks per pipeline pass.
fn cbc_decrypt_blocks(cbc: &mut cbc::Decryptor<aes::Aes256>, buf: &mut [u8]) {
    use aes::cipher::{Block, BlockModeDecrypt};
    let (blocks, rest) = Block::<aes::Aes256>::slice_as_chunks_mut(buf);
    debug_assert!(rest.is_empty(), "batches are whole AES blocks");
    cbc.decrypt_blocks(blocks);
}

pub struct DownloadUtils;

// IPv6 permits multiple spellings for one address. Parse only bracketed IP
// literals; DNS names keep their existing case-insensitive comparison.
fn same_media_host(left: &str, right: &str) -> bool {
    if left.eq_ignore_ascii_case(right) {
        return true;
    }
    let parse = |host: &str| {
        host.strip_prefix('[')?
            .strip_suffix(']')?
            .parse::<std::net::Ipv6Addr>()
            .ok()
    };
    matches!((parse(left), parse(right)), (Some(left), Some(right)) if left == right)
}

/// Which SHA-256 checks a decrypt stream maintains while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MediaHashChecks {
    None,
    Encrypted,
    Plaintext,
    Both,
}

impl MediaHashChecks {
    /// The checks needed for the expected hashes a caller will verify.
    pub fn for_expected(encrypted: Option<&[u8]>, plaintext: Option<&[u8]>) -> Self {
        match (encrypted.is_some(), plaintext.is_some()) {
            (true, true) => Self::Both,
            (true, false) => Self::Encrypted,
            (false, true) => Self::Plaintext,
            (false, false) => Self::None,
        }
    }

    fn checks_encrypted(self) -> bool {
        matches!(self, Self::Encrypted | Self::Both)
    }

    fn checks_plaintext(self) -> bool {
        matches!(self, Self::Plaintext | Self::Both)
    }
}

/// Incremental authenticated media decryption for callers that schedule their own I/O.
#[doc(hidden)]
pub struct MediaDecryptStream {
    encrypted_hasher: Option<Sha256>,
    plaintext_hasher: Option<Sha256>,
    hmac: Hmac<Sha256>,
    cbc: cbc::Decryptor<aes::Aes256>,
    bytes_written: u64,
    buf: [u8; STREAM_CHUNK_SIZE],
    filled: usize,
}

impl MediaDecryptStream {
    pub fn new(
        media_key: &[u8],
        app_info: MediaType,
        hash_checks: MediaHashChecks,
    ) -> Result<Self, MediaDecryptionError> {
        use aes::cipher::{KeyInit, KeyIvInit};
        use sha2::Digest;

        let keys = DownloadUtils::get_media_keys(media_key, app_info)?;
        let mut hmac = <Hmac<Sha256> as KeyInit>::new_from_slice(keys.mac_key.as_bytes())
            .map_err(|_| MediaDecryptionError::HmacInit)?;
        hmac.update(keys.iv.as_bytes());
        Ok(Self {
            encrypted_hasher: hash_checks.checks_encrypted().then(Sha256::new),
            plaintext_hasher: hash_checks.checks_plaintext().then(Sha256::new),
            hmac,
            cbc: cbc::Decryptor::new(
                &keys.cipher_key.into_bytes().into(),
                &keys.iv.into_bytes().into(),
            ),
            bytes_written: 0,
            buf: [0; STREAM_CHUNK_SIZE],
            filled: 0,
        })
    }

    fn input(&mut self) -> &mut [u8] {
        &mut self.buf[self.filled..]
    }

    fn advance(
        &mut self,
        count: usize,
        writer: &mut impl std::io::Write,
    ) -> Result<(), MediaDecryptionError> {
        use sha2::Digest;
        if let Some(hasher) = &mut self.encrypted_hasher {
            hasher.update(&self.buf[self.filled..self.filled + count]);
        }
        self.filled += count;
        // The carry may contain the terminal MAC. Process only complete
        // SHA-256 blocks, which also contain complete AES blocks.
        let available = self.filled.saturating_sub(WITHHELD);
        let processable = available - available % SHA256_BLOCK_SIZE;
        if processable == 0 {
            return Ok(());
        }
        let blocks = &mut self.buf[..processable];
        self.hmac.update(blocks);
        cbc_decrypt_blocks(&mut self.cbc, blocks);
        if let Some(hasher) = &mut self.plaintext_hasher {
            hasher.update(&*blocks);
        }
        writer.write_all(blocks)?;
        self.bytes_written += processable as u64;
        self.buf.copy_within(processable..self.filled, 0);
        self.filled -= processable;
        Ok(())
    }

    pub fn push(
        &mut self,
        mut ciphertext: &[u8],
        writer: &mut impl std::io::Write,
    ) -> Result<(), MediaDecryptionError> {
        while !ciphertext.is_empty() {
            let input = self.input();
            let len = input.len().min(ciphertext.len());
            input[..len].copy_from_slice(&ciphertext[..len]);
            self.advance(len, writer)?;
            ciphertext = &ciphertext[len..];
        }
        Ok(())
    }

    pub fn finish(
        self,
        expected_enc_sha256: Option<&[u8]>,
        expected_sha256: Option<&[u8]>,
        writer: &mut impl std::io::Write,
    ) -> Result<u64, MediaDecryptionError> {
        use sha2::Digest;
        let Self {
            encrypted_hasher,
            mut plaintext_hasher,
            mut hmac,
            mut cbc,
            mut bytes_written,
            mut buf,
            filled,
        } = self;
        let tail = &mut buf[..filled];
        if tail.len() < WITHHELD || !(tail.len() - MEDIA_MAC_SIZE).is_multiple_of(AES_BLOCK_SIZE) {
            return Err(MediaDecryptionError::InvalidFinalMediaSize);
        }
        let mac_index = tail.len() - MEDIA_MAC_SIZE;
        let (final_ciphertext, mac_bytes) = tail.split_at_mut(mac_index);
        hmac.update(final_ciphertext);
        let expected_mac_full = hmac.finalize().into_bytes();
        let expected_mac = &expected_mac_full[..MEDIA_MAC_SIZE];
        if subtle::ConstantTimeEq::ct_eq(&*mac_bytes, expected_mac).unwrap_u8() == 0 {
            return Err(MediaDecryptionError::InvalidMac);
        }
        if let Some((hasher, expected)) = encrypted_hasher.zip(expected_enc_sha256)
            && hasher.finalize().as_slice() != expected
        {
            return Err(MediaDecryptionError::EncryptedSha256Mismatch);
        }

        cbc_decrypt_blocks(&mut cbc, final_ciphertext);
        let pad_len = match final_ciphertext.last() {
            Some(&v) => v as usize,
            None => return Err(MediaDecryptionError::EmptyPlaintext),
        };
        if pad_len == 0 || pad_len > AES_BLOCK_SIZE || pad_len > final_ciphertext.len() {
            return Err(MediaDecryptionError::InvalidPkcs7Padding);
        }
        if !final_ciphertext[final_ciphertext.len() - pad_len..]
            .iter()
            .all(|&b| b as usize == pad_len)
        {
            return Err(MediaDecryptionError::BadPkcs7PaddingBytes);
        }
        let final_plain = &final_ciphertext[..final_ciphertext.len() - pad_len];
        if let Some(hasher) = &mut plaintext_hasher {
            hasher.update(final_plain);
        }
        writer.write_all(final_plain)?;
        bytes_written += final_plain.len() as u64;

        if let Some((hasher, expected)) = plaintext_hasher.zip(expected_sha256)
            && hasher.finalize().as_slice() != expected
        {
            return Err(MediaDecryptionError::PlaintextSha256Mismatch);
        }

        Ok(bytes_written)
    }
}

#[inline(never)]
fn build_host_download_request(
    host: &MediaHost,
    direct_path: &str,
    token: Option<&str>,
    decryption: &MediaDecryption,
) -> Result<DownloadRequest, DownloadPreparationError> {
    use fluent_uri::{Uri, UriRef, component::Host, pct_enc::EStr};

    let base = Uri::parse(format!("https://{}/", host.hostname))
        .map_err(|_| DownloadPreparationError::InvalidRouteHost)?;
    let base_authority = base
        .authority()
        .ok_or(DownloadPreparationError::InvalidRouteHost)?;
    // CDN authorities must be DNS names or IP literals, not arbitrary
    // RFC reg-names that an HTTP backend might interpret differently.
    let valid_host = match base_authority.host_parsed() {
        Host::IpvFuture { .. } => false,
        Host::RegName(name) => {
            !name.is_empty()
                && name
                    .as_str()
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        }
        _ => true,
    };
    if !valid_host
        || base_authority.userinfo().is_some()
        || base.path().as_str() != "/"
        || base.query().is_some()
        || base.fragment().is_some()
        || base_authority.port().is_some_and(|port| port.is_empty())
    {
        return Err(DownloadPreparationError::InvalidRouteHost);
    }
    let base_port = base_authority
        .port_to_u16()
        .map_err(|_| DownloadPreparationError::InvalidRoutePort)?
        .unwrap_or(443);
    // Signed CDN references are already URI-encoded. Reject malformed
    // escapes, raw whitespace and backslashes instead of repairing them.
    let url = UriRef::parse(direct_path)
        .map_err(|_| DownloadPreparationError::InvalidDirectPath)?
        .resolve_against(&base)
        .map_err(|_| DownloadPreparationError::InvalidDirectPath)?;
    let authority = url
        .authority()
        .ok_or(DownloadPreparationError::OriginChanged)?;
    if url.scheme() != base.scheme()
        || !same_media_host(authority.host(), base_authority.host())
        || authority
            .port_to_u16()
            .map_err(|_| DownloadPreparationError::InvalidDirectPathPort)?
            .unwrap_or(443)
            != base_port
        || authority.userinfo().is_some()
        || authority.port().is_some_and(|port| port.is_empty())
    {
        return Err(DownloadPreparationError::OriginChanged);
    }
    // Preserve the signed query byte-for-byte; only our URL-safe base64
    // token is appended when present. The URI builder retains the fragment separately.
    let mut query = url.query().map_or("", |q| q.as_str()).to_owned();
    if let Some(token) = token {
        if !query.is_empty() {
            query.push('&');
        }
        query.push_str("token=");
        query.push_str(token);
    }
    let query_ref = (!query.is_empty())
        .then(|| EStr::new(&query).ok_or(DownloadPreparationError::InvalidQuery))
        .transpose()?;
    let url = Uri::builder()
        .scheme(url.scheme())
        .authority(authority)
        .path(url.path())
        .optional(|builder, query_ref| builder.query(query_ref), query_ref)
        .optional(
            |builder, fragment| builder.fragment(fragment),
            url.fragment(),
        )
        .build()
        .map_err(|_| DownloadPreparationError::InvalidUrl)?;
    Ok(DownloadRequest {
        url: url.into_string(),
        decryption: decryption.clone(),
    })
}

impl DownloadUtils {
    /// Checks transport metadata before acquiring a CDN route or sending HTTP.
    /// Optional hashes remain optional; present hashes must be SHA-256 digests.
    /// Raw transport keys retain their HKDF input contract. The SDK's owned
    /// parameter container separately guarantees a 32-byte media key.
    pub fn validate_download_metadata(
        downloadable: &dyn Downloadable,
    ) -> Result<(), DownloadPreparationError> {
        let encrypted = downloadable.is_encrypted();
        let media_type = downloadable.app_info();
        if encrypted && !media_type.is_encrypted() {
            return Err(DownloadPreparationError::RequiresPlaintext);
        }
        if !encrypted && media_type == MediaType::MusicArtwork {
            return Err(DownloadPreparationError::RequiresEncryption);
        }
        if encrypted && downloadable.media_key().is_none() {
            return Err(DownloadPreparationError::MissingMediaKey);
        }
        if !encrypted && downloadable.file_sha256().is_none() {
            return Err(DownloadPreparationError::MissingPlaintextHash);
        }
        if downloadable
            .file_sha256()
            .is_some_and(|hash| hash.len() != 32)
        {
            return Err(DownloadPreparationError::InvalidPlaintextHashLength);
        }
        if downloadable
            .file_enc_sha256()
            .is_some_and(|hash| hash.len() != 32)
        {
            return Err(DownloadPreparationError::InvalidEncryptedHashLength);
        }
        if downloadable.static_url().is_none() {
            if downloadable.direct_path().is_none() {
                return Err(DownloadPreparationError::MissingDirectPath);
            }
            if encrypted
                && downloadable.requires_encrypted_hash()
                && downloadable.file_enc_sha256().is_none()
            {
                return Err(DownloadPreparationError::MissingEncryptedHash);
            }
        }
        Ok(())
    }

    #[inline]
    pub fn prepare_download_requests(
        downloadable: &dyn Downloadable,
        route: &MediaRoute,
    ) -> Result<Vec<DownloadRequest>, DownloadPreparationError> {
        Self::prepare_download_requests_with_hosts(downloadable, &route.hosts)
    }

    /// Prepare requests using borrowed route hosts, without a temporary owned route.
    /// Applies the same origin and metadata validation as [`Self::prepare_download_requests`].
    #[inline(never)]
    pub fn prepare_download_requests_with_hosts(
        downloadable: &dyn Downloadable,
        hosts: &[MediaHost],
    ) -> Result<Vec<DownloadRequest>, DownloadPreparationError> {
        Self::validate_download_metadata(downloadable)?;
        let is_encrypted = downloadable.is_encrypted();
        let media_type = downloadable.app_info();

        let decryption = if is_encrypted {
            let media_key = downloadable
                .media_key()
                .ok_or(DownloadPreparationError::MissingMediaKey)?
                .to_vec();
            MediaDecryption::Encrypted {
                media_key,
                media_type,
            }
        } else {
            // validate_download_metadata above guarantees 32 bytes.
            let file_sha256 = downloadable
                .file_sha256()
                .ok_or(DownloadPreparationError::MissingPlaintextHash)?
                .try_into()
                .map_err(|_| DownloadPreparationError::InvalidPlaintextHashLength)?;
            MediaDecryption::Plaintext { file_sha256 }
        };

        // WA Web `WAWebMediaUrlAllowlist.isAllowedMediaUrl` checks HTTPS and
        // whatsapp.net. Always enforce it here, independently of its A/B gate.
        // Other CDNs require an explicit route; transport must not follow redirects.
        if let Some(static_url) = downloadable.static_url() {
            validate_static_media_url(static_url, hosts)?;
            return Ok(vec![DownloadRequest {
                url: static_url.to_string(),
                decryption,
            }]);
        }

        let direct_path = downloadable
            .direct_path()
            .ok_or(DownloadPreparationError::MissingDirectPath)?;

        // Encrypted media uses file_enc_sha256 as URL token when required/present,
        // unencrypted (newsletter) uses file_sha256 instead.
        let token = if is_encrypted {
            match downloadable.file_enc_sha256() {
                Some(hash) => Some(BASE64_URL_SAFE_NO_PAD.encode(hash)),
                None if !downloadable.requires_encrypted_hash() => None,
                None => return Err(DownloadPreparationError::MissingEncryptedHash),
            }
        } else {
            let hash = downloadable
                .file_sha256()
                .ok_or(DownloadPreparationError::MissingPlaintextHash)?;
            Some(BASE64_URL_SAFE_NO_PAD.encode(hash))
        };

        let candidates = hosts.iter().map(|host| {
            build_host_download_request(host, direct_path, token.as_deref(), &decryption)
        });
        let mut requests = Vec::with_capacity(hosts.len());
        let mut last_error = None;
        for candidate in candidates {
            match candidate {
                Ok(request) => requests.push(request),
                Err(error) => last_error = Some(error),
            }
        }
        // A bad host must not discard a usable fallback. Keep preparation
        // errors when no candidate can be used, and preserve the empty route.
        if requests.is_empty()
            && let Some(error) = last_error
        {
            return Err(error);
        }
        Ok(requests)
    }

    /// Validate SHA-256 hash of plaintext (unencrypted) media data.
    ///
    /// Used for newsletter/channel media which is not encrypted but
    /// still needs integrity verification (matches WhatsApp Web's
    /// `validateFilehash()` call for unencrypted downloads).
    pub fn validate_plaintext_sha256(
        data: &[u8],
        expected_sha256: &FileSha256,
    ) -> Result<(), MediaDecryptionError> {
        use sha2::Digest;
        let actual = Sha256::digest(data);
        if actual.as_slice() != expected_sha256.as_bytes() {
            return Err(MediaDecryptionError::PlaintextChecksumMismatch {
                expected: hex::encode(expected_sha256.as_bytes()),
                got: hex::encode(actual),
            });
        }
        Ok(())
    }

    /// Stream plaintext (unencrypted) media to a writer while computing and
    /// validating the SHA-256 hash. Returns the number of bytes written.
    ///
    /// On hash mismatch, data has already been written to the writer;
    /// callers should discard writer contents on error.
    pub fn copy_and_validate_plaintext_to_writer<R: std::io::Read, W: std::io::Write>(
        mut reader: R,
        expected_sha256: &FileSha256,
        writer: &mut W,
    ) -> Result<u64, MediaDecryptionError> {
        use sha2::Digest;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 8 * 1024];
        let mut total: u64 = 0;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            writer.write_all(&buf[..n])?;
            total += n as u64;
        }
        let actual = hasher.finalize();
        if actual.as_slice() != expected_sha256.as_bytes() {
            return Err(MediaDecryptionError::PlaintextHashMismatch);
        }
        Ok(total)
    }

    /// Decrypt a media stream, writing plaintext chunks to the given writer.
    ///
    /// Reads encrypted data in 8KB chunks from `reader`, decrypts with AES-256-CBC,
    /// verifies HMAC-SHA256 integrity, and writes decrypted plaintext to `writer`.
    /// Returns the number of plaintext bytes written.
    ///
    /// If MAC verification fails, an error is returned. Note that some data may
    /// already have been written to `writer` before the MAC is checked (the MAC
    /// covers the last 10 bytes of the stream). Callers should discard the writer
    /// contents on error.
    pub fn decrypt_stream_to_writer<R: std::io::Read, W: std::io::Write>(
        reader: R,
        media_key: &[u8],
        app_info: MediaType,
        writer: &mut W,
    ) -> Result<u64, MediaDecryptionError> {
        Self::decrypt_stream_to_writer_with_hashes(reader, media_key, app_info, None, None, writer)
    }

    /// Authenticate and decrypt, checking each declared hash when present.
    /// The encrypted hash covers ciphertext plus its trailing MAC; the plaintext
    /// hash excludes padding. Uses constant memory. As with the MAC-only helper,
    /// callers must discard writer contents on any error.
    pub fn decrypt_stream_to_writer_with_hashes<R: std::io::Read, W: std::io::Write>(
        mut reader: R,
        media_key: &[u8],
        app_info: MediaType,
        expected_enc_sha256: Option<&[u8]>,
        expected_sha256: Option<&[u8]>,
        writer: &mut W,
    ) -> Result<u64, MediaDecryptionError> {
        let mut stream = MediaDecryptStream::new(
            media_key,
            app_info,
            MediaHashChecks::for_expected(expected_enc_sha256, expected_sha256),
        )?;
        loop {
            let n = reader.read(stream.input())?;
            if n == 0 {
                return stream.finish(expected_enc_sha256, expected_sha256, writer);
            }
            stream.advance(n, writer)?;
        }
    }

    /// Decrypt a media stream, returning the plaintext as a `Vec<u8>`.
    ///
    /// This is a convenience wrapper around [`decrypt_stream_to_writer`](Self::decrypt_stream_to_writer) that
    /// accumulates output in memory.
    pub fn decrypt_stream<R: std::io::Read>(
        reader: R,
        media_key: &[u8],
        app_info: MediaType,
    ) -> Result<Vec<u8>, MediaDecryptionError> {
        let mut buf = Vec::new();
        Self::decrypt_stream_to_writer(reader, media_key, app_info, &mut buf)?;
        Ok(buf)
    }

    pub fn get_media_keys(
        media_key: &[u8],
        app_info: MediaType,
    ) -> Result<DerivedMediaKeys, MediaDecryptionError> {
        let mut expanded = [0u8; 112];
        crate::crypto::hkdf_sha256_into(
            media_key,
            None,
            app_info.app_info().as_bytes(),
            &mut expanded,
        )
        .map_err(|e| MediaDecryptionError::HkdfExpand(e.to_string()))?;
        let iv: [u8; 16] = expanded[0..16]
            .try_into()
            .map_err(|_| MediaDecryptionError::HkdfLength("IV"))?;
        let cipher_key: [u8; 32] = expanded[16..48]
            .try_into()
            .map_err(|_| MediaDecryptionError::HkdfLength("cipher key"))?;
        let mac_key: [u8; 32] = expanded[48..80]
            .try_into()
            .map_err(|_| MediaDecryptionError::HkdfLength("MAC key"))?;
        Ok(DerivedMediaKeys {
            iv: MediaIv::from_bytes(iv),
            cipher_key: MediaCipherKey::from_bytes(cipher_key),
            mac_key: MediaMacKey::from_bytes(mac_key),
        })
    }

    pub fn verify_and_decrypt(
        encrypted_payload: &[u8],
        media_key: &[u8],
        media_type: MediaType,
    ) -> Result<Vec<u8>, MediaDecryptionError> {
        let mut output = encrypted_payload.to_vec();
        Self::verify_and_decrypt_in_place(&mut output, media_key, media_type)?;
        Ok(output)
    }

    /// Authenticate and decrypt an encrypted media payload in its existing
    /// allocation. This is the zero-copy counterpart to [`Self::verify_and_decrypt`]
    /// for buffered HTTP clients: the trailing MAC and PKCS#7 padding are removed
    /// by truncating the input vector after CBC decryption.
    ///
    /// Authentication is completed before any byte is mutated, so an invalid
    /// MAC leaves `encrypted_payload` unchanged. Errors after successful
    /// authentication, such as malformed padding, may leave the buffer
    /// truncated or partially decrypted.
    pub fn verify_and_decrypt_in_place(
        encrypted_payload: &mut Vec<u8>,
        media_key: &[u8],
        media_type: MediaType,
    ) -> Result<(), MediaDecryptionError> {
        Self::verify_and_decrypt_using(
            encrypted_payload,
            media_key,
            media_type,
            |key, iv, ciphertext| Ok(hmac_sha256_two_part(key, iv, ciphertext)),
            |buffer, key, iv| aes_256_cbc_decrypt_in_place(buffer, key, iv),
        )
    }

    /// Authenticate media and decrypt through the caller's symmetric backend.
    /// CBC decryption is called only after the media MAC authenticates and the
    /// ciphertext has a valid block length.
    pub fn verify_and_decrypt_in_place_with_provider(
        provider: &dyn crate::libsignal::crypto::SymmetricCryptoProvider,
        encrypted_payload: &mut Vec<u8>,
        media_key: &[u8],
        media_type: MediaType,
    ) -> Result<(), MediaDecryptionError> {
        Self::verify_and_decrypt_using(
            encrypted_payload,
            media_key,
            media_type,
            |key, iv, ciphertext| provider.hmac_sha256(key, &[iv, ciphertext]),
            |buffer, key, iv| {
                let ciphertext_len = buffer.len();
                provider
                    .aes_256_cbc_decrypt_in_place(key, iv, buffer)
                    .map_err(AesCbcDecryptionError::Provider)?;
                if !ciphertext_len
                    .checked_sub(buffer.len())
                    .is_some_and(|padding| (1..=AES_BLOCK_SIZE).contains(&padding))
                {
                    return Err(AesCbcDecryptionError::Provider(
                        crate::libsignal::crypto::CryptoProviderError::BackendFailed,
                    ));
                }
                Ok(())
            },
        )
    }

    fn verify_and_decrypt_using(
        encrypted_payload: &mut Vec<u8>,
        media_key: &[u8],
        media_type: MediaType,
        mac: impl FnOnce(
            &[u8; 32],
            &[u8; 16],
            &[u8],
        ) -> Result<[u8; 32], crate::libsignal::crypto::CryptoProviderError>,
        decrypt: impl FnOnce(&mut Vec<u8>, &[u8; 32], &[u8; 16]) -> Result<(), AesCbcDecryptionError>,
    ) -> Result<(), MediaDecryptionError> {
        if encrypted_payload.len() <= MEDIA_MAC_SIZE {
            return Err(MediaDecryptionError::PayloadTooShort);
        }

        let ciphertext_len = encrypted_payload.len() - MEDIA_MAC_SIZE;
        let received_mac: [u8; MEDIA_MAC_SIZE] = encrypted_payload[ciphertext_len..]
            .try_into()
            .map_err(|_| MediaDecryptionError::PayloadTooShort)?;
        let keys = Self::get_media_keys(media_key, media_type)?;

        let computed_mac_full = mac(
            keys.mac_key.as_bytes(),
            keys.iv.as_bytes(),
            &encrypted_payload[..ciphertext_len],
        )
        .map_err(MediaDecryptionError::MacProvider)?;
        if subtle::ConstantTimeEq::ct_eq(&computed_mac_full[..MEDIA_MAC_SIZE], &received_mac)
            .unwrap_u8()
            == 0
        {
            return Err(MediaDecryptionError::InvalidMac);
        }
        if ciphertext_len == 0 || !ciphertext_len.is_multiple_of(AES_BLOCK_SIZE) {
            return Err(MediaDecryptionError::Decryption(
                AesCbcDecryptionError::BadCiphertext("invalid ciphertext length"),
            ));
        }

        encrypted_payload.truncate(ciphertext_len);
        decrypt(
            encrypted_payload,
            keys.cipher_key.as_bytes(),
            keys.iv.as_bytes(),
        )
        .map_err(MediaDecryptionError::Decryption)
    }

    /// Authenticate and decrypt in the same allocation, then verify the declared
    /// ciphertext and plaintext hashes when present. The encrypted digest must
    /// be computed before decryption removes the MAC and overwrites ciphertext.
    /// On any error the caller must discard the buffer, which may be mutated.
    pub fn verify_and_decrypt_in_place_with_hashes(
        encrypted_payload: &mut Vec<u8>,
        media_key: &[u8],
        media_type: MediaType,
        expected_enc_sha256: Option<&[u8]>,
        expected_sha256: Option<&[u8]>,
    ) -> Result<(), MediaDecryptionError> {
        Self::verify_and_decrypt_with_hashes_using(
            encrypted_payload,
            expected_enc_sha256,
            expected_sha256,
            |payload| Self::verify_and_decrypt_in_place(payload, media_key, media_type),
        )
    }

    pub fn verify_and_decrypt_in_place_with_hashes_and_provider(
        provider: &dyn crate::libsignal::crypto::SymmetricCryptoProvider,
        encrypted_payload: &mut Vec<u8>,
        media_key: &[u8],
        media_type: MediaType,
        expected_enc_sha256: Option<&[u8]>,
        expected_sha256: Option<&[u8]>,
    ) -> Result<(), MediaDecryptionError> {
        Self::verify_and_decrypt_with_hashes_using(
            encrypted_payload,
            expected_enc_sha256,
            expected_sha256,
            |payload| {
                Self::verify_and_decrypt_in_place_with_provider(
                    provider, payload, media_key, media_type,
                )
            },
        )
    }

    fn verify_and_decrypt_with_hashes_using(
        encrypted_payload: &mut Vec<u8>,
        expected_enc_sha256: Option<&[u8]>,
        expected_sha256: Option<&[u8]>,
        decrypt: impl FnOnce(&mut Vec<u8>) -> Result<(), MediaDecryptionError>,
    ) -> Result<(), MediaDecryptionError> {
        use sha2::Digest;
        let encrypted_digest = expected_enc_sha256.map(|_| Sha256::digest(&*encrypted_payload));
        decrypt(encrypted_payload)?;
        if let Some((actual, expected)) = encrypted_digest.zip(expected_enc_sha256)
            && actual.as_slice() != expected
        {
            return Err(MediaDecryptionError::EncryptedSha256Mismatch);
        }
        if let Some(expected) = expected_sha256
            && Sha256::digest(encrypted_payload).as_slice() != expected
        {
            return Err(MediaDecryptionError::PlaintextSha256Mismatch);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_role_types_are_layout_identical_and_redact_the_key() {
        let key = MediaKey::from_bytes([7; 32]);
        let plain = FileSha256::from_bytes([8; 32]);
        let encrypted = FileEncSha256::from([9; 32]);
        assert_eq!(key.as_bytes(), &[7; 32]);
        assert_eq!(plain.into_bytes(), [8; 32]);
        assert_eq!(encrypted.as_bytes(), &[9; 32]);
        assert_eq!(format!("{key:?}"), "MediaKey([redacted])");
        assert!(MediaKey::try_from(&[7; 31][..]).is_err());
        assert!(FileSha256::try_from(&[8; 33][..]).is_err());
        assert_eq!(FileEncSha256::try_from(&[9; 32][..]).unwrap(), encrypted);
    }

    #[test]
    fn existing_media_type_numeric_casts_remain_stable() {
        for (media_type, expected) in [
            (MediaType::Image, 0),
            (MediaType::Video, 1),
            (MediaType::Audio, 2),
            (MediaType::Document, 3),
            (MediaType::History, 4),
            (MediaType::AppState, 5),
            (MediaType::Sticker, 6),
            (MediaType::StickerPack, 7),
            (MediaType::StickerPackThumbnail, 8),
            (MediaType::LinkThumbnail, 9),
            (MediaType::ProductCatalogImage, 10),
        ] {
            assert_eq!(media_type as isize, expected, "{media_type:?}");
        }
    }

    #[test]
    fn music_artwork_uses_the_fixed_hkdf_context_and_offsets() {
        let key: [u8; 32] = std::array::from_fn(|i| i as u8);
        let mut expanded = [0; 112];
        crate::crypto::hkdf_sha256_into(
            &key,
            None,
            MediaType::MusicArtwork.app_info().as_bytes(),
            &mut expanded,
        )
        .unwrap();
        let expected = hex::decode("7e8118adc593efbab3564bd1c11c16bf215fa9ee4b83c91b9878fbe04895379cbb30e875056436bf91a36f80c22be3ef8c3dd4822ed2140b4ded31e13bfded333e0ca74c166f6b46dd82cd39656a09c463d427103e1d14ef0f4ee035fcefa74d7d85b465c4d878f70a8cd03bbfdecb80").unwrap();
        assert_eq!(expanded.as_slice(), expected);
        let keys = DownloadUtils::get_media_keys(&key, MediaType::MusicArtwork).unwrap();
        assert_eq!(&keys.iv.as_bytes()[..], &expected[..16]);
        assert_eq!(&keys.cipher_key.as_bytes()[..], &expected[16..48]);
        assert_eq!(&keys.mac_key.as_bytes()[..], &expected[48..80]);
        assert_eq!(MediaType::MusicArtwork.mms_type(), "music-artwork");
        assert_eq!(MediaType::MusicArtwork.upload_path(), "/mms/music-artwork");
    }

    #[test]
    fn music_artwork_downloads_and_rejects_wrong_hashes() {
        let plaintext = b"synthetic music artwork";
        let key = MediaKey::from_bytes([7; 32]);
        let enc =
            crate::upload::encrypt_media_with_key(plaintext, MediaType::MusicArtwork, Some(&key))
                .unwrap();
        let metadata = {
            let mut proto_contract_fixture = wa::EmbeddedMusic::default();
            proto_contract_fixture.artwork_direct_path =
                Some("/mms/music-artwork/synthetic".into());
            proto_contract_fixture.artwork_media_key = Some(key.as_bytes().to_vec());
            proto_contract_fixture.artwork_sha256 = Some(enc.file_sha256.as_bytes().to_vec());
            proto_contract_fixture.artwork_enc_sha256 =
                Some(enc.file_enc_sha256.as_bytes().to_vec());
            proto_contract_fixture
        };
        assert_eq!(metadata.app_info(), MediaType::MusicArtwork);
        assert_eq!(metadata.file_length(), None);
        let requests = DownloadUtils::prepare_download_requests(&metadata, &mock_route()).unwrap();
        assert!(requests[0].url.contains(&format!(
            "/mms/music-artwork/synthetic?token={}",
            BASE64_URL_SAFE_NO_PAD.encode(enc.file_enc_sha256.as_bytes())
        )));
        assert!(
            matches!(&requests[0].decryption, MediaDecryption::Encrypted { media_key, media_type: MediaType::MusicArtwork } if media_key == key.as_bytes())
        );
        let mut output = Vec::new();
        DownloadUtils::decrypt_stream_to_writer_with_hashes(
            std::io::Cursor::new(enc.data_to_upload.as_slice()),
            key.as_bytes(),
            MediaType::MusicArtwork,
            Some(enc.file_enc_sha256.as_bytes()),
            Some(enc.file_sha256.as_bytes()),
            &mut output,
        )
        .unwrap();
        assert_eq!(output, plaintext);
        for (encrypted_hash, plaintext_hash, expected_error) in [
            (
                FileEncSha256::from_bytes([0; 32]),
                enc.file_sha256,
                "SHA-256 mismatch for encrypted media bytes",
            ),
            (
                enc.file_enc_sha256,
                FileSha256::from_bytes([0; 32]),
                "SHA-256 mismatch for decrypted media bytes",
            ),
        ] {
            let error = DownloadUtils::decrypt_stream_to_writer_with_hashes(
                std::io::Cursor::new(enc.data_to_upload.as_slice()),
                key.as_bytes(),
                MediaType::MusicArtwork,
                Some(encrypted_hash.as_bytes()),
                Some(plaintext_hash.as_bytes()),
                &mut Vec::new(),
            )
            .unwrap_err();
            assert!(error.to_string().contains(expected_error), "{error}");
        }
    }

    #[test]
    fn music_artwork_missing_key_never_implies_plaintext() {
        let mut metadata = {
            let mut proto_contract_fixture = wa::EmbeddedMusic::default();
            proto_contract_fixture.artwork_direct_path =
                Some("/mms/music-artwork/synthetic".into());
            proto_contract_fixture.artwork_sha256 = Some(vec![1; 32]);
            proto_contract_fixture.artwork_enc_sha256 = Some(vec![2; 32]);
            proto_contract_fixture
        };
        let chat = "15551234567@s.whatsapp.net".parse().unwrap();
        let artwork = MusicArtwork::for_chat(&metadata, &chat);
        let raw = MockDownloadable {
            direct_path: metadata.artwork_direct_path.clone(),
            static_url: None,
            media_key: None,
            file_sha256: metadata.artwork_sha256.clone(),
            file_enc_sha256: metadata.artwork_enc_sha256.clone(),
            media_type: MediaType::MusicArtwork,
        };
        assert!(metadata.is_encrypted() && artwork.is_encrypted());
        for downloadable in [
            &metadata as &dyn Downloadable,
            &artwork as &dyn Downloadable,
            &raw as &dyn Downloadable,
        ] {
            assert!(
                DownloadUtils::prepare_download_requests(downloadable, &mock_route())
                    .unwrap_err()
                    .to_string()
                    .contains("Missing media_key")
            );
        }
        metadata.artwork_media_key = Some(vec![7; 32]);
        metadata.artwork_enc_sha256 = None;
        assert!(
            DownloadUtils::prepare_download_requests(&metadata, &mock_route())
                .unwrap_err()
                .to_string()
                .contains("Missing file_enc_sha256")
        );
    }

    #[test]
    fn music_artwork_newsletter_context_uses_plaintext_and_its_own_route() {
        use sha2::Digest;
        let plaintext = b"synthetic newsletter artwork";
        let hash = FileSha256::from_bytes(Sha256::digest(plaintext).into());
        let metadata = {
            let mut proto_contract_fixture = wa::EmbeddedMusic::default();
            proto_contract_fixture.artwork_direct_path =
                Some("/mms/newsletter-music-artwork/synthetic".into());
            proto_contract_fixture.artwork_sha256 = Some(hash.as_bytes().to_vec());
            proto_contract_fixture.artwork_media_key = Some(vec![7; 32]);
            proto_contract_fixture
        };
        let chat = Jid::newsletter("42");
        let artwork = MusicArtwork::for_chat(&metadata, &chat);
        assert!(!artwork.is_encrypted());
        assert_eq!(artwork.app_info(), MediaType::NewsletterMusicArtwork);
        assert_eq!(artwork.app_info().mms_type(), "newsletter-music-artwork");
        assert_eq!(
            artwork.app_info().upload_path(),
            "/mms/newsletter-music-artwork"
        );
        let requests = DownloadUtils::prepare_download_requests(&artwork, &mock_route()).unwrap();
        assert!(requests[0].url.ends_with(&format!(
            "token={}",
            BASE64_URL_SAFE_NO_PAD.encode(hash.as_bytes())
        )));
        assert!(
            matches!(&requests[0].decryption, MediaDecryption::Plaintext { file_sha256 } if file_sha256 == &hash)
        );
        DownloadUtils::validate_plaintext_sha256(plaintext, &hash).unwrap();
        assert!(
            DownloadUtils::validate_plaintext_sha256(plaintext, &FileSha256::from_bytes([0; 32]))
                .is_err()
        );
    }

    #[test]
    fn chat_wallpaper_image_uses_its_own_media_path_and_key_derivation_context() {
        assert_eq!(
            MediaType::ChatWallpaperImage.app_info(),
            "WhatsApp Chat Wallpaper Keys"
        );
        assert_eq!(
            MediaType::ChatWallpaperImage.mms_type(),
            "chat-wallpaper-image"
        );
        assert_eq!(
            MediaType::ChatWallpaperImage.upload_path(),
            "/mms/chat-wallpaper-image"
        );
        assert!(MediaType::ChatWallpaperImage.is_encrypted());
    }

    #[test]
    fn custom_chat_wallpaper_downloads_through_the_typed_media_path() {
        let plaintext = b"synthetic chat wallpaper bytes";
        let enc = crate::upload::encrypt_media(plaintext, MediaType::ChatWallpaperImage)
            .expect("encrypt chat wallpaper fixture");
        let mut wallpaper = wa::message::ChatCustomImageWallpaper::default();
        wallpaper.direct_path = Some("/v/t62.7118-24/example.enc".into());
        wallpaper.media_key = Some(enc.media_key.as_bytes().to_vec());
        wallpaper.file_enc_sha256 = Some(enc.file_enc_sha256.as_bytes().to_vec());
        wallpaper.file_sha256 = Some(enc.file_sha256.as_bytes().to_vec());
        assert!(wallpaper.file_length().is_none());
        assert_eq!(wallpaper.app_info(), MediaType::ChatWallpaperImage);

        let requests = DownloadUtils::prepare_download_requests(&wallpaper, &mock_route())
            .expect("wallpaper download requests");
        assert!(!requests.is_empty());
        let MediaDecryption::Encrypted {
            media_key,
            media_type,
        } = &requests[0].decryption
        else {
            panic!("chat wallpaper must decrypt as E2E media");
        };
        assert_eq!(*media_type, MediaType::ChatWallpaperImage);
        let decrypted =
            DownloadUtils::verify_and_decrypt(&enc.data_to_upload, media_key, *media_type)
                .expect("decrypt chat wallpaper fixture");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn group_history_uses_its_own_media_path_and_key_derivation_context() {
        assert_eq!(MediaType::GroupHistory.app_info(), "Group History");
        assert_eq!(MediaType::GroupHistory.mms_type(), "group-history");
        assert_eq!(MediaType::GroupHistory.upload_path(), "/mms/group-history");
        assert_ne!(
            MediaType::GroupHistory.app_info(),
            MediaType::History.app_info()
        );

        let media_key = [0x5A; 32];
        let group_history_keys = DownloadUtils::get_media_keys(&media_key, MediaType::GroupHistory)
            .expect("group history media keys");
        let history_keys = DownloadUtils::get_media_keys(&media_key, MediaType::History)
            .expect("history media keys");
        assert_ne!(group_history_keys, history_keys);
        // Independent Node.js hkdfSync('sha256', [0x5a; 32], empty salt,
        // 'Group History', 112) fixture from the pinned WA Web media info.
        assert_eq!(
            *group_history_keys.iv.as_bytes(),
            [
                0x71, 0xba, 0xe6, 0x97, 0x44, 0x61, 0xbf, 0x53, 0xab, 0xc8, 0x9a, 0xcd, 0xf9, 0xca,
                0xbe, 0x19
            ]
        );
    }

    #[test]
    fn chat_wallpaper_uses_mobile_hkdf_context() {
        let keys = DownloadUtils::get_media_keys(&[0x5A; 32], MediaType::ChatWallpaperImage)
            .expect("chat wallpaper media keys");
        // Independent HKDF-SHA256 (empty salt, 112 bytes) over
        // `WhatsApp Chat Wallpaper Keys`, the info string the Baileys forks
        // that implement shared themes derive from. Only the IV is pinned:
        // the cipher and MAC keys follow from the same expansion.
        assert_eq!(
            *keys.iv.as_bytes(),
            [
                0xF3, 0x66, 0x11, 0x59, 0xEB, 0x9D, 0x7F, 0x60, 0x37, 0x56, 0x78, 0x4D, 0x6E, 0x0D,
                0x29, 0xDC
            ]
        );
    }

    #[test]
    fn group_history_bundle_downloads_through_the_typed_media_path() {
        let plaintext = b"synthetic group history bundle bytes";
        let enc = crate::upload::encrypt_media(plaintext, MediaType::GroupHistory)
            .expect("encrypt group history fixture");
        let bundle = {
            let mut proto_contract_fixture = wa::message::MessageHistoryBundle::default();
            proto_contract_fixture.mimetype = Some("application/protobuf".into());
            proto_contract_fixture.file_sha256 = Some(enc.file_sha256.as_bytes().to_vec());
            proto_contract_fixture.media_key = Some(enc.media_key.as_bytes().to_vec());
            proto_contract_fixture.file_enc_sha256 = Some(enc.file_enc_sha256.as_bytes().to_vec());
            proto_contract_fixture.direct_path = Some("/v/synthetic-group-history.enc".into());
            proto_contract_fixture
        };
        assert!(bundle.file_length().is_none());
        assert_eq!(bundle.app_info(), MediaType::GroupHistory);

        let requests = DownloadUtils::prepare_download_requests(&bundle, &mock_route())
            .expect("bundle download requests");
        assert!(!requests.is_empty());
        let MediaDecryption::Encrypted {
            media_key,
            media_type,
        } = &requests[0].decryption
        else {
            panic!("group history bundle must decrypt as E2E media");
        };
        assert_eq!(*media_type, MediaType::GroupHistory);
        let decrypted =
            DownloadUtils::verify_and_decrypt(&enc.data_to_upload, media_key, *media_type)
                .expect("decrypt group history fixture");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn hash_checked_decryption_covers_padding_and_short_reads() {
        use std::io::{Cursor, Read};
        struct ShortReads<'a> {
            remaining: &'a [u8],
            chunk: usize,
        }
        impl Read for ShortReads<'_> {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let n = out.len().min(self.chunk).min(self.remaining.len());
                out[..n].copy_from_slice(&self.remaining[..n]);
                self.remaining = &self.remaining[n..];
                Ok(n)
            }
        }

        for len in [
            0, 1, 15, 16, 17, 25, 26, 27, 63, 64, 65, 79, 80, 81, 89, 90, 91, 127, 128, 129, 8127,
            8128, 8129, 8191, 8192, 8193, 32781,
        ] {
            let plaintext = vec![0x59; len];
            let enc = crate::upload::encrypt_media(&plaintext, MediaType::Image).unwrap();
            for chunk in [1, 7, 10, 16, 31, 63, 64, 65, 89, 90, 127, 128, 129, 8192] {
                let mut output = Cursor::new(Vec::new());
                let written = DownloadUtils::decrypt_stream_to_writer_with_hashes(
                    ShortReads {
                        remaining: &enc.data_to_upload,
                        chunk,
                    },
                    enc.media_key.as_bytes(),
                    MediaType::Image,
                    Some(enc.file_enc_sha256.as_bytes()),
                    Some(enc.file_sha256.as_bytes()),
                    &mut output,
                )
                .unwrap();
                assert_eq!(written, len as u64);
                assert_eq!(output.into_inner(), plaintext);
            }
            let mut buffered = enc.data_to_upload.clone();
            DownloadUtils::verify_and_decrypt_in_place_with_hashes(
                &mut buffered,
                enc.media_key.as_bytes(),
                MediaType::Image,
                Some(enc.file_enc_sha256.as_bytes()),
                Some(enc.file_sha256.as_bytes()),
            )
            .unwrap();
            assert_eq!(buffered, plaintext);
        }
    }

    #[test]
    fn hash_checked_decryption_still_rejects_bad_mac_and_padding() {
        use hmac::KeyInit;
        use sha2::Digest;

        let plaintext = b"authenticated fixture";
        let media_key = [0x4A; 32];
        let mut bad_mac = encrypted_media_fixture(plaintext, &media_key, MediaType::Image);
        let bad_mac_len = bad_mac.len() - 1;
        bad_mac[bad_mac_len] ^= 1;
        let expected_bad_mac_hash = Sha256::digest(&bad_mac);

        let mut bad_padding = encrypted_media_fixture(&[0x62; 16], &media_key, MediaType::Image);
        let ciphertext_len = bad_padding.len() - MEDIA_MAC_SIZE;
        // Alter the previous CBC block so the final PKCS#7 byte becomes 17,
        // then authenticate the malformed ciphertext with the synthetic key.
        bad_padding[ciphertext_len - AES_BLOCK_SIZE - 1] ^= 1;
        let keys = DownloadUtils::get_media_keys(&media_key, MediaType::Image).unwrap();
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(keys.mac_key.as_bytes()).unwrap();
        mac.update(keys.iv.as_bytes());
        mac.update(&bad_padding[..ciphertext_len]);
        let tag = mac.finalize().into_bytes();
        bad_padding[ciphertext_len..].copy_from_slice(&tag[..MEDIA_MAC_SIZE]);
        let expected_bad_padding_hash = Sha256::digest(&bad_padding);

        for (payload, encrypted_hash) in [
            (&bad_mac, expected_bad_mac_hash.as_slice()),
            (&bad_padding, expected_bad_padding_hash.as_slice()),
        ] {
            let mut output = Vec::new();
            assert!(
                DownloadUtils::decrypt_stream_to_writer_with_hashes(
                    payload.as_slice(),
                    &media_key,
                    MediaType::Image,
                    Some(encrypted_hash),
                    Some(Sha256::digest(plaintext).as_slice()),
                    &mut output,
                )
                .is_err()
            );

            let mut buffered = payload.clone();
            assert!(
                DownloadUtils::verify_and_decrypt_in_place_with_hashes(
                    &mut buffered,
                    &media_key,
                    MediaType::Image,
                    Some(encrypted_hash),
                    Some(Sha256::digest(plaintext).as_slice()),
                )
                .is_err()
            );
        }
    }

    #[test]
    fn streamed_batches_still_require_complete_authenticated_input() {
        let plaintext = vec![0x59; 20_000];
        let enc = crate::upload::encrypt_media(&plaintext, MediaType::Image).unwrap();
        let decode = |data: &[u8], encrypted_hash: &[u8], plaintext_hash: &[u8]| {
            let mut output = Vec::new();
            let result = DownloadUtils::decrypt_stream_to_writer_with_hashes(
                data,
                enc.media_key.as_bytes(),
                MediaType::Image,
                Some(encrypted_hash),
                Some(plaintext_hash),
                &mut output,
            );
            (result, output)
        };
        for removed in 1..=128 {
            let (result, _) = decode(
                &enc.data_to_upload[..enc.data_to_upload.len() - removed],
                enc.file_enc_sha256.as_bytes(),
                enc.file_sha256.as_bytes(),
            );
            assert!(result.is_err(), "accepted a prefix missing {removed} bytes");
        }
        let mut corrupt = enc.data_to_upload.clone();
        corrupt[8192] ^= 1;
        let (result, output) = decode(
            &corrupt,
            enc.file_enc_sha256.as_bytes(),
            enc.file_sha256.as_bytes(),
        );
        assert!(!output.is_empty(), "fixture must exercise emitted batches");
        assert!(matches!(
            result.unwrap_err(),
            MediaDecryptionError::InvalidMac
        ));
        for (encrypted, plaintext_hash, expected) in [
            (
                &[0; 32],
                enc.file_sha256.as_bytes(),
                MediaDecryptionError::EncryptedSha256Mismatch,
            ),
            (
                enc.file_enc_sha256.as_bytes(),
                &[0; 32],
                MediaDecryptionError::PlaintextSha256Mismatch,
            ),
        ] {
            let (result, _) = decode(&enc.data_to_upload, encrypted, plaintext_hash);
            let actual = result.unwrap_err();
            assert_eq!(
                std::mem::discriminant(&actual),
                std::mem::discriminant(&expected)
            );
        }
    }

    #[test]
    fn hash_checked_decryption_distinguishes_absent_and_incorrect_hashes() {
        let plaintext = b"independent hash checks";
        let enc = crate::upload::encrypt_media(plaintext, MediaType::Image).unwrap();
        for (encrypted, decrypted) in [
            (None, None),
            (Some(enc.file_enc_sha256.as_bytes().as_slice()), None),
            (None, Some(enc.file_sha256.as_bytes().as_slice())),
        ] {
            let mut output = Vec::new();
            DownloadUtils::decrypt_stream_to_writer_with_hashes(
                enc.data_to_upload.as_slice(),
                enc.media_key.as_bytes(),
                MediaType::Image,
                encrypted,
                decrypted,
                &mut output,
            )
            .unwrap();
            assert_eq!(output, plaintext);
            let mut buffered = enc.data_to_upload.clone();
            DownloadUtils::verify_and_decrypt_in_place_with_hashes(
                &mut buffered,
                enc.media_key.as_bytes(),
                MediaType::Image,
                encrypted,
                decrypted,
            )
            .unwrap();
            assert_eq!(buffered, plaintext);
        }
        let mut wrong = *enc.file_sha256.as_bytes();
        wrong[0] ^= 1;
        for bad in [&wrong[..], &[][..]] {
            let mut output = Vec::new();
            let error = DownloadUtils::decrypt_stream_to_writer_with_hashes(
                enc.data_to_upload.as_slice(),
                enc.media_key.as_bytes(),
                MediaType::Image,
                Some(enc.file_enc_sha256.as_bytes()),
                Some(bad),
                &mut output,
            )
            .unwrap_err();
            assert!(matches!(
                error,
                MediaDecryptionError::PlaintextSha256Mismatch
            ));
            let error = DownloadUtils::verify_and_decrypt_in_place_with_hashes(
                &mut enc.data_to_upload.clone(),
                enc.media_key.as_bytes(),
                MediaType::Image,
                Some(enc.file_enc_sha256.as_bytes()),
                Some(bad),
            )
            .unwrap_err();
            assert!(matches!(
                error,
                MediaDecryptionError::PlaintextSha256Mismatch
            ));
        }
    }

    #[test]
    fn download_debug_redacts_nested_keys_and_signed_urls() {
        let decryption = MediaDecryption::Encrypted {
            media_key: vec![179; 32],
            media_type: MediaType::Video,
        };
        for rendered in [format!("{decryption:?}"), format!("{decryption:#?}")] {
            assert!(!rendered.contains("179"), "{rendered}");
            assert!(rendered.contains("Video"), "{rendered}");
        }
        let request = DownloadRequest {
            url: "https://synthetic-user:synthetic-password@cdn.example.com/file?auth=synthetic-auth#synthetic-fragment".into(),
            decryption,
        };
        for rendered in [format!("{request:?}"), format!("{request:#?}")] {
            assert!(!rendered.contains("synthetic-"), "{rendered}");
            assert!(!rendered.contains("179"), "{rendered}");
            assert!(rendered.contains("Video"), "{rendered}");
            assert!(rendered.contains("cdn.example.com"), "{rendered}");
        }
        assert!(
            matches!(request.decryption, MediaDecryption::Encrypted { media_key, .. } if media_key == vec![179; 32])
        );
    }

    struct MockDownloadable {
        direct_path: Option<String>,
        static_url: Option<String>,
        media_key: Option<Vec<u8>>,
        file_sha256: Option<Vec<u8>>,
        file_enc_sha256: Option<Vec<u8>>,
        media_type: MediaType,
    }

    impl Downloadable for MockDownloadable {
        fn direct_path(&self) -> Option<&str> {
            self.direct_path.as_deref()
        }
        fn media_key(&self) -> Option<&[u8]> {
            self.media_key.as_deref()
        }
        fn file_enc_sha256(&self) -> Option<&[u8]> {
            self.file_enc_sha256.as_deref()
        }
        fn file_sha256(&self) -> Option<&[u8]> {
            self.file_sha256.as_deref()
        }
        fn file_length(&self) -> Option<u64> {
            Some(1024)
        }
        fn app_info(&self) -> MediaType {
            self.media_type
        }
        fn static_url(&self) -> Option<&str> {
            self.static_url.as_deref()
        }
    }

    fn mock_hosts() -> Vec<MediaHost> {
        vec![
            MediaHost::new("cdn1.example.com"),
            MediaHost::new("cdn2.example.com"),
        ]
    }

    fn mock_route() -> MediaRoute {
        MediaRoute::new(mock_hosts())
    }

    /// Every variant. The exhaustive match in
    /// `every_media_type_builds_download_urls` is what forces a new
    /// one to be named here instead of silently skipping the URL assertions.
    const ALL_MEDIA_TYPES: [MediaType; 17] = [
        MediaType::Image,
        MediaType::Video,
        MediaType::Audio,
        MediaType::Document,
        MediaType::History,
        MediaType::GroupHistory,
        MediaType::AppState,
        MediaType::Sticker,
        MediaType::StickerPack,
        MediaType::StickerPackThumbnail,
        MediaType::LinkThumbnail,
        MediaType::ProductCatalogImage,
        MediaType::MusicArtwork,
        MediaType::NewsletterMusicArtwork,
        MediaType::Ptt,
        MediaType::Gif,
        MediaType::ChatWallpaperImage,
    ];

    fn encrypted_media_fixture(
        plaintext: &[u8],
        media_key: &[u8],
        media_type: MediaType,
    ) -> Vec<u8> {
        use crate::libsignal::crypto::{CryptographicMac, aes_256_cbc_encrypt_into};

        let keys = DownloadUtils::get_media_keys(media_key, media_type).unwrap();
        let mut payload = Vec::new();
        aes_256_cbc_encrypt_into(
            plaintext,
            keys.cipher_key.as_bytes(),
            keys.iv.as_bytes(),
            &mut payload,
        )
        .unwrap();
        let mut mac = CryptographicMac::new("HmacSha256", keys.mac_key.as_bytes()).unwrap();
        mac.update(keys.iv.as_bytes());
        mac.update(&payload);
        payload.extend_from_slice(&mac.finalize()[..MEDIA_MAC_SIZE]);
        payload
    }

    #[test]
    fn in_place_media_decrypt_matches_streaming_without_reallocating() {
        let media_key = [0x42; 32];
        for plaintext_len in [0_usize, 1, 15, 16, 17, 8 * 1024 + 7, 128 * 1024 + 3] {
            let plaintext: Vec<u8> = (0..plaintext_len)
                .map(|index| index.wrapping_mul(31) as u8)
                .collect();
            let encrypted = encrypted_media_fixture(&plaintext, &media_key, MediaType::History);
            let streaming = DownloadUtils::decrypt_stream(
                std::io::Cursor::new(&encrypted),
                &media_key,
                MediaType::History,
            )
            .unwrap();

            let mut in_place = encrypted;
            let allocation = in_place.as_ptr();
            let capacity = in_place.capacity();
            DownloadUtils::verify_and_decrypt_in_place(
                &mut in_place,
                &media_key,
                MediaType::History,
            )
            .unwrap();

            assert_eq!(in_place, plaintext, "plaintext length {plaintext_len}");
            assert_eq!(in_place, streaming, "plaintext length {plaintext_len}");
            assert_eq!(in_place.as_ptr(), allocation, "allocation must be reused");
            assert_eq!(in_place.capacity(), capacity, "capacity must be reused");
        }
    }

    /// A `Read` that never returns more than `step` bytes, so the streaming
    /// decryptor's carry/compaction path sees non-block-aligned refills.
    struct ThrottledReader<'a> {
        data: &'a [u8],
        step: usize,
    }

    impl std::io::Read for ThrottledReader<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let n = self.step.min(out.len()).min(self.data.len());
            out[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    /// A `Write` that records how many calls it received and how much they carried.
    #[derive(Default)]
    struct CountingWriter {
        writes: usize,
        bytes: Vec<u8>,
    }

    impl std::io::Write for CountingWriter {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn incremental_decrypt_checks_complete_authenticated_input() {
        let plaintext = vec![0x59; 20_000];
        let encrypted = crate::upload::encrypt_media(&plaintext, MediaType::Image).unwrap();
        let decode = |ciphertext: &[u8]| {
            let mut output = Vec::new();
            let mut stream = MediaDecryptStream::new(
                encrypted.media_key.as_bytes(),
                MediaType::Image,
                MediaHashChecks::Both,
            )
            .unwrap();
            for chunk in ciphertext.chunks(5003) {
                stream.push(chunk, &mut output).unwrap();
            }
            let result = stream.finish(
                Some(encrypted.file_enc_sha256.as_bytes()),
                Some(encrypted.file_sha256.as_bytes()),
                &mut output,
            );
            (result, output)
        };
        let (result, output) = decode(&encrypted.data_to_upload);
        assert_eq!(result.unwrap(), plaintext.len() as u64);
        assert_eq!(output, plaintext);
        let (result, _) = decode(&encrypted.data_to_upload[..encrypted.data_to_upload.len() - 1]);
        assert!(result.is_err());
    }

    #[test]
    fn streaming_decrypt_is_independent_of_reader_chunking() {
        // The refill loop withholds a MAC + one block and only ever processes a
        // block-aligned prefix, so odd read sizes must not shift a single byte.
        let media_key = [0x5B; 32];
        let plaintext: Vec<u8> = (0..70_000_usize)
            .map(|index| index.wrapping_mul(17) as u8)
            .collect();
        let encrypted = encrypted_media_fixture(&plaintext, &media_key, MediaType::Video);

        for step in [1_usize, 7, 15, 16, 17, 26, 4096, 8192, 8193, 100_000] {
            let out = DownloadUtils::decrypt_stream(
                ThrottledReader {
                    data: &encrypted,
                    step,
                },
                &media_key,
                MediaType::Video,
            )
            .unwrap();
            assert_eq!(out, plaintext, "reader step {step}");
        }
    }

    #[test]
    fn streaming_decrypt_writes_whole_batches_not_single_blocks() {
        // Pins the batching: an unbuffered writer (a `File`) pays one syscall
        // per write, so a 16-byte-per-block loop would be ~64k writes here.
        let media_key = [0x6C; 32];
        let plaintext = vec![0xA7u8; 1024 * 1024];
        let encrypted = encrypted_media_fixture(&plaintext, &media_key, MediaType::Document);

        let mut writer = CountingWriter::default();
        DownloadUtils::decrypt_stream_to_writer(
            std::io::Cursor::new(&encrypted),
            &media_key,
            MediaType::Document,
            &mut writer,
        )
        .unwrap();

        assert_eq!(writer.bytes, plaintext);
        let blocks = plaintext.len() / AES_BLOCK_SIZE;
        let max_writes = encrypted.len().div_ceil(STREAM_CHUNK_SIZE) + 2;
        assert!(
            writer.writes <= max_writes,
            "expected at most {max_writes} batched writes for {blocks} blocks, got {}",
            writer.writes
        );
    }

    #[test]
    fn in_place_media_decrypt_authenticates_before_mutating() {
        let media_key = [0x24; 32];
        let mut encrypted =
            encrypted_media_fixture(b"authenticated payload", &media_key, MediaType::History);
        let last = encrypted.len() - 1;
        encrypted[last] ^= 1;
        let original = encrypted.clone();

        assert!(matches!(
            DownloadUtils::verify_and_decrypt_in_place(
                &mut encrypted,
                &media_key,
                MediaType::History,
            ),
            Err(MediaDecryptionError::InvalidMac)
        ));
        assert_eq!(encrypted, original);
    }

    #[test]
    fn download_urls_preserve_signed_queries_encoding_and_fragments() {
        for direct_path in [
            "/mms/a%2Fb.enc?x=one%26two&plus=%2B&empty=#part%20one",
            "mms/a%2Fb.enc?x=one%26two&plus=%2B&empty=#part%20one",
        ] {
            let media = MockDownloadable {
                direct_path: Some(direct_path.into()),
                static_url: None,
                media_key: Some(vec![1; 32]),
                file_sha256: Some(vec![2; 32]),
                file_enc_sha256: Some(vec![3; 32]),
                media_type: MediaType::Image,
            };
            let requests = DownloadUtils::prepare_download_requests(&media, &mock_route()).unwrap();
            assert_eq!(requests.len(), 2);
            for (index, request) in requests.iter().enumerate() {
                let url = url::Url::parse(&request.url).unwrap();
                assert_eq!(url.host_str(), Some(mock_hosts()[index].hostname.as_str()));
                assert_eq!(url.path(), "/mms/a%2Fb.enc");
                assert_eq!(url.fragment(), Some("part%20one"));
                let pairs = url.query_pairs().collect::<Vec<_>>();
                assert_eq!(
                    pairs
                        .iter()
                        .map(|(k, v)| (k.as_ref(), v.as_ref()))
                        .collect::<Vec<_>>(),
                    vec![
                        ("x", "one&two"),
                        ("plus", "+"),
                        ("empty", ""),
                        ("token", BASE64_URL_SAFE_NO_PAD.encode([3; 32]).as_str()),
                    ]
                );
                assert!(request.url.contains("x=one%26two&plus=%2B&empty=&token="));
            }
        }
    }

    #[test]
    fn adding_a_token_preserves_existing_query_bytes() {
        let query = "space=a%20b&plus=a+b&lower=%2f&upper=%2F&empty=&flag&dup=1&dup=2";
        let media = MockDownloadable {
            direct_path: Some(format!("/media?{query}#fragment")),
            static_url: None,
            media_key: Some(vec![1; 32]),
            file_sha256: Some(vec![2; 32]),
            file_enc_sha256: Some(vec![3; 32]),
            media_type: MediaType::Image,
        };
        let requests = DownloadUtils::prepare_download_requests(&media, &mock_route()).unwrap();
        let expected = format!("{query}&token={}", BASE64_URL_SAFE_NO_PAD.encode([3; 32]));
        for request in requests {
            let url = url::Url::parse(&request.url).unwrap();
            assert_eq!(url.query(), Some(expected.as_str()));
            assert_eq!(url.fragment(), Some("fragment"));
        }
    }

    #[test]
    fn uri_download_resolution_matches_the_url_oracle() {
        for (host, path) in [
            (
                "cdn.example.com",
                "/a%2Fb?x=%20&plus=+&dup=1&dup=2#part%20one",
            ),
            ("cdn.example.com", "relative/../file?flag&empty=&tail=1&"),
            ("cdn.example.com", "../file?x=%2f"),
            ("cdn.example.com", "?x=one%26two#fragment"),
            ("cdn.example.com", "#fragment"),
            ("cdn.example.com", ""),
            ("cdn.example.com", "//cdn.example.com/file"),
            ("cdn.example.com", "https://CDN.EXAMPLE.COM:443/file?x=1"),
            ("cdn.example.com:8443", "/file?x=1"),
            ("[::1]:8443", "https://[::1]:8443/file?x=1#part"),
            ("127.0.0.1:8080", "/file"),
        ] {
            let media = MockDownloadable {
                direct_path: Some(path.into()),
                static_url: None,
                media_key: Some(vec![1; 32]),
                file_sha256: Some(vec![2; 32]),
                file_enc_sha256: Some(vec![3; 32]),
                media_type: MediaType::Image,
            };
            let mut oracle = url::Url::parse(&format!("https://{host}/"))
                .unwrap()
                .join(path)
                .unwrap();
            oracle
                .query_pairs_mut()
                .append_pair("token", &BASE64_URL_SAFE_NO_PAD.encode([3; 32]));
            let requests = DownloadUtils::prepare_download_requests(
                &media,
                &MediaRoute::new(vec![MediaHost::new(host)]),
            )
            .unwrap();
            let actual = url::Url::parse(&requests[0].url).unwrap();
            assert_eq!(actual, oracle, "{host} {path}");
        }
    }

    #[test]
    fn download_references_reject_uri_repairs_and_ambiguous_authorities() {
        let mut media = MockDownloadable {
            direct_path: None,
            static_url: None,
            media_key: Some(vec![1; 32]),
            file_sha256: Some(vec![2; 32]),
            file_enc_sha256: Some(vec![3; 32]),
            media_type: MediaType::Image,
        };
        let route = MediaRoute::new(vec![MediaHost::new("cdn.example.com")]);
        for path in [
            "/raw space",
            "/raw\tcontrol",
            "/café",
            "/file?bad=%zz",
            "/file?bad=%",
            "https://cdn.example.com:65536/file",
            "https://cdn.example.com:/file",
            "https://%63dn.example.com/file",
            "https://@cdn.example.com/file",
            "https:///evil.example/file",
            "https:evil.example/file",
        ] {
            media.direct_path = Some(path.into());
            assert!(
                DownloadUtils::prepare_download_requests(&media, &route).is_err(),
                "{path}"
            );
        }
        media.direct_path = Some("/file".into());
        for host in [
            "",
            "cdn.example.com:",
            "cdn.example.com:65536",
            "cdn.example.com:port",
            "%63dn.example.com",
            "cdn.example.com%2f.evil.example",
            "[v1.example]",
            "@cdn.example.com",
            "cdn.example.com;other",
            "cdn.example.com\n",
        ] {
            let route = MediaRoute::new(vec![MediaHost::new(host)]);
            assert!(
                DownloadUtils::prepare_download_requests(&media, &route).is_err(),
                "{host}"
            );
        }
    }

    #[test]
    fn invalid_hosts_do_not_discard_valid_fallbacks() {
        let media = MockDownloadable {
            direct_path: Some("/media?x=1".into()),
            static_url: None,
            media_key: Some(vec![1; 32]),
            file_sha256: Some(vec![2; 32]),
            file_enc_sha256: Some(vec![3; 32]),
            media_type: MediaType::Image,
        };
        let route = MediaRoute::new(vec![
            MediaHost::new("bad.example/path"),
            MediaHost::new("cdn1.example.com"),
            MediaHost::new("bad.example?query"),
            MediaHost::new("cdn2.example.com"),
        ]);
        let requests = DownloadUtils::prepare_download_requests(&media, &route).unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].url.starts_with("https://cdn1.example.com/"));
        assert!(requests[1].url.starts_with("https://cdn2.example.com/"));
    }

    #[test]
    fn ipv6_origins_compare_addresses_without_rewriting_signed_urls() {
        let query = "sig=%2f%2F&plus=+&flag&dup=1&dup=2";
        for (host, reference) in [
            ("[0:0:0:0:0:0:0:1]:8443", "https://[::1]:8443"),
            ("[::1]:8443", "https://[0:0:0:0:0:0:0:1]:8443"),
            ("[2001:db8::a]", "https://[2001:0DB8:0:0:0:0:0:000A]:443"),
            ("[::ffff:192.0.2.1]", "https://[0:0:0:0:0:ffff:c000:201]"),
        ] {
            let media = MockDownloadable {
                direct_path: Some(format!("{reference}/file%2Fname?{query}#part%20one")),
                static_url: None,
                media_key: Some(vec![1; 32]),
                file_sha256: Some(vec![2; 32]),
                file_enc_sha256: Some(vec![3; 32]),
                media_type: MediaType::Image,
            };
            let route = MediaRoute::new(vec![MediaHost::new(host)]);
            let requests = DownloadUtils::prepare_download_requests(&media, &route).unwrap();
            assert_eq!(
                requests[0].url,
                format!(
                    "{reference}/file%2Fname?{query}&token={}#part%20one",
                    BASE64_URL_SAFE_NO_PAD.encode([3; 32])
                )
            );
        }
        for reference in [
            "https://[::2]:8443/file",
            "https://[::1]:8444/file",
            "http://[::1]:8443/file",
            "https://secret@[::1]:8443/file",
            "https://[::1]:/file",
            "https://127.0.0.1:8443/file",
        ] {
            let media = MockDownloadable {
                direct_path: Some(reference.into()),
                static_url: None,
                media_key: Some(vec![1; 32]),
                file_sha256: Some(vec![2; 32]),
                file_enc_sha256: Some(vec![3; 32]),
                media_type: MediaType::Image,
            };
            let route = MediaRoute::new(vec![MediaHost::new("[0:0:0:0:0:0:0:1]:8443")]);
            assert!(
                DownloadUtils::prepare_download_requests(&media, &route).is_err(),
                "{reference}"
            );
        }
    }

    #[test]
    fn download_direct_paths_cannot_change_the_route_origin() {
        let mut media = MockDownloadable {
            direct_path: None,
            static_url: None,
            media_key: Some(vec![1; 32]),
            file_sha256: Some(vec![2; 32]),
            file_enc_sha256: Some(vec![3; 32]),
            media_type: MediaType::Image,
        };
        let route = MediaRoute::new(vec![MediaHost::new("cdn.example.com")]);
        for path in [
            "//evil.example/file",
            "https://evil.example/file",
            "http://cdn.example.com/file",
            "https://cdn.example.com:444/file",
            "https://user:secret@cdn.example.com/file",
            "\\\\evil.example/file",
        ] {
            media.direct_path = Some(path.into());
            assert!(
                DownloadUtils::prepare_download_requests(&media, &route).is_err(),
                "{path}"
            );
        }
        media.direct_path = Some("https://cdn.example.com/file?existing=value".into());
        assert!(DownloadUtils::prepare_download_requests(&media, &route).is_ok());
        for host in [
            "cdn.example.com/other",
            "user:secret@cdn.example.com",
            "cdn.example.com?secret=value",
            "cdn.example.com#secret",
        ] {
            let route = MediaRoute::new(vec![MediaHost::new(host)]);
            assert!(
                DownloadUtils::prepare_download_requests(&media, &route).is_err(),
                "{host}"
            );
        }
    }

    #[test]
    fn transport_validation_preserves_optional_metadata_and_raw_keys() {
        let mut media = MockDownloadable {
            direct_path: None,
            static_url: Some("https://mmg.whatsapp.net/static?signature=unchanged#fragment".into()),
            media_key: Some(vec![1; 16]),
            file_sha256: None,
            file_enc_sha256: None,
            media_type: MediaType::Image,
        };
        let route = MediaRoute::new(Vec::new());
        let request = DownloadUtils::prepare_download_requests(&media, &route)
            .unwrap()
            .remove(0);
        assert_eq!(request.url, media.static_url.as_deref().unwrap());
        assert!(
            matches!(request.decryption, MediaDecryption::Encrypted { media_key, .. } if media_key.len() == 16)
        );

        media.static_url = None;
        media.direct_path = Some("/file".into());
        media.file_enc_sha256 = Some(vec![3; 32]);
        // A plaintext hash has always been optional for encrypted references.
        assert!(DownloadUtils::prepare_download_requests(&media, &mock_route()).is_ok());

        media.media_type = MediaType::NewsletterMusicArtwork;
        media.file_sha256 = Some(vec![2; 32]);
        let request = DownloadUtils::prepare_download_requests(&media, &mock_route())
            .unwrap()
            .remove(0);
        assert!(matches!(
            request.decryption,
            MediaDecryption::Plaintext { .. }
        ));
    }

    #[test]
    fn transport_validation_rejects_present_invalid_hashes_and_incompatible_modes() {
        let mut media = MockDownloadable {
            direct_path: Some("/file".into()),
            static_url: None,
            media_key: Some(vec![1; 32]),
            file_sha256: Some(vec![2; 32]),
            file_enc_sha256: Some(vec![3; 32]),
            media_type: MediaType::Image,
        };
        for length in [0, 31, 33] {
            media.file_sha256 = Some(vec![2; length]);
            assert_eq!(
                DownloadUtils::validate_download_metadata(&media),
                Err(DownloadPreparationError::InvalidPlaintextHashLength)
            );
            media.file_sha256 = Some(vec![2; 32]);
            media.file_enc_sha256 = Some(vec![3; length]);
            assert_eq!(
                DownloadUtils::validate_download_metadata(&media),
                Err(DownloadPreparationError::InvalidEncryptedHashLength)
            );
            media.file_enc_sha256 = Some(vec![3; 32]);
        }
        media.media_type = MediaType::ProductCatalogImage;
        assert_eq!(
            DownloadUtils::validate_download_metadata(&media),
            Err(DownloadPreparationError::RequiresPlaintext)
        );
    }

    #[test]
    fn prepare_requests_encrypted() {
        let d = MockDownloadable {
            direct_path: Some("/v/t1/media.enc".into()),
            static_url: None,
            media_key: Some(vec![1; 32]),
            file_sha256: Some(vec![2; 32]),
            file_enc_sha256: Some(vec![3; 32]),
            media_type: MediaType::Image,
        };
        let reqs = DownloadUtils::prepare_download_requests(&d, &mock_route()).unwrap();
        assert_eq!(reqs.len(), 2);
        assert!(matches!(
            &reqs[0].decryption,
            MediaDecryption::Encrypted { media_type, .. } if *media_type == MediaType::Image
        ));
        let expected_token = BASE64_URL_SAFE_NO_PAD.encode([3u8; 32]);
        assert!(reqs[0].url.contains(&expected_token));
        assert!(reqs[0].url.starts_with("https://cdn1.example.com"));
        assert!(reqs[1].url.starts_with("https://cdn2.example.com"));
    }

    #[test]
    fn unauthenticated_urls_omit_auth_and_cover_every_host_in_order() {
        let d = MockDownloadable {
            direct_path: Some("/v/t1/media.enc".into()),
            static_url: None,
            media_key: Some(vec![1; 32]),
            file_sha256: Some(vec![2; 32]),
            file_enc_sha256: Some(vec![3; 32]),
            media_type: MediaType::Image,
        };
        let route = MediaRoute::new(mock_hosts());
        let reqs = DownloadUtils::prepare_download_requests(&d, &route).unwrap();
        let token = BASE64_URL_SAFE_NO_PAD.encode([3u8; 32]);
        assert_eq!(
            reqs.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(),
            vec![
                format!("https://cdn1.example.com/v/t1/media.enc?token={token}"),
                format!("https://cdn2.example.com/v/t1/media.enc?token={token}"),
            ],
        );
        assert!(reqs.iter().all(|r| !r.url.contains("auth=")));
    }

    #[test]
    fn default_route_uses_the_known_cdn_hosts_without_auth() {
        let route = MediaRoute::default_hosts();
        assert_eq!(
            route
                .hosts
                .iter()
                .map(|h| h.hostname.as_str())
                .collect::<Vec<_>>(),
            vec!["mmg.whatsapp.net", "mmg-fallback.whatsapp.net"],
        );
    }

    #[test]
    fn every_media_type_builds_download_urls() {
        for media_type in ALL_MEDIA_TYPES {
            // No wildcard arm: a new variant stops compiling here until it is
            // added to ALL_MEDIA_TYPES, which is the only thing that makes the
            // array's length a guarantee rather than a hand-kept count.
            match media_type {
                MediaType::Image
                | MediaType::Video
                | MediaType::Audio
                | MediaType::Document
                | MediaType::History
                | MediaType::GroupHistory
                | MediaType::AppState
                | MediaType::Sticker
                | MediaType::StickerPack
                | MediaType::StickerPackThumbnail
                | MediaType::LinkThumbnail
                | MediaType::ProductCatalogImage
                | MediaType::MusicArtwork
                | MediaType::NewsletterMusicArtwork
                | MediaType::Ptt
                | MediaType::Gif
                | MediaType::ChatWallpaperImage => {}
            }

            let d = MockDownloadable {
                direct_path: Some("/v/t1/media.enc".into()),
                static_url: None,
                media_key: media_type.is_encrypted().then(|| vec![1; 32]),
                file_sha256: Some(vec![2; 32]),
                file_enc_sha256: Some(vec![3; 32]),
                media_type,
            };
            let token = BASE64_URL_SAFE_NO_PAD.encode(if d.is_encrypted() {
                [3u8; 32]
            } else {
                [2u8; 32]
            });

            let requests =
                DownloadUtils::prepare_download_requests(&d, &MediaRoute::new(mock_hosts()))
                    .unwrap();
            assert_eq!(
                requests[0].url,
                format!("https://cdn1.example.com/v/t1/media.enc?token={token}"),
                "{media_type:?}"
            );
        }
    }

    #[test]
    fn route_without_hosts_yields_no_requests() {
        let d = MockDownloadable {
            direct_path: Some("/v/t1/media.enc".into()),
            static_url: None,
            media_key: Some(vec![1; 32]),
            file_sha256: Some(vec![2; 32]),
            file_enc_sha256: Some(vec![3; 32]),
            media_type: MediaType::Image,
        };
        let reqs =
            DownloadUtils::prepare_download_requests(&d, &MediaRoute::new(Vec::new())).unwrap();
        assert!(reqs.is_empty());
    }

    #[test]
    fn prepare_requests_plaintext_newsletter() {
        let d = MockDownloadable {
            direct_path: Some("/newsletter/newsletter-image/abc".into()),
            static_url: None,
            media_key: None,
            file_sha256: Some(vec![4; 32]),
            file_enc_sha256: None,
            media_type: MediaType::Image,
        };
        let reqs = DownloadUtils::prepare_download_requests(&d, &mock_route()).unwrap();
        assert_eq!(reqs.len(), 2);
        assert!(matches!(
            &reqs[0].decryption,
            MediaDecryption::Plaintext { file_sha256 } if file_sha256 == &FileSha256::from_bytes([4u8; 32])
        ));
        // Token should be base64url of file_sha256 (not file_enc_sha256)
        let expected_token = BASE64_URL_SAFE_NO_PAD.encode([4u8; 32]);
        assert!(reqs[0].url.contains(&expected_token));
    }

    #[test]
    fn static_media_origins_fail_closed_and_allow_explicit_tls_fixtures() {
        let default_route = MediaRoute::default_hosts();
        for url in [
            "http://mmg.whatsapp.net/file",
            "https://127.0.0.1/file",
            "https://[::1]/file",
            "https://localhost/file",
            "https://mmg.whatsapp.net.evil.example/file",
            "https://mmg.whatsapp.net@localhost/file",
            "https://mmg.whatsapp.net:8443/file",
            "file:///etc/passwd",
            "https://mmg.whatsapp.net:/file",
            "https://%6dmg.whatsapp.net/file",
        ] {
            assert!(
                validate_static_media_url(url, &default_route.hosts).is_err(),
                "{url}"
            );
        }
        assert!(
            validate_static_media_url("https://mmg.whatsapp.net/file", &default_route.hosts)
                .is_ok()
        );
        assert!(
            validate_static_media_url(
                "https://scontent.example.fbcdn.net/file",
                &default_route.hosts
            )
            .is_err()
        );
        let local = MediaRoute::new(vec![MediaHost::new("127.0.0.1:8443")]);
        assert!(validate_static_media_url("https://127.0.0.1:8443/file", &local.hosts).is_ok());
        assert!(validate_static_media_url("https://127.0.0.1:8444/file", &local.hosts).is_err());
        assert!(validate_static_media_url("http://127.0.0.1:8443/file", &local.hosts).is_err());
    }

    #[test]
    fn prepare_requests_static_url() {
        let d = MockDownloadable {
            direct_path: Some("/unused".into()),
            static_url: Some("https://static.whatsapp.net/media/abc123".into()),
            media_key: None,
            file_sha256: Some(vec![5; 32]),
            file_enc_sha256: None,
            media_type: MediaType::Image,
        };
        let reqs = DownloadUtils::prepare_download_requests(&d, &mock_route()).unwrap();
        // Static URL bypasses host construction → single request
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].url, "https://static.whatsapp.net/media/abc123");
        assert!(matches!(
            &reqs[0].decryption,
            MediaDecryption::Plaintext { .. }
        ));
    }

    #[test]
    fn prepare_requests_static_url_needs_no_hosts() {
        let d = MockDownloadable {
            direct_path: Some("/unused".into()),
            static_url: Some("https://static.whatsapp.net/media/abc123".into()),
            media_key: None,
            file_sha256: Some(vec![5; 32]),
            file_enc_sha256: None,
            media_type: MediaType::Image,
        };
        let reqs =
            DownloadUtils::prepare_download_requests(&d, &MediaRoute::new(Vec::new())).unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].url, "https://static.whatsapp.net/media/abc123");
    }

    #[test]
    fn prepare_requests_missing_direct_path_no_static_url() {
        let d = MockDownloadable {
            direct_path: None,
            static_url: None,
            media_key: Some(vec![1; 32]),
            file_sha256: Some(vec![2; 32]),
            file_enc_sha256: Some(vec![3; 32]),
            media_type: MediaType::Image,
        };
        let err = DownloadUtils::prepare_download_requests(&d, &mock_route()).unwrap_err();
        assert!(err.to_string().contains("Missing direct_path"));
    }

    #[test]
    fn validate_plaintext_sha256_ok() {
        use sha2::Digest;
        let data = b"test newsletter media content";
        let hash = FileSha256::from_bytes(Sha256::digest(data).into());
        assert!(DownloadUtils::validate_plaintext_sha256(data, &hash).is_ok());
    }

    #[test]
    fn validate_plaintext_sha256_mismatch() {
        let data = b"test newsletter media content";
        let wrong_hash = FileSha256::from_bytes([0u8; 32]);
        let err = DownloadUtils::validate_plaintext_sha256(data, &wrong_hash).unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));
    }

    #[test]
    fn copy_and_validate_plaintext_ok() {
        use sha2::Digest;
        use std::io::Cursor;
        let data = b"streaming newsletter content";
        let hash = FileSha256::from_bytes(Sha256::digest(data).into());
        let reader = Cursor::new(data.to_vec());
        let mut writer = Vec::new();
        let bytes =
            DownloadUtils::copy_and_validate_plaintext_to_writer(reader, &hash, &mut writer)
                .unwrap();
        assert_eq!(bytes, data.len() as u64);
        assert_eq!(writer, data);
    }

    #[test]
    fn copy_and_validate_plaintext_mismatch() {
        use std::io::Cursor;
        let data = b"streaming newsletter content";
        let wrong_hash = FileSha256::from_bytes([0u8; 32]);
        let reader = Cursor::new(data.to_vec());
        let mut writer = Vec::new();
        let err =
            DownloadUtils::copy_and_validate_plaintext_to_writer(reader, &wrong_hash, &mut writer)
                .unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));
    }

    #[test]
    fn media_decryption_decryption_preserves_aes_cbc_source() {
        let inner = AesCbcDecryptionError::BadKeyOrIv;
        let mde = MediaDecryptionError::Decryption(inner);
        let src = std::error::Error::source(&mde).expect("source preserved");
        let cbc = src
            .downcast_ref::<AesCbcDecryptionError>()
            .expect("downcasts to AesCbcDecryptionError");
        assert!(matches!(cbc, AesCbcDecryptionError::BadKeyOrIv));
    }

    #[test]
    fn media_mac_provider_failure_is_named_without_running_cbc_or_mutating_input() {
        use crate::libsignal::crypto::{CryptoProviderError, SymmetricCryptoProvider};
        struct Unavailable;
        impl SymmetricCryptoProvider for Unavailable {
            fn hmac_sha256(&self, _: &[u8], _: &[&[u8]]) -> Result<[u8; 32], CryptoProviderError> {
                Err(CryptoProviderError::BackendFailed)
            }
            fn aes_256_cbc_decrypt_in_place(
                &self,
                _: &[u8; 32],
                _: &[u8; 16],
                _: &mut Vec<u8>,
            ) -> Result<(), CryptoProviderError> {
                panic!("CBC must not run after MAC provider failure")
            }
        }
        let mut input = vec![7; 26];
        let error = DownloadUtils::verify_and_decrypt_in_place_with_provider(
            &Unavailable,
            &mut input,
            &[3; 32],
            MediaType::Image,
        )
        .unwrap_err();
        assert_eq!(input, vec![7; 26]);
        assert!(error.to_string().contains("MAC"));
        assert!(!error.to_string().contains("AES-CBC"));
        assert!(matches!(
            std::error::Error::source(&error)
                .unwrap()
                .downcast_ref::<CryptoProviderError>(),
            Some(CryptoProviderError::BackendFailed)
        ));
    }
    #[test]
    fn media_decryption_mac_preserves_crypto_error_source() {
        let inner = CryptoError::UnknownAlgorithm("MAC", "BogusAlg".into());
        let mde = MediaDecryptionError::Mac(inner);
        let src = std::error::Error::source(&mde).expect("source preserved");
        let ce = src
            .downcast_ref::<CryptoError>()
            .expect("downcasts to CryptoError");
        assert!(matches!(ce, CryptoError::UnknownAlgorithm("MAC", _)));
    }

    #[test]
    fn optional_encrypted_hash_omits_token_and_preserves_signed_query() {
        struct ReuploadRef<'a> {
            direct_path: &'a str,
            media_key: &'a [u8],
            file_sha256: &'a [u8],
        }
        impl Downloadable for ReuploadRef<'_> {
            fn direct_path(&self) -> Option<&str> {
                Some(self.direct_path)
            }
            fn media_key(&self) -> Option<&[u8]> {
                Some(self.media_key)
            }
            fn file_enc_sha256(&self) -> Option<&[u8]> {
                None
            }
            fn file_sha256(&self) -> Option<&[u8]> {
                Some(self.file_sha256)
            }
            fn file_length(&self) -> Option<u64> {
                None
            }
            fn app_info(&self) -> MediaType {
                MediaType::Video
            }
            fn requires_encrypted_hash(&self) -> bool {
                false
            }
        }

        let key = MediaKey::from_bytes([7u8; 32]);
        let plaintext = b"re-uploaded video payload";
        let enc =
            crate::upload::encrypt_media_with_key(plaintext, MediaType::Video, Some(&key)).unwrap();
        let with_query = ReuploadRef {
            direct_path: "/v/t62.7118-24/retried.enc?ccb=11-4&oh=01_abc&oe=65BCEDEA",
            media_key: key.as_bytes(),
            file_sha256: enc.file_sha256.as_bytes(),
        };
        let requests =
            DownloadUtils::prepare_download_requests(&with_query, &mock_route()).unwrap();
        assert_eq!(
            requests[0].url,
            "https://cdn1.example.com/v/t62.7118-24/retried.enc?ccb=11-4&oh=01_abc&oe=65BCEDEA"
        );

        let without_query = ReuploadRef {
            direct_path: "/v/t62.7118-24/retried.enc",
            media_key: key.as_bytes(),
            file_sha256: enc.file_sha256.as_bytes(),
        };
        let requests =
            DownloadUtils::prepare_download_requests(&without_query, &mock_route()).unwrap();
        assert_eq!(
            requests[0].url,
            "https://cdn1.example.com/v/t62.7118-24/retried.enc"
        );
    }
}

/// Immutable host-selected mobile CDN profile. Values are artifact/profile inputs,
/// never a discovered current version. Origin is absent unless the host explicitly selects a validated adapted profile.
/// Native routes follow pinned Zapo constants.ts and whalibmob MediaService.js;
/// these references are not official APK qualification.
///
/// Source pins: Zapo `bceb268c846763a2cd0b494da830a54aacdc3818`,
/// `src/media/constants.ts`; whalibmob `8f50db4c586534dc0af4d13b26bdd09ef42660c0`,
/// `lib/MediaService.js` (`mediaHeaders`, `mediaPathFor`). Cobalt
/// `cb9fbf172507626948fbc3611d0a6fb00bb3a0f1` uses an adapted Web Origin in
/// `LiveMediaConnectionService.tryUpload`; select that Origin explicitly via
/// [`Self::new`] rather than inheriting it into the native profile.
#[derive(Clone)]
pub struct MobileMediaHttpProfile {
    user_agent: std::sync::Arc<str>,
    origin: Option<std::sync::Arc<str>>,
    upload_routes: std::sync::Arc<[(MediaType, String)]>,
}

impl crate::stats::HeapSize for MobileMediaHttpProfile {
    fn heap_bytes(&self) -> usize {
        let arc_header = 2 * size_of::<usize>();
        arc_header
            + self.user_agent.len()
            + self
                .origin
                .as_ref()
                .map_or(0, |value| arc_header + value.len())
            + arc_header
            + size_of_val(self.upload_routes.as_ref())
            + self
                .upload_routes
                .iter()
                .map(|(_, path)| path.capacity())
                .sum::<usize>()
    }
}
impl MobileMediaHttpProfile {
    pub fn new(
        user_agent: String,
        origin: Option<String>,
        upload_routes: Vec<(MediaType, String)>,
    ) -> Result<Self, MobileMediaHttpProfileError> {
        if user_agent.trim().is_empty()
            || user_agent.len() > 1024
            || !user_agent.bytes().all(|b| (0x20..=0x7e).contains(&b))
            || upload_routes.len() > 64
        {
            return Err(MobileMediaHttpProfileError::InvalidProfile);
        }
        if let Some(value) = &origin {
            if value.len() > 512 {
                return Err(MobileMediaHttpProfileError::InvalidOrigin);
            }
            use fluent_uri::{Uri, component::Host};
            let parsed = Uri::parse(value.as_str())
                .map_err(|_| MobileMediaHttpProfileError::InvalidOrigin)?;
            let authority = parsed
                .authority()
                .ok_or(MobileMediaHttpProfileError::InvalidOrigin)?;
            let host_valid = match authority.host_parsed() {
                Host::IpvFuture { .. } => false,
                Host::RegName(name) => {
                    !name.is_empty()
                        && name
                            .as_str()
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
                }
                _ => true,
            };
            if parsed.scheme().as_str() != "https"
                || !host_valid
                || authority.userinfo().is_some()
                || !parsed.path().is_empty()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
                || authority.port().is_some_and(|p| p.is_empty())
                || authority.port_to_u16().is_err()
            {
                return Err(MobileMediaHttpProfileError::InvalidOrigin);
            }
        }
        for (index, (kind, path)) in upload_routes.iter().enumerate() {
            if upload_routes[..index].iter().any(|(old, _)| old == kind)
                || path.len() > 128
                || !path.starts_with('/')
                || path.ends_with('/')
                || path.contains("..")
                || path.contains("//")
                || !path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/-_".contains(&b))
            {
                return Err(MobileMediaHttpProfileError::InvalidUploadRoute);
            }
        }
        Ok(Self {
            user_agent: user_agent.into(),
            origin: origin.map(Into::into),
            upload_routes: upload_routes.into(),
        })
    }
    /// Explicit native routing profile; the caller supplies the exact versioned UA.
    pub fn native_mms(user_agent: String) -> Result<Self, MobileMediaHttpProfileError> {
        Self::new(
            user_agent,
            None,
            vec![
                (MediaType::Sticker, "/mms/sticker".into()),
                (MediaType::Ptt, "/mms/ptt".into()),
                (MediaType::Gif, "/mms/gif".into()),
            ],
        )
    }
    pub fn origin(&self) -> Option<&str> {
        self.origin.as_deref()
    }
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }
    pub fn upload_path(&self, kind: MediaType) -> &str {
        self.upload_routes
            .iter()
            .find(|(candidate, _)| *candidate == kind)
            .map(|(_, path)| path.as_str())
            .unwrap_or_else(|| kind.upload_path())
    }
    pub fn apply(&self, mut request: crate::net::HttpRequest) -> crate::net::HttpRequest {
        request.headers.retain(|name, _| {
            !name.eq_ignore_ascii_case("origin") && !name.eq_ignore_ascii_case("user-agent")
        });
        request = request.with_header("User-Agent", self.user_agent());
        if let Some(origin) = self.origin() {
            request = request.with_header("Origin", origin);
        }
        request
    }
}

#[cfg(test)]
mod mobile_media_profile_tests {
    use super::*;
    #[test]
    fn native_routes_keep_web_routes_and_hkdf_contexts_separate() {
        let profile = MobileMediaHttpProfile::native_mms("WhatsApp/synthetic A".into()).unwrap();
        for (kind, web, native, context) in [
            (
                MediaType::Ptt,
                "/mms/audio",
                "/mms/ptt",
                "WhatsApp Audio Keys",
            ),
            (
                MediaType::Gif,
                "/mms/video",
                "/mms/gif",
                "WhatsApp Video Keys",
            ),
            (
                MediaType::Sticker,
                "/mms/image",
                "/mms/sticker",
                "WhatsApp Image Keys",
            ),
        ] {
            assert_eq!(kind.upload_path(), web);
            assert_eq!(profile.upload_path(kind), native);
            assert_eq!(kind.app_info(), context);
        }
    }
    #[test]
    fn native_voice_and_gif_routes_do_not_change_encrypted_bytes() {
        for (native, shared) in [
            (MediaType::Ptt, MediaType::Audio),
            (MediaType::Gif, MediaType::Video),
        ] {
            let key = MediaKey::from_bytes([41; 32]);
            let bytes = b"same plaintext, key and crypto context";
            let actual = crate::upload::encrypt_media_with_key(bytes, native, Some(&key)).unwrap();
            let expected =
                crate::upload::encrypt_media_with_key(bytes, shared, Some(&key)).unwrap();
            assert_eq!(actual.data_to_upload, expected.data_to_upload);
            assert_eq!(actual.file_enc_sha256, expected.file_enc_sha256);
            assert_eq!(actual.streaming_sidecar, expected.streaming_sidecar);
        }
    }

    #[test]
    fn profile_rejects_header_injection_ambiguous_origin_and_routes() {
        for ua in ["", "test\r\nOrigin: injected"] {
            assert!(MobileMediaHttpProfile::native_mms(ua.into()).is_err());
        }
        for origin in [
            "http://example.com",
            "https://user@example.com",
            "https://example.com/path",
            "https://example.com/",
            "https://example.com?x=1",
        ] {
            assert!(
                MobileMediaHttpProfile::new("test".into(), Some(origin.into()), vec![]).is_err()
            );
        }
        for path in [
            "//host/path",
            "/mms/../image",
            "/mms/image?x=1",
            "/mms/%2fimage",
        ] {
            assert!(
                MobileMediaHttpProfile::new(
                    "test".into(),
                    None,
                    vec![(MediaType::Image, path.into())]
                )
                .is_err()
            );
        }
        let profile = MobileMediaHttpProfile::new(
            "test".into(),
            Some("https://adapted.invalid".into()),
            vec![],
        )
        .unwrap();
        let request = profile.apply(
            crate::net::HttpRequest::get("https://cdn.invalid/path")
                .with_header("origin", "https://web.whatsapp.com")
                .with_header("user-agent", "old"),
        );
        assert_eq!(request.headers.len(), 2);
        assert_eq!(
            request.headers.get("Origin").map(String::as_str),
            Some("https://adapted.invalid")
        );
    }
}
