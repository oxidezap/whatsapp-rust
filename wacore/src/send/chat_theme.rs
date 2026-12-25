//! Builders for shared-chat-theme protocol messages.

use super::*;
use crate::types::chat_theme::{ChatTheme, ChatThemeValidationError};

/// Build a `Message.ProtocolMessage` of type `CHAT_THEME_SETTING` carrying
/// `theme`, for the normal E2EE send path to the chat JID (DM or group).
///
/// `setting_timestamp_ms` is unix milliseconds, matching the field name
/// (unlike the member-label timestamp, which is seconds). No message key
/// is set: the setting is not anchored to another message, same as the
/// member-label precedent.
///
/// The theme is validated here, so a direct caller of this builder cannot
/// encode an empty or otherwise invalid setting.
pub fn build_chat_theme_message(
    theme: &ChatTheme,
    setting_timestamp_ms: i64,
) -> Result<wa::Message, ChatThemeValidationError> {
    let mut setting = theme.to_proto()?;
    setting.setting_timestamp_ms = Some(setting_timestamp_ms);
    Ok(build_chat_theme_setting_message(setting))
}

/// Build the clear form: `clearTheme=true` with no color scheme and no
/// wallpaper, asking receivers to drop the shared theme for the chat.
pub fn build_clear_chat_theme_message(setting_timestamp_ms: i64) -> wa::Message {
    let mut setting = wa::message::ChatThemeSetting::default();
    setting.setting_timestamp_ms = Some(setting_timestamp_ms);
    setting.clear_theme = Some(true);
    build_chat_theme_setting_message(setting)
}

fn build_chat_theme_setting_message(setting: wa::message::ChatThemeSetting) -> wa::Message {
    let mut proto = wa::Message::default();
    proto.protocol_message = waproto::protobuf::MessageField::some({
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.r#type = Some(wa::message::protocol_message::Type::ChatThemeSetting);
        protocol.chat_theme_setting = waproto::protobuf::MessageField::some(setting);
        protocol
    });
    proto
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::chat_theme::ChatWallpaper;

    fn setting_of(msg: &wa::Message) -> &wa::message::ChatThemeSetting {
        let protocol = msg.protocol_message.as_option().expect("protocol message");
        assert_eq!(
            protocol.r#type,
            Some(wa::message::protocol_message::Type::ChatThemeSetting)
        );
        assert!(protocol.key.as_option().is_none(), "no key is set");
        protocol
            .chat_theme_setting
            .as_option()
            .expect("chat theme setting")
    }

    #[test]
    fn chat_theme_message_carries_theme_and_timestamp_ms() {
        let theme =
            ChatTheme::color_scheme("Default-Blue@Minimal").with_wallpaper(ChatWallpaper::Stock {
                stock_image_id: "00002".into(),
                dim_level: Some(0.5),
            });
        let msg = build_chat_theme_message(&theme, 1_766_847_151_123).unwrap();
        let setting = setting_of(&msg);
        assert_eq!(setting.setting_timestamp_ms, Some(1_766_847_151_123));
        assert_eq!(setting.clear_theme, None);
        assert_eq!(
            setting.color_scheme_id.as_deref(),
            Some("Default-Blue@Minimal")
        );
        assert_eq!(ChatTheme::from_proto(setting), Some(theme));
    }

    #[test]
    fn chat_theme_clear_message_has_no_theme_halves() {
        let msg = build_clear_chat_theme_message(42);
        let setting = setting_of(&msg);
        assert_eq!(setting.setting_timestamp_ms, Some(42));
        assert_eq!(setting.clear_theme, Some(true));
        assert_eq!(setting.color_scheme_id, None);
        assert!(setting.wallpaper.is_none());
    }

    #[test]
    fn chat_theme_message_goes_out_like_the_phone_sends_it() {
        // Captured from an Android phone setting a group theme (Dec 2026):
        // type="media" with mediatype="chat_theme" on the <enc>. Sent as
        // "text", or as "media" without a mediatype, the server accepts it and
        // no member ever sees the theme change.
        let msg = build_chat_theme_message(&ChatTheme::color_scheme("Emerald"), 1).unwrap();
        assert_eq!(stanza_type_from_message(&msg), "media");
        assert_eq!(media_type_from_message(&msg), Some("chat_theme"));
        let clear = build_clear_chat_theme_message(1);
        assert_eq!(stanza_type_from_message(&clear), "media");
        assert_eq!(media_type_from_message(&clear), Some("chat_theme"));
        assert!(message_meta_from_message(&msg).is_none());
        assert!(should_hide_decrypt_fail(&msg));
        assert!(should_hide_decrypt_fail(&build_clear_chat_theme_message(1)));
    }

    #[test]
    fn chat_theme_message_round_trips_through_proto_codec() {
        let theme = ChatTheme::wallpaper(ChatWallpaper::Solid {
            background_light_argb: 0xFFE7_FFDB,
            background_dark_argb: 0xFF0B_141A,
            doodle_enabled: true,
            doodle_light_argb: None,
            doodle_dark_argb: None,
        });
        let msg = build_chat_theme_message(&theme, 7).unwrap();
        let encoded = waproto::codec::message_to_vec(&msg);
        let decoded = waproto::codec::message_decode(&encoded).expect("decode");
        assert_eq!(ChatTheme::from_proto(setting_of(&decoded)), Some(theme));
    }
}
