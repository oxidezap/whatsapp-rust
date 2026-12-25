use super::*;
use crate::test_utils::{TestEventCollector, create_test_client};
use serde_json::{Value, json};
use wacore::store::commands::DeviceCommand;
use wacore::types::events::{EventKind, OwnUsernameInfo};
use wacore_binary::Node;
use wacore_binary::builder::NodeBuilder;

// Synthetic fixtures with fictitious JIDs. Shapes follow WA Web
// 2.3000.1057172481: WAWebUsernameMexNotificationHandlers routes by op_name,
// WAWebMexUsernameUpdateNotificationHandler reads the set and delete bodies and
// WAWebMexUsernameAccountSyncNotificationHandler reads the account-sync body.
const OWN_LID: &str = "100000000000001@lid";
const OTHER_LID: &str = "100000000000002@lid";

fn notification(op: &str, payload: &Value) -> Node {
    NodeBuilder::new("notification")
        .attr("type", "mex")
        .attr("from", "s.whatsapp.net")
        .attr("id", "username-update")
        .attr("offline", "1704067200")
        .children([NodeBuilder::new("update")
            .attr("op_name", op)
            .string_content(payload.to_string())
            .build()])
        .build()
}

/// Delivers one notification to a client whose own LID is [`OWN_LID`] and
/// returns every event it dispatched.
async fn deliver(op: &str, payload: &Value) -> Vec<Arc<Event>> {
    let client = create_test_client().await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(OWN_LID.parse().unwrap())))
        .await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let node = notification(op, payload);
    let mut cancelled = false;
    assert!(
        NotificationHandler
            .handle(
                client,
                crate::test_utils::node_to_owned_ref(&node),
                &mut cancelled
            )
            .await
    );
    collector.events()
}

fn assert_raw_twin(events: &[Arc<Event>], op: &str, payload: &Value) {
    let Event::MexNotification(raw) = &**events.last().unwrap() else {
        panic!("the raw twin comes last");
    };
    assert_eq!(raw.op_name, op);
    assert_eq!(&raw.payload, payload);
}

#[tokio::test]
async fn username_set_is_typed_before_its_raw_twin() {
    let op = "UsernameSetNotification";
    let payload = json!({"data": {"xwa2_notify_username_on_change": {
        "lid": OTHER_LID, "username": "synthetic.user"
    }}});
    let events = deliver(op, &payload).await;
    assert_eq!(events.len(), 2);
    let Event::UsernameSet(set) = &*events[0] else {
        panic!("expected a typed set event first");
    };
    assert_eq!(events[0].kind(), EventKind::UsernameSet);
    assert_eq!(set.lid.to_string(), OTHER_LID);
    assert_eq!(set.username, "synthetic.user");
    assert_eq!(set.stanza_id.as_deref(), Some("username-update"));
    assert_eq!(set.offline.as_deref(), Some("1704067200"));
    assert_raw_twin(&events, op, &payload);
}

#[tokio::test]
async fn username_delete_keeps_an_optional_display_name() {
    let op = "UsernameDeleteNotification";
    for (body, display_name) in [
        (
            json!({"lid": OTHER_LID, "display_name": "Synthetic Name"}),
            Some("Synthetic Name"),
        ),
        (json!({"lid": OTHER_LID, "display_name": null}), None),
        (json!({"lid": OTHER_LID}), None),
    ] {
        let payload = json!({"data": {"xwa2_notify_username_delete": body}});
        let events = deliver(op, &payload).await;
        assert_eq!(events.len(), 2);
        let Event::UsernameDelete(delete) = &*events[0] else {
            panic!("expected a typed delete event first");
        };
        assert_eq!(delete.lid.to_string(), OTHER_LID);
        assert_eq!(delete.display_name.as_deref(), display_name);
        assert_raw_twin(&events, op, &payload);
    }
}

#[tokio::test]
async fn own_username_update_carries_the_settings_or_none() {
    let op = "AccountSyncUsernameNotification";
    let payload = json!({"data": {"xwa2_notify_wa_user": {
        "lid_jid": OWN_LID,
        "username_info": {
            "username": "synthetic.self", "state": "ACTIVE",
            "pin": "AB12CD", "context": "REVOKED"
        }
    }}});
    let events = deliver(op, &payload).await;
    assert_eq!(events.len(), 2);
    let Event::OwnUsernameUpdate(update) = &*events[0] else {
        panic!("expected a typed own-username event first");
    };
    assert_eq!(update.lid.to_string(), OWN_LID);
    assert_eq!(
        update.info,
        Some(
            OwnUsernameInfo::builder()
                .username("synthetic.self".to_owned())
                .state("ACTIVE".to_owned())
                .key("AB12CD".to_owned())
                .context("REVOKED".to_owned())
                .build()
        )
    );
    assert_raw_twin(&events, op, &payload);

    // A removed username and key arrive as nulls.
    let payload = json!({"data": {"xwa2_notify_wa_user": {
        "lid_jid": OWN_LID,
        "username_info": {"username": null, "state": null, "pin": null}
    }}});
    let events = deliver(op, &payload).await;
    let Event::OwnUsernameUpdate(update) = &*events[0] else {
        panic!("expected a typed own-username event first");
    };
    assert_eq!(update.info, Some(OwnUsernameInfo::default()));

    // Without username_info, WA Web fetches the settings instead.
    for body in [
        json!({"lid_jid": OWN_LID, "username_info": null}),
        json!({"lid_jid": OWN_LID}),
    ] {
        let payload = json!({"data": {"xwa2_notify_wa_user": body}});
        let events = deliver(op, &payload).await;
        let Event::OwnUsernameUpdate(update) = &*events[0] else {
            panic!("expected a typed own-username event first");
        };
        assert_eq!(update.info, None);
    }
}

#[tokio::test]
async fn invalid_or_foreign_username_notifications_stay_raw() {
    let cases = [
        (
            "AccountSyncUsernameNotification",
            json!({"data": {"xwa2_notify_wa_user": {"lid_jid": OTHER_LID, "username_info": null}}}),
        ),
        (
            "AccountSyncUsernameNotification",
            json!({"data": {"xwa2_notify_wa_user": {"lid_jid": null}}}),
        ),
        (
            "AccountSyncUsernameNotification",
            json!({"data": {"xwa2_notify_wa_user": {"lid_jid": OWN_LID, "username_info": []}}}),
        ),
        // Serde would read this positionally as four null fields.
        (
            "AccountSyncUsernameNotification",
            json!({"data": {"xwa2_notify_wa_user": {"lid_jid": OWN_LID, "username_info": [null, null, null, null]}}}),
        ),
        (
            "AccountSyncUsernameNotification",
            json!({"data": {"xwa2_notify_wa_user": {"lid_jid": OWN_LID, "username_info": "synthetic"}}}),
        ),
        (
            "UsernameSetNotification",
            json!({"data": {"xwa2_notify_username_on_change": {"lid": "100000000000002", "username": "u"}}}),
        ),
        (
            "UsernameSetNotification",
            json!({"data": {"xwa2_notify_username_on_change": {"lid": "100000000000002:3@lid", "username": "u"}}}),
        ),
        // The JID parser reads these device suffixes as device 0.
        (
            "UsernameSetNotification",
            json!({"data": {"xwa2_notify_username_on_change": {"lid": "100000000000002:abc@lid", "username": "u"}}}),
        ),
        (
            "UsernameSetNotification",
            json!({"data": {"xwa2_notify_username_on_change": {"lid": "100000000000002:99999999999@lid", "username": "u"}}}),
        ),
        (
            "UsernameSetNotification",
            json!({"data": {"xwa2_notify_username_on_change": {"lid": "100000000000002:0@lid", "username": "u"}}}),
        ),
        (
            "UsernameDeleteNotification",
            json!({"data": {"xwa2_notify_username_delete": {"lid": "100000000000002:abc@lid"}}}),
        ),
        (
            "AccountSyncUsernameNotification",
            json!({"data": {"xwa2_notify_wa_user": {"lid_jid": "100000000000001:abc@lid", "username_info": null}}}),
        ),
        (
            "UsernameSetNotification",
            json!({"data": {"xwa2_notify_username_on_change": {"lid": "15550000002@s.whatsapp.net", "username": "u"}}}),
        ),
        (
            "UsernameSetNotification",
            json!({"data": {"xwa2_notify_username_on_change": {"lid": OTHER_LID}}}),
        ),
        (
            "UsernameDeleteNotification",
            json!({"data": {"xwa2_notify_username_delete": {}}}),
        ),
        // Only a contact hash, which this client cannot resolve.
        (
            "UsernameUpdateNotification",
            json!({"data": {"xwa2_notify_username_on_update_side_sub": {"hash": "synthetic"}}}),
        ),
    ];
    for (op, payload) in cases {
        let events = deliver(op, &payload).await;
        assert_eq!(events.len(), 1, "{op} {payload}");
        assert_raw_twin(&events, op, &payload);
    }
}
