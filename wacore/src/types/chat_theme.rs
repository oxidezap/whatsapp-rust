//! Shared chat themes: the domain form of `Message.ChatThemeSetting`.
//!
//! A shared theme applies to everyone in a DM or group. It travels as an
//! E2EE `ProtocolMessage` of type `CHAT_THEME_SETTING` addressed to the
//! chat itself (see `crate::send::build_chat_theme_message`); there is no
//! app-state leg, so a theme set on one device reaches the others only
//! through that message. Receiving clients render the "X changed the
//! theme" system message themselves from the setting, which is why the
//! inbound surface is a typed event carrying the author and the setting
//! rather than a stored message.

use serde::Serialize;
use std::fmt;
use waproto::whatsapp as wa;

/// A shared chat theme: an optional bubble color scheme and/or wallpaper.
///
/// Either half may be absent. What a receiver does with an omitted half —
/// keep the current value or reset it — is not verified against a live
/// client, so a partial theme is sent exactly as constructed; callers who
/// want a deterministic result should set both halves.
///
/// `color_scheme_id` is an opaque catalog string from the official
/// clients (for example `"Default-Blue@Minimal"`, `"Royal-Blue@Tonal"` or
/// `"Emerald"`). It is deliberately not a closed enum: the catalog is
/// server/client-defined and grows without a protocol change, so any
/// non-empty string is accepted and passed through verbatim.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ChatTheme {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_scheme_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallpaper: Option<ChatWallpaper>,
}

impl ChatTheme {
    /// A theme carrying both halves; pass `None` for a half to omit it.
    pub fn new(color_scheme_id: Option<String>, wallpaper: Option<ChatWallpaper>) -> Self {
        Self {
            color_scheme_id,
            wallpaper,
        }
    }

    /// A color-scheme-only theme (no wallpaper half on the wire).
    pub fn color_scheme(color_scheme_id: impl Into<String>) -> Self {
        Self::new(Some(color_scheme_id.into()), None)
    }

    /// A wallpaper-only theme (no color-scheme half on the wire).
    pub fn wallpaper(wallpaper: ChatWallpaper) -> Self {
        Self::new(None, Some(wallpaper))
    }

    pub fn with_color_scheme_id(mut self, color_scheme_id: impl Into<String>) -> Self {
        self.color_scheme_id = Some(color_scheme_id.into());
        self
    }

    pub fn with_wallpaper(mut self, wallpaper: ChatWallpaper) -> Self {
        self.wallpaper = Some(wallpaper);
        self
    }

    /// Check the invariants an outgoing theme must hold. Inbound settings
    /// are parsed leniently instead (see [`Self::from_proto`]): a peer's
    /// out-of-range value must not suppress the whole update.
    pub fn validate(&self) -> Result<(), ChatThemeValidationError> {
        if self.color_scheme_id.is_none() && self.wallpaper.is_none() {
            return Err(ChatThemeValidationError::EmptyTheme);
        }
        if let Some(id) = &self.color_scheme_id
            && id.trim().is_empty()
        {
            return Err(ChatThemeValidationError::EmptyColorSchemeId);
        }
        if let Some(wallpaper) = &self.wallpaper {
            wallpaper.validate()?;
        }
        Ok(())
    }

    /// Validate the parts of a custom-image theme known before upload
    /// supplies the media key and digests.
    pub fn validate_custom_image(
        color_scheme_id: Option<&str>,
        dim_level: Option<f32>,
    ) -> Result<(), ChatThemeValidationError> {
        if let Some(id) = color_scheme_id
            && id.trim().is_empty()
        {
            return Err(ChatThemeValidationError::EmptyColorSchemeId);
        }
        if let Some(dim) = dim_level
            && !(dim.is_finite() && (0.0..=1.0).contains(&dim))
        {
            return Err(ChatThemeValidationError::InvalidDimLevel(dim));
        }
        Ok(())
    }

    /// The wire form, without `setting_timestamp_ms`/`clear_theme`: those
    /// belong to the enclosing setting the send builder assembles.
    pub fn to_proto(&self) -> Result<wa::message::ChatThemeSetting, ChatThemeValidationError> {
        self.validate()?;
        Ok(self.to_proto_unchecked())
    }

    /// Wire form without validation, for callers that already validated
    /// and must not encode the same theme twice.
    pub(crate) fn to_proto_unchecked(&self) -> wa::message::ChatThemeSetting {
        let mut proto = wa::message::ChatThemeSetting::default();
        proto.color_scheme_id = self.color_scheme_id.clone();
        proto.wallpaper = self.wallpaper.as_ref().map(ChatWallpaper::to_proto);
        proto
    }

    /// Parse an inbound setting leniently: unusable pieces (empty IDs, a
    /// non-finite `dim_level`, a custom image missing its key material, a
    /// solid color with no readable background) are dropped rather than
    /// rejecting the update, and a clear or content-free setting yields
    /// `None`. A finite but out-of-range `dim_level` is kept verbatim —
    /// clamping a peer's value would invent state the sender never set.
    pub fn from_proto(setting: &wa::message::ChatThemeSetting) -> Option<Self> {
        if setting.clear_theme == Some(true) {
            return None;
        }
        let color_scheme_id = setting
            .color_scheme_id
            .clone()
            .filter(|id| !id.trim().is_empty());
        let wallpaper = setting
            .wallpaper
            .as_ref()
            .and_then(ChatWallpaper::from_proto);
        if color_scheme_id.is_none() && wallpaper.is_none() {
            return None;
        }
        Some(Self::new(color_scheme_id, wallpaper))
    }
}

/// The wallpaper half of a [`ChatTheme`], mirroring the proto oneof.
#[derive(Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub enum ChatWallpaper {
    /// The client's default wallpaper.
    Default { doodle_enabled: bool },
    /// A flat background color, as ARGB for light and dark mode. The
    /// doodle (pattern overlay) colors are optional; absent means the
    /// client picks its own.
    Solid {
        background_light_argb: u32,
        background_dark_argb: u32,
        doodle_enabled: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        doodle_light_argb: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        doodle_dark_argb: Option<u32>,
    },
    /// A catalog wallpaper. `stock_image_id` is an opaque catalog string
    /// (official clients use zero-padded numeric IDs such as `"00002"`);
    /// `dim_level` is the overlay dimming, `0.0..=1.0`.
    Stock {
        stock_image_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        dim_level: Option<f32>,
    },
    /// An uploaded image, addressed by its encrypted-media reference (the
    /// fields an upload returns). `media_key` decrypts it and is never
    /// serialized.
    Custom {
        direct_path: String,
        #[serde(skip)]
        media_key: Vec<u8>,
        file_enc_sha256: Vec<u8>,
        file_sha256: Vec<u8>,
        #[serde(skip_serializing_if = "Option::is_none")]
        dim_level: Option<f32>,
    },
    /// An animated ("live") catalog wallpaper; ID semantics match
    /// [`Self::Stock`].
    Animated {
        animated_wallpaper_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        dim_level: Option<f32>,
    },
}

impl fmt::Debug for ChatWallpaper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Hand-written so the custom image's media key never reaches a log.
        match self {
            Self::Default { doodle_enabled } => f
                .debug_struct("Default")
                .field("doodle_enabled", doodle_enabled)
                .finish(),
            Self::Solid {
                background_light_argb,
                background_dark_argb,
                doodle_enabled,
                doodle_light_argb,
                doodle_dark_argb,
            } => f
                .debug_struct("Solid")
                .field("background_light_argb", background_light_argb)
                .field("background_dark_argb", background_dark_argb)
                .field("doodle_enabled", doodle_enabled)
                .field("doodle_light_argb", doodle_light_argb)
                .field("doodle_dark_argb", doodle_dark_argb)
                .finish(),
            Self::Stock {
                stock_image_id,
                dim_level,
            } => f
                .debug_struct("Stock")
                .field("stock_image_id", stock_image_id)
                .field("dim_level", dim_level)
                .finish(),
            Self::Custom {
                direct_path,
                dim_level,
                ..
            } => f
                .debug_struct("Custom")
                .field("direct_path", direct_path)
                .field("media_key", &"<redacted>")
                .field("dim_level", dim_level)
                .finish(),
            Self::Animated {
                animated_wallpaper_id,
                dim_level,
            } => f
                .debug_struct("Animated")
                .field("animated_wallpaper_id", animated_wallpaper_id)
                .field("dim_level", dim_level)
                .finish(),
        }
    }
}

impl ChatWallpaper {
    fn validate(&self) -> Result<(), ChatThemeValidationError> {
        let dim_level = match self {
            Self::Default { .. } | Self::Solid { .. } => None,
            Self::Stock { dim_level, .. }
            | Self::Custom { dim_level, .. }
            | Self::Animated { dim_level, .. } => *dim_level,
        };
        if let Some(dim) = dim_level
            && !(dim.is_finite() && (0.0..=1.0).contains(&dim))
        {
            return Err(ChatThemeValidationError::InvalidDimLevel(dim));
        }
        match self {
            Self::Stock { stock_image_id, .. } if stock_image_id.trim().is_empty() => {
                Err(ChatThemeValidationError::EmptyStockImageId)
            }
            Self::Animated {
                animated_wallpaper_id,
                ..
            } if animated_wallpaper_id.trim().is_empty() => {
                Err(ChatThemeValidationError::EmptyAnimatedWallpaperId)
            }
            Self::Custom {
                direct_path,
                media_key,
                file_enc_sha256,
                file_sha256,
                ..
            } => {
                if direct_path.trim().is_empty() {
                    return Err(ChatThemeValidationError::EmptyDirectPath);
                }
                // Media keys and SHA-256 digests are 32 bytes by
                // construction (the upload path returns `[u8; 32]`); a
                // different length can only be a caller bug, and the
                // receiving client could not decrypt with it anyway.
                for (field, value) in [
                    ("media_key", media_key),
                    ("file_enc_sha256", file_enc_sha256),
                    ("file_sha256", file_sha256),
                ] {
                    if value.len() != 32 {
                        return Err(ChatThemeValidationError::InvalidCustomImageFieldLength {
                            field,
                            len: value.len(),
                        });
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn to_proto(&self) -> wa::message::chat_theme_setting::Wallpaper {
        use wa::message::chat_theme_setting::Wallpaper;
        match self {
            Self::Default { doodle_enabled } => {
                let mut proto = wa::message::ChatDefaultWallpaper::default();
                proto.is_doodle_enabled = Some(*doodle_enabled);
                Wallpaper::DefaultWallpaper(Box::new(proto))
            }
            Self::Solid {
                background_light_argb,
                background_dark_argb,
                doodle_enabled,
                doodle_light_argb,
                doodle_dark_argb,
            } => {
                // Write only the fixed32 ARGB fields. The legacy string
                // fields share numbers 1/2 and are distinguished by wire
                // type; emitting both would make the receiver's choice
                // ambiguous.
                let mut proto = wa::message::ChatSolidColorWallpaper::default();
                proto.background_light_argb = Some(*background_light_argb);
                proto.background_dark_argb = Some(*background_dark_argb);
                proto.is_doodle_enabled = Some(*doodle_enabled);
                proto.doodle_light_argb = *doodle_light_argb;
                proto.doodle_dark_argb = *doodle_dark_argb;
                Wallpaper::SolidColor(Box::new(proto))
            }
            Self::Stock {
                stock_image_id,
                dim_level,
            } => {
                let mut proto = wa::message::ChatStockImageWallpaper::default();
                proto.stock_image_id = Some(stock_image_id.clone());
                proto.dim_level = *dim_level;
                Wallpaper::StockImage(Box::new(proto))
            }
            Self::Custom {
                direct_path,
                media_key,
                file_enc_sha256,
                file_sha256,
                dim_level,
            } => {
                let mut proto = wa::message::ChatCustomImageWallpaper::default();
                proto.direct_path = Some(direct_path.clone());
                proto.media_key = Some(media_key.clone());
                proto.file_enc_sha256 = Some(file_enc_sha256.clone());
                proto.file_sha256 = Some(file_sha256.clone());
                proto.dim_level = *dim_level;
                Wallpaper::CustomImage(Box::new(proto))
            }
            Self::Animated {
                animated_wallpaper_id,
                dim_level,
            } => {
                let mut proto = wa::message::ChatAnimatedWallpaper::default();
                proto.animated_wallpaper_id = Some(animated_wallpaper_id.clone());
                proto.dim_level = *dim_level;
                Wallpaper::AnimatedWallpaper(Box::new(proto))
            }
        }
    }

    fn from_proto(wallpaper: &wa::message::chat_theme_setting::Wallpaper) -> Option<Self> {
        use wa::message::chat_theme_setting::Wallpaper;
        // A non-finite dim is not a value a renderer can apply; drop just
        // the dim, keep the wallpaper.
        let dim = |dim_level: Option<f32>| dim_level.filter(|d| d.is_finite());
        match wallpaper {
            Wallpaper::DefaultWallpaper(proto) => Some(Self::Default {
                doodle_enabled: proto.is_doodle_enabled.unwrap_or(false),
            }),
            Wallpaper::SolidColor(proto) => {
                // Prefer the fixed32 ARGB fields; fall back to the legacy
                // hex strings retained on the same field numbers for
                // settings written by older clients.
                let light = proto
                    .background_light_argb
                    .or_else(|| proto.color_light.as_deref().and_then(parse_hex_argb))?;
                let dark = proto
                    .background_dark_argb
                    .or_else(|| proto.color_dark.as_deref().and_then(parse_hex_argb))?;
                Some(Self::Solid {
                    background_light_argb: light,
                    background_dark_argb: dark,
                    doodle_enabled: proto.is_doodle_enabled.unwrap_or(false),
                    doodle_light_argb: proto.doodle_light_argb,
                    doodle_dark_argb: proto.doodle_dark_argb,
                })
            }
            Wallpaper::StockImage(proto) => {
                let stock_image_id = proto
                    .stock_image_id
                    .clone()
                    .filter(|id| !id.trim().is_empty())?;
                Some(Self::Stock {
                    stock_image_id,
                    dim_level: dim(proto.dim_level),
                })
            }
            Wallpaper::CustomImage(proto) => {
                let direct_path = proto
                    .direct_path
                    .clone()
                    .filter(|path| !path.trim().is_empty())?;
                // Without the key material the image is undecryptable;
                // surface no wallpaper rather than a broken reference.
                let media_key = proto.media_key.clone().filter(|key| key.len() == 32)?;
                let file_enc_sha256 = proto
                    .file_enc_sha256
                    .clone()
                    .filter(|hash| hash.len() == 32)?;
                let file_sha256 = proto.file_sha256.clone().filter(|hash| hash.len() == 32)?;
                Some(Self::Custom {
                    direct_path,
                    media_key,
                    file_enc_sha256,
                    file_sha256,
                    dim_level: dim(proto.dim_level),
                })
            }
            Wallpaper::AnimatedWallpaper(proto) => {
                let animated_wallpaper_id = proto
                    .animated_wallpaper_id
                    .clone()
                    .filter(|id| !id.trim().is_empty())?;
                Some(Self::Animated {
                    animated_wallpaper_id,
                    dim_level: dim(proto.dim_level),
                })
            }
            _ => None,
        }
    }
}

/// Parse a legacy solid-color string (`#RRGGBB`, `RRGGBB`, `#AARRGGBB` or
/// `AARRGGBB`) into ARGB. A 6-digit value is opaque.
fn parse_hex_argb(value: &str) -> Option<u32> {
    let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let parsed = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(0xFF00_0000 | parsed),
        8 => Some(parsed),
        _ => None,
    }
}

/// Why an outgoing [`ChatTheme`] cannot be sent as constructed.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum ChatThemeValidationError {
    #[error("theme must carry a color scheme, a wallpaper, or both")]
    EmptyTheme,
    #[error("color_scheme_id must not be empty")]
    EmptyColorSchemeId,
    #[error("stock_image_id must not be empty")]
    EmptyStockImageId,
    #[error("animated_wallpaper_id must not be empty")]
    EmptyAnimatedWallpaperId,
    #[error("custom wallpaper direct_path must not be empty")]
    EmptyDirectPath,
    #[error("dim_level must be finite and within 0.0..=1.0, got {0}")]
    InvalidDimLevel(f32),
    #[error("custom wallpaper {field} must be 32 bytes, got {len}")]
    InvalidCustomImageFieldLength { field: &'static str, len: usize },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom() -> ChatWallpaper {
        ChatWallpaper::Custom {
            direct_path: "/v/t62.7118-24/example.enc".into(),
            media_key: vec![1; 32],
            file_enc_sha256: vec![2; 32],
            file_sha256: vec![3; 32],
            dim_level: Some(0.25),
        }
    }

    #[test]
    fn chat_theme_round_trips_every_wallpaper_variant() {
        for wallpaper in [
            ChatWallpaper::Default {
                doodle_enabled: true,
            },
            ChatWallpaper::Solid {
                background_light_argb: 0xFFE7_FFDB,
                background_dark_argb: 0xFF0B_141A,
                doodle_enabled: false,
                doodle_light_argb: Some(0xFF11_2233),
                doodle_dark_argb: None,
            },
            ChatWallpaper::Stock {
                stock_image_id: "00002".into(),
                dim_level: Some(0.5),
            },
            custom(),
            ChatWallpaper::Animated {
                animated_wallpaper_id: "live-1".into(),
                dim_level: None,
            },
        ] {
            let theme = ChatTheme::color_scheme("Royal-Blue@Tonal").with_wallpaper(wallpaper);
            let proto = theme.to_proto().expect("valid theme");
            assert_eq!(ChatTheme::from_proto(&proto), Some(theme));
        }
    }

    #[test]
    fn chat_theme_validation_rejects_bad_values() {
        assert_eq!(
            ChatTheme::new(None, None).validate(),
            Err(ChatThemeValidationError::EmptyTheme)
        );
        assert_eq!(
            ChatTheme::color_scheme("  ").validate(),
            Err(ChatThemeValidationError::EmptyColorSchemeId)
        );
        for dim in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
            assert!(matches!(
                ChatTheme::wallpaper(ChatWallpaper::Stock {
                    stock_image_id: "00002".into(),
                    dim_level: Some(dim),
                })
                .validate(),
                Err(ChatThemeValidationError::InvalidDimLevel(_))
            ));
        }
        assert_eq!(
            ChatTheme::wallpaper(ChatWallpaper::Stock {
                stock_image_id: String::new(),
                dim_level: None,
            })
            .validate(),
            Err(ChatThemeValidationError::EmptyStockImageId)
        );
        let mut bad_custom = custom();
        if let ChatWallpaper::Custom { media_key, .. } = &mut bad_custom {
            media_key.truncate(31);
        }
        assert!(matches!(
            ChatTheme::wallpaper(bad_custom).validate(),
            Err(ChatThemeValidationError::InvalidCustomImageFieldLength {
                field: "media_key",
                len: 31
            })
        ));
    }

    #[test]
    fn chat_theme_from_proto_is_lenient_and_honors_clear() {
        // Clear wins even when a wallpaper rides along.
        let mut setting = ChatTheme::wallpaper(custom()).to_proto().unwrap();
        setting.clear_theme = Some(true);
        assert_eq!(ChatTheme::from_proto(&setting), None);

        // Content-free setting: nothing to apply.
        assert_eq!(
            ChatTheme::from_proto(&wa::message::ChatThemeSetting::default()),
            None
        );

        // Non-finite dim drops only the dim; out-of-range finite is kept.
        let mut setting = wa::message::ChatThemeSetting::default();
        let mut stock = wa::message::ChatStockImageWallpaper::default();
        stock.stock_image_id = Some("00002".into());
        stock.dim_level = Some(f32::NAN);
        setting.wallpaper = Some(wa::message::chat_theme_setting::Wallpaper::StockImage(
            Box::new(stock),
        ));
        assert_eq!(
            ChatTheme::from_proto(&setting).and_then(|t| t.wallpaper),
            Some(ChatWallpaper::Stock {
                stock_image_id: "00002".into(),
                dim_level: None,
            })
        );
    }

    #[test]
    fn chat_theme_from_proto_drops_custom_wallpaper_with_wrong_key_lengths() {
        let wa::message::chat_theme_setting::Wallpaper::CustomImage(proto) = custom().to_proto()
        else {
            panic!("custom wallpaper expected");
        };
        let proto = *proto;
        let parse = |wallpaper: wa::message::ChatCustomImageWallpaper| {
            let mut setting = wa::message::ChatThemeSetting::default();
            setting.wallpaper = Some(wa::message::chat_theme_setting::Wallpaper::CustomImage(
                Box::new(wallpaper),
            ));
            ChatTheme::from_proto(&setting)
        };
        assert!(parse(proto.clone()).is_some());

        // Exactly 32 bytes on every field, or the image is undecryptable.
        for corrupt in [
            {
                let mut p = proto.clone();
                p.media_key = Some(vec![1; 31]);
                p
            },
            {
                let mut p = proto.clone();
                p.file_enc_sha256 = Some(vec![2; 33]);
                p
            },
            {
                let mut p = proto;
                p.file_sha256 = Some(Vec::new());
                p
            },
        ] {
            assert_eq!(parse(corrupt), None);
        }
    }

    #[test]
    fn chat_theme_solid_reads_legacy_hex_strings() {
        let mut solid = wa::message::ChatSolidColorWallpaper::default();
        solid.color_light = Some("#e7ffdb".into());
        solid.color_dark = Some("800b141a".into());
        solid.is_doodle_enabled = Some(true);
        let mut setting = wa::message::ChatThemeSetting::default();
        setting.wallpaper = Some(wa::message::chat_theme_setting::Wallpaper::SolidColor(
            Box::new(solid),
        ));
        assert_eq!(
            ChatTheme::from_proto(&setting).and_then(|t| t.wallpaper),
            Some(ChatWallpaper::Solid {
                background_light_argb: 0xFFE7_FFDB,
                background_dark_argb: 0x800B_141A,
                doodle_enabled: true,
                doodle_light_argb: None,
                doodle_dark_argb: None,
            })
        );

        // Writing emits ARGB only, never the legacy strings.
        let theme = ChatTheme::wallpaper(ChatWallpaper::Solid {
            background_light_argb: 0xFFE7_FFDB,
            background_dark_argb: 0xFF0B_141A,
            doodle_enabled: true,
            doodle_light_argb: None,
            doodle_dark_argb: None,
        });
        let proto = theme.to_proto().unwrap();
        let Some(wa::message::chat_theme_setting::Wallpaper::SolidColor(solid)) = proto.wallpaper
        else {
            panic!("solid wallpaper expected");
        };
        assert_eq!(solid.background_light_argb, Some(0xFFE7_FFDB));
        assert_eq!(solid.color_light, None);
        assert_eq!(solid.color_dark, None);
    }

    #[test]
    fn chat_theme_custom_debug_and_serialize_redact_media_key() {
        let theme = ChatTheme::wallpaper(custom());
        assert!(!format!("{theme:?}").contains("1, 1, 1"));
        let json = serde_json::to_value(&theme).unwrap();
        assert!(json["wallpaper"]["Custom"].get("media_key").is_none());
        assert_eq!(
            json["wallpaper"]["Custom"]["direct_path"],
            "/v/t62.7118-24/example.enc"
        );
    }
}
