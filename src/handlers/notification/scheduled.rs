use serde_json::Value;
use wacore::scheduled::ScheduledRevealKey;
use wacore::types::events::{
    CoreEventBus, Event, EventKind, ScheduledMessagePosted, ScheduledMessageRevealed,
};
use wacore_binary::Jid;

pub(super) fn dispatch(bus: &CoreEventBus, operation: &str, payload: &Value) {
    match operation {
        "NotificationScheduledMessageReveal"
            if bus.has_handler_for(EventKind::ScheduledMessageRevealed) =>
        {
            if let Some(revealed) = parse_reveal(payload) {
                bus.dispatch(Event::ScheduledMessageRevealed(Box::new(revealed)));
            }
        }
        "NotificationScheduledMessagePost"
            if bus.has_handler_for(EventKind::ScheduledMessagePosted) =>
        {
            if let Some(posted) = parse_post(payload) {
                bus.dispatch(Event::ScheduledMessagePosted(posted));
            }
        }
        _ => {}
    }
}

fn parse_reveal(payload: &Value) -> Option<ScheduledMessageRevealed> {
    let data = payload
        .get("data")?
        .get("xwa2_notify_scheduled_message_reveal")?;
    let id = nonempty_string(data.get("rkid")?)?;
    let key = ScheduledRevealKey::from_base64(data.get("rk")?.as_str()?)?;
    let chat = match data.get("chat_jid") {
        None | Some(Value::Null) => None,
        Some(value) => Some(nonempty_string(value)?.parse::<Jid>().ok()?),
    };
    Some(
        ScheduledMessageRevealed::builder()
            .reveal_key_id(id.into())
            .reveal_key(key)
            .maybe_chat(chat)
            .maybe_scheduled_at(
                data.get("st")
                    .and_then(Value::as_u64)
                    .filter(|&time| time > 0),
            )
            .build(),
    )
}

fn parse_post(payload: &Value) -> Option<ScheduledMessagePosted> {
    let data = payload
        .get("data")?
        .get("xwa2_notify_scheduled_message_post")?;
    let id = nonempty_string(data.get("rkid")?)?;
    let status = nonempty_string(data.get("status")?)?;
    Some(
        ScheduledMessagePosted::builder()
            .reveal_key_id(id.into())
            .status(status.into())
            .build(),
    )
}

fn nonempty_string(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde_json::json;
    use wacore_binary::JidExt;

    #[tokio::test]
    async fn dispatcher_delivers_scheduled_events_and_raw_twins() {
        use crate::handlers::{notification::NotificationHandler, traits::StanzaHandler};
        use crate::test_utils::{TestEventCollector, create_test_client, node_to_owned_ref};
        use std::sync::Arc;
        use wacore_binary::builder::NodeBuilder;

        let client = create_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let key = [0xfb; 32];

        // Each notification is delivered twice, as a redelivery would be.
        // The SDK cannot tell whether handling of the first copy committed,
        // because the consumer owns the retained envelope and its durable
        // store. So every copy dispatches its typed event and raw twin
        // again, and every copy still answers the transport ack path.
        // Deduplication belongs to the consumer after durable processing.
        // This mirrors Web, where the reveal key record is deleted only
        // after a successful insert and kept when the insert fails.
        for _ in 0..2 {
            for (op, payload) in [
                (
                    "NotificationScheduledMessageReveal",
                    json!({"data": {"xwa2_notify_scheduled_message_reveal": {
                        "chat_jid": "123456789012345@g.us", "rkid": "key-id", "st": 12345, "rk": URL_SAFE_NO_PAD.encode(key),
                    }}}),
                ),
                (
                    "NotificationScheduledMessagePost",
                    json!({"data": {"xwa2_notify_scheduled_message_post": {
                        "rkid": "key-id", "status": "SUCCESS",
                    }}}),
                ),
            ] {
                let node = NodeBuilder::new("notification")
                    .attr("type", "mex")
                    .attr("from", "s.whatsapp.net")
                    .attr("id", op)
                    .children([NodeBuilder::new("update")
                        .attr("op_name", op)
                        .bytes(payload.to_string().into_bytes())
                        .build()])
                    .build();
                let mut cancelled = false;
                assert!(
                    NotificationHandler
                        .handle(client.clone(), node_to_owned_ref(&node), &mut cancelled)
                        .await
                );
                assert!(!cancelled);
            }
        }

        let events = collector.events();
        assert!(
            matches!(&*events[0], Event::ScheduledMessageRevealed(e) if e.reveal_key.as_bytes() == &key)
        );
        assert!(matches!(&*events[1], Event::MexNotification(_)));
        assert!(matches!(&*events[2], Event::ScheduledMessagePosted(e) if e.was_posted()));
        assert!(matches!(&*events[3], Event::MexNotification(_)));
        assert_eq!(events.len(), 8);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.as_ref(), Event::ScheduledMessageRevealed(_)))
                .count(),
            2
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.as_ref(), Event::ScheduledMessagePosted(_)))
                .count(),
            2
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.as_ref(), Event::MexNotification(_)))
                .count(),
            4
        );
    }

    #[test]
    fn parses_scheduled_reveal_and_post_payloads() {
        let key = [0xfb; 32];
        let reveal = json!({"data": {"xwa2_notify_scheduled_message_reveal": {
            "chat_jid": "123456789012345@g.us", "rkid": "key-id", "st": 12345,
            "rk": URL_SAFE_NO_PAD.encode(key)
        }}});
        let event = parse_reveal(&reveal).unwrap();
        assert_eq!(event.reveal_key_id, "key-id");
        assert_eq!(event.reveal_key.as_bytes(), &key);
        assert_eq!(event.scheduled_at, Some(12345));
        assert!(event.chat.unwrap().is_group());

        let post = |status: &str| {
            json!({"data": {"xwa2_notify_scheduled_message_post": {
                "rkid": "key-id", "status": status
            }}})
        };
        assert!(parse_post(&post("SUCCESS")).unwrap().was_posted());
        assert!(!parse_post(&post("UNRECOGNIZED")).unwrap().was_posted());
        assert!(parse_post(&post("")).is_none());
        assert!(
            parse_reveal(&json!({"data": {"xwa2_notify_scheduled_message_reveal": {
                "rkid": "key-id", "rk": "AQ"
            }}}))
            .is_none()
        );
    }
}
