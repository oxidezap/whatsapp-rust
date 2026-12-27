use crate::client::Client;
use crate::lid_pn_cache::LearningSource;
use crate::types::events::{Event, EventKind};
use log::{debug, warn};
use std::sync::Arc;
use wacore::types::events::{
    ContactNumberChanged, ContactSyncRequested, ContactUpdated, PictureUpdate, UserAboutUpdate,
};
use wacore_binary::Jid;
use wacore_binary::NodeContentRef;
use wacore_binary::NodeRef;

/// Handle profile picture change notifications.
///
/// Matches WhatsApp Web's `WAWebHandleProfilePicNotification`.
///
/// Structure:
/// ```xml
/// <notification type="picture" from="user@s.whatsapp.net" t="1234567890" id="...">
///   <set jid="user@s.whatsapp.net" id="pic_id" author="author@s.whatsapp.net"/>
/// </notification>
/// ```
///
/// Or for removal (no child or `<delete>` child):
/// ```xml
/// <notification type="picture" from="user@s.whatsapp.net" t="1234567890" id="...">
///   <delete jid="user@s.whatsapp.net"/>
/// </notification>
/// ```
pub(crate) async fn handle_picture_notification(client: &Arc<Client>, node: &NodeRef<'_>) {
    let from = crate::require_from_jid!(
        node,
        target: "Client/Picture",
        "picture notification"
    );

    let timestamp = notification_timestamp(node, || client.runtime.wall_time_utc());

    // Look for <set>, <delete>, or <request> child to determine the action.
    // WhatsApp Web has two formats:
    // - With `jid` attr: direct update for that JID
    // - With `hash` attr (no `jid`): side contact, resolved via contact hash lookup
    let (jid, author, removed, picture_id) = if let Some(set_node) = node.get_optional_child("set")
    {
        let Some(jid) = resolve_picture_target(client, &from, set_node).await else {
            return;
        };
        let author = set_node.attrs().optional_jid("author");
        let pic_id = set_node
            .attrs()
            .optional_string("id")
            .map(|s| s.to_string());
        (jid, author, false, pic_id)
    } else if let Some(delete_node) = node.get_optional_child("delete") {
        let Some(jid) = resolve_picture_target(client, &from, delete_node).await else {
            return;
        };
        let author = delete_node.attrs().optional_jid("author");
        (jid, author, true, None)
    } else {
        // No <set> or <delete> child. Check if notification has no children at all,
        // which WhatsApp uses as a deletion signal (bare notification).
        let children = node.children().map(|c| c.len()).unwrap_or(0);
        if children == 0 {
            let jid = node
                .attrs()
                .optional_jid("jid")
                .unwrap_or_else(|| from.clone());
            let author = node.attrs().optional_jid("author");
            (jid, author, true, None)
        } else {
            // Unknown child type (e.g., "request", "set_avatar") — log and skip
            let child_tag = node
                .children()
                .and_then(|c| c.first().map(|n| n.tag.as_ref()));
            debug!(
                target: "Client/Picture",
                "Ignoring picture notification with child {:?} from {}", child_tag, from.observe()
            );
            return;
        }
    };

    debug!(
        target: "Client/Picture",
        "Picture {}: jid={}, author={:?}, pic_id={:?}",
        if removed { "removed" } else { "updated" },
        jid.observe(), author, picture_id
    );

    let event = Event::PictureUpdate(
        PictureUpdate::builder()
            .jid(jid)
            .maybe_author(author)
            .timestamp(timestamp)
            .removed(removed)
            .maybe_picture_id(picture_id)
            .build(),
    );
    client.core.event_bus.dispatch(event);
}

/// The chat whose picture changed is the child's `jid`. A child without `jid`
/// names a side contact by hash instead; `from` is only the sender.
/// WA Web (`WAWebHandleProfilePicNotification`) looks that hash up and does
/// nothing when the contact is unknown.
async fn resolve_picture_target(
    client: &Arc<Client>,
    from: &Jid,
    child: &NodeRef<'_>,
) -> Option<Jid> {
    if let Some(jid) = child.attrs().optional_jid("jid") {
        return Some(jid);
    }
    let Some(hash) = child.attrs().optional_string("hash") else {
        return Some(from.clone());
    };
    let Some(parsed) = wacore::crypto::parse_contact_notification_hash(hash.as_ref()) else {
        debug!(
            target: "Client/Picture",
            "Ignoring picture notification with unusable contact hash"
        );
        return None;
    };
    let Some(lid) = client.lid_pn_cache.lid_for_contact_hash(parsed).await else {
        debug!(
            target: "Client/Picture",
            "Ignoring picture notification for an unknown contact hash"
        );
        return None;
    };
    Some(Jid::new(lid.as_ref(), wacore_binary::Server::Lid))
}

/// Handle status/about text change notifications.
///
/// Matches WhatsApp Web's `WAWebHandleAboutNotification`.
///
/// Structure:
/// ```xml
/// <notification type="status" from="user@s.whatsapp.net" t="1234567890" notify="PushName">
///   <set>new status text</set>
/// </notification>
/// ```
pub(crate) fn handle_status_notification(client: &Arc<Client>, node: &NodeRef<'_>) {
    let from = crate::require_from_jid!(
        node,
        target: "Client/Status",
        "status notification"
    );

    let timestamp = notification_timestamp(node, || client.runtime.wall_time_utc());

    if let Some(set_node) = node.get_optional_child("set") {
        let status_text = match set_node.content.as_ref() {
            Some(NodeContentRef::String(s)) => s.to_string(),
            Some(NodeContentRef::Bytes(b)) => String::from_utf8_lossy(b.as_ref()).into_owned(),
            _ => String::new(),
        };

        debug!(
            target: "Client/Status",
            "Status update from {} (length={})", from.observe(), status_text.len()
        );

        let event = Event::UserAboutUpdate(
            UserAboutUpdate::builder()
                .jid(from)
                .status(status_text)
                .timestamp(timestamp)
                .build(),
        );
        client.core.event_bus.dispatch(event);
    } else {
        debug!(
            target: "Client/Status",
            "Status notification from {} without <set> child, ignoring", from.observe()
        );
    }
}

fn parse_optional_timestamp_attr(node: &NodeRef<'_>, key: &str) -> Option<wacore::time::Timestamp> {
    node.attrs()
        .optional_u64(key)
        .and_then(|secs| i64::try_from(secs).ok())
        .and_then(wacore::time::from_secs)
}

pub(crate) fn notification_timestamp(
    node: &NodeRef<'_>,
    now: impl FnOnce() -> wacore::time::Timestamp,
) -> wacore::time::Timestamp {
    parse_optional_timestamp_attr(node, "t").unwrap_or_else(now)
}

/// Learn LID-PN mappings from a contacts modify notification.
///
/// WA Web (`WAWebHandleContactNotification` → `WAWebDBCreateLidPnMappings`):
/// The `<modify>` child carries four attributes:
/// - `old` / `new` — old and new PN (phone number) JIDs
/// - `old_lid` / `new_lid` — old and new LID JIDs (optional)
///
/// When both `old_lid` and `new_lid` are present, WA Web creates two mappings:
/// `{ lid: old_lid, pn: old }` and `{ lid: new_lid, pn: new }`.
pub(crate) async fn learn_contact_modify_mappings(
    client: &Arc<Client>,
    old_pn: &Jid,
    new_pn: &Jid,
    old_lid: Option<&Jid>,
    new_lid: Option<&Jid>,
) {
    // WA Web: createLidPnMappings({mappings:[{lid:oldLid,pn:oldJid},{lid:newLid,pn:newJid}]})
    if let (Some(old_lid), Some(new_lid)) = (old_lid, new_lid) {
        for (lid, pn) in [(old_lid, old_pn), (new_lid, new_pn)] {
            if let Err(e) = client
                .add_lid_pn_mapping(&lid.user, &pn.user, LearningSource::DeviceNotification)
                .await
            {
                warn!(
                    target: "Client/Contacts",
                    "Failed to add LID-PN mapping lid={} pn={}: {e}",
                    lid.observe(), pn.observe()
                );
            }
        }
    } else {
        debug!(
            target: "Client/Contacts",
            "Contacts modify without old_lid/new_lid, skipping LID-PN mapping (old={}, new={})",
            old_pn.observe(), new_pn.observe()
        );
    }
}

/// Handle contact change notifications.
///
/// WA Web: `WAWebHandleContactNotification`
///
/// These stanzas are sent as `<notification type="contacts">` with a single child action:
/// - `<update jid="..."/>` — contact profile changed. Consumers should
///   invalidate cached presence/profile picture (WA Web resets PresenceCollection
///   and refreshes profile pic thumb).
/// - `<modify old="..." new="..." old_lid="..." new_lid="..."/>` — contact
///   changed phone number. Creates LID-PN mappings when LID attrs present.
/// - `<sync after="..."/>` — server requests full contact re-sync.
/// - `<add .../>` or `<remove .../>` — lightweight roster changes (ACK only).
pub(crate) async fn handle_contacts_notification(client: &Arc<Client>, node: &NodeRef<'_>) {
    let timestamp = notification_timestamp(node, || client.runtime.wall_time_utc());

    let Some(child) = node.children().and_then(|children| children.first()) else {
        debug!(
            target: "Client/Contacts",
            "Ignoring contacts notification without child action"
        );
        return;
    };

    match child.tag.as_ref() {
        "update" => {
            let Some(jid) = child.attrs().optional_jid("jid") else {
                // WA Web: when no jid, tries hash-based lookup against local contacts
                // (first 4 chars of contact userhash). If no match, it's a no-op.
                // We don't maintain a userhash index, so just ack and move on.
                debug!(target: "Client/Contacts", "contacts update with hash but no jid, ignoring (hash={:?})",
                    child.attrs().optional_string("hash"));
                return;
            };

            debug!(target: "Client/Contacts", "Contact updated for {}", jid.observe());
            client.core.event_bus.dispatch(Event::ContactUpdated(
                ContactUpdated::builder()
                    .jid(jid)
                    .timestamp(timestamp)
                    .build(),
            ));
        }
        "modify" => {
            // WA Web: old/new are PN JIDs, old_lid/new_lid are optional LID JIDs.
            let mut child_attrs = child.attrs();
            let Some(old_jid) = child_attrs.optional_jid("old") else {
                warn!(target: "Client/Contacts", "contacts modify missing 'old' attribute");
                return;
            };
            let Some(new_jid) = child_attrs.optional_jid("new") else {
                warn!(target: "Client/Contacts", "contacts modify missing 'new' attribute");
                return;
            };
            let old_lid = child_attrs.optional_jid("old_lid");
            let new_lid = child_attrs.optional_jid("new_lid");

            learn_contact_modify_mappings(
                client,
                &old_jid,
                &new_jid,
                old_lid.as_ref(),
                new_lid.as_ref(),
            )
            .await;

            debug!(
                target: "Client/Contacts",
                "Contact number changed: {} -> {} (old_lid={:?}, new_lid={:?})",
                old_jid.observe(), new_jid.observe(), old_lid, new_lid
            );
            client
                .core
                .event_bus
                .dispatch_with(EventKind::ContactNumberChanged, || {
                    Event::ContactNumberChanged(
                        ContactNumberChanged::builder()
                            .old_jid(old_jid)
                            .new_jid(new_jid)
                            .maybe_old_lid(old_lid)
                            .maybe_new_lid(new_lid)
                            .timestamp(timestamp)
                            .build(),
                    )
                });
        }
        "sync" => {
            let after = parse_optional_timestamp_attr(child, "after");

            debug!(
                target: "Client/Contacts",
                "Contact sync requested after {:?}",
                after
            );
            client.core.event_bus.dispatch(Event::ContactSyncRequested(
                ContactSyncRequested::builder()
                    .maybe_after(after)
                    .timestamp(timestamp)
                    .build(),
            ));
        }
        "add" | "remove" => {
            debug!(
                target: "Client/Contacts",
                "Contact {} notification handled without extra work",
                child.tag
            );
        }
        other => {
            debug!(
                target: "Client/Contacts",
                "Ignoring unknown contacts notification child {:?}",
                other
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{TestEventCollector, create_test_client};
    use wacore::time::Timestamp;
    use wacore_binary::builder::NodeBuilder;

    #[tokio::test]
    async fn contacts_sync_rejects_out_of_range_after_timestamps() {
        let client = create_test_client().await;
        let max_valid_secs = (Timestamp::MAX_MILLIS / 1000) as u64;
        let min_wrapping_u64 = (Timestamp::MIN_MILLIS / 1000) as u64;

        for raw in [
            u64::MAX.to_string(),
            min_wrapping_u64.to_string(),
            (i64::MAX as u64 + 1).to_string(),
            (max_valid_secs + 1).to_string(),
            "-1".to_string(),
            "not-a-timestamp".to_string(),
        ] {
            let collector = Arc::new(TestEventCollector::default());
            let sub = client.subscribe_handler(collector.clone());

            let node = NodeBuilder::new("notification")
                .attr("type", "contacts")
                .attr("from", "s.whatsapp.net")
                .attr("id", "contacts-sync-oob")
                .children([NodeBuilder::new("sync").attr("after", raw.as_str()).build()])
                .build();

            handle_contacts_notification(&client, &node.as_node_ref()).await;
            drop(sub);

            let events = collector.events();
            assert_eq!(events.len(), 1, "raw={raw}");
            match &*events[0] {
                Event::ContactSyncRequested(ContactSyncRequested { after, .. }) => {
                    assert_eq!(
                        *after, None,
                        "out-of-range after={raw} must not wrap into a valid timestamp"
                    );
                }
                other => panic!("unexpected event for raw={raw}: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn contacts_sync_preserves_valid_after_timestamps() {
        let client = create_test_client().await;
        let max_valid_secs = Timestamp::MAX_MILLIS / 1000;
        let max_valid_str = max_valid_secs.to_string();

        for (raw, expected) in [
            (Some("0"), Some(Timestamp::UNIX_EPOCH)),
            (Some("1773519041"), wacore::time::from_secs(1_773_519_041)),
            (
                Some(max_valid_str.as_str()),
                wacore::time::from_secs(max_valid_secs),
            ),
            (None, None),
        ] {
            let collector = Arc::new(TestEventCollector::default());
            let sub = client.subscribe_handler(collector.clone());

            let sync_child = match raw {
                Some(v) => NodeBuilder::new("sync").attr("after", v).build(),
                None => NodeBuilder::new("sync").build(),
            };
            let node = NodeBuilder::new("notification")
                .attr("type", "contacts")
                .attr("from", "s.whatsapp.net")
                .attr("id", "contacts-sync-valid")
                .children([sync_child])
                .build();

            handle_contacts_notification(&client, &node.as_node_ref()).await;
            drop(sub);

            let events = collector.events();
            assert_eq!(events.len(), 1, "raw={raw:?}");
            match &*events[0] {
                Event::ContactSyncRequested(ContactSyncRequested { after, .. }) => {
                    assert_eq!(*after, expected, "raw={raw:?}");
                }
                other => panic!("unexpected event for raw={raw:?}: {other:?}"),
            }
        }
    }

    fn picture_updates(events: &[Arc<Event>]) -> Vec<PictureUpdate> {
        events
            .iter()
            .filter_map(|event| match event.as_ref() {
                Event::PictureUpdate(update) => Some(update.clone()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn hash_only_picture_notification_uses_the_resolved_contact() {
        let client = create_test_client().await;
        client
            .add_lid_pn_mapping("111111111111111", "100000000000001", LearningSource::Usync)
            .await
            .unwrap();
        let events = Arc::new(TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();

        let node = NodeBuilder::new("notification")
            .attr("type", "picture")
            .attr("from", "222222222222222@lid")
            .attr("t", "1700000000")
            .attr("id", "PIC1")
            .children([NodeBuilder::new("set").attr("hash", "s7oK").build()])
            .build();
        handle_picture_notification(&client, &node.as_node_ref()).await;

        let updates = picture_updates(&events.events());
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].jid.user.as_str(), "111111111111111");
        assert!(updates[0].jid.is_lid());
        assert!(!updates[0].removed);
    }

    #[tokio::test]
    async fn unknown_picture_hash_does_not_attribute_the_sender() {
        let client = create_test_client().await;
        let events = Arc::new(TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();

        let node = NodeBuilder::new("notification")
            .attr("type", "picture")
            .attr("from", "222222222222222@lid")
            .attr("t", "1700000000")
            .attr("id", "PIC2")
            .children([NodeBuilder::new("delete").attr("hash", "s7oK").build()])
            .build();
        handle_picture_notification(&client, &node.as_node_ref()).await;

        assert!(picture_updates(&events.events()).is_empty());
    }

    #[tokio::test]
    async fn picture_notification_with_jid_keeps_that_chat() {
        let client = create_test_client().await;
        let events = Arc::new(TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();

        let node = NodeBuilder::new("notification")
            .attr("type", "picture")
            .attr("from", "222222222222222@lid")
            .attr("t", "1700000000")
            .attr("id", "PIC3")
            .children([NodeBuilder::new("set")
                .attr("jid", "333333333333333@lid")
                .attr("id", "9")
                .build()])
            .build();
        handle_picture_notification(&client, &node.as_node_ref()).await;

        let updates = picture_updates(&events.events());
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].jid.user.as_str(), "333333333333333");
        assert_eq!(updates[0].picture_id.as_deref(), Some("9"));
    }
}
