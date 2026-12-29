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

mod picture_target;
use picture_target::resolve_contact_target;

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
pub(super) fn handle_picture<'a>(
    client: &'a Arc<Client>,
    node: &NodeRef<'_>,
    scope: crate::client::NotificationScope<'a>,
) -> futures::future::Either<std::future::Ready<bool>, wacore::runtime::BoxFuture<'a, bool>> {
    use futures::future::Either::{Left, Right};
    use std::future::ready;
    let Some(from) = node.attrs().optional_jid("from") else {
        warn!(target: "Client/Picture", "Picture notification missing required 'from' attribute");
        return Left(ready(true));
    };

    let timestamp = notification_timestamp(node, || client.runtime.wall_time_utc());

    let child = node
        .get_optional_child("set")
        .map(|child| (child, false))
        .or_else(|| node.get_optional_child("delete").map(|child| (child, true)));
    let (target, author, removed, picture_id) = if let Some((child, removed)) = child {
        let target = resolve_contact_target(client, scope, Some(&from), child);
        let mut attrs = child.attrs();
        let picture_id = if removed {
            None
        } else {
            attrs.optional_string("id").map(|id| id.into_owned())
        };
        (target, attrs.optional_jid("author"), removed, picture_id)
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
            (Left(ready(Ok(Some(jid)))), author, true, None)
        } else {
            // Unknown child type (e.g., "request", "set_avatar") — log and skip
            let child_tag = node
                .children()
                .and_then(|c| c.first().map(|n| n.tag.as_ref()));
            debug!(
                target: "Client/Picture",
                "Ignoring picture notification with child {:?} from {}", child_tag, from.observe()
            );
            return Left(ready(true));
        }
    };

    let publish = move |result: Result<Option<Jid>, ()>| {
        let jid = match result {
            Ok(Some(jid)) => jid,
            Ok(None) => return true,
            Err(()) => return false,
        };
        debug!(
            target: "Client/Picture",
            "Picture {}: jid={}, author={:?}, pic_id={:?}",
            if removed { "removed" } else { "updated" },
            jid.observe(), author, picture_id
        );

        if !scope.is_current(client) {
            return false;
        }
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
        true
    };
    // Only hash resolution suspends. Explicit and bare JIDs need no boxed handler.
    match target {
        Left(result) => Left(ready(publish(result.into_inner()))),
        Right(lookup) => Right(Box::pin(async move { publish(lookup.await) })),
    }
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
pub(super) async fn handle_contacts_notification(
    client: &Arc<Client>,
    node: &NodeRef<'_>,
    scope: crate::client::NotificationScope<'_>,
) -> bool {
    let timestamp = notification_timestamp(node, || client.runtime.wall_time_utc());

    let Some(child) = node.children().and_then(|children| children.first()) else {
        debug!(
            target: "Client/Contacts",
            "Ignoring contacts notification without child action"
        );
        return true;
    };

    match child.tag.as_ref() {
        "update" => {
            let jid = match resolve_contact_target(client, scope, None, child).await {
                Ok(Some(jid)) if scope.is_current(client) => jid,
                Ok(None) => return true,
                Ok(Some(_)) | Err(()) => return false,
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
                return true;
            };
            let Some(new_jid) = child_attrs.optional_jid("new") else {
                warn!(target: "Client/Contacts", "contacts modify missing 'new' attribute");
                return true;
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
    true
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

            assert!(dispatch_profile(&client, &node).await);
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

            assert!(dispatch_profile(&client, &node).await);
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

    mod contact_hash_tests;

    fn contact_updates(events: &[Arc<Event>]) -> Vec<ContactUpdated> {
        events
            .iter()
            .filter_map(|event| match event.as_ref() {
                Event::ContactUpdated(update) => Some(update.clone()),
                _ => None,
            })
            .collect()
    }

    async fn contacts_update(client: &Arc<Client>, child: wacore_binary::Node) {
        let node = NodeBuilder::new("notification")
            .attr("type", "contacts")
            .attr("from", "s.whatsapp.net")
            .attr("t", "1700000000")
            .attr("id", "contacts-update")
            .children([child])
            .build();
        assert!(dispatch_profile(client, &node).await);
    }

    #[tokio::test]
    async fn hash_only_contacts_update_uses_the_resolved_contact() {
        let client = create_test_client().await;
        client
            .add_lid_pn_mapping("111111111111111", "100000000000001", LearningSource::Usync)
            .await
            .unwrap();
        let collector = Arc::new(TestEventCollector::default());
        let sub = client.subscribe_handler(collector.clone());

        contacts_update(
            &client,
            NodeBuilder::new("update").attr("hash", "s7oK").build(),
        )
        .await;
        drop(sub);

        let updates = contact_updates(&collector.events());
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].jid.user.as_str(), "111111111111111");
        assert!(updates[0].jid.is_lid());
    }

    #[tokio::test]
    async fn unknown_contacts_update_hash_emits_nothing() {
        let client = create_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        let sub = client.subscribe_handler(collector.clone());

        contacts_update(
            &client,
            NodeBuilder::new("update").attr("hash", "s7oK").build(),
        )
        .await;
        contacts_update(&client, NodeBuilder::new("update").build()).await;
        drop(sub);

        assert!(contact_updates(&collector.events()).is_empty());
    }

    #[tokio::test]
    async fn contacts_update_with_jid_keeps_that_contact() {
        let client = create_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        let sub = client.subscribe_handler(collector.clone());

        contacts_update(
            &client,
            NodeBuilder::new("update")
                .attr("jid", "333333333333333@lid")
                .build(),
        )
        .await;
        drop(sub);

        let updates = contact_updates(&collector.events());
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].jid.user.as_str(), "333333333333333");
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

    async fn dispatch_profile(client: &Arc<Client>, node: &wacore_binary::Node) -> bool {
        super::super::NotificationHandler::handle_scoped(
            client,
            crate::test_utils::node_to_owned_ref(node),
            &client.connection_shutdown_signal(),
            client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire),
        )
        .await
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
        assert!(dispatch_profile(&client, &node).await);

        let updates = picture_updates(&events.events());
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].jid.user.as_str(), "111111111111111");
        assert!(updates[0].jid.is_lid());
        assert!(!updates[0].removed);
    }

    #[tokio::test]
    async fn picture_hash_resolves_durable_aliases_without_a_resident_index() {
        use crate::cache_config::{CacheConfig, CacheEntryConfig};
        use crate::store::release::tests::ProbeBackend;
        use crate::test_utils::create_iq_test_client_with_runtime_and_config;
        use base64::Engine as _;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::LidPnMappingEntry;

        let (mut probe, _) = ProbeBackend::new();
        let (entered, reading) = async_channel::bounded(1);
        let (resume, gate) = async_channel::bounded(1);
        let gate_enabled = Arc::new(AtomicBool::new(false));
        probe.gate_method = "get_all_lid_mappings";
        probe.gate_once = true;
        probe.gate_enabled = Some(Arc::clone(&gate_enabled));
        probe.entered = Some(entered);
        probe.gate = Some(gate);
        let (client, _transport) = create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            CacheConfig::default().with_lid_pn_cache(CacheEntryConfig::new(None, 0)),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        let lid = "111111111111111";
        let phone = "12025550111";
        client
            .persistence_manager
            .backend()
            .put_lid_mappings(&[("111111111111110", 1), (lid, 2)].map(|(lid, at)| {
                LidPnMappingEntry {
                    lid: lid.into(),
                    phone_number: phone.into(),
                    created_at: at,
                    updated_at: at,
                    learning_source: "usync".into(),
                }
            }))
            .await
            .unwrap();
        let events = Arc::new(TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();

        for (attempt, user) in [lid, phone, lid, phone].into_iter().enumerate() {
            let hash = wacore::crypto::contact_notification_hash(user);
            assert!(
                client
                    .lid_pn_cache
                    .lid_for_contact_hash(hash)
                    .await
                    .is_none()
            );
            let node = NodeBuilder::new("notification")
                .attr("type", "picture")
                .attr("from", "222222222222222@lid")
                .attr("t", "1700000000")
                .attr("id", "PIC-COLD")
                .children([NodeBuilder::new("delete")
                    .attr(
                        "hash",
                        base64::engine::general_purpose::STANDARD.encode(hash),
                    )
                    .build()])
                .build();
            if attempt == 0 {
                gate_enabled.store(true, Ordering::Release);
                let notification = dispatch_profile(&client, &node);
                let concurrent_write = async {
                    tokio::time::timeout(std::time::Duration::from_secs(5), reading.recv())
                        .await
                        .unwrap()
                        .unwrap();
                    client
                        .lid_pn_cache
                        .add(&crate::lid_pn_cache::LidPnEntry::new(
                            "222222222222220",
                            "12025550112",
                            LearningSource::Usync,
                        ))
                        .await;
                    resume.send(()).await.unwrap();
                };
                let (ack, ()) = tokio::join!(notification, concurrent_write);
                assert!(ack);
            } else {
                assert!(dispatch_profile(&client, &node).await);
            }
        }

        let updates = picture_updates(&events.events());
        assert_eq!(updates.len(), 4);
        assert!(
            updates
                .iter()
                .all(|update| update.jid == Jid::lid(lid) && update.removed)
        );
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
        assert!(dispatch_profile(&client, &node).await);

        assert!(picture_updates(&events.events()).is_empty());
    }

    #[tokio::test]
    async fn picture_hash_replay_reads_storage_while_startup_is_parked() {
        use crate::store::release::tests::ProbeBackend;
        use base64::Engine as _;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::LidPnMappingEntry;

        let (mut probe, _) = ProbeBackend::new();
        let backend = Arc::clone(&probe.backend);
        let (entered, startup_parked) = async_channel::bounded(1);
        let (resume_startup, gate) = async_channel::bounded(1);
        probe.gate_method = "get_all_lid_mappings";
        probe.gate_once = true;
        probe.entered = Some(entered);
        probe.gate = Some(gate);
        let failed = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("get_all_lid_mappings", Arc::clone(&failed)));
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: "111111111111111".into(),
                phone_number: "12025550111".into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), startup_parked.recv())
            .await
            .unwrap()
            .unwrap();
        let events = Arc::new(TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();
        let node = NodeBuilder::new("notification")
            .attr("type", "picture")
            .attr("from", "222222222222222@lid")
            .attr("t", "1700000000")
            .attr("id", "PIC-REPLAY")
            .children([NodeBuilder::new("delete")
                .attr(
                    "hash",
                    base64::engine::general_purpose::STANDARD
                        .encode(wacore::crypto::contact_notification_hash("111111111111111")),
                )
                .build()])
            .build();

        assert!(!dispatch_profile(&client, &node).await);
        assert!(picture_updates(&events.events()).is_empty());
        failed.store(false, Ordering::Release);
        assert!(dispatch_profile(&client, &node).await);

        let updates = picture_updates(&events.events());
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].jid, Jid::lid("111111111111111"));
        resume_startup.send(()).await.unwrap();
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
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
        assert!(dispatch_profile(&client, &node).await);

        let updates = picture_updates(&events.events());
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].jid.user.as_str(), "333333333333333");
        assert_eq!(updates[0].picture_id.as_deref(), Some("9"));
    }

    #[tokio::test]
    async fn retired_picture_scope_cannot_dispatch_an_update() {
        let client = create_test_client().await;
        let events = Arc::new(TestEventCollector::default());
        client.subscribe_handler(events.clone()).detach();
        let shutdown = client.connection_shutdown_signal();
        let stale = crate::client::NotificationScope::new(
            client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire)
                .wrapping_add(1),
            &shutdown,
        );
        let node = NodeBuilder::new("notification")
            .attr("type", "picture")
            .attr("from", "222222222222222@lid")
            .attr("t", "1700000000")
            .attr("id", "PIC-RETIRED")
            .children([NodeBuilder::new("set")
                .attr("jid", "333333333333333@lid")
                .build()])
            .build();

        assert!(!handle_picture(&client, &node.as_node_ref(), stale).await);
        assert!(picture_updates(&events.events()).is_empty());
    }
}
