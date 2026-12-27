//! Link preview metadata: what a URL preview carries, and how the primary
//! phone's PDO answer becomes it.
use crate::types::byte_roles::JpegThumbnail;

use crate::stats::HeapSize;
use base64::Engine;
use waproto::whatsapp as wa;

/// How a link preview renders on the receiving client. Closed on purpose:
/// an unrecognized primary value degrades to [`Self::None`] rather than
/// inventing a rendering the receiving side may not understand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum LinkPreviewType {
    #[default]
    None,
    Video,
    Placeholder,
    Image,
    PaymentLinks,
    Profile,
}

impl LinkPreviewType {
    /// Map the primary's `previewType` string. Anything unrecognized,
    /// including an empty string, is [`Self::None`].
    pub fn from_pdo_str(value: &str) -> Self {
        if value.eq_ignore_ascii_case("VIDEO") {
            Self::Video
        } else if value.eq_ignore_ascii_case("PLACEHOLDER") {
            Self::Placeholder
        } else if value.eq_ignore_ascii_case("IMAGE") {
            Self::Image
        } else if value.eq_ignore_ascii_case("PAYMENT_LINKS") {
            Self::PaymentLinks
        } else if value.eq_ignore_ascii_case("PROFILE") {
            Self::Profile
        } else {
            Self::None
        }
    }

    pub(crate) fn to_proto(self) -> wa::message::extended_text_message::PreviewType {
        match self {
            Self::None => wa::message::extended_text_message::PreviewType::NONE,
            Self::Video => wa::message::extended_text_message::PreviewType::VIDEO,
            Self::Placeholder => wa::message::extended_text_message::PreviewType::PLACEHOLDER,
            Self::Image => wa::message::extended_text_message::PreviewType::IMAGE,
            Self::PaymentLinks => wa::message::extended_text_message::PreviewType::PAYMENT_LINKS,
            Self::Profile => wa::message::extended_text_message::PreviewType::PROFILE,
        }
    }
}

/// The high quality thumbnail as message metadata. Every field is optional
/// because a partial HQ thumbnail is still describable, but only a complete
/// one (direct path, both hashes and the media key) is attached to a
/// message. An incomplete one is dropped at attach time, never sent
/// half-formed.
#[derive(Debug, Clone, PartialEq, Eq, Default, bon::Builder)]
#[non_exhaustive]
pub struct HqThumbnail {
    #[builder(into)]
    pub direct_path: Option<String>,
    pub thumb_hash: Option<crate::download::FileSha256>,
    pub enc_thumb_hash: Option<crate::download::FileEncSha256>,
    pub media_key: Option<crate::download::MediaKey>,
    /// Message timestamps are milliseconds here, matching the wire field.
    pub media_key_timestamp_ms: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl HqThumbnail {
    pub(crate) fn is_complete(&self) -> bool {
        self.direct_path
            .as_deref()
            .is_some_and(|path| !path.is_empty())
            && self.thumb_hash.is_some()
            && self.enc_thumb_hash.is_some()
            && self.media_key.is_some()
    }
}

impl HeapSize for HqThumbnail {
    fn heap_bytes(&self) -> usize {
        option_heap_bytes(&self.direct_path)
    }
}

fn option_heap_bytes<T: HeapSize>(value: &Option<T>) -> usize {
    value.as_ref().map_or(0, HeapSize::heap_bytes)
}

/// One link preview, ready to attach to a text message. Absent parts are
/// `None`, never empty-string sentinels.
///
/// ```
/// use wacore::types::link_preview::LinkPreview;
///
/// let preview = LinkPreview::builder()
///     .url("https://example.com/article")
///     .title("Example")
///     .build();
/// assert_eq!(preview.title.as_deref(), Some("Example"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, bon::Builder)]
#[non_exhaustive]
pub struct LinkPreview {
    #[builder(into)]
    pub url: String,
    #[builder(into)]
    pub title: Option<String>,
    #[builder(into)]
    pub description: Option<String>,
    /// The exact substring of the message text the preview belongs to. When
    /// the primary answers a request it echoes what it matched there, and
    /// the requested URL is used when it does not.
    #[builder(into)]
    pub matched_text: Option<String>,
    /// Small inline JPEG thumbnail, attached verbatim.
    pub jpeg_thumbnail: Option<JpegThumbnail>,
    pub hq_thumbnail: Option<HqThumbnail>,
    /// Original image bytes a generator fetched for the HQ thumbnail but
    /// has not uploaded yet. `Client::generate_link_preview_with` uploads
    /// these with `MediaType::LinkThumbnail` and fills `hq_thumbnail`.
    /// Attaching a preview to a message ignores this field, because bytes
    /// alone are not CDN metadata.
    pub hq_thumbnail_bytes: Option<Vec<u8>>,
    #[builder(default)]
    pub preview_type: LinkPreviewType,
}

impl LinkPreview {
    /// Convert one PDO `LinkPreviewResponse` into a preview. The requested
    /// URL stands in where the response left its own out.
    ///
    /// HQ hashes arrive as strings on this path and are bytes in a message.
    /// They are decoded as hex when they look like hex and as base64
    /// otherwise. A hash in neither form leaves the HQ thumbnail
    /// incomplete, and an incomplete HQ thumbnail is dropped when the
    /// preview is attached to a message, keeping the small thumbnail.
    pub fn from_pdo_response(
        response: &wa::message::peer_data_operation_request_response_message::peer_data_operation_result::LinkPreviewResponse,
        requested_url: &str,
    ) -> Self {
        let url = response
            .url
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| requested_url.to_string());
        let mut preview_type = response
            .preview_type
            .as_deref()
            .map_or(LinkPreviewType::None, LinkPreviewType::from_pdo_str);
        if preview_type == LinkPreviewType::None && response.preview_metadata.is_set() {
            preview_type = LinkPreviewType::PaymentLinks;
        }
        let hq_thumbnail = response.hq_thumbnail.as_option().map(|hq| HqThumbnail {
            direct_path: hq.direct_path.clone(),
            thumb_hash: hq
                .thumb_hash
                .as_deref()
                .and_then(decode_hash)
                .and_then(|hash| hash.try_into().ok()),
            enc_thumb_hash: hq
                .enc_thumb_hash
                .as_deref()
                .and_then(decode_hash)
                .and_then(|hash| hash.try_into().ok()),
            media_key: hq.media_key.clone().and_then(|key| key.try_into().ok()),
            media_key_timestamp_ms: hq.media_key_timestamp_ms,
            width: positive_u32(hq.thumb_width),
            height: positive_u32(hq.thumb_height),
        });
        Self {
            url,
            title: response.title.clone(),
            description: response.description.clone(),
            // The message text carries the requested URL, so matched_text
            // falls back to it rather than to whatever URL the primary
            // answered with.
            matched_text: response
                .match_text
                .clone()
                .filter(|value| !value.is_empty())
                .or_else(|| Some(requested_url.to_string())),
            jpeg_thumbnail: response.thumb_data.clone().map(JpegThumbnail::from_vec),
            hq_thumbnail,
            hq_thumbnail_bytes: None,
            preview_type,
        }
    }
}

impl HeapSize for LinkPreview {
    /// Retained heap: the strings and byte buffers this preview holds, not
    /// the struct itself. Cache accounting charges exactly this.
    fn heap_bytes(&self) -> usize {
        self.url.capacity()
            + option_heap_bytes(&self.title)
            + option_heap_bytes(&self.description)
            + option_heap_bytes(&self.matched_text)
            + option_heap_bytes(&self.jpeg_thumbnail)
            + self.hq_thumbnail.as_ref().map_or(0, HeapSize::heap_bytes)
            + option_heap_bytes(&self.hq_thumbnail_bytes)
    }
}

fn positive_u32(value: Option<i32>) -> Option<u32> {
    value
        .and_then(|value| u32::try_from(value).ok())
        .filter(|v| *v > 0)
}

fn decode_hash(value: &str) -> Option<Vec<u8>> {
    let trimmed = value.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return hex::decode(trimmed).ok();
    }
    base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .ok()
        .filter(|decoded| !decoded.is_empty())
}

/// Per-call knobs for a [`LinkPreviewGenerator`]. Every bound is the
/// caller's to set, and defaulted to values a hostile server cannot abuse:
/// a total timeout, capped bodies and a plain user agent.
///
/// There is deliberately no switch for private-address hosts. A generator
/// fetching arbitrary URLs must refuse loopback and LAN targets, and a
/// caller who truly needs one runs their own generator instead.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FetchOptions {
    /// Total budget for one generation, redirects and bodies included.
    pub timeout: std::time::Duration,
    /// Cap on the HTML body read while looking for Open Graph tags.
    pub max_html_bytes: usize,
    /// Cap on the thumbnail image body.
    pub max_image_bytes: usize,
    /// Send the original image bytes back for HQ upload when the image is
    /// not already a small inline JPEG.
    pub include_hq_thumbnail: bool,
    pub user_agent: String,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            timeout: std::time::Duration::from_secs(10),
            max_html_bytes: 512 * 1024,
            max_image_bytes: 5 * 1024 * 1024,
            include_hq_thumbnail: true,
            user_agent: "Mozilla/5.0 (compatible; whatsapp-rust link preview)".to_string(),
        }
    }
}

/// A source of link previews fetched from the URL itself, as opposed to
/// generated by the primary phone. Implementations fetch under their own
/// SSRF policy: refusing private-address hosts is part of the contract for
/// anything that dials arbitrary URLs.
///
/// This is a separate trait from `HttpClient` on purpose. It is consumed
/// generically, so a build that never names a generator never links one.
///
/// # Writing your own generator
///
/// Fetching arbitrary URLs from untrusted message text is an SSRF surface,
/// and the guard is yours to write. The bundled ureq fetcher refuses
/// private, loopback, link-local, CGNAT, documentation and other
/// non-routable addresses including IPv4-mapped and NAT64-embedded forms,
/// fails the whole resolution when any answer is private, dials only the
/// validated addresses with the hostname kept for TLS, revalidates every
/// redirect hop, ignores proxy environment variables, and caps bodies and
/// total time. Copy that policy, not just the shape: a generator that
/// resolves through the system resolver and then checks the result still
/// loses to DNS rebinding. Never follow redirects through a stock HTTP
/// helper, never send credentials or cookies to redirect targets, and
/// never offer a switch that turns the address guard off.
///
/// A generator that already has metadata needs no fetching at all. Attach
/// it directly:
///
/// ```
/// use wacore::proto_helpers::MessageBuilderExt;
/// use wacore::types::link_preview::LinkPreview;
/// use waproto::whatsapp as wa;
///
/// let preview = LinkPreview::builder()
///     .url("https://example.com/article")
///     .title("Example")
///     .build();
/// let message = wa::Message::text_with_link_preview(
///     "read https://example.com/article",
///     Some(preview),
/// );
/// assert!(message.extended_text_message.is_set());
/// ```
///
/// For an HQ thumbnail of your own, upload the image with the client's
/// `MediaType::LinkThumbnail` upload and fill an
/// [`HqThumbnail`] from the result: direct path, file SHA-256 as the thumb
/// hash, encrypted SHA-256 as the encrypted thumb hash, the media key and
/// its timestamp in milliseconds. The bundled fetcher returns original
/// bytes in `hq_thumbnail_bytes` for exactly this, and
/// `generate_link_preview_with` performs the upload for you.
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
pub trait LinkPreviewGenerator: crate::sync_marker::MaybeSendSync {
    async fn generate_link_preview(
        &self,
        url: &str,
        options: &FetchOptions,
    ) -> Result<LinkPreview, LinkPreviewError>;
}

/// Why generating a link preview failed. Variants say what went wrong in
/// terms a caller can act on without string matching.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum LinkPreviewError {
    #[error("invalid link preview URL: {0}")]
    InvalidUrl(String),
    #[error("link previews are turned off for this account")]
    Disabled,
    #[error("the primary phone does not advertise link preview support")]
    UnsupportedByPrimary,
    #[error("timed out waiting for a link preview")]
    Timeout,
    #[error("link preview generation failed: {0}")]
    Failed(String),
}

impl std::fmt::Debug for LinkPreviewError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waproto::protobuf::MessageField;

    type PdoResponse = wa::message::peer_data_operation_request_response_message::peer_data_operation_result::LinkPreviewResponse;

    fn response() -> PdoResponse {
        let mut response = PdoResponse::default();
        response.url = Some("https://example.com/a".into());
        response.title = Some("Title".into());
        response.description = Some("Desc".into());
        response.thumb_data = Some(vec![0xFF, 0xD8, 0xFF]);
        response.match_text = Some("https://example.com/a".into());
        response.preview_type = Some("VIDEO".into());
        response.hq_thumbnail = MessageField::some({
            let mut hq =
                wa::message::peer_data_operation_request_response_message::peer_data_operation_result::link_preview_response::LinkPreviewHighQualityThumbnail::default();
            hq.direct_path = Some("/v/t62.123".into());
            // 32 bytes of 0xAB as hex.
            hq.thumb_hash = Some("ab".repeat(32));
            // 32 bytes of 0xCD as base64.
            hq.enc_thumb_hash =
                Some(base64::engine::general_purpose::STANDARD.encode([0xCDu8; 32]));
            hq.media_key = Some(vec![7u8; 32]);
            hq.media_key_timestamp_ms = Some(1_700_000_000_000);
            hq.thumb_width = Some(800);
            hq.thumb_height = Some(600);
            hq
        });
        response
    }

    #[test]
    fn pdo_response_converts_with_hq_hashes_decoded() {
        let preview = LinkPreview::from_pdo_response(&response(), "https://fallback.invalid/");
        assert_eq!(preview.url, "https://example.com/a");
        assert_eq!(preview.title.as_deref(), Some("Title"));
        assert_eq!(preview.preview_type, LinkPreviewType::Video);
        let hq = preview.hq_thumbnail.expect("hq present");
        assert!(hq.is_complete());
        assert_eq!(
            hq.thumb_hash.as_ref().map(|h| h.as_bytes()),
            Some(&[0xAB; 32])
        );
        assert_eq!(
            hq.enc_thumb_hash.as_ref().map(|h| h.as_bytes()),
            Some(&[0xCD; 32])
        );
        assert_eq!(hq.width, Some(800));
        assert_eq!(hq.media_key_timestamp_ms, Some(1_700_000_000_000));
    }

    #[test]
    fn pdo_response_falls_back_to_the_requested_url() {
        let mut response = PdoResponse::default();
        response.preview_type = Some("SOMETHING_ELSE".into());
        response.url = Some("https://final.example/elsewhere".into());
        let preview = LinkPreview::from_pdo_response(&response, "https://asked.example/x");
        assert_eq!(preview.url, "https://final.example/elsewhere");
        assert_eq!(
            preview.matched_text.as_deref(),
            Some("https://asked.example/x"),
            "matched_text falls back to the requested URL, not the answered one"
        );
        assert_eq!(preview.preview_type, LinkPreviewType::None);
    }

    #[test]
    fn undecodable_hash_leaves_hq_incomplete() {
        let mut response = response();
        response
            .hq_thumbnail
            .as_option_mut()
            .expect("hq")
            .thumb_hash = Some("not hex, not base64!!".into());
        let preview = LinkPreview::from_pdo_response(&response, "https://example.com/");
        let hq = preview.hq_thumbnail.expect("hq present");
        assert_eq!(hq.thumb_hash, None);
        assert!(!hq.is_complete());
    }

    #[test]
    fn payment_metadata_maps_to_payment_links() {
        let mut response = PdoResponse::default();
        response.preview_metadata = MessageField::some(
            wa::message::peer_data_operation_request_response_message::peer_data_operation_result::link_preview_response::PaymentLinkPreviewMetadata::default(),
        );
        let preview = LinkPreview::from_pdo_response(&response, "https://pay.example/");
        assert_eq!(preview.preview_type, LinkPreviewType::PaymentLinks);
    }

    #[test]
    fn preview_type_strings_are_case_insensitive() {
        assert_eq!(
            LinkPreviewType::from_pdo_str("video"),
            LinkPreviewType::Video
        );
        assert_eq!(
            LinkPreviewType::from_pdo_str("Payment_Links"),
            LinkPreviewType::PaymentLinks
        );
        assert_eq!(LinkPreviewType::from_pdo_str(""), LinkPreviewType::None);
    }
}
