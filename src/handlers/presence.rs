//! Handler for incoming `<presence>` stanzas.

use crate::client::Client;
use log::debug;
use wacore::types::events::{Event, PresenceUpdate};
use wacore::types::presence::PresenceStatus;
use wacore_binary::NodeRef;

#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.recv.presence", level = "debug", skip_all)
)]
pub(crate) fn handle_presence(client: &Client, nr: &NodeRef<'_>) {
    let from_jid = match nr.get_attr("from").and_then(|v| v.to_jid()) {
        Some(jid) => jid,
        None => {
            debug!(target: "PresenceHandler", "Presence stanza missing or invalid 'from' attribute");
            return;
        }
    };

    let unavailable = nr
        .get_attr("type")
        .is_some_and(|v| v.as_str() == "unavailable");

    // Parse last_seen from 'last' attribute if present
    let last_seen = nr
        .get_attr("last")
        .map(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .and_then(wacore::time::from_secs);

    debug!(
        target: "PresenceHandler",
        "Received presence from {}: unavailable={}",
        from_jid.observe(), unavailable
    );

    client.core.event_bus.dispatch(Event::Presence(
        PresenceUpdate::builder()
            .from(from_jid)
            .status(if unavailable {
                PresenceStatus::Unavailable
            } else {
                PresenceStatus::Available
            })
            .maybe_last_seen(last_seen)
            .build(),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore::types::events::{ChannelEventHandler, EventInterest, EventKind};
    use wacore_binary::builder::NodeBuilder;

    #[tokio::test]
    async fn availability_event_retains_identity_and_last_seen() {
        let client = crate::test_utils::create_test_client().await;
        let (handler, events) = ChannelEventHandler::with_capacity(4);
        let _subscription = client.subscribe(EventInterest::of(&[EventKind::Presence]), handler);
        let from = "12025550100@s.whatsapp.net";
        for (wire_type, status) in [
            (None, PresenceStatus::Available),
            (Some("available"), PresenceStatus::Available),
            (Some("unavailable"), PresenceStatus::Unavailable),
            (Some("future-value"), PresenceStatus::Available),
        ] {
            let mut node = NodeBuilder::new("presence")
                .attr("from", from)
                .attr("last", "1700000000");
            if let Some(value) = wire_type {
                node = node.attr("type", value);
            }
            client
                .process_node(crate::test_utils::node_to_owned_ref(&node.build()))
                .await;
            let event = events.recv().await.unwrap();
            let Event::Presence(update) = &*event else {
                panic!("presence event")
            };
            assert_eq!(update.from.to_string(), from);
            assert_eq!(update.status, status);
            assert_eq!(update.last_seen.unwrap().as_secs(), 1700000000);
        }
    }
}
