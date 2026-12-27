use wacore::time::Timestamp;
use whatsapp_rust::types::events::AppStateSyncOrigin;
use whatsapp_rust::types::events::{
    LabelAssociationUpdate, LabelEditUpdate, MessageLabelAssociationUpdate,
};

#[test]
fn existing_label_builders_keep_the_optional_timestamp_unset() {
    let timestamp = Timestamp::from_millis(0).unwrap();
    let edit = LabelEditUpdate::builder()
        .label_id("5".into())
        .timestamp(timestamp)
        .action(Box::default())
        .sync_origin(AppStateSyncOrigin::Incremental)
        .build();
    let association = LabelAssociationUpdate::builder()
        .label_id("5".into())
        .chat_jid("12025550111@s.whatsapp.net".parse().unwrap())
        .timestamp(timestamp)
        .action(Box::default())
        .sync_origin(AppStateSyncOrigin::Incremental)
        .build();
    let message = MessageLabelAssociationUpdate::builder()
        .label_id("5".into())
        .chat_jid("12025550111@s.whatsapp.net".parse().unwrap())
        .message_id("MSGID".into())
        .timestamp(timestamp)
        .action(Box::default())
        .sync_origin(AppStateSyncOrigin::Incremental)
        .build();
    assert_eq!(edit.action_timestamp, None);
    assert_eq!(association.action_timestamp, None);
    assert_eq!(message.action_timestamp, None);
    for json in [
        serde_json::to_value(edit).unwrap(),
        serde_json::to_value(association).unwrap(),
        serde_json::to_value(message).unwrap(),
    ] {
        assert_eq!(json["timestamp"], 0);
        assert_eq!(json.get("action_timestamp"), Some(&serde_json::Value::Null));
    }
}

#[test]
fn label_builders_accept_carried_and_optional_timestamps() {
    for millis in [0, 1_700_000_000_123] {
        let timestamp = Timestamp::from_millis(millis).unwrap();
        let edit = LabelEditUpdate::builder()
            .label_id("5".into())
            .timestamp(timestamp)
            .action_timestamp(timestamp)
            .action(Box::default())
            .sync_origin(AppStateSyncOrigin::FullSync)
            .build();
        let association = LabelAssociationUpdate::builder()
            .label_id("5".into())
            .chat_jid("12025550111@s.whatsapp.net".parse().unwrap())
            .timestamp(timestamp)
            .maybe_action_timestamp(Some(timestamp))
            .action(Box::default())
            .sync_origin(AppStateSyncOrigin::FullSync)
            .build();
        let message = MessageLabelAssociationUpdate::builder()
            .label_id("5".into())
            .chat_jid("12025550111@s.whatsapp.net".parse().unwrap())
            .message_id("MSGID".into())
            .timestamp(timestamp)
            .maybe_action_timestamp(Some(timestamp))
            .action(Box::default())
            .sync_origin(AppStateSyncOrigin::FullSync)
            .build();
        assert_eq!(edit.action_timestamp, Some(timestamp));
        assert_eq!(association.action_timestamp, Some(timestamp));
        assert_eq!(message.action_timestamp, Some(timestamp));
        for json in [
            serde_json::to_value(edit).unwrap(),
            serde_json::to_value(association).unwrap(),
            serde_json::to_value(message).unwrap(),
        ] {
            assert_eq!(json["action_timestamp"], millis);
            assert_eq!(json["timestamp"], millis);
        }
    }
}
