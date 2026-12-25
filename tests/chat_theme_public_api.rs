use whatsapp_rust::types::events::{ChatThemeUpdate, Event, EventInterest, EventKind};
use whatsapp_rust::{ChatTheme, ChatWallpaper};

#[test]
fn chat_theme_event_is_extensible_constructible_and_selectable() {
    let theme =
        ChatTheme::color_scheme("Default-Blue@Minimal").with_wallpaper(ChatWallpaper::Default {
            doodle_enabled: true,
        });
    theme.validate().unwrap();
    let update = ChatThemeUpdate::builder()
        .chat("120363000000000001@g.us".parse().unwrap())
        .sender("12025550111@s.whatsapp.net".parse().unwrap())
        .message_id("THEME1".into())
        .timestamp(whatsapp_rust::Timestamp::UNIX_EPOCH)
        .setting_timestamp_ms(1_766_847_151_123)
        .clear_theme(false)
        .theme(theme)
        .is_from_me(false)
        .build();
    let ChatThemeUpdate {
        clear_theme, theme, ..
    } = &update;
    assert!(!clear_theme);
    assert_eq!(
        theme.as_ref().and_then(|t| t.color_scheme_id.as_deref()),
        Some("Default-Blue@Minimal")
    );
    let json = serde_json::to_value(&update).unwrap();
    assert_eq!(json["setting_timestamp_ms"], 1_766_847_151_123_i64);
    assert_eq!(json["theme"]["color_scheme_id"], "Default-Blue@Minimal");

    let event = Event::ChatThemeUpdate(Box::new(update));
    assert_eq!(event.kind(), EventKind::ChatThemeUpdate);
    assert!(EventInterest::of(&[EventKind::ChatThemeUpdate]).wants(event.kind()));
    assert!(!EventInterest::of(&[EventKind::Messages]).wants(event.kind()));
}
