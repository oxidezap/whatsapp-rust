//! Sticker pack creation helpers.
//!
//! Same pattern as album messages: proto-level helpers, no dedicated send method.
//!
//! ```rust,ignore
//! let stickers = vec![
//!     StickerInput::new(&webp_bytes).with_emojis(vec!["😀".into()]),
//!     StickerInput::new(&webp_bytes_2),
//! ];
//! let zip_result = create_sticker_pack_zip("pack-id", &stickers, &cover_webp)?;
//!
//! // The pack zip and its thumbnail are independent uploads that share one
//! // media key. Generate the key up front and upload both concurrently instead
//! // of chaining the thumbnail behind the zip's result — two CDN round-trips
//! // collapse into one wall-clock. (`upload` takes `&self`, so concurrent calls
//! // are fine.)
//! let media_key = MediaKey::from_bytes(rand::random());
//! let (zip_upload, thumb_upload) = futures::try_join!(
//!     client.upload(zip_result.zip_bytes.clone(), MediaType::StickerPack,
//!         UploadOptions::new().with_media_key(media_key)),
//!     client.upload(thumbnail_jpeg, MediaType::StickerPackThumbnail,
//!         UploadOptions::new().with_media_key(media_key)),
//! )?;
//!
//! let metadata = StickerPackMetadata::new(pack_id, "My Pack".into(), "Me".into());
//! let msg = build_sticker_pack_message(&zip_result, &zip_upload.into(), &thumb_upload.into(), metadata)?;
//! client.send_message(jid, msg).await?;
//! ```
//!
//! Sticker format requirements (user's responsibility):
//! - Stickers: 512x512 WebP
//! - Cover: WebP, stored in ZIP as `{pack_id}.webp`
//! - Thumbnail: JPEG, uploaded separately with the same `media_key`

use crate::download::{FileEncSha256, FileSha256, MediaKey};
use crate::webp;
use crate::zip::ZipWriter;
use sha2::{Digest, Sha256};
use waproto::whatsapp as wa;

#[non_exhaustive]
pub struct StickerInput<'a> {
    pub data: &'a [u8],
    pub emojis: Vec<String>,
    pub accessibility_label: Option<String>,
}

impl<'a> StickerInput<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            emojis: Vec::new(),
            accessibility_label: None,
        }
    }

    pub fn with_emojis(mut self, emojis: Vec<String>) -> Self {
        self.emojis = emojis;
        self
    }

    pub fn with_accessibility_label(mut self, label: String) -> Self {
        self.accessibility_label = Some(label);
        self
    }
}

#[non_exhaustive]
pub struct StickerPackZipResult {
    pub zip_bytes: Vec<u8>,
    pub stickers: Vec<wa::message::sticker_pack_message::Sticker>,
    pub tray_icon_file_name: String,
}

#[non_exhaustive]
pub struct StickerPackMetadata {
    pub pack_id: String,
    pub name: String,
    pub publisher: String,
    pub description: Option<String>,
    pub caption: Option<String>,
}

impl StickerPackMetadata {
    pub fn new(pack_id: String, name: String, publisher: String) -> Self {
        Self {
            pack_id,
            name,
            publisher,
            description: None,
            caption: None,
        }
    }

    pub fn with_description(mut self, desc: String) -> Self {
        self.description = Some(desc);
        self
    }

    pub fn with_caption(mut self, caption: String) -> Self {
        self.caption = Some(caption);
        self
    }
}

/// Upload result fields for proto construction.
/// The high-level crate provides `From<UploadResponse>`.
#[non_exhaustive]
pub struct MediaUploadInfo {
    pub direct_path: String,
    pub media_key: MediaKey,
    pub file_sha256: FileSha256,
    pub file_enc_sha256: FileEncSha256,
    pub file_length: u64,
    pub media_key_timestamp: i64,
}

impl MediaUploadInfo {
    pub fn new(
        direct_path: String,
        media_key: MediaKey,
        file_sha256: FileSha256,
        file_enc_sha256: FileEncSha256,
        file_length: u64,
        media_key_timestamp: i64,
    ) -> Self {
        Self {
            direct_path,
            media_key,
            file_sha256,
            file_enc_sha256,
            file_length,
            media_key_timestamp,
        }
    }
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum StickerPackError {
    #[error(
        "invalid pack_id: must be non-empty, <= 128 bytes, no path separators or control chars"
    )]
    InvalidPackId,
    #[error("sticker pack must contain at least 1 sticker")]
    Empty,
    #[error("sticker pack exceeds maximum of {max} stickers (got {got})")]
    TooMany { max: usize, got: usize },
    #[error("thumbnail must be uploaded with the same media_key as the zip")]
    MismatchedMediaKey,
    #[error("failed to parse sticker pack response: {0}")]
    InvalidResponse(#[source] serde_json::Error),
    #[error("no sticker pack found in response")]
    MissingPack,
}

impl std::fmt::Debug for StickerPackError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

const MAX_STICKERS: usize = 60;

/// Bundles stickers into a store-only ZIP and builds proto metadata.
/// Filenames use `{base64url(sha256)}.webp`. Identical stickers are deduplicated.
pub fn create_sticker_pack_zip(
    pack_id: &str,
    stickers: &[StickerInput],
    cover: &[u8],
) -> Result<StickerPackZipResult, StickerPackError> {
    if pack_id.is_empty()
        || pack_id.len() > 128
        || pack_id
            .bytes()
            .any(|b| b == b'/' || b == b'\\' || b == b'.' || b < 0x20)
    {
        return Err(StickerPackError::InvalidPackId);
    }
    if stickers.is_empty() {
        return Err(StickerPackError::Empty);
    }
    if stickers.len() > MAX_STICKERS {
        return Err(StickerPackError::TooMany {
            max: MAX_STICKERS,
            got: stickers.len(),
        });
    }

    let mut zip = ZipWriter::new();
    let mut proto_stickers = Vec::with_capacity(stickers.len());

    let tray_icon_file_name = format!("{pack_id}.webp");
    zip.add_file(&tray_icon_file_name, cover);

    let mut seen_hashes = std::collections::HashSet::new();

    for input in stickers {
        let hash: [u8; 32] = Sha256::digest(input.data).into();
        let file_name = format!("{}.webp", base64url_encode(&hash));

        if seen_hashes.insert(hash) {
            zip.add_file(&file_name, input.data);
        }

        let is_animated = webp::is_animated(input.data);
        proto_stickers.push({
            let mut proto = wa::message::sticker_pack_message::Sticker::default();
            proto.file_name = Some(file_name);
            proto.is_animated = Some(is_animated);
            proto.emojis = input.emojis.clone();
            proto.accessibility_label = input.accessibility_label.clone();
            proto.is_lottie = Some(false);
            proto.mimetype = Some("image/webp".to_string());
            proto
        });
    }

    Ok(StickerPackZipResult {
        zip_bytes: zip.finish(),
        stickers: proto_stickers,
        tray_icon_file_name,
    })
}

/// Builds a `wa::Message` with `StickerPackMessage` from upload results.
///
/// Proto fields match WA Web's `GenerateStickerPackMessageProto.js` exactly.
/// Caller must supply a JPEG thumbnail uploaded with the same `media_key` as
/// the zip (via `UploadOptions::with_media_key(zip_upload.media_key)`).
///
/// # Errors
///
/// Returns an error if the thumbnail was uploaded with a different media key
/// than the zip, since the proto only carries one `media_key` for both.
pub fn build_sticker_pack_message(
    zip_result: &StickerPackZipResult,
    zip_upload: &MediaUploadInfo,
    thumb_upload: &MediaUploadInfo,
    metadata: StickerPackMetadata,
) -> Result<wa::Message, StickerPackError> {
    if zip_upload.media_key != thumb_upload.media_key {
        return Err(StickerPackError::MismatchedMediaKey);
    }

    let pack_msg = {
        let mut proto = wa::message::StickerPackMessage::default();
        proto.sticker_pack_id = Some(metadata.pack_id);
        proto.name = Some(metadata.name);
        proto.publisher = Some(metadata.publisher);
        proto.stickers = zip_result.stickers.clone();
        proto.file_length = Some(zip_upload.file_length);
        proto.file_sha256 = Some(zip_upload.file_sha256.as_bytes().to_vec());
        proto.file_enc_sha256 = Some(zip_upload.file_enc_sha256.as_bytes().to_vec());
        proto.media_key = Some(zip_upload.media_key.as_bytes().to_vec());
        proto.direct_path = Some(zip_upload.direct_path.clone());
        proto.caption = metadata.caption;
        proto.pack_description = metadata.description;
        proto.thumbnail_sha256 = Some(thumb_upload.file_sha256.as_bytes().to_vec());
        proto.thumbnail_enc_sha256 = Some(thumb_upload.file_enc_sha256.as_bytes().to_vec());
        proto.thumbnail_direct_path = Some(thumb_upload.direct_path.clone());
        proto.sticker_pack_size = Some(zip_result.zip_bytes.len() as u64);
        proto.tray_icon_file_name = Some(zip_result.tray_icon_file_name.clone());
        proto
    };

    Ok({
        let mut proto = wa::Message::default();
        proto.sticker_pack_message = waproto::protobuf::MessageField::some(pack_msg);
        proto
    })
}

fn base64url_encode(data: &[u8]) -> String {
    use base64::engine::{Engine, general_purpose::URL_SAFE_NO_PAD};
    URL_SAFE_NO_PAD.encode(data)
}

// --- First-party sticker pack fetch (download side) ---

use crate::download::{Downloadable, MediaType};
use serde::Deserialize;

/// Static CDN endpoint serving first-party sticker pack metadata.
const STICKER_CDN_BASE: &str = "https://static.whatsapp.net/sticker";

/// Build the URL that returns a pack's metadata + sticker list as JSON.
///
/// WA Web: `WAWebFetchFirstPartyStickerPacksAction` queries the same endpoint
/// with `cat=sticker_pack_data&id=<pack>&lg=<locale>`; `lottie=1` (from
/// `getStickerFetchParamsFromABConfig`) makes lottie packs return lottie data.
pub fn sticker_pack_data_url(pack_id: &str, locale: &str) -> String {
    // Encode the values so characters such as &, # and + cannot change the
    // query string. Ordinary pack IDs and locales are left unchanged.
    fn append_encoded(url: &mut String, value: &str) {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        for byte in value.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                url.push(char::from(byte));
            } else {
                url.push('%');
                url.push(char::from(HEX[usize::from(byte >> 4)]));
                url.push(char::from(HEX[usize::from(byte & 15)]));
            }
        }
    }

    let mut url = format!("{STICKER_CDN_BASE}?lottie=1&cat=sticker_pack_data&id=");
    append_encoded(&mut url, pack_id);
    url.push_str("&lg=");
    append_encoded(&mut url, locale);
    url
}

/// Decode one base64 media field. Absent/empty is `Absent`; present but
/// undecodable or the wrong length is `Malformed`, so one bad sticker does
/// not block the pack and is not silently treated as absent metadata.
enum B64Media<T> {
    Absent,
    Malformed,
    Present(T),
}

fn decode_b64_media<T: TryFrom<Vec<u8>>>(raw: Option<String>) -> B64Media<T> {
    use base64::engine::{Engine, general_purpose::STANDARD};
    match raw {
        Some(s) if !s.is_empty() => match STANDARD.decode(s).ok().and_then(|b| b.try_into().ok()) {
            Some(value) => B64Media::Present(value),
            None => B64Media::Malformed,
        },
        _ => B64Media::Absent,
    }
}

/// One sticker inside a first-party pack, as returned by the CDN.
///
/// Implements [`Downloadable`] (as a `Sticker`) so each entry can be fetched
/// directly. Unknown JSON fields are ignored.
#[derive(Debug, Clone, Default)]
pub struct StickerPackItem {
    pub media_key: Option<MediaKey>,
    pub file_hash: Option<FileSha256>,
    pub enc_file_hash: Option<FileEncSha256>,
    /// A media field was present but malformed; this sticker cannot be
    /// downloaded, but the rest of the pack is unaffected.
    pub malformed_media_metadata: bool,
    pub direct_path: Option<String>,
    pub url: Option<String>,
    pub file_size: Option<u64>,
    pub mimetype: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub emojis: Vec<String>,
    pub accessibility_text: Option<String>,
}

impl<'de> Deserialize<'de> for StickerPackItem {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default, rename = "media-key")]
            media_key: Option<String>,
            #[serde(default, rename = "file-hash")]
            file_hash: Option<String>,
            #[serde(default, rename = "enc-file-hash")]
            enc_file_hash: Option<String>,
            #[serde(default, rename = "direct-path")]
            direct_path: Option<String>,
            #[serde(default)]
            url: Option<String>,
            #[serde(default, rename = "file-size")]
            file_size: Option<u64>,
            #[serde(default)]
            mimetype: Option<String>,
            #[serde(default)]
            width: Option<u32>,
            #[serde(default)]
            height: Option<u32>,
            #[serde(default)]
            emojis: Vec<String>,
            #[serde(default, rename = "accessibility-text")]
            accessibility_text: Option<String>,
        }

        fn take<T>(field: B64Media<T>, malformed: &mut bool) -> Option<T> {
            match field {
                B64Media::Present(value) => Some(value),
                B64Media::Absent => None,
                B64Media::Malformed => {
                    *malformed = true;
                    None
                }
            }
        }

        let raw = Raw::deserialize(deserializer)?;
        let mut malformed = false;
        let media_key = take(decode_b64_media::<MediaKey>(raw.media_key), &mut malformed);
        let file_hash = take(
            decode_b64_media::<FileSha256>(raw.file_hash),
            &mut malformed,
        );
        let enc_file_hash = take(
            decode_b64_media::<FileEncSha256>(raw.enc_file_hash),
            &mut malformed,
        );
        Ok(Self {
            media_key,
            file_hash,
            enc_file_hash,
            malformed_media_metadata: malformed,
            direct_path: raw.direct_path,
            url: raw.url,
            file_size: raw.file_size,
            mimetype: raw.mimetype,
            width: raw.width,
            height: raw.height,
            emojis: raw.emojis,
            accessibility_text: raw.accessibility_text,
        })
    }
}

impl Downloadable for StickerPackItem {
    fn direct_path(&self) -> Option<&str> {
        self.direct_path.as_deref()
    }
    fn media_key(&self) -> Option<&[u8]> {
        self.media_key.as_ref().map(|key| key.as_bytes() as &[u8])
    }
    fn file_enc_sha256(&self) -> Option<&[u8]> {
        self.enc_file_hash
            .as_ref()
            .map(|hash| hash.as_bytes() as &[u8])
    }
    fn file_sha256(&self) -> Option<&[u8]> {
        self.file_hash.as_ref().map(|hash| hash.as_bytes() as &[u8])
    }
    fn file_length(&self) -> Option<u64> {
        self.file_size
    }
    fn app_info(&self) -> MediaType {
        MediaType::Sticker
    }
    fn is_encrypted(&self) -> bool {
        // Malformed metadata must fail as missing encrypted material, not
        // fall through to the plaintext path as if it were absent.
        self.malformed_media_metadata || self.media_key.is_some()
    }
}

/// A first-party sticker pack fetched from the CDN.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct StickerPack {
    #[serde(default, rename = "sticker-pack-id")]
    pub sticker_pack_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "file-size")]
    pub file_size: Option<String>,
    #[serde(default, rename = "image-data-hash")]
    pub image_data_hash: Option<String>,
    #[serde(default)]
    pub stickers: Vec<StickerPackItem>,
    #[serde(default)]
    pub animated: i32,
    #[serde(default)]
    pub lottie: i32,
    #[serde(default, rename = "preview-image-ids")]
    pub preview_image_ids: Vec<String>,
    #[serde(default, rename = "tray-image-id")]
    pub tray_image_id: Option<String>,
    #[serde(default, rename = "tray-image-preview")]
    pub tray_image_preview: Option<String>,
}

/// Parse the CDN response (a JSON array) and return its first pack.
///
/// WA Web treats an empty array as an error; so do we.
pub fn parse_sticker_pack_response(body: &[u8]) -> Result<StickerPack, StickerPackError> {
    // Only the first pack is used; a malformed entry in a later pack must
    // not block it, so decode the array shape first and the pack second.
    let packs: Vec<serde_json::Value> =
        serde_json::from_slice(body).map_err(StickerPackError::InvalidResponse)?;
    let first = packs
        .into_iter()
        .next()
        .ok_or(StickerPackError::MissingPack)?;
    serde_json::from_value(first).map_err(StickerPackError::InvalidResponse)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_webp(extra: u8) -> Vec<u8> {
        // Minimal valid-ish WebP (just RIFF+WEBP+VP8 header, not animated)
        let mut buf = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"WEBP");
        buf.extend_from_slice(b"VP8 ");
        buf.extend_from_slice(&4u32.to_le_bytes());
        buf.extend_from_slice(&[extra, 0, 0, 0]);
        let riff_size = (buf.len() - 8) as u32;
        buf[4..8].copy_from_slice(&riff_size.to_le_bytes());
        buf
    }

    #[test]
    fn malformed_sticker_metadata_does_not_block_pack() {
        use base64::engine::{Engine, general_purpose::STANDARD};
        let good = STANDARD.encode([7u8; 32]);
        let body = format!(
            r#"[{{"stickers":[{{"media-key":"{}"}},{{"media-key":"{good}"}}]}},{{"stickers":[{{"media-key":"!!!"}}]}}]"#,
            STANDARD.encode([1u8; 31])
        );
        let pack = parse_sticker_pack_response(body.as_bytes()).unwrap();
        assert_eq!(pack.stickers.len(), 2);
        assert!(pack.stickers[0].malformed_media_metadata);
        assert!(pack.stickers[0].media_key.is_none());
        assert!(!pack.stickers[1].malformed_media_metadata);
        assert_eq!(
            pack.stickers[1].media_key.as_ref().map(|k| k.as_bytes()),
            Some(&[7u8; 32])
        );
    }

    #[test]
    fn create_zip_basic() {
        let s1 = dummy_webp(1);
        let s2 = dummy_webp(2);
        let cover = dummy_webp(0);

        let stickers = vec![StickerInput::new(&s1), StickerInput::new(&s2)];
        let result = create_sticker_pack_zip("test-pack", &stickers, &cover).unwrap();

        assert_eq!(result.stickers.len(), 2);
        assert_eq!(result.tray_icon_file_name, "test-pack.webp");
        assert!(
            result.stickers[0]
                .file_name
                .as_ref()
                .unwrap()
                .ends_with(".webp")
        );
        assert!(
            result.stickers[1]
                .file_name
                .as_ref()
                .unwrap()
                .ends_with(".webp")
        );
        assert_ne!(result.stickers[0].file_name, result.stickers[1].file_name);
        // ZIP should start with local file header magic
        assert_eq!(&result.zip_bytes[0..4], &[0x50, 0x4B, 0x03, 0x04]);
    }

    #[test]
    fn create_zip_deduplication() {
        let s1 = dummy_webp(1);
        let cover = dummy_webp(0);

        // Two identical stickers
        let stickers = vec![StickerInput::new(&s1), StickerInput::new(&s1)];
        let result = create_sticker_pack_zip("dedup-test", &stickers, &cover).unwrap();

        // Both proto entries exist with same filename
        assert_eq!(result.stickers.len(), 2);
        assert_eq!(result.stickers[0].file_name, result.stickers[1].file_name);

        // But ZIP should be smaller than if we added both (only 2 entries: cover + 1 sticker)
        let s2 = dummy_webp(2);
        let non_dedup_stickers = vec![StickerInput::new(&s1), StickerInput::new(&s2)];
        let non_dedup =
            create_sticker_pack_zip("dedup-test2", &non_dedup_stickers, &cover).unwrap();
        assert!(result.zip_bytes.len() < non_dedup.zip_bytes.len());
    }

    #[test]
    fn create_zip_empty_rejected() {
        let cover = dummy_webp(0);
        let result = create_sticker_pack_zip("empty", &[], &cover);
        assert!(result.is_err());
    }

    #[test]
    fn create_zip_too_many_rejected() {
        let sticker = dummy_webp(1);
        let cover = dummy_webp(0);
        let stickers: Vec<_> = (0..61).map(|_| StickerInput::new(&sticker)).collect();
        let result = create_sticker_pack_zip("big", &stickers, &cover);
        assert!(result.is_err());
    }

    #[test]
    fn create_zip_with_emojis() {
        let s1 = dummy_webp(1);
        let cover = dummy_webp(0);

        let stickers = vec![
            StickerInput::new(&s1)
                .with_emojis(vec!["😀".into(), "🎉".into()])
                .with_accessibility_label("happy face".into()),
        ];
        let result = create_sticker_pack_zip("emoji-test", &stickers, &cover).unwrap();

        let sticker = &result.stickers[0];
        assert_eq!(sticker.emojis, vec!["😀", "🎉"]);
        assert_eq!(sticker.accessibility_label.as_deref(), Some("happy face"));
    }

    #[test]
    fn invalid_pack_id_rejected() {
        let s = dummy_webp(1);
        let cover = dummy_webp(0);
        let stickers = vec![StickerInput::new(&s)];

        assert!(create_sticker_pack_zip("", &stickers, &cover).is_err());
        assert!(create_sticker_pack_zip("../evil", &stickers, &cover).is_err());
        assert!(create_sticker_pack_zip("a/b", &stickers, &cover).is_err());
        assert!(create_sticker_pack_zip("a\\b", &stickers, &cover).is_err());
        assert!(create_sticker_pack_zip("has.dot", &stickers, &cover).is_err());
        assert!(create_sticker_pack_zip("valid-pack_id", &stickers, &cover).is_ok());
    }

    #[test]
    fn build_message_fields() {
        let s1 = dummy_webp(1);
        let cover = dummy_webp(0);
        let stickers = vec![StickerInput::new(&s1)];
        let zip_result = create_sticker_pack_zip("msg-test", &stickers, &cover).unwrap();

        let zip_upload = MediaUploadInfo::new(
            "/mms/sticker-pack/abc".into(),
            MediaKey::from_bytes([0u8; 32]),
            FileSha256::from_bytes([1u8; 32]),
            FileEncSha256::from_bytes([2u8; 32]),
            zip_result.zip_bytes.len() as u64,
            1234567890,
        );
        let thumb_upload = MediaUploadInfo::new(
            "/mms/thumbnail-sticker-pack/def".into(),
            MediaKey::from_bytes([0u8; 32]),
            FileSha256::from_bytes([3u8; 32]),
            FileEncSha256::from_bytes([4u8; 32]),
            1000,
            1234567890,
        );

        let metadata = StickerPackMetadata::new(
            "msg-test".into(),
            "Test Pack".into(),
            "Test Publisher".into(),
        )
        .with_description("A test pack".into());

        let msg =
            build_sticker_pack_message(&zip_result, &zip_upload, &thumb_upload, metadata).unwrap();
        let pack = msg.sticker_pack_message.as_option().unwrap();

        assert_eq!(pack.sticker_pack_id.as_deref(), Some("msg-test"));
        assert_eq!(pack.name.as_deref(), Some("Test Pack"));
        assert_eq!(pack.publisher.as_deref(), Some("Test Publisher"));
        assert_eq!(pack.pack_description.as_deref(), Some("A test pack"));
        assert_eq!(pack.stickers.len(), 1);
        assert_eq!(pack.direct_path.as_deref(), Some("/mms/sticker-pack/abc"));
        assert_eq!(
            pack.thumbnail_direct_path.as_deref(),
            Some("/mms/thumbnail-sticker-pack/def")
        );
        assert_eq!(pack.tray_icon_file_name.as_deref(), Some("msg-test.webp"));
        // WA Web doesn't set these on outgoing sticker packs
        assert_eq!(pack.thumbnail_height, None);
        assert_eq!(pack.thumbnail_width, None);
        assert_eq!(pack.sticker_pack_origin, None);
        assert_eq!(pack.media_key_timestamp, None);
        assert_eq!(pack.image_data_hash, None);
    }

    #[test]
    fn sticker_pack_data_url_matches_wa_web_shape() {
        let url = sticker_pack_data_url("PACK123", "en");
        assert_eq!(
            url,
            "https://static.whatsapp.net/sticker?lottie=1&cat=sticker_pack_data&id=PACK123&lg=en"
        );
    }

    #[test]
    fn sticker_pack_data_url_encodes_pack_id_and_locale() {
        let url = sticker_pack_data_url("pack +/&id=1#x%20", "pt_BR é");
        assert_eq!(
            url,
            "https://static.whatsapp.net/sticker?lottie=1&cat=sticker_pack_data&id=pack%20%2B%2F%26id%3D1%23x%2520&lg=pt_BR%20%C3%A9"
        );
        assert_eq!(
            sticker_pack_data_url("Ab-09._~", "en-US"),
            "https://static.whatsapp.net/sticker?lottie=1&cat=sticker_pack_data&id=Ab-09._~&lg=en-US"
        );
        assert_eq!(
            sticker_pack_data_url("", ""),
            "https://static.whatsapp.net/sticker?lottie=1&cat=sticker_pack_data&id=&lg="
        );
    }

    #[test]
    fn parse_sticker_pack_response_decodes_items() {
        use base64::engine::{Engine, general_purpose::STANDARD};
        let media_key = STANDARD.encode([1u8; 32]);
        let file_hash = STANDARD.encode([2u8; 32]);
        let enc_file_hash = STANDARD.encode([3u8; 32]);
        let body = format!(
            r#"[{{
                "sticker-pack-id": "PACK123",
                "name": "Cats",
                "publisher": "Me",
                "file-size": "1234",
                "animated": 1,
                "lottie": 0,
                "preview-image-ids": ["a", "b"],
                "tray-image-id": "tray1",
                "stickers": [{{
                    "media-key": "{media_key}",
                    "file-hash": "{file_hash}",
                    "enc-file-hash": "{enc_file_hash}",
                    "direct-path": "/mms/sticker/abc",
                    "url": "https://mmg.whatsapp.net/x",
                    "file-size": 555,
                    "mimetype": "image/webp",
                    "width": 512,
                    "height": 512,
                    "emojis": ["🐱"],
                    "accessibility-text": "a cat",
                    "some-unknown-field": "ignored"
                }}]
            }}]"#
        );

        let pack = parse_sticker_pack_response(body.as_bytes()).unwrap();
        assert_eq!(pack.sticker_pack_id.as_deref(), Some("PACK123"));
        assert_eq!(pack.name.as_deref(), Some("Cats"));
        assert_eq!(pack.file_size.as_deref(), Some("1234"));
        assert_eq!(pack.animated, 1);
        assert_eq!(pack.preview_image_ids, vec!["a", "b"]);
        assert_eq!(pack.stickers.len(), 1);

        let item = &pack.stickers[0];
        assert_eq!(
            item.media_key.as_ref().map(|k| k.as_bytes()),
            Some(&[1u8; 32])
        );
        assert_eq!(
            item.file_hash.as_ref().map(|k| k.as_bytes()),
            Some(&[2u8; 32])
        );
        assert_eq!(
            item.enc_file_hash.as_ref().map(|k| k.as_bytes()),
            Some(&[3u8; 32])
        );
        assert_eq!(item.file_size, Some(555));
        assert_eq!(item.emojis, vec!["🐱"]);

        // Downloadable mapping feeds the standard sticker media download.
        assert_eq!(item.direct_path(), Some("/mms/sticker/abc"));
        assert_eq!(item.media_key(), Some(&[1u8; 32][..]));
        assert_eq!(item.file_sha256(), Some(&[2u8; 32][..]));
        assert_eq!(item.file_enc_sha256(), Some(&[3u8; 32][..]));
        assert_eq!(item.file_length(), Some(555));
        assert_eq!(item.app_info(), MediaType::Sticker);
        assert!(item.is_encrypted());
    }

    #[test]
    fn parse_sticker_pack_response_flags_wrong_length_media_key() {
        // Valid base64, wrong decoded length: the pack loads, the sticker
        // is flagged, and download validation fails closed on it.
        let body = br#"[{"stickers":[{"media-key":"AQID"}]}]"#;
        let pack = parse_sticker_pack_response(body).unwrap();
        assert!(pack.stickers[0].malformed_media_metadata);
        assert!(pack.stickers[0].is_encrypted());
        assert!(pack.stickers[0].media_key().is_none());
    }

    #[test]
    fn parse_sticker_pack_response_ignores_malformed_later_pack() {
        let body = br#"[{"name":"Cats","stickers":[]},{"stickers":[{"media-key":"AQID"}]}]"#;
        let pack = parse_sticker_pack_response(body).unwrap();
        assert_eq!(pack.name.as_deref(), Some("Cats"));
    }

    #[test]
    fn parse_sticker_pack_response_rejects_empty_array() {
        assert!(parse_sticker_pack_response(b"[]").is_err());
    }
}
