//! Client integration and unit tests.

use super::*;
use crate::lid_pn_cache::LearningSource;
use crate::test_utils::MockHttpClient;
use futures::channel::oneshot;
use wacore_binary::SERVER_JID;

#[cfg(all(
    feature = "instance-clock",
    feature = "tokio-runtime",
    not(target_arch = "wasm32")
))]
mod instance_clocks;
mod online_device_sync;
mod owned_waiters;

#[tokio::test]
async fn replacing_status_privacy_releases_the_assembled_copy() {
    let backend = crate::test_utils::create_test_backend().await;
    let persistence_manager = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager"),
    );
    let first = {
        let mut proto = wa::sync_action_value::StatusPrivacyAction::default();
        proto.mode = Some(waproto::protobuf::EnumValue::Unknown(99));
        proto.user_jid = vec!["120363000000000042@lid".into()];
        proto
    };
    persistence_manager
        .persist_status_privacy(&first)
        .await
        .unwrap();
    let held = persistence_manager
        .get_device_snapshot()
        .status_privacy
        .clone()
        .expect("seeded audience");
    let old_allocation = Arc::downgrade(&held);

    let (_client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(persistence_manager.clone())
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    let second = {
        let mut proto = wa::sync_action_value::StatusPrivacyAction::default();
        proto.mode = Some(waproto::protobuf::EnumValue::Unknown(100));
        proto
    };
    persistence_manager
        .persist_status_privacy(&second)
        .await
        .unwrap();
    drop(held);
    assert!(old_allocation.upgrade().is_none());
}

#[tokio::test]
async fn test_ack_behavior_for_incoming_stanzas() {
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // --- Assertions ---

    // Verify that we still ack other critical stanzas (regression check).
    use wacore_binary::{Attrs, Node, NodeContent};

    let mut receipt_attrs = Attrs::new();
    receipt_attrs.insert("from".to_string(), "@s.whatsapp.net".to_string());
    receipt_attrs.insert("id".to_string(), "RCPT-1".to_string());
    let receipt_node = Node::new(
        "receipt",
        receipt_attrs,
        Some(NodeContent::String("test".into())),
    );

    let mut notification_attrs = Attrs::new();
    notification_attrs.insert("from".to_string(), "@s.whatsapp.net".to_string());
    notification_attrs.insert("id".to_string(), "NOTIF-1".to_string());
    let notification_node = Node::new(
        "notification",
        notification_attrs,
        Some(NodeContent::String("test".into())),
    );

    assert!(
        client.should_ack(&receipt_node.as_node_ref()),
        "should_ack must still return TRUE for <receipt> stanzas."
    );
    assert!(
        client.should_ack(&notification_node.as_node_ref()),
        "should_ack must still return TRUE for <notification> stanzas."
    );

    // Regular <message> stanzas (DM / group) are acked via the delivery
    // <receipt>, not a bare <ack class="message">. WA Web only emits
    // <ack class="message"> for newsletter deliveries.
    let mut dm_attrs = Attrs::new();
    dm_attrs.insert(
        "from".to_string(),
        "5511999999999@s.whatsapp.net".to_string(),
    );
    dm_attrs.insert("id".to_string(), "MSG-DM-1".to_string());
    let dm_message = Node::new("message", dm_attrs, None);
    assert!(
        !client.should_ack(&dm_message.as_node_ref()),
        "should_ack must return FALSE for regular DM <message> (delivery receipt covers it)."
    );

    let mut group_attrs = Attrs::new();
    group_attrs.insert("from".to_string(), "120363098765432100@g.us".to_string());
    group_attrs.insert("id".to_string(), "MSG-GROUP-1".to_string());
    let group_message = Node::new("message", group_attrs, None);
    assert!(
        !client.should_ack(&group_message.as_node_ref()),
        "should_ack must return FALSE for group <message>."
    );

    let mut newsletter_attrs = Attrs::new();
    newsletter_attrs.insert(
        "from".to_string(),
        "120363298765432100@newsletter".to_string(),
    );
    newsletter_attrs.insert("id".to_string(), "MSG-NL-1".to_string());
    let newsletter_message = Node::new("message", newsletter_attrs, None);
    assert!(
        client.should_ack(&newsletter_message.as_node_ref()),
        "should_ack must return TRUE for newsletter <message>."
    );

    // status@broadcast gets the transport <ack> as a fallback so that
    // drop paths in process_group_enc_batch (expired status, missing
    // sender key, decrypt error) don't leave the server retransmitting.
    // The success path also emits <receipt class="status">; the
    // duplicate is tolerated.
    let mut status_attrs = Attrs::new();
    status_attrs.insert("from".to_string(), "status@broadcast".to_string());
    status_attrs.insert("id".to_string(), "MSG-STATUS-1".to_string());
    let status_message = Node::new("message", status_attrs, None);
    assert!(
        client.should_ack(&status_message.as_node_ref()),
        "should_ack must return TRUE for status@broadcast <message> (fallback for drop paths)."
    );

    // A status update delivered as a top-level <status> stanza is owed the same
    // transport ack; the server recycles the stream until it arrives.
    let mut status_stanza_attrs = Attrs::new();
    status_stanza_attrs.insert("from".to_string(), "status@broadcast".to_string());
    status_stanza_attrs.insert("id".to_string(), "STATUS-STANZA-1".to_string());
    status_stanza_attrs.insert("participant".to_string(), "200725430796339@lid".to_string());
    status_stanza_attrs.insert("type".to_string(), "media".to_string());
    let status_stanza = Node::new("status", status_stanza_attrs, None);
    assert!(
        client.should_ack(&status_stanza.as_node_ref()),
        "should_ack must return TRUE for a top-level <status> stanza."
    );

    info!(
        "✅ test_ack_behavior_for_incoming_stanzas passed: Client correctly differentiates which stanzas to acknowledge."
    );
}

#[tokio::test]
async fn test_ack_waiter_resolves() {
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // 1. Insert a waiter for a specific ID
    let test_id = "ack-test-123".to_string();
    let (tx, rx) = oneshot::channel();
    client
        .response_waiters_guard()
        .insert(test_id.clone(), ResponseWaiter::Iq(tx));
    assert!(
        client.response_waiters_guard().contains_key(&test_id),
        "Waiter should be inserted before handling ack"
    );

    // 2. Create a mock <ack/> node with the test ID
    let ack_node = NodeBuilder::new("ack")
        .attr("id", test_id.clone())
        .attr("from", SERVER_JID)
        .build();

    // 3. Handle the ack
    let handled = client.handle_ack_response_arc(&Arc::new(to_owned_node(&ack_node)));
    assert!(
        handled,
        "handle_ack_response should return true when waiter exists"
    );

    // 4. Await the receiver with a timeout
    match tokio::time::timeout(Duration::from_secs(1), rx).await {
        Ok(Ok(response_node)) => {
            assert!(
                response_node
                    .get()
                    .get_attr("id")
                    .is_some_and(|v| v.as_str() == test_id.as_str()),
                "Response node should have correct ID"
            );
        }
        Ok(Err(_)) => panic!("Receiver was dropped without being sent a value"),
        Err(_) => panic!("Test timed out waiting for ack response"),
    }

    // 5. Verify the waiter was removed
    assert!(
        !client.response_waiters_guard().contains_key(&test_id),
        "Waiter should be removed after handling"
    );

    info!("✅ test_ack_waiter_resolves passed: ACK response correctly resolves pending waiters");
}

#[tokio::test]
async fn test_ack_without_matching_waiter() {
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Create an ack without any matching waiter
    let ack_node = NodeBuilder::new("ack")
        .attr("id", "non-existent-id")
        .attr("from", SERVER_JID)
        .build();

    // Should return false since there's no waiter
    let handled = client.handle_ack_response_arc(&Arc::new(to_owned_node(&ack_node)));
    assert!(
        !handled,
        "handle_ack_response should return false when no waiter exists"
    );

    info!(
        "✅ test_ack_without_matching_waiter passed: ACK without matching waiter handled gracefully"
    );
}

/// Round-trip a built `Node` into the shape the receive path holds: node bytes,
/// as `unpack` hands them over once the format byte is off.
fn to_owned_node(node: &Node) -> OwnedNodeRef {
    let marshaled = wacore_binary::marshal::marshal_ref(&node.as_node_ref()).expect("valid node");
    let node_bytes = wacore_binary::util::unpack(&marshaled).expect("packed payload");
    OwnedNodeRef::new(node_bytes.into_owned()).expect("valid node")
}

fn owned_ack_node(id: &str) -> OwnedNodeRef {
    to_owned_node(
        &NodeBuilder::new("ack")
            .attr("id", id)
            .attr("from", SERVER_JID)
            .build(),
    )
}

/// The Arc entry point must hand the waiter the SAME allocation it was given
/// (no re-encode + re-parse round trip).
#[tokio::test]
async fn ack_arc_delivery_shares_allocation() {
    let client = crate::test_utils::create_test_client().await;

    let test_id = "ack-arc-456";
    let (tx, rx) = oneshot::channel();
    client
        .response_waiters_guard()
        .insert(test_id.to_string(), ResponseWaiter::Iq(tx));

    let node = Arc::new(owned_ack_node(test_id));
    assert!(client.handle_ack_response_arc(&node));

    let received = tokio::time::timeout(Duration::from_secs(1), rx)
        .await
        .expect("waiter should resolve")
        .expect("sender must not drop");
    assert!(
        Arc::ptr_eq(&received, &node),
        "waiter must receive the original allocation, not a re-encoded copy"
    );

    // No waiter: must report unhandled without consuming anything.
    assert!(!client.handle_ack_response_arc(&Arc::new(owned_ack_node("ack-arc-none"))));
}

/// The owned entry point (read-loop fast path) resolves the waiter from the
/// node it already owns.
#[tokio::test]
async fn ack_owned_delivery_resolves_waiter() {
    let client = crate::test_utils::create_test_client().await;

    let test_id = "ack-owned-789";
    let (tx, rx) = oneshot::channel();
    client
        .response_waiters_guard()
        .insert(test_id.to_string(), ResponseWaiter::Iq(tx));

    assert!(client.handle_ack_response_owned(owned_ack_node(test_id)));
    let received = tokio::time::timeout(Duration::from_secs(1), rx)
        .await
        .expect("waiter should resolve")
        .expect("sender must not drop");
    assert!(
        received
            .get()
            .get_attr("id")
            .is_some_and(|v| v.as_str() == test_id),
        "delivered node must carry the ack id"
    );

    assert!(!client.handle_ack_response_owned(owned_ack_node("ack-owned-none")));
}

/// Every server `<ack>` with an id dispatches an observe-only
/// `Event::ServerAck` carrying the ack's class/from/t, independent of
/// waiter state; a nack carries its error code. Lets consumers measure
/// send → server-accept latency and see nack codes programmatically
/// instead of scraping warn! logs.
#[tokio::test]
async fn test_ack_dispatches_server_ack_event() {
    use wacore::types::events::{Event, EventHandler};

    let client = crate::test_utils::create_test_client().await;
    let collector = Arc::new(crate::test_utils::TestEventCollector::default());
    client
        .subscribe_handler(collector.clone() as Arc<dyn EventHandler>)
        .detach();

    // Plain message ack (no waiter registered): event fires with the ack's
    // class, from and server timestamp; error is None.
    let ack_node = NodeBuilder::new("ack")
        .attr("id", "ack-evt-1")
        .attr("class", "message")
        .attr("from", "123456789@s.whatsapp.net")
        .attr("t", "1720000000")
        .build();
    client.handle_ack_response_arc(&Arc::new(to_owned_node(&ack_node)));
    assert!(
        collector.events().iter().any(|e| matches!(
            e.as_ref(),
            Event::ServerAck(ack)
                if ack.id == "ack-evt-1"
                    && ack.class.as_deref() == Some("message")
                    && ack.from.as_ref().is_some_and(|j| j.to_string() == "123456789@s.whatsapp.net")
                    && ack.timestamp.is_some_and(|t| t.as_secs() == 1_720_000_000)
                    && ack.error.is_none()
        )),
        "server <ack> should dispatch Event::ServerAck with class/from/t"
    );

    // Nack: the error code rides along; absent class/t stay None.
    let nack_node = NodeBuilder::new("ack")
        .attr("id", "ack-evt-2")
        .attr("error", "479")
        .attr("from", SERVER_JID)
        .build();
    client.handle_ack_response_arc(&Arc::new(to_owned_node(&nack_node)));
    assert!(
        collector.events().iter().any(|e| matches!(
            e.as_ref(),
            Event::ServerAck(ack)
                if ack.id == "ack-evt-2"
                    && ack.class.is_none()
                    && ack.timestamp.is_none()
                    && ack.error.as_deref() == Some("479")
        )),
        "server nack should dispatch Event::ServerAck carrying the error code"
    );

    // An ack without an id (e.g. non-message acks) dispatches nothing.
    let anon_ack = NodeBuilder::new("ack").attr("from", SERVER_JID).build();
    client.handle_ack_response_arc(&Arc::new(to_owned_node(&anon_ack)));
    assert_eq!(
        collector
            .events()
            .iter()
            .filter(|e| matches!(e.as_ref(), Event::ServerAck(_)))
            .count(),
        2,
        "an <ack> without an id must not dispatch Event::ServerAck"
    );

    // The headline guarantee: with a waiter registered for the same id, the
    // event STILL fires and the waiter STILL resolves — dispatch and waiter
    // resolution are independent.
    let (tx, rx) = oneshot::channel();
    client
        .response_waiters_guard()
        .insert("ack-evt-3".to_string(), ResponseWaiter::Iq(tx));
    let waited_ack = NodeBuilder::new("ack")
        .attr("id", "ack-evt-3")
        .attr("class", "message")
        .attr("from", SERVER_JID)
        .build();
    let handled = client.handle_ack_response_arc(&Arc::new(to_owned_node(&waited_ack)));
    assert!(handled, "waiter for the id should have been resolved");
    let resolved = tokio::time::timeout(Duration::from_secs(1), rx)
        .await
        .expect("timed out waiting for ack waiter")
        .expect("waiter sender was dropped");
    assert!(
        resolved
            .get()
            .get_attr("id")
            .is_some_and(|v| v.as_str() == "ack-evt-3"),
        "waiter should receive the ack node"
    );
    assert!(
        collector.events().iter().any(|e| matches!(
            e.as_ref(),
            Event::ServerAck(ack) if ack.id == "ack-evt-3"
        )),
        "Event::ServerAck should fire even when a waiter consumes the ack"
    );
}

/// `from` arrives as a JID token, so reading it must take the JID the decoder
/// already built rather than rendering and re-parsing it. Two things ride on
/// that: the render is pure churn on every acked message, and it silently drops
/// the interop `integrator`, which the wire does carry.
#[tokio::test]
async fn server_ack_from_preserves_the_wire_jid() {
    use wacore::types::events::{Event, EventHandler};

    let client = crate::test_utils::create_test_client().await;
    let collector = Arc::new(crate::test_utils::TestEventCollector::default());
    client
        .subscribe_handler(collector.clone() as Arc<dyn EventHandler>)
        .detach();

    // An addressed device JID: same value the render-and-reparse produced.
    let device: Jid = "551199990001:3@s.whatsapp.net".parse().expect("device jid");
    let ack = NodeBuilder::new("ack")
        .attr("id", "ack-from-ad")
        .attr("class", "message")
        .attr("from", device.clone())
        .build();
    client.handle_ack_response_arc(&Arc::new(to_owned_node(&ack)));
    assert!(
        collector.events().iter().any(|e| matches!(
            e.as_ref(),
            Event::ServerAck(a) if a.id == "ack-from-ad" && a.from.as_ref() == Some(&device)
        )),
        "an addressed `from` must reach the event unchanged"
    );

    // A `from` that reached the node as a plain string still parses, so the
    // switch does not narrow what is accepted.
    let string_ack = NodeBuilder::new("ack")
        .attr("id", "ack-from-str")
        .attr("from", "not-a-phone-user@g.us")
        .build();
    client.handle_ack_response_arc(&Arc::new(to_owned_node(&string_ack)));
    assert!(
        collector.events().iter().any(|e| matches!(
            e.as_ref(),
            Event::ServerAck(a)
                if a.id == "ack-from-str"
                    && a.from.as_ref().is_some_and(|j| j.to_string() == "not-a-phone-user@g.us")
        )),
        "a string-form `from` must still parse into the event"
    );
}

/// The allocation guard for the same call. `from` reaching the event is not by
/// itself evidence the display form is gone, since both spellings produce the
/// same JID for everything our own encoder can emit; the count is.
///
/// Baseline three: the event's owned `id` and `class` strings, and the `Arc`
/// `dispatch` wraps the event in. A user too long to sit inline in its
/// `CompactString` adds exactly one for that copy, and no more: it is owning the
/// JID that costs, not rendering it. Re-introducing the render moves both.
#[tokio::test]
async fn server_ack_event_build_does_not_render_the_from_jid() {
    use wacore::types::events::EventHandler;

    let client = crate::test_utils::create_test_client().await;
    let collector = Arc::new(crate::test_utils::TestEventCollector::default());
    client
        .subscribe_handler(collector.clone() as Arc<dyn EventHandler>)
        .detach();

    // Both arrive as JID tokens, which is how `from` comes off the wire: that is
    // the case where rendering it costs a String the parse then throws away. The
    // long one is a legacy group id, whose `<creator>-<timestamp>` user is the
    // real shape that outgrows the inline buffer.
    let ack_with_from = |from: Jid| {
        let node = Arc::new(to_owned_node(
            &NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("from", from)
                .attr("id", "3EB0A1B2C3D4E5F60718")
                .attr("t", "1758000000")
                .build(),
        ));
        assert!(
            node.get()
                .get_attr("from")
                .is_some_and(|v| v.as_jid().is_some()),
            "the fixture must reach the handler as a JID token, not a string"
        );
        node
    };

    let inline_user = ack_with_from("551199990001@s.whatsapp.net".parse().expect("jid"));
    let heap_user = ack_with_from("5511999988887-1600000000123456@g.us".parse().expect("jid"));

    let inline_delta = crate::test_alloc::min_allocs(3, || {
        assert!(!client.handle_ack_response_arc(&inline_user));
    });
    assert_eq!(
        inline_delta, 3,
        "the ServerAck build must allocate only its two owned strings and the event Arc"
    );

    let heap_delta = crate::test_alloc::min_allocs(4, || {
        assert!(!client.handle_ack_response_arc(&heap_user));
    });
    assert_eq!(
        heap_delta,
        inline_delta + 1,
        "a heap-backed JID user must cost its own copy and nothing else"
    );
}

/// The other half of the reason `from` stopped going through the display form:
/// an interop JID's `integrator` is carried on the wire but is not part of the
/// rendered JID, so rendering and re-parsing silently dropped it.
#[test]
fn jid_attr_display_round_trip_drops_the_interop_integrator() {
    use wacore_binary::node::{NodeStr, ValueRef};
    use wacore_binary::{JidRef, Server};

    let value = ValueRef::Jid(JidRef {
        user: NodeStr::Borrowed("551199990002"),
        server: Server::Interop,
        agent: 0,
        device: 1,
        integrator: 7,
    });

    let via_display: Option<Jid> = value.as_str().parse().ok();
    assert_eq!(
        via_display.map(|j| j.integrator),
        Some(0),
        "the display form carries no integrator, which is what the old path lost"
    );
    assert_eq!(
        value.to_jid().map(|j| j.integrator),
        Some(7),
        "to_jid takes the decoded JID as-is"
    );
}

/// Failure shape: a `from` that is not a JID still yields `None` rather than a
/// partially-parsed value, and the ack is otherwise handled as before.
#[tokio::test]
async fn server_ack_from_stays_none_for_a_malformed_jid() {
    use wacore::types::events::{Event, EventHandler};

    let client = crate::test_utils::create_test_client().await;
    let collector = Arc::new(crate::test_utils::TestEventCollector::default());
    client
        .subscribe_handler(collector.clone() as Arc<dyn EventHandler>)
        .detach();

    let ack = NodeBuilder::new("ack")
        .attr("id", "ack-from-bad")
        .attr("class", "message")
        .attr("from", "not a jid at all")
        .build();
    client.handle_ack_response_arc(&Arc::new(to_owned_node(&ack)));
    assert!(
        collector.events().iter().any(|e| matches!(
            e.as_ref(),
            Event::ServerAck(a)
                if a.id == "ack-from-bad"
                    && a.from.is_none()
                    && a.class.as_deref() == Some("message")
        )),
        "an unparseable `from` must land as None without disturbing the rest"
    );
}

/// Test that the lid_pn_cache correctly stores and retrieves LID mappings.
///
/// This is critical for the LID-PN session mismatch fix. When we receive a message
/// with sender_lid, we cache the phone->LID mapping so that when sending replies,
/// we can reuse the existing LID session instead of creating a new PN session.
#[tokio::test]
async fn test_lid_pn_cache_basic_operations() {
    let backend = Arc::new(
        crate::store::SqliteStore::open("file:memdb_lid_cache_basic?mode=memory&cache=shared")
            .await
            .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Initially, the cache should be empty for a phone number
    let phone = "559980000001";
    let lid = "100000012345678";

    assert!(
        client.lid_pn_cache.get_current_lid(phone).await.is_none(),
        "Cache should be empty initially"
    );

    // Insert a phone->LID mapping using add_lid_pn_mapping
    client
        .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
        .await
        .expect("Failed to persist LID-PN mapping in tests");

    // Verify we can retrieve it (phone -> LID lookup)
    let cached_lid = client.lid_pn_cache.get_current_lid(phone).await;
    assert!(cached_lid.is_some(), "Cache should contain the mapping");
    assert_eq!(
        cached_lid.expect("cache should have LID"),
        lid,
        "Cached LID should match what we inserted"
    );

    // Verify reverse lookup works (LID -> phone)
    let cached_phone = client.lid_pn_cache.get_phone_number(lid).await;
    assert!(cached_phone.is_some(), "Reverse lookup should work");
    assert_eq!(
        cached_phone.expect("reverse lookup should return phone"),
        phone,
        "Cached phone should match what we inserted"
    );

    // Verify a different phone number returns None
    assert!(
        client
            .lid_pn_cache
            .get_current_lid("559980000002")
            .await
            .is_none(),
        "Different phone number should not have a mapping"
    );

    info!("✅ test_lid_pn_cache_basic_operations passed: LID-PN cache works correctly");
}

/// Test that the lid_pn_cache respects timestamp-based conflict resolution.
///
/// When a phone number has multiple LIDs, the most recent one should be returned.
#[tokio::test]
async fn test_lid_pn_cache_timestamp_resolution() {
    let backend = Arc::new(
        crate::store::SqliteStore::open("file:memdb_lid_cache_timestamp?mode=memory&cache=shared")
            .await
            .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    let phone = "559980000001";
    let lid_old = "100000012345678";
    let lid_new = "100000087654321";

    // Insert initial mapping
    client
        .add_lid_pn_mapping(lid_old, phone, LearningSource::Usync)
        .await
        .expect("Failed to persist LID-PN mapping in tests");

    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(phone)
            .await
            .expect("cache should have LID"),
        lid_old,
        "Initial LID should be stored"
    );

    // Small delay to ensure different timestamp
    tokio::time::sleep(Duration::from_millis(10)).await;

    // Add new mapping with newer timestamp
    client
        .add_lid_pn_mapping(lid_new, phone, LearningSource::PeerPnMessage)
        .await
        .expect("Failed to persist LID-PN mapping in tests");

    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(phone)
            .await
            .expect("cache should have newer LID"),
        lid_new,
        "Newer LID should be returned for phone lookup"
    );

    // Both LIDs should still resolve to the same phone
    assert_eq!(
        client
            .lid_pn_cache
            .get_phone_number(lid_old)
            .await
            .expect("reverse lookup should return phone"),
        phone,
        "Old LID should still map to phone"
    );
    assert_eq!(
        client
            .lid_pn_cache
            .get_phone_number(lid_new)
            .await
            .expect("reverse lookup should return phone"),
        phone,
        "New LID should also map to phone"
    );

    info!(
        "✅ test_lid_pn_cache_timestamp_resolution passed: Timestamp-based resolution works correctly"
    );
}

/// Test that get_lid_for_phone (from SendContextResolver) returns the cached value.
///
/// This is the method used by wacore::send to look up LID mappings when encrypting.
#[tokio::test]
async fn test_get_lid_for_phone_via_send_context_resolver() {
    use wacore::client::context::SendContextResolver;

    let backend = Arc::new(
        crate::store::SqliteStore::open("file:memdb_get_lid_for_phone?mode=memory&cache=shared")
            .await
            .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    let phone = "559980000001";
    let lid = "100000012345678";

    // Before caching, should return None
    assert!(
        client.get_lid_for_phone(phone).await.is_none(),
        "get_lid_for_phone should return None before caching"
    );

    // Cache the mapping using add_lid_pn_mapping
    client
        .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
        .await
        .expect("Failed to persist LID-PN mapping in tests");

    // Now it should return the LID
    let result = client.get_lid_for_phone(phone).await;
    assert!(
        result.is_some(),
        "get_lid_for_phone should return Some after caching"
    );
    assert_eq!(
        result.expect("get_lid_for_phone should return Some"),
        lid,
        "get_lid_for_phone should return the cached LID"
    );

    info!(
        "✅ test_get_lid_for_phone_via_send_context_resolver passed: SendContextResolver correctly returns cached LID"
    );
}

/// Test that wait_for_offline_delivery_end returns immediately when the flag is already set.
#[tokio::test]
async fn test_wait_for_offline_delivery_end_returns_immediately_when_flag_set() {
    let backend = Arc::new(
        crate::store::SqliteStore::open(
            "file:memdb_offline_sync_flag_set?mode=memory&cache=shared",
        )
        .await
        .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Set the flag to true (simulating offline sync completed)
    client.offline_sync_completed.store(true, Ordering::Relaxed);

    // This should return immediately (not wait 10 seconds)
    let start = wacore::time::Instant::now();
    client.wait_for_offline_delivery_end().await;
    let elapsed = start.elapsed();

    // Should complete in < 100ms (not 10 second timeout)
    assert!(
        elapsed.as_millis() < 100,
        "wait_for_offline_delivery_end should return immediately when flag is set, took {:?}",
        elapsed
    );

    info!("✅ test_wait_for_offline_delivery_end_returns_immediately_when_flag_set passed");
}

/// The wait's timeout bounds the caller, not the drain: WA Web's
/// `OFFLINE_STANZA_TIMEOUT_MS` is an inactivity timer, so a healthy drain
/// outlives any total-duration wait. Timing out must leave the sync
/// uncompleted — only the end marker or the inactivity watchdog completes
/// it — or continuations are refused and the backlog is truncated.
#[tokio::test]
async fn test_wait_for_offline_delivery_end_timeout_leaves_sync_uncompleted() {
    let client = create_offline_sync_test_client().await;

    let start = wacore::time::Instant::now();
    client
        .wait_for_offline_delivery_end_with_timeout(Duration::from_millis(50))
        .await;

    assert!(
        start.elapsed().as_millis() >= 45,
        "should have waited for the configured timeout, took {:?}",
        start.elapsed()
    );
    assert!(
        !client.offline_sync_completed.load(Ordering::Relaxed),
        "a timed-out wait must not mark the offline sync complete"
    );
}

/// Test that wait_for_offline_delivery_end returns when notified.
#[tokio::test]
async fn test_wait_for_offline_delivery_end_returns_on_notify() {
    let backend = Arc::new(
        crate::store::SqliteStore::open("file:memdb_offline_notify?mode=memory&cache=shared")
            .await
            .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    let client_clone = client.clone();

    // Spawn a task that will notify after 50ms
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        client_clone.offline_sync_notifier.notify(usize::MAX);
    });

    let start = wacore::time::Instant::now();
    client.wait_for_offline_delivery_end().await;
    let elapsed = start.elapsed();

    // Should complete around 50ms (when notified), not 10 seconds
    assert!(
        elapsed.as_millis() < 200,
        "wait_for_offline_delivery_end should return when notified, took {:?}",
        elapsed
    );
    assert!(
        elapsed.as_millis() >= 45, // Should have waited for the notify
        "Should have waited for the notify, only took {:?}",
        elapsed
    );

    info!("✅ test_wait_for_offline_delivery_end_returns_on_notify passed");
}

/// Test that the offline_sync_completed flag starts as false.
#[tokio::test]
async fn test_offline_sync_flag_initially_false() {
    let backend = Arc::new(
        crate::store::SqliteStore::open("file:memdb_offline_flag_initial?mode=memory&cache=shared")
            .await
            .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // The flag should be false initially
    assert!(
        !client.offline_sync_completed.load(Ordering::Relaxed),
        "offline_sync_completed should be false when Client is first created"
    );

    info!("✅ test_offline_sync_flag_initially_false passed");
}

/// Test the complete offline sync lifecycle:
/// 1. Flag starts false
/// 2. Flag is set true after IB offline stanza
/// 3. Notify is called
#[tokio::test]
async fn test_offline_sync_lifecycle() {
    use std::sync::atomic::Ordering;

    let backend = Arc::new(
        crate::store::SqliteStore::open("file:memdb_offline_lifecycle?mode=memory&cache=shared")
            .await
            .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // 1. Initially false
    assert!(!client.offline_sync_completed.load(Ordering::Relaxed));

    // 2. Spawn a waiter
    let client_waiter = client.clone();
    let waiter_handle = tokio::spawn(async move {
        client_waiter.wait_for_offline_delivery_end().await;
        true // Return that we completed
    });

    // A registered listener proves the waiter reached its await point, so the
    // "still waiting" assertion below cannot pass just because the spawned task
    // never got scheduled.
    crate::test_utils::wait_for_notifier_listeners(&client.offline_sync_notifier, 1).await;

    // Verify waiter hasn't completed yet
    assert!(
        !waiter_handle.is_finished(),
        "Waiter should still be waiting"
    );

    // 3. Simulate IB handler behavior (set flag and notify)
    client.offline_sync_completed.store(true, Ordering::Relaxed);
    client.offline_sync_notifier.notify(usize::MAX);

    // 4. Waiter should complete
    let result = tokio::time::timeout(Duration::from_millis(100), waiter_handle)
        .await
        .expect("Waiter should complete after notify")
        .expect("Waiter task should not panic");

    assert!(result, "Waiter should have completed successfully");
    assert!(client.offline_sync_completed.load(Ordering::Relaxed));

    info!("✅ test_offline_sync_lifecycle passed");
}

/// Test that log_primary_phone_session_state returns error when no PN is set.
/// This verifies the "not logged in" guard works.
#[tokio::test]
async fn test_primary_phone_session_probe_fails_without_pn() {
    let backend = Arc::new(
        crate::store::SqliteStore::open("file:memdb_no_pn?mode=memory&cache=shared")
            .await
            .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // No PN set, so this should fail
    let result = client.log_primary_phone_session_state().await;

    assert!(
        result.is_err(),
        "log_primary_phone_session_state should fail when no PN is set"
    );

    let err = result.unwrap_err();
    assert!(
        matches!(err, ClientError::NotLoggedIn),
        "Error should be ClientError::NotLoggedIn, got: {}",
        err
    );

    info!("✅ test_primary_phone_session_probe_fails_without_pn passed");
}

/// Test that ensure_e2e_sessions waits for offline sync to complete.
/// This is the CRITICAL difference between ensure_e2e_sessions and
/// log_primary_phone_session_state.
#[tokio::test]
async fn test_ensure_e2e_sessions_waits_for_offline_sync() {
    use std::sync::atomic::Ordering;
    use wacore_binary::Jid;

    let backend = Arc::new(
        crate::store::SqliteStore::open("file:memdb_ensure_e2e_waits?mode=memory&cache=shared")
            .await
            .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Flag is false (offline sync not complete)
    assert!(!client.offline_sync_completed.load(Ordering::Relaxed));

    // Call ensure_e2e_sessions with an empty list (so it returns early after the wait)
    // This lets us test the waiting behavior without needing network
    let client_clone = client.clone();
    let ensure_handle = tokio::spawn(async move {
        // Start with some JIDs - but since we're testing the wait, we use empty
        // to avoid needing actual session establishment
        client_clone.ensure_e2e_sessions(&[]).await
    });

    // An empty list must not wait for offline sync: the flag is still false, so a
    // waiting call would hang until DEFAULT_OFFLINE_SYNC_TIMEOUT.
    tokio::time::timeout(Duration::from_secs(5), ensure_handle)
        .await
        .expect("ensure_e2e_sessions should return immediately for empty JID list")
        .expect("ensure_e2e_sessions task should not panic")
        .expect("empty JID list should succeed");

    // Now test with actual JIDs - it should wait for offline sync
    let client_clone = client.clone();
    let test_jid = Jid::pn("559999999999");
    let ensure_handle = tokio::spawn(async move {
        // This will wait for offline sync before proceeding
        let start = wacore::time::Instant::now();
        let _ = client_clone.ensure_e2e_sessions(&[test_jid]).await;
        start.elapsed()
    });

    // Registration is what makes the assertion below scheduler-independent: it
    // pins down that `ensure_e2e_sessions` is blocked on offline sync rather than
    // simply not started yet.
    crate::test_utils::wait_for_notifier_listeners(&client.offline_sync_notifier, 1).await;

    // It should still be waiting (offline sync not complete)
    assert!(
        !ensure_handle.is_finished(),
        "ensure_e2e_sessions should be waiting for offline sync"
    );

    // Now complete offline sync
    client.offline_sync_completed.store(true, Ordering::Relaxed);
    client.offline_sync_notifier.notify(usize::MAX);

    // Now it should complete (might fail on session establishment, but that's ok)
    let result = tokio::time::timeout(Duration::from_secs(2), ensure_handle).await;

    assert!(
        result.is_ok(),
        "ensure_e2e_sessions should complete after offline sync"
    );

    info!("✅ test_ensure_e2e_sessions_waits_for_offline_sync passed");
}

/// A warm session cache must satisfy the ensure without any network fetch:
/// the client here is disconnected, so reaching the usync fetch would error.
#[tokio::test]
async fn ensure_sessions_warm_cache_short_circuits() {
    use wacore::types::jid::JidExt;
    let client = crate::test_utils::create_test_client().await;
    let jid: Jid = "15550005555@s.whatsapp.net".parse().unwrap();

    // Cold cache and disconnected: the probe misses, so the fetch runs and
    // fails — proves the pre-filter does not silently skip unknown sessions.
    assert!(
        client
            .ensure_e2e_sessions_resolved(std::slice::from_ref(&jid))
            .await
            .is_err(),
        "unknown session must still attempt the fetch"
    );

    assert!(
        client
            .signal_cache
            .try_put_session(
                &jid.to_protocol_address(),
                wacore::libsignal::protocol::SessionRecord::new_fresh(),
            )
            .is_ok()
    );
    client
        .ensure_e2e_sessions_resolved(&[jid])
        .await
        .expect("cached session must satisfy ensure without network");
}

/// Integration test: the primary-phone probe answers from local state alone —
/// it never blocks on the offline drain, which is what would make it unsafe to
/// run at login at all.
#[tokio::test]
async fn test_primary_phone_session_probe_does_not_wait_for_offline_sync() {
    use std::sync::atomic::Ordering;
    use wacore_binary::Jid;

    let backend = Arc::new(
        crate::store::SqliteStore::open("file:memdb_immediate_no_wait?mode=memory&cache=shared")
            .await
            .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend.clone())
            .await
            .expect("persistence manager should initialize"),
    );

    // Set a PN so log_primary_phone_session_state doesn't fail early
    pm.modify_device(|device| {
        device.pn = Some(Jid::pn("559999999999"));
    })
    .await;

    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Flag is false (offline sync not complete - simulating login state)
    assert!(!client.offline_sync_completed.load(Ordering::Relaxed));

    // Call log_primary_phone_session_state
    // It should NOT wait for offline sync - it should proceed immediately
    let start = wacore::time::Instant::now();

    // Note: This will fail because we can't actually fetch prekeys in tests,
    // but the important thing is that it doesn't WAIT for offline sync
    let result = tokio::time::timeout(
        Duration::from_millis(500),
        client.log_primary_phone_session_state(),
    )
    .await;

    let elapsed = start.elapsed();

    // The call should complete (or fail) quickly, NOT wait for 10 second timeout
    assert!(
        result.is_ok(),
        "log_primary_phone_session_state should not wait for offline sync, timed out"
    );

    // It should complete in < 500ms (not 10 second wait)
    assert!(
        elapsed.as_millis() < 500,
        "log_primary_phone_session_state should not wait, took {:?}",
        elapsed
    );

    // The actual result might be an error (no network), but that's fine
    // The important thing is it didn't wait for offline sync
    info!(
        "log_primary_phone_session_state completed in {:?} (result: {:?})",
        elapsed,
        result.unwrap().is_ok()
    );

    info!("✅ test_primary_phone_session_probe_does_not_wait_for_offline_sync passed");
}

/// Integration test: the probe reports an existing session and touches nothing.
///
/// It once called `process_prekey_bundle()` unconditionally, replacing a live
/// session with a fresh one while the remote device kept using the old state —
/// which is how MAC verification started failing. It must stay read-only.
#[tokio::test]
async fn test_primary_phone_session_probe_leaves_an_existing_session_alone() {
    use wacore::libsignal::protocol::SessionRecord;
    use wacore::libsignal::store::SessionStore;
    use wacore::types::jid::JidExt;
    use wacore_binary::Jid;

    let backend = Arc::new(
        crate::store::SqliteStore::open("file:memdb_skip_existing?mode=memory&cache=shared")
            .await
            .expect("Failed to create in-memory backend for test"),
    );
    let pm = Arc::new(
        PersistenceManager::new(backend.clone())
            .await
            .expect("persistence manager should initialize"),
    );

    // A PN so the probe does not fail early, and a LID so it reaches the
    // session check at all: without an own LID it returns before probing.
    let own_pn = Jid::pn("559999999999");
    pm.process_command(DeviceCommand::SetId(Some(own_pn.clone())))
        .await;
    pm.process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000002"))))
        .await;

    // Pre-populate a session for the primary phone JID (device 0)
    let primary_phone_jid = own_pn.with_device(0);
    let signal_addr = primary_phone_jid.to_protocol_address();

    // Create a dummy session record
    let dummy_session = SessionRecord::new_fresh();
    let record_before = {
        let device = pm.get_device_snapshot();
        device
            .store_session(&signal_addr, &dummy_session)
            .await
            .expect("Failed to store test session");

        // Verify session exists
        let exists = device
            .contains_session(&signal_addr)
            .await
            .expect("Failed to check session");
        assert!(exists, "Session should exist after store");
        device
            .load_session(&signal_addr)
            .await
            .expect("Failed to load the stored session")
            .serialize()
            .expect("a stored session serializes")
    };

    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm.clone())
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Call log_primary_phone_session_state
    // It should return Ok(()) immediately without fetching prekeys
    let result = client.log_primary_phone_session_state().await;

    assert!(
        result.is_ok(),
        "log_primary_phone_session_state should succeed when session exists"
    );

    // The critical assertion: a replaced record is what caused the MAC failures,
    // and `contains_session` alone cannot tell a replaced record from the original.
    // A missing session loads as a fresh record, so existence is still checked
    // separately.
    {
        let device = pm.get_device_snapshot();
        let exists = device
            .contains_session(&signal_addr)
            .await
            .expect("Failed to check session");
        assert!(exists, "Session should still exist after the call");
        let record_after = device
            .load_session(&signal_addr)
            .await
            .expect("Failed to load the session after the probe")
            .serialize()
            .expect("a stored session serializes");
        assert_eq!(
            record_after, record_before,
            "the probe must leave the existing session record untouched"
        );
    }

    info!("✅ test_primary_phone_session_probe_leaves_an_existing_session_alone passed");
}

/// Integration test: Verify that the session check prevents MAC failures
/// by documenting the exact control flow that caused the bug.
#[test]
fn test_mac_failure_prevention_flow_documentation() {
    // Simulate the decision logic
    fn should_establish_session(check_result: Result<bool, &'static str>) -> Result<bool, String> {
        match check_result {
            Ok(true) => Ok(false), // Session exists → DON'T establish
            Ok(false) => Ok(true), // No session → establish
            Err(e) => Err(format!("Cannot verify session: {}", e)), // Fail-safe
        }
    }

    // Test Case 1: Session exists → skip (prevents MAC failure)
    let result = should_establish_session(Ok(true));
    assert_eq!(result, Ok(false), "Should skip when session exists");

    // Test Case 2: No session → establish
    let result = should_establish_session(Ok(false));
    assert_eq!(result, Ok(true), "Should establish when no session");

    // Test Case 3: Check fails → error (fail-safe)
    let result = should_establish_session(Err("database error"));
    assert!(result.is_err(), "Should fail when check fails");

    info!("✅ test_mac_failure_prevention_flow_documentation passed");
}

#[test]
fn test_unified_session_id_calculation() {
    // Test the mathematical calculation of the unified session ID.
    // Formula: (now_ms + server_offset_ms + 3_days_ms) % 7_days_ms

    const DAY_MS: i64 = 24 * 60 * 60 * 1000;
    const WEEK_MS: i64 = 7 * DAY_MS;
    const OFFSET_MS: i64 = 3 * DAY_MS;

    // Helper function matching the implementation
    fn calculate_session_id(now_ms: i64, server_offset_ms: i64) -> i64 {
        let adjusted_now = now_ms + server_offset_ms;
        (adjusted_now + OFFSET_MS) % WEEK_MS
    }

    // Test 1: Zero offset
    let now_ms = 1706000000000_i64; // Some arbitrary timestamp
    let id = calculate_session_id(now_ms, 0);
    assert!(
        (0..WEEK_MS).contains(&id),
        "Session ID should be in [0, WEEK_MS)"
    );

    // Test 2: Positive server offset (server is ahead)
    let id_with_positive_offset = calculate_session_id(now_ms, 5000);
    assert!(
        (0..WEEK_MS).contains(&id_with_positive_offset),
        "Session ID should be in [0, WEEK_MS)"
    );
    // The ID should be different from zero offset (unless wrap-around)
    // Not testing exact value as it depends on the offset

    // Test 3: Negative server offset (server is behind)
    let id_with_negative_offset = calculate_session_id(now_ms, -5000);
    assert!(
        (0..WEEK_MS).contains(&id_with_negative_offset),
        "Session ID should be in [0, WEEK_MS)"
    );

    // Test 4: Verify modulo wrap-around
    // If adjusted_now + OFFSET_MS >= WEEK_MS, it should wrap
    let wrap_test_now = WEEK_MS - OFFSET_MS + 1000; // Should produce small result
    let wrapped_id = calculate_session_id(wrap_test_now, 0);
    assert_eq!(wrapped_id, 1000, "Should wrap around correctly");

    // Test 5: Edge case - at exact boundary
    let boundary_now = WEEK_MS - OFFSET_MS;
    let boundary_id = calculate_session_id(boundary_now, 0);
    assert_eq!(boundary_id, 0, "At exact boundary should be 0");
}

#[tokio::test]
async fn test_server_time_offset_extraction() {
    use wacore_binary::builder::NodeBuilder;

    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Initially, offset should be 0
    assert_eq!(
        client.unified_session.server_time_offset_ms(),
        0,
        "Initial offset should be 0"
    );

    // Create a node with a 't' attribute
    let server_time = wacore::time::now_secs() + 10; // Server is 10 seconds ahead
    let node = NodeBuilder::new("success").attr("t", server_time).build();

    // Update the offset
    client.update_server_time_offset(&node.as_node_ref());

    // The offset should be approximately 10 * 1000 = 10000 ms
    // Allow some tolerance for timing differences during the test
    let offset = client.unified_session.server_time_offset_ms();
    assert!(
        (offset - 10000).abs() < 1000, // Allow 1 second tolerance
        "Offset should be approximately 10000ms, got {}",
        offset
    );

    // Test with no 't' attribute - should not change offset
    let node_no_t = NodeBuilder::new("success").build();
    client.update_server_time_offset(&node_no_t.as_node_ref());
    let offset_after = client.unified_session.server_time_offset_ms();
    assert!(
        (offset_after - offset).abs() < 100, // Should be same (or very close)
        "Offset should not change when 't' is missing"
    );

    // Test with invalid 't' attribute - should not change offset
    let node_invalid = NodeBuilder::new("success")
        .attr("t", "not_a_number")
        .build();
    client.update_server_time_offset(&node_invalid.as_node_ref());
    let offset_after_invalid = client.unified_session.server_time_offset_ms();
    assert!(
        (offset_after_invalid - offset).abs() < 100,
        "Offset should not change when 't' is invalid"
    );

    // Test with negative/zero 't' - should not change offset
    let node_zero = NodeBuilder::new("success").attr("t", "0").build();
    client.update_server_time_offset(&node_zero.as_node_ref());
    let offset_after_zero = client.unified_session.server_time_offset_ms();
    assert!(
        (offset_after_zero - offset).abs() < 100,
        "Offset should not change when 't' is 0"
    );

    info!("✅ test_server_time_offset_extraction passed");
}

#[tokio::test]
async fn test_unified_session_manager_integration() {
    // Test the unified session manager through the client

    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Initially, sequence should be 0
    assert_eq!(
        client.unified_session.sequence(),
        0,
        "Initial sequence should be 0"
    );

    // Duplicate prevention depends on the session ID staying the same between calls.
    // Since the session ID is millisecond-based, use a retry loop to handle
    // the rare case where we cross a millisecond boundary between calls.
    loop {
        client.unified_session.reset().await;

        let result = client.unified_session.prepare_send().await;
        assert!(result.is_some(), "First send should succeed");
        let (node, seq) = result.unwrap();
        assert_eq!(node.tag, "ib", "Should be an IB stanza");
        assert_eq!(seq, 1, "First sequence should be 1 (pre-increment)");
        assert_eq!(client.unified_session.sequence(), 1);

        let result2 = client.unified_session.prepare_send().await;
        if result2.is_none() {
            // Duplicate was prevented within the same millisecond
            assert_eq!(client.unified_session.sequence(), 1);
            break;
        }
        // Millisecond boundary crossed, retry
        tokio::task::yield_now().await;
    }

    // Clear last sent and try again - sequence resets on "new" session ID
    client.unified_session.clear_last_sent().await;
    let result3 = client.unified_session.prepare_send().await;
    assert!(result3.is_some(), "Should succeed after clearing");
    let (_, seq3) = result3.unwrap();
    assert_eq!(seq3, 1, "Sequence resets when session ID changes");
    assert_eq!(client.unified_session.sequence(), 1);

    info!("✅ test_unified_session_manager_integration passed");
}

#[test]
fn test_unified_session_protocol_node() {
    // Test the type-safe protocol node implementation
    use wacore::ib::{IbStanza, UnifiedSession};
    use wacore::protocol::ProtocolNode;

    // Create a unified session
    let session = UnifiedSession::new("123456789");
    assert_eq!(session.id, "123456789");
    assert_eq!(session.tag(), "unified_session");

    // Convert to node
    let node = session.into_node();
    assert_eq!(node.tag, "unified_session");
    assert!(node.attrs.get("id").is_some_and(|v| v == "123456789"));

    // Create an IB stanza
    let stanza = IbStanza::unified_session(UnifiedSession::new("987654321"));
    assert_eq!(stanza.tag(), "ib");

    // Convert to node and verify structure
    let ib_node = stanza.into_node();
    assert_eq!(ib_node.tag, "ib");
    let children = ib_node.children().expect("IB stanza should have children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].tag, "unified_session");
    assert!(
        children[0]
            .attrs
            .get("id")
            .is_some_and(|v| v == "987654321")
    );

    info!("✅ test_unified_session_protocol_node passed");
}

fn node_to_owned_ref(node: Node) -> Arc<OwnedNodeRef> {
    crate::test_utils::node_to_owned_ref(&node)
}

/// Helper to create a test client for offline sync tests
async fn create_offline_sync_test_client() -> Arc<Client> {
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();
    client
}

/// Regression: a transport disconnect must flush dirty Signal state before
/// clearing the cache, or a just-advanced sender-key chain is lost (forcing
/// a full SKDM re-fanout on the next send).
#[tokio::test]
async fn cleanup_connection_state_flushes_dirty_signal_state() {
    use wacore::libsignal::protocol::ProtocolAddress;
    let client = create_offline_sync_test_client().await;

    // A dirty identity lives only in the write-back cache until flushed.
    let addr = ProtocolAddress::new("5550001000@s.whatsapp.net", 1u32.into());
    client.signal_cache.put_identity(&addr, &[7u8; 32]).await;

    client.cleanup_connection_state().await;

    // cleanup cleared the cache, so a hit now can only come from the DB,
    // proving the flush ran before the clear.
    let backend = client.persistence_manager.backend();
    let persisted = client
        .signal_cache
        .get_identity(&addr, &*backend)
        .await
        .expect("get_identity must not error");
    assert!(
        persisted.is_some(),
        "dirty Signal state must survive a transport disconnect (flush-before-clear)"
    );
}

/// Same guarantee on the sender-key store, which drives SKDM fanout.
#[tokio::test]
async fn cleanup_connection_state_flushes_dirty_sender_key() {
    use wacore::libsignal::protocol::SenderKeyRecord;
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    let client = create_offline_sync_test_client().await;

    let name = SenderKeyName::from_parts("group@g.us", "5550001000@s.whatsapp.net:1");
    client
        .signal_cache
        .put_sender_key(&name, SenderKeyRecord::new_empty())
        .await;

    client.cleanup_connection_state().await;

    let backend = client.persistence_manager.backend();
    let persisted = client
        .signal_cache
        .get_sender_key(&name, &*backend)
        .await
        .expect("get_sender_key must not error");
    assert!(
        persisted.is_some(),
        "dirty sender key must survive a transport disconnect (flush-before-clear)"
    );
}

#[tokio::test]
async fn cleanup_connection_state_does_not_burn_a_clean_sender_key_lease() {
    use wacore::libsignal::protocol::{KeyPair, SenderKeyRecord};
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    let client = create_offline_sync_test_client().await;
    let name = SenderKeyName::from_parts("group@g.us", "5550001001@s.whatsapp.net:1");
    let mut rng = rand::make_rng::<rand::rngs::StdRng>();
    let signing_key = KeyPair::generate(&mut rng);
    let mut record = SenderKeyRecord::new_empty();
    record
        .add_sender_key_state(
            3,
            12345,
            0,
            &[0x42; 32],
            signing_key.public_key,
            Some(signing_key.private_key),
        )
        .expect("sender key state");
    record.reserve_iterations(0);
    client.signal_cache.put_sender_key(&name, record).await;

    client.cleanup_connection_state().await;

    let backend = client.persistence_manager.backend();
    let reloaded = client
        .signal_cache
        .get_sender_key(&name, &*backend)
        .await
        .expect("sender key load")
        .expect("sender key");
    assert_eq!(
        reloaded
            .sender_key_state()
            .expect("sender key state")
            .sender_chain_key()
            .expect("sender chain")
            .iteration(),
        0
    );
}

/// When the flush itself fails, cleanup must NOT clear the cache, or it would
/// drop the very state the flush was meant to persist.
#[tokio::test]
async fn cleanup_connection_state_keeps_state_when_flush_fails() {
    use wacore::libsignal::protocol::{ProtocolAddress, SenderKeyRecord};
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    let client = create_offline_sync_test_client().await;

    // A malformed identity (not 32 bytes) makes flush() error out, standing
    // in for a transient backend write failure during cleanup.
    let bad = ProtocolAddress::new("5550002000@s.whatsapp.net", 1u32.into());
    client.signal_cache.put_identity(&bad, &[0u8; 16]).await;

    // A valid dirty sender key that must not be dropped when the flush fails.
    let name = SenderKeyName::from_parts("group@g.us", "5550001000@s.whatsapp.net:1");
    client
        .signal_cache
        .put_sender_key(&name, SenderKeyRecord::new_empty())
        .await;

    client.cleanup_connection_state().await;

    // flush() failed, so clear() was skipped; the unpersisted sender key
    // survives in the write-back cache instead of being dropped.
    let backend = client.persistence_manager.backend();
    let persisted = client
        .signal_cache
        .get_sender_key(&name, &*backend)
        .await
        .expect("get_sender_key must not error");
    assert!(
        persisted.is_some(),
        "a flush failure must not drop dirty Signal state"
    );
}

/// A 403 connect failure is WA Web's REASON_LOCKED: it must surface a logout
/// carrying AccountLocked and disable auto-reconnect (a lock is not transient).
#[tokio::test]
async fn connect_failure_403_dispatches_account_locked_logout() {
    use wacore::types::events::ChannelEventHandler;
    let client = create_offline_sync_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    client.subscribe_handler(handler).detach();

    // location="rva" is a region routing token and must not change the verdict.
    let failure = NodeBuilder::new("failure")
        .attr("reason", "403")
        .attr("location", "rva")
        .build();
    client.handle_connect_failure(&failure.as_node_ref()).await;

    let evt = events
        .try_recv()
        .expect("403 must dispatch a LoggedOut event");
    match &*evt {
        Event::LoggedOut(lo) => {
            assert!(lo.on_connect, "403 arrives as a failure-on-connect");
            assert_eq!(lo.reason, ConnectFailureReason::AccountLocked);
        }
        _ => panic!("expected Event::LoggedOut for reason=403"),
    }
    assert!(
        !client.session_state.load(Ordering::Relaxed),
        "a server-side lock must not auto-reconnect"
    );
}

/// An account lock states its enforcement data exactly once: the appeal token is
/// the only route to contest the lock, and `violation_reason` / `vt` are the
/// only description of it. WA Web ignores those attributes (its appeal flow is
/// native), so nothing parses them here either — but dropping them makes them
/// unrecoverable, so the whole stanza rides on the event.
#[tokio::test]
async fn account_lock_logout_preserves_enforcement_attributes() {
    use wacore::types::events::ChannelEventHandler;
    let client = create_offline_sync_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    client.subscribe_handler(handler).detach();

    let failure = NodeBuilder::new("failure")
        .attr("reason", "403")
        .attr("location", "rva")
        .attr("violation_reason", "other_harm")
        .attr("vt", "1")
        .attr("appeal_token", "0aFICTITIOUSappealTOKEN00")
        .attr("logout_message_header", "Conta desconectada")
        .attr("logout_message_subtext", "Abra o WhatsApp no celular")
        .attr("logout_message_locale", "pt_BR")
        .build();
    client.handle_connect_failure(&failure.as_node_ref()).await;

    let evt = events.try_recv().expect("403 dispatches LoggedOut");
    match &*evt {
        Event::LoggedOut(lo) => {
            let raw = lo.raw.as_ref().expect("the <failure> stanza must survive");
            assert_eq!(
                raw.attrs.get("appeal_token").map(|v| v.as_str()).as_deref(),
                Some("0aFICTITIOUSappealTOKEN00"),
                "the one-time appeal token must reach the embedder"
            );
            assert_eq!(
                raw.attrs
                    .get("violation_reason")
                    .map(|v| v.as_str())
                    .as_deref(),
                Some("other_harm")
            );
            assert_eq!(
                raw.attrs.get("vt").map(|v| v.as_str()).as_deref(),
                Some("1")
            );

            // The localized copy is typed, the way WA Web parses it, with the
            // locale that decides whether it is safe to render.
            let msg = lo
                .logout_message
                .as_ref()
                .expect("logout_message_* must be surfaced");
            assert_eq!(msg.header.as_deref(), Some("Conta desconectada"));
            assert_eq!(msg.subtext.as_deref(), Some("Abra o WhatsApp no celular"));
            assert_eq!(msg.locale.as_deref(), Some("pt_BR"));
        }
        _ => panic!("expected Event::LoggedOut for reason=403"),
    }
}

/// WA Web hands `code`, `expire`, `message` and `url` to its temporary-ban UI —
/// `url` is the link it opens. All four must survive the dispatch.
#[tokio::test]
async fn temporary_ban_carries_message_url_and_stanza() {
    use wacore::types::events::{ChannelEventHandler, TempBanReason};
    let client = create_offline_sync_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    client.subscribe_handler(handler).detach();

    let failure = NodeBuilder::new("failure")
        .attr("reason", "402")
        .attr("code", "101")
        .attr("expire", "3600")
        .attr("message", "too many messages")
        .attr("url", "https://faq.example.invalid/ban")
        .build();
    client.handle_connect_failure(&failure.as_node_ref()).await;

    match &*events.try_recv().expect("402 dispatches TemporaryBan") {
        Event::TemporaryBan(ban) => {
            assert_eq!(ban.code, TempBanReason::SentToTooManyPeople);
            assert_eq!(ban.expire, Duration::from_secs(3600));
            assert_eq!(
                serde_json::to_value(ban).unwrap()["expire"],
                serde_json::json!([3600, 0])
            );
            assert_eq!(ban.message.as_deref(), Some("too many messages"));
            assert_eq!(ban.url.as_deref(), Some("https://faq.example.invalid/ban"));
            assert!(ban.raw.is_some(), "the <failure> stanza must survive");
        }
        _ => panic!("expected Event::TemporaryBan for reason=402"),
    }
}

/// A 402 without `expire` is not a ban that lifted at the epoch. WA Web errors
/// out rather than reporting one, so we surface the raw failure instead of
/// fabricating a zero duration.
#[tokio::test]
async fn temporary_ban_without_expire_falls_back_to_connect_failure() {
    use wacore::types::events::ChannelEventHandler;
    let client = create_offline_sync_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    client.subscribe_handler(handler).detach();

    let failure = NodeBuilder::new("failure")
        .attr("reason", "402")
        .attr("code", "101")
        .build();
    client.handle_connect_failure(&failure.as_node_ref()).await;

    match &*events
        .try_recv()
        .expect("an incomplete 402 still dispatches")
    {
        Event::ConnectFailure(cf) => {
            assert_eq!(cf.reason, ConnectFailureReason::TempBanned);
            assert!(cf.raw.is_some(), "the <failure> stanza must survive");
        }
        other => panic!("expected Event::ConnectFailure, got {other:?}"),
    }
}

/// An `expire` that cannot be a `Duration` is no better than a missing one: it
/// must not reach a consumer as a ban of length zero.
#[tokio::test]
async fn temporary_ban_with_unrepresentable_expire_falls_back_to_connect_failure() {
    use wacore::types::events::ChannelEventHandler;
    let client = create_offline_sync_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    client.subscribe_handler(handler).detach();

    let failure = NodeBuilder::new("failure")
        .attr("reason", "402")
        .attr("code", "101")
        .attr("expire", u64::MAX.to_string())
        .build();
    client.handle_connect_failure(&failure.as_node_ref()).await;

    match &*events.try_recv().expect("a garbage 402 still dispatches") {
        Event::ConnectFailure(cf) => {
            assert_eq!(cf.reason, ConnectFailureReason::TempBanned);
            assert!(cf.raw.is_some(), "the <failure> stanza must survive");
        }
        other => panic!("expected Event::ConnectFailure, got {other:?}"),
    }
}

/// 405 is the one branch with nothing to parse, which is exactly why it used to
/// throw the stanza away; the client version the server rejected is in there.
#[tokio::test]
async fn client_outdated_carries_the_stanza() {
    use wacore::types::events::ChannelEventHandler;
    let client = create_offline_sync_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    client.subscribe_handler(handler).detach();

    let failure = NodeBuilder::new("failure")
        .attr("reason", "405")
        .attr("message", "client too old")
        .build();
    client.handle_connect_failure(&failure.as_node_ref()).await;

    match &*events.try_recv().expect("405 dispatches ClientOutdated") {
        Event::ClientOutdated(co) => {
            assert!(co.raw.is_some(), "the <failure> stanza must survive")
        }
        _ => panic!("expected Event::ClientOutdated for reason=405"),
    }
}

#[tokio::test]
async fn delivery_receipt_activity_state_machine() {
    let client = create_offline_sync_test_client().await;
    assert!(
        !client.receipts_are_active(),
        "default is inactive (background companion)"
    );
    client.mark_receipts_active_on_presence();
    assert!(client.receipts_are_active(), "presence available -> active");
    client.mark_receipts_inactive_on_presence();
    assert!(
        !client.receipts_are_active(),
        "presence unavailable -> inactive"
    );
    client.set_force_active_delivery_receipts(true);
    assert!(client.receipts_are_active(), "forced active");
    client.mark_receipts_inactive_on_presence();
    assert!(
        client.receipts_are_active(),
        "forced (2) survives a presence-unavailable CAS(1,0)"
    );
    client.set_force_active_delivery_receipts(false);
    assert!(!client.receipts_are_active());

    // Teardown resets presence-driven active (so it doesn't leak across
    // reconnects) but preserves a forced value.
    client.mark_receipts_active_on_presence();
    client.cleanup_connection_state().await;
    assert!(
        !client.receipts_are_active(),
        "teardown resets presence-driven active"
    );
    client.set_force_active_delivery_receipts(true);
    client.cleanup_connection_state().await;
    assert!(
        client.receipts_are_active(),
        "teardown preserves forced active"
    );
}

#[tokio::test]
async fn test_ib_thread_metadata_does_not_end_sync() {
    let client = create_offline_sync_test_client().await;
    client
        .offline_sync_metrics
        .active
        .store(true, Ordering::Release);

    let node = NodeBuilder::new("ib")
        .children([NodeBuilder::new("thread_metadata")
            .children([NodeBuilder::new("item").build()])
            .build()])
        .build();

    client.process_node(node_to_owned_ref(node)).await;
    assert!(
        client.offline_sync_metrics.active.load(Ordering::Acquire),
        "<ib><thread_metadata> should NOT end offline sync"
    );
}

#[tokio::test]
async fn test_ib_edge_routing_does_not_end_sync() {
    let client = create_offline_sync_test_client().await;
    client
        .offline_sync_metrics
        .active
        .store(true, Ordering::Release);

    let node = NodeBuilder::new("ib")
        .children([NodeBuilder::new("edge_routing")
            .children([NodeBuilder::new("routing_info")
                .bytes(vec![1, 2, 3])
                .build()])
            .build()])
        .build();

    client.process_node(node_to_owned_ref(node)).await;
    assert!(
        client.offline_sync_metrics.active.load(Ordering::Acquire),
        "<ib><edge_routing> should NOT end offline sync"
    );
}

#[tokio::test]
async fn test_ib_dirty_does_not_end_sync() {
    let client = create_offline_sync_test_client().await;
    client
        .offline_sync_metrics
        .active
        .store(true, Ordering::Release);

    let node = NodeBuilder::new("ib")
        .children([NodeBuilder::new("dirty")
            .attr("type", "groups")
            .attr("timestamp", "1234")
            .build()])
        .build();

    client.process_node(node_to_owned_ref(node)).await;
    assert!(
        client.offline_sync_metrics.active.load(Ordering::Acquire),
        "<ib><dirty> should NOT end offline sync"
    );
}

#[tokio::test]
async fn test_ib_offline_child_ends_sync() {
    let client = create_offline_sync_test_client().await;
    client
        .offline_sync_metrics
        .active
        .store(true, Ordering::Release);
    client
        .offline_sync_metrics
        .total_messages
        .store(301, Ordering::Release);

    let node = NodeBuilder::new("ib")
        .children([NodeBuilder::new("offline").attr("count", "301").build()])
        .build();

    client.process_node(node_to_owned_ref(node)).await;
    assert!(
        !client.offline_sync_metrics.active.load(Ordering::Acquire),
        "<ib><offline count='301'/> should end offline sync"
    );
}

#[tokio::test]
async fn test_ib_offline_preview_starts_sync() {
    let client = create_offline_sync_test_client().await;

    let node = NodeBuilder::new("ib")
        .children([NodeBuilder::new("offline_preview")
            .attr("count", "301")
            .attr("message", "168")
            .attr("notification", "62")
            .attr("receipt", "68")
            .attr("appdata", "0")
            .build()])
        .build();

    client.process_node(node_to_owned_ref(node)).await;
    assert!(
        client.offline_sync_metrics.active.load(Ordering::Acquire),
        "offline_preview with count>0 should activate sync"
    );
    assert_eq!(
        client
            .offline_sync_metrics
            .total_messages
            .load(Ordering::Acquire),
        301
    );
}

#[tokio::test]
async fn test_offline_message_increments_processed() {
    let client = create_offline_sync_test_client().await;
    client
        .offline_sync_metrics
        .active
        .store(true, Ordering::Release);
    client
        .offline_sync_metrics
        .total_messages
        .store(100, Ordering::Release);

    let node = NodeBuilder::new("message")
        .attr("offline", "1")
        .attr("from", "5551234567@s.whatsapp.net")
        .attr("id", "TEST123")
        .attr("t", "1772884671")
        .attr("type", "text")
        .build();

    client.process_node(node_to_owned_ref(node)).await;
    assert_eq!(
        client
            .offline_sync_metrics
            .processed_messages
            .load(Ordering::Acquire),
        1,
        "offline message should increment processed count"
    );
}

// Server pings: legacy child-element and WA Web xmlns-attribute formats
// (WAWebCommsHandleStanza); both need a pong or keepalive times out.

#[tokio::test]
async fn test_handle_iq_ping_with_child_element() {
    // Format 1: <iq type="get"><ping/></iq> — the legacy format with a <ping> child node.
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    let ping_node = NodeBuilder::new("iq")
        .attr("type", "get")
        .attr("from", SERVER_JID)
        .attr("id", "ping-child-1")
        .children([NodeBuilder::new("ping").build()])
        .build();

    let handled = client.handle_iq(&ping_node.as_node_ref()).await;
    assert!(
        handled,
        "handle_iq must recognize ping with <ping> child element"
    );
}

#[tokio::test]
async fn test_handle_iq_ping_with_xmlns_attribute() {
    // Format 2: <iq type="get" xmlns="urn:xmpp:ping"/> — the real WhatsApp Web format.
    // This is a self-closing IQ with NO children, only an xmlns attribute.
    // The server sends this format; failing to respond causes keepalive timeout cascade.
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    let ping_node = NodeBuilder::new("iq")
        .attr("type", "get")
        .attr("from", SERVER_JID)
        .attr("id", "ping-xmlns-1")
        .attr("xmlns", "urn:xmpp:ping")
        .build();

    let handled = client.handle_iq(&ping_node.as_node_ref()).await;
    assert!(
        handled,
        "handle_iq must recognize ping with xmlns=\"urn:xmpp:ping\" attribute (no children)"
    );
}

#[tokio::test]
async fn test_handle_iq_ping_with_both_child_and_xmlns() {
    // Edge case: node has BOTH a <ping> child AND xmlns="urn:xmpp:ping".
    // Should still be handled (OR condition).
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    let ping_node = NodeBuilder::new("iq")
        .attr("type", "get")
        .attr("from", SERVER_JID)
        .attr("id", "ping-both-1")
        .attr("xmlns", "urn:xmpp:ping")
        .children([NodeBuilder::new("ping").build()])
        .build();

    let handled = client.handle_iq(&ping_node.as_node_ref()).await;
    assert!(
        handled,
        "handle_iq must handle ping with both child and xmlns"
    );
}

#[tokio::test]
async fn test_handle_iq_ping_without_type_attr() {
    // WA Web pongs for any xmlns="urn:xmpp:ping" regardless of (or absent) type.
    // A ping with no type attr must still be answered, not dropped.
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    let ping_node = NodeBuilder::new("iq")
        .attr("from", SERVER_JID)
        .attr("id", "ping-notype-1")
        .attr("xmlns", "urn:xmpp:ping")
        .build();

    let handled = client.handle_iq(&ping_node.as_node_ref()).await;
    assert!(
        handled,
        "handle_iq must pong a urn:xmpp:ping IQ even without a type attribute"
    );
}

#[tokio::test]
async fn test_handle_iq_non_ping_returns_false() {
    // A type="get" IQ without ping child or xmlns should NOT be handled as ping.
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    let non_ping_node = NodeBuilder::new("iq")
        .attr("type", "get")
        .attr("from", SERVER_JID)
        .attr("id", "not-a-ping")
        .attr("xmlns", "some:other:namespace")
        .build();

    let handled = client.handle_iq(&non_ping_node.as_node_ref()).await;
    assert!(
        !handled,
        "handle_iq must NOT treat non-ping xmlns as a ping"
    );
}

#[tokio::test]
async fn test_handle_iq_ping_wrong_type_returns_false() {
    // xmlns="urn:xmpp:ping" but type="result" (not "get") — should NOT be handled as ping.
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    let result_node = NodeBuilder::new("iq")
        .attr("type", "result")
        .attr("from", SERVER_JID)
        .attr("id", "ping-result-1")
        .attr("xmlns", "urn:xmpp:ping")
        .build();

    let handled = client.handle_iq(&result_node.as_node_ref()).await;
    assert!(
        !handled,
        "handle_iq must NOT respond to type=\"result\" even with ping xmlns"
    );
}

// ── build_pong tests ──────────────────────────────────────────────

#[test]
fn test_build_pong_with_id() {
    let pong = build_pong("s.whatsapp.net".to_string(), Some("ping-123"));
    assert!(
        pong.attrs.get("id").is_some_and(|v| v == "ping-123"),
        "pong should include id when server ping has one"
    );
    assert!(pong.attrs.get("type").is_some_and(|v| v == "result"));
    assert!(pong.attrs.get("to").is_some_and(|v| v == "s.whatsapp.net"));
}

#[test]
fn test_build_pong_without_id() {
    let pong = build_pong("s.whatsapp.net".to_string(), None);
    assert!(
        !pong.attrs.contains_key("id"),
        "pong should NOT include id when server ping has none"
    );
    assert!(pong.attrs.get("type").is_some_and(|v| v == "result"));
}

#[test]
fn test_encrypt_identity_notification_omits_type() {
    let node = NodeBuilder::new("notification")
        .attr("from", "186303081611421@lid")
        .attr("id", "4128735301")
        .attr("type", "encrypt")
        .children([NodeBuilder::new("identity").build()])
        .build();

    assert!(
        is_encrypt_notification(&node.as_node_ref()),
        "identity-change notification ACK must omit type to match WA Web"
    );
}

/// Every `<notification type="encrypt">` acks without a `type`, not just the
/// identity-change one. The three WA Web handlers this mirrors are named at
/// `encode_ack_bytes`.
#[test]
fn test_encrypt_count_and_digest_notifications_also_omit_type() {
    for child in ["count", "pq_count", "digest"] {
        let node = NodeBuilder::new("notification")
            .attr("from", "s.whatsapp.net")
            .attr("id", "4128735302")
            .attr("type", "encrypt")
            .children([NodeBuilder::new(child).build()])
            .build();

        let ack = build_ack_node(&node.as_node_ref(), None).expect("ack");
        assert!(
            ack.attrs.get("type").is_none(),
            "<{child}> encrypt notification ack must omit type to match WA Web"
        );
    }
}

#[test]
fn test_device_notification_is_not_an_encrypt_notification() {
    let node = NodeBuilder::new("notification")
        .attr("from", "186303081611421@lid")
        .attr("id", "269488578")
        .attr("type", "devices")
        .children([NodeBuilder::new("remove").build()])
        .build();

    assert!(
        !is_encrypt_notification(&node.as_node_ref()),
        "device notification is not an encrypt notification"
    );
}

#[test]
fn test_build_ack_node_for_message_preserves_type_and_includes_from() {
    // Generic message acknowledgements echo the stanza type and identify the
    // local device in `from`.
    let incoming = NodeBuilder::new("message")
        .attr("from", "120363161500776365@g.us")
        .attr("id", "A5791A5392EF60E3FB0670098DE010D4")
        .attr("type", "text")
        .attr("participant", "181531758878822@lid")
        .build();
    let own_device_pn: Jid = "155500012345:48@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let ack = build_ack_node(&incoming.as_node_ref(), Some(&own_device_pn))
        .expect("message ack should be buildable");

    assert_eq!(ack.tag, "ack");
    // Use PartialEq<str> on NodeValue — works for both String and Jid variants
    // without allocation, so tests don't depend on internal representation.
    assert!(ack.attrs.get("class").is_some_and(|v| v == "message"));
    assert!(
        ack.attrs
            .get("to")
            .is_some_and(|v| v == "120363161500776365@g.us")
    );
    assert!(
        ack.attrs
            .get("from")
            .is_some_and(|v| v == "155500012345:48@s.whatsapp.net")
    );
    assert!(
        ack.attrs
            .get("participant")
            .is_some_and(|v| v == "181531758878822@lid")
    );
    assert!(
        ack.attrs.get("type").is_some_and(|v| v == "text"),
        "message ACK must echo its explicit type"
    );
}

#[test]
fn test_build_ack_node_for_identity_change_omits_type_and_from() {
    let incoming = NodeBuilder::new("notification")
        .attr("from", "186303081611421@lid")
        .attr("id", "4128735301")
        .attr("type", "encrypt")
        .children([NodeBuilder::new("identity").build()])
        .build();
    let own_device_pn: Jid = "155500012345:48@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let ack = build_ack_node(&incoming.as_node_ref(), Some(&own_device_pn))
        .expect("notification ack should be buildable");

    assert!(ack.attrs.get("class").is_some_and(|v| v == "notification"));
    assert!(
        !ack.attrs.contains_key("type"),
        "identity-change notification ACK must omit type"
    );
    assert!(
        !ack.attrs.contains_key("from"),
        "notification ACKs should not include our device PN"
    );
}

#[test]
fn test_build_ack_node_for_receipt_with_type_echoes_type() {
    // Receipt acks should echo the type attribute when present (e.g. "read", "played").
    let incoming = NodeBuilder::new("receipt")
        .attr("from", "156535032389744@lid")
        .attr("id", "RCPT-WITH-TYPE")
        .attr("type", "read")
        .build();
    let own_device_pn: Jid = "155500012345:48@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let ack = build_ack_node(&incoming.as_node_ref(), Some(&own_device_pn))
        .expect("receipt ack should be buildable");

    assert!(ack.attrs.get("class").is_some_and(|v| v == "receipt"));
    assert!(
        ack.attrs.get("type").is_some_and(|v| v == "read"),
        "receipt ACK must echo the type attribute when present"
    );
    assert!(
        !ack.attrs.contains_key("from"),
        "receipt ACKs should not include our device PN"
    );
}

#[test]
fn test_build_ack_node_drops_participant_when_equal_to_from() {
    // WAWebReceiptAck: `participant: r && r !== e ? DEVICE_JID(r) : DROP_ATTR`.
    // When the incoming stanza carries participant == from (redundant),
    // the ack must not echo it.
    let incoming = NodeBuilder::new("receipt")
        .attr("from", "156535032389744@lid")
        .attr("participant", "156535032389744@lid")
        .attr("id", "RCPT-PARTICIPANT-EQ-FROM")
        .build();
    let own_device_pn: Jid = "155500012345:48@s.whatsapp.net".parse().unwrap();

    let ack =
        build_ack_node(&incoming.as_node_ref(), Some(&own_device_pn)).expect("ack should build");
    assert!(
        !ack.attrs.contains_key("participant"),
        "ack must drop participant when it duplicates `to` (the flipped from); got {:?}",
        ack.attrs.get("participant")
    );
}

#[test]
fn test_build_ack_node_keeps_participant_when_distinct_from_from() {
    // Group receipt: participant = sender (user), from = group jid; must be kept.
    let incoming = NodeBuilder::new("receipt")
        .attr("from", "120363098765432100@g.us")
        .attr("participant", "5511999999999@s.whatsapp.net")
        .attr("id", "RCPT-GROUP")
        .build();
    let own_device_pn: Jid = "155500012345:48@s.whatsapp.net".parse().unwrap();

    let ack =
        build_ack_node(&incoming.as_node_ref(), Some(&own_device_pn)).expect("ack should build");
    assert!(
        ack.attrs
            .get("participant")
            .is_some_and(|v| v == "5511999999999@s.whatsapp.net"),
        "ack must keep participant when it differs from `to`"
    );
}

#[test]
fn test_build_ack_node_for_receipt_without_type_omits_type() {
    // Delivery receipts have no type attribute — the ack must also omit it.
    // Sending type="delivery" in the ack causes stream:error disconnections.
    let incoming = NodeBuilder::new("receipt")
        .attr("from", "156535032389744@lid")
        .attr("id", "RCPT-NO-TYPE")
        .build();
    let own_device_pn: Jid = "155500012345:48@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let ack = build_ack_node(&incoming.as_node_ref(), Some(&own_device_pn))
        .expect("receipt ack should be buildable");

    assert!(ack.attrs.get("class").is_some_and(|v| v == "receipt"));
    assert!(
        !ack.attrs.contains_key("type"),
        "receipt ACK must NOT contain type when the incoming receipt has no type attribute"
    );
    assert!(
        !ack.attrs.contains_key("from"),
        "receipt ACKs should not include our device PN"
    );
}

#[test]
fn test_build_ack_node_for_message_with_recipient_preserves_recipient() {
    // Peer / hosted-companion / LID-routed messages carry `recipient`.
    // The server uses it to route the ack back to the origin device;
    // without it the stream is torn down with <stream:error><ack/></stream:error>.
    let incoming = NodeBuilder::new("message")
        .attr("from", "166361967902821@lid")
        .attr("id", "2A32F960553696093D99")
        .attr("type", "text")
        .attr("recipient", "146991363395800@lid")
        .build();
    let own_device_pn: Jid = "155500012345:48@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let ack = build_ack_node(&incoming.as_node_ref(), Some(&own_device_pn))
        .expect("message ack should be buildable");

    assert!(ack.attrs.get("class").is_some_and(|v| v == "message"));
    assert!(
        ack.attrs
            .get("recipient")
            .is_some_and(|v| v == "146991363395800@lid"),
        "message ACK must echo the incoming `recipient` attribute"
    );
}

#[test]
fn test_build_ack_node_for_receipt_with_recipient_preserves_recipient() {
    // Receipt acks must also echo `recipient` when the incoming carries it.
    let incoming = NodeBuilder::new("receipt")
        .attr("from", "120363098765432100@g.us")
        .attr("id", "RCPT-WITH-RECIPIENT")
        .attr("type", "read")
        .attr("recipient", "242395589390497@lid")
        .build();
    let own_device_pn: Jid = "155500012345:48@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let ack = build_ack_node(&incoming.as_node_ref(), Some(&own_device_pn))
        .expect("receipt ack should be buildable");

    assert!(ack.attrs.get("class").is_some_and(|v| v == "receipt"));
    assert!(
        ack.attrs
            .get("recipient")
            .is_some_and(|v| v == "242395589390497@lid"),
        "receipt ACK must echo the incoming `recipient` attribute"
    );
}

#[test]
fn test_build_ack_node_for_message_without_recipient_omits_recipient() {
    // Regression guard: never synthesise a `recipient` field if the
    // incoming stanza did not carry one — server would reject the ack.
    let incoming = NodeBuilder::new("message")
        .attr("from", "120363161500776365@g.us")
        .attr("id", "A5791A5392EF60E3FB06")
        .attr("type", "text")
        .attr("participant", "181531758878822@lid")
        .build();
    let own_device_pn: Jid = "155500012345:48@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let ack = build_ack_node(&incoming.as_node_ref(), Some(&own_device_pn))
        .expect("message ack should be buildable");

    assert!(
        !ack.attrs.contains_key("recipient"),
        "ACK must NOT add `recipient` when the incoming stanza has none"
    );
}

#[test]
fn test_encode_ack_bytes_roundtrip_recipient() {
    // Exercises the real wire encoder (`encode_ack_bytes`), not just the
    // `build_ack_node` test mirror: serialize, decode the bytes back, and
    // assert the parsed ACK echoes `recipient` when present and omits it
    // when absent. Guards against the two builders silently diverging.
    let own_device_pn: Jid = "155500012345:48@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let with_recipient = NodeBuilder::new("message")
        .attr("from", "166361967902821@lid")
        .attr("id", "2A32F960553696093D99")
        .attr("type", "text")
        .attr("recipient", "146991363395800@lid")
        .build();
    let buf = encode_ack_bytes(
        &with_recipient.as_node_ref(),
        Some(&own_device_pn),
        AckParticipantPolicy::Preserve,
    )
    .expect("encode_ack_bytes should produce bytes");
    let decoded =
        wacore_binary::marshal::unmarshal_packed_ref(&buf).expect("encoded ack should decode");
    assert_eq!(decoded.tag, "ack");
    assert!(
        decoded
            .get_attr("class")
            .is_some_and(|v| v.as_str() == "message"),
        "decoded ack must have class=message"
    );
    assert!(
        decoded
            .get_attr("recipient")
            .is_some_and(|v| v.as_str() == "146991363395800@lid"),
        "encode_ack_bytes must echo `recipient` onto the wire"
    );
    assert!(
        decoded
            .get_attr("type")
            .is_some_and(|value| value.as_str() == "text"),
        "generic message ACK must echo its explicit type"
    );

    let without_recipient = NodeBuilder::new("message")
        .attr("from", "120363161500776365@g.us")
        .attr("id", "A5791A5392EF60E3FB06")
        .attr("type", "text")
        .attr("participant", "181531758878822@lid")
        .build();
    let buf = encode_ack_bytes(
        &without_recipient.as_node_ref(),
        Some(&own_device_pn),
        AckParticipantPolicy::Preserve,
    )
    .expect("encode_ack_bytes should produce bytes");
    let decoded =
        wacore_binary::marshal::unmarshal_packed_ref(&buf).expect("encoded ack should decode");
    assert!(
        decoded.get_attr("recipient").is_none(),
        "encode_ack_bytes must not synthesise `recipient` when absent"
    );
}

#[test]
fn test_encode_ack_bytes_requires_public_response_inputs() {
    let without_id = NodeBuilder::new("receipt")
        .attr("from", "12025550111@s.whatsapp.net")
        .build();
    assert!(matches!(
        encode_ack_bytes(
            &without_id.as_node_ref(),
            None,
            AckParticipantPolicy::Preserve,
        ),
        Err(crate::features::StanzaResponseError::MissingAttribute("id"))
    ));

    let empty_id = NodeBuilder::new("receipt")
        .attr("id", "")
        .attr("from", "12025550111@s.whatsapp.net")
        .build();
    assert!(matches!(
        encode_ack_bytes(
            &empty_id.as_node_ref(),
            None,
            AckParticipantPolicy::Preserve,
        ),
        Err(crate::features::StanzaResponseError::MissingAttribute("id"))
    ));

    let without_from = NodeBuilder::new("receipt")
        .attr("id", "MISSING-FROM")
        .build();
    assert!(matches!(
        encode_ack_bytes(
            &without_from.as_node_ref(),
            None,
            AckParticipantPolicy::Preserve,
        ),
        Err(crate::features::StanzaResponseError::MissingAttribute(
            "from"
        ))
    ));

    let empty_from = NodeBuilder::new("receipt")
        .attr("id", "EMPTY-FROM")
        .attr("from", "")
        .build();
    assert!(matches!(
        encode_ack_bytes(
            &empty_from.as_node_ref(),
            None,
            AckParticipantPolicy::Preserve,
        ),
        Err(crate::features::StanzaResponseError::MissingAttribute(
            "from"
        ))
    ));

    let message = NodeBuilder::new("message")
        .attr("id", "MISSING-IDENTITY")
        .attr("from", "12025550111@s.whatsapp.net")
        .build();
    assert!(matches!(
        encode_ack_bytes(&message.as_node_ref(), None, AckParticipantPolicy::Preserve,),
        Err(crate::features::StanzaResponseError::MissingLocalIdentity)
    ));
}

#[test]
fn test_encode_ack_bytes_preserves_specialized_receipt_rules() {
    let from: Jid = "12025550111@s.whatsapp.net".parse().unwrap();
    let receipt = NodeBuilder::new("receipt")
        .attr("id", "RECEIPT-ACK")
        .attr("from", &from)
        .attr("participant", "12025550111@s.whatsapp.net")
        .attr("type", "retry")
        .build();
    let bytes = encode_ack_bytes(
        &receipt.as_node_ref(),
        None,
        AckParticipantPolicy::OmitReceiptDestinationDuplicate,
    )
    .expect("complete receipt should produce an ack");
    let ack = wacore_binary::marshal::unmarshal_packed_ref(&bytes)
        .expect("encoded receipt ack should decode");

    assert!(
        ack.get_attr("class")
            .is_some_and(|value| value.as_str() == "receipt")
    );
    assert!(
        ack.get_attr("type")
            .is_some_and(|value| value.as_str() == "retry")
    );
    assert!(
        ack.get_attr("participant").is_none(),
        "receipt ack must omit a participant that duplicates its destination"
    );
    assert!(ack.get_attr("from").is_none());

    let group_receipt = NodeBuilder::new("receipt")
        .attr("id", "GROUP-RECEIPT-ACK")
        .attr("from", "120363098765432100@g.us")
        .attr("participant", "12025550111:7@s.whatsapp.net")
        .build();
    let bytes = encode_ack_bytes(
        &group_receipt.as_node_ref(),
        None,
        AckParticipantPolicy::OmitReceiptDestinationDuplicate,
    )
    .expect("group receipt should produce an ack");
    let ack = wacore_binary::marshal::unmarshal_packed_ref(&bytes)
        .expect("encoded group receipt ack should decode");
    assert!(
        ack.get_attr("participant")
            .is_some_and(|value| value.as_str() == "12025550111:7@s.whatsapp.net"),
        "receipt ack must preserve a participant distinct from its destination"
    );

    let generic = NodeBuilder::new("message")
        .attr("id", "MESSAGE-ACK")
        .attr("from", "12025550111@s.whatsapp.net")
        .attr("participant", &from)
        .build();
    let bytes = encode_ack_bytes(
        &generic.as_node_ref(),
        Some(&from),
        AckParticipantPolicy::Preserve,
    )
    .expect("complete message should produce an ack");
    let ack = wacore_binary::marshal::unmarshal_packed_ref(&bytes)
        .expect("encoded message ack should decode");
    assert!(
        ack.get_attr("participant")
            .is_some_and(|value| value.as_str() == "12025550111@s.whatsapp.net"),
        "generic ack must not inherit the receipt-only participant rule"
    );
}

#[test]
fn test_encode_ack_bytes_compares_jid_participants_by_display() {
    let from = Jid {
        user: "12025550111".into(),
        server: wacore_binary::Server::Hosted,
        agent: 1,
        device: 7,
        integrator: 0,
    };
    let participant = Jid {
        agent: 2,
        ..from.clone()
    };
    assert_eq!(from.to_string(), participant.to_string());

    let receipt = NodeBuilder::new("receipt")
        .attr("id", "DISPLAY-EQUIVALENT-PARTICIPANT")
        .attr("from", &from)
        .attr("participant", &participant)
        .build();
    let bytes = encode_ack_bytes(
        &receipt.as_node_ref(),
        None,
        AckParticipantPolicy::OmitReceiptDestinationDuplicate,
    )
    .expect("complete receipt should produce an ack");
    let ack = wacore_binary::marshal::unmarshal_packed_ref(&bytes)
        .expect("encoded receipt ack should decode");

    assert!(
        ack.get_attr("participant").is_none(),
        "receipt ack must omit display-equivalent participant JIDs"
    );
}

#[test]
fn test_encode_ack_bytes_drops_encrypt_identity_notification_type() {
    let notification = NodeBuilder::new("notification")
        .attr("id", "IDENTITY-NOTIFICATION")
        .attr("from", "12025550111@s.whatsapp.net")
        .attr("type", "encrypt")
        .children([NodeBuilder::new("identity").build()])
        .build();
    let bytes = encode_ack_bytes(
        &notification.as_node_ref(),
        None,
        AckParticipantPolicy::Preserve,
    )
    .expect("complete notification should produce an ack");
    let ack = wacore_binary::marshal::unmarshal_packed_ref(&bytes)
        .expect("encoded notification ack should decode");

    assert!(
        ack.get_attr("class")
            .is_some_and(|value| value.as_str() == "notification")
    );
    assert!(ack.get_attr("type").is_none());
    assert!(ack.get_attr("from").is_none());
}

#[test]
fn test_encode_ack_bytes_preserves_call_class_and_type() {
    let call = NodeBuilder::new("call")
        .attr("id", "CALL-ACK")
        .attr("from", "12025550111@s.whatsapp.net")
        .attr("type", "offer_notice")
        .build();
    let bytes = encode_ack_bytes(&call.as_node_ref(), None, AckParticipantPolicy::Preserve)
        .expect("complete call should produce an ack");
    let ack = wacore_binary::marshal::unmarshal_packed_ref(&bytes)
        .expect("encoded call ack should decode");

    assert!(
        ack.get_attr("class")
            .is_some_and(|value| value.as_str() == "call")
    );
    assert!(
        ack.get_attr("type")
            .is_some_and(|value| value.as_str() == "offer_notice")
    );
    assert!(ack.get_attr("from").is_none());
}

/// Own-account fan-out ack must address back to the original `from` (own
/// LID) echoing `recipient`, not to the chat. Guards against regressing to
/// the chat-addressed `build_nack_node` style.
#[test]
fn test_message_ack_source_node_own_device_addressing() {
    use crate::types::message::{MessageInfo, MessageSource};
    // Own-account branch: sender == `from` (device-qualified), chat is the
    // device-stripped recipient. `to` must come from sender, not chat.
    let info = MessageInfo {
        id: "AC055553E56A2C12DE592DAD6353C477".into(),
        source: MessageSource {
            sender: "236395184570386@lid".parse().expect("sender"),
            chat: "156535032389744@lid".parse().expect("chat"),
            recipient: Some("156535032389744@lid".parse().expect("recipient")),
            is_group: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let own_device_pn: Jid = "559984726662:95@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let source = message_ack_source_node(&info, None);
    let built = build_ack_node(&source.as_node_ref(), Some(&own_device_pn))
        .expect("message ack should be buildable");

    assert!(built.attrs.get("class").is_some_and(|v| v == "message"));
    assert!(
        built
            .attrs
            .get("to")
            .is_some_and(|v| v == "236395184570386@lid"),
        "ack `to` must be the original `from` (own LID), not the chat"
    );
    assert!(
        built
            .attrs
            .get("recipient")
            .is_some_and(|v| v == "156535032389744@lid"),
        "ack must echo `recipient` so the server can route/clear it"
    );
    assert!(
        !built.attrs.contains_key("type"),
        "message-class acks never carry a `type`"
    );
}

/// Common incoming DM from another user: `to` is the device-qualified
/// sender, with no `recipient`/`participant` synthesised.
#[test]
fn test_message_ack_source_node_incoming_dm_addressing() {
    use crate::types::message::{MessageInfo, MessageSource};
    let info = MessageInfo {
        id: "MSGID".into(),
        source: MessageSource {
            sender: "5511999998888:3@s.whatsapp.net".parse().expect("sender"),
            chat: "5511999998888@s.whatsapp.net".parse().expect("chat"),
            is_group: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let own_device_pn: Jid = "559984726662:95@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let source = message_ack_source_node(&info, None);
    let built = build_ack_node(&source.as_node_ref(), Some(&own_device_pn))
        .expect("dm ack should be buildable");

    assert!(
        built
            .attrs
            .get("to")
            .is_some_and(|v| v == "5511999998888:3@s.whatsapp.net"),
        "ack `to` must be the device-qualified sender (the original `from`)"
    );
    assert!(!built.attrs.contains_key("recipient"));
    assert!(!built.attrs.contains_key("participant"));
}

/// status@broadcast (is_group=true in the parser) addresses the ack to the
/// status chat, with the sender as participant, not to the sender.
#[test]
fn test_message_ack_source_node_status_addressing() {
    use crate::types::message::{MessageInfo, MessageSource};
    let info = MessageInfo {
        id: "STATUSMSG".into(),
        source: MessageSource {
            chat: "status@broadcast".parse().expect("status chat"),
            sender: "181531758878822@lid".parse().expect("participant"),
            is_group: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let own_device_pn: Jid = "559984726662:95@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let source = message_ack_source_node(&info, None);
    let built = build_ack_node(&source.as_node_ref(), Some(&own_device_pn))
        .expect("status ack should be buildable");

    assert!(
        built
            .attrs
            .get("to")
            .is_some_and(|v| v == "status@broadcast"),
        "status ack `to` must be the status chat, not the sender"
    );
    assert!(
        built
            .attrs
            .get("participant")
            .is_some_and(|v| v == "181531758878822@lid"),
        "status ack must preserve the sending participant"
    );
}

/// Group failure ack: `to` is the group, `participant` is preserved.
#[test]
fn test_message_ack_source_node_group_addressing() {
    use crate::types::message::{MessageInfo, MessageSource};
    // Group branch: chat == group `from`, sender == participant.
    let info = MessageInfo {
        id: "GROUPMSGID".into(),
        source: MessageSource {
            chat: "120363011111111111@g.us".parse().expect("group"),
            sender: "181531758878822@lid".parse().expect("participant"),
            is_group: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let own_device_pn: Jid = "559984726662:95@s.whatsapp.net"
        .parse()
        .expect("own device PN JID should parse");

    let source = message_ack_source_node(&info, None);
    let built = build_ack_node(&source.as_node_ref(), Some(&own_device_pn))
        .expect("group message ack should be buildable");

    assert!(
        built
            .attrs
            .get("to")
            .is_some_and(|v| v == "120363011111111111@g.us"),
        "group ack `to` must be the group JID"
    );
    assert!(
        built
            .attrs
            .get("participant")
            .is_some_and(|v| v == "181531758878822@lid"),
        "group ack must preserve the sending `participant`"
    );
}

/// Smoke test: server ping with xmlns but no id attribute is handled.
#[tokio::test]
async fn test_handle_iq_ping_without_id() {
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Server ping without id — real format observed in production logs
    let ping_node = NodeBuilder::new("iq")
        .attr("type", "get")
        .attr("from", SERVER_JID)
        .attr("xmlns", "urn:xmpp:ping")
        .build();

    let handled = client.handle_iq(&ping_node.as_node_ref()).await;
    assert!(
        handled,
        "handle_iq must recognize ping without id attribute"
    );
}

// ── fibonacci_backoff tests ────────────────────────────────────────

#[test]
fn test_fibonacci_backoff_sequence() {
    // WA Web: first=1000, second=1000 → 1,1,2,3,5,8,13,21,34,55,89,144...s
    // We test base values without jitter by checking the range (±10%).
    let expected_base_ms = [1000, 1000, 2000, 3000, 5000, 8000, 13000, 21000];
    for (attempt, &base) in expected_base_ms.iter().enumerate() {
        let delay = fibonacci_backoff(attempt as u32);
        let ms = delay.as_millis() as u64;
        let low = base - base / 10;
        let high = base + base / 10;
        assert!(
            ms >= low && ms <= high,
            "attempt {attempt}: expected {low}..={high}ms, got {ms}ms"
        );
    }
}

#[test]
fn test_fibonacci_backoff_max_900s() {
    // After many attempts, should cap at 900s (±10%)
    let delay = fibonacci_backoff(100);
    let ms = delay.as_millis() as u64;
    assert!(
        ms <= 990_000,
        "should never exceed 900s + 10% jitter, got {ms}ms"
    );
    assert!(
        ms >= 810_000,
        "should be at least 900s - 10% jitter, got {ms}ms"
    );
}

/// The sequence stops changing at the cap, so the work of computing it must
/// stop there too. The counter feeding this is only reset by a connection that
/// stays up 30 s, so on a link that flaps for weeks it is the one input here
/// with no natural bound.
#[test]
fn fibonacci_backoff_stops_at_the_cap_instead_of_counting_out_the_attempt() {
    let capped = fibonacci_backoff(20);
    let far_past_the_cap = fibonacci_backoff(u32::MAX);
    for (label, delay) in [
        ("attempt 20", capped),
        ("attempt u32::MAX", far_past_the_cap),
    ] {
        let ms = delay.as_millis() as u64;
        assert!(
            (810_000..=990_000).contains(&ms),
            "{label} should be the 900s cap (±10% jitter), got {ms}ms"
        );
    }
}

/// The counter itself saturates, so a month of flapping cannot run it up (or,
/// with the 429 handler adding five at a time, wrap it). The delay is pinned at
/// the cap long before the ceiling, so nothing about the schedule moves.
#[test]
fn reconnect_attempts_saturate_at_the_ceiling() {
    assert_eq!(next_backoff_attempt(0), 1);
    assert_eq!(
        next_backoff_attempt(MAX_BACKOFF_ATTEMPTS - 1),
        MAX_BACKOFF_ATTEMPTS
    );
    assert_eq!(
        next_backoff_attempt(MAX_BACKOFF_ATTEMPTS),
        MAX_BACKOFF_ATTEMPTS
    );
    assert_eq!(next_backoff_attempt(u32::MAX), MAX_BACKOFF_ATTEMPTS);
    const {
        assert!(
            MAX_BACKOFF_ATTEMPTS > 17,
            "the ceiling must sit past the attempt at which the delay reaches \
             its cap, so saturating never changes a wait"
        )
    };
}

#[test]
fn test_fibonacci_backoff_first_attempt_is_1s() {
    let delay = fibonacci_backoff(0);
    let ms = delay.as_millis() as u64;
    assert!(
        (900..=1100).contains(&ms),
        "first attempt should be ~1s (±10%), got {ms}ms"
    );
}

// ── connection stability / backoff reset (WA Web resetDelay) ────────

#[test]
fn should_reset_backoff_requires_uptime_window_and_no_penalty() {
    let start = wacore::time::Instant::ZERO + Duration::from_secs(1_000);
    let window = Client::STABLE_CONNECTION_RESET;
    let stable = start + window;
    // Never authenticated this cycle → not stable, whatever the clock says.
    assert!(!should_reset_backoff(None, stable, false));
    // Authenticated but dropped inside the 30s window → keep escalating.
    assert!(!should_reset_backoff(
        Some(start),
        start + window - Duration::from_millis(1),
        false
    ));
    // Survived the full window with no penalty → reset the backoff.
    assert!(should_reset_backoff(Some(start), stable, false));
    assert!(should_reset_backoff(
        Some(start),
        start + Duration::from_secs(60),
        false
    ));
    // An explicit penalty (429 / manual reconnect) survives even a stable
    // connection (WA Web cancelReset).
    assert!(!should_reset_backoff(Some(start), stable, true));
    assert!(!should_reset_backoff(
        Some(start),
        start + Duration::from_secs(60),
        true
    ));
}

/// The stability window is real elapsed time: a connection one second old is
/// not thirty seconds stable, so the guard against a flapping server holds.
///
/// This is the window's arithmetic, not the clock-jump regression. A wall-clock
/// reading can no longer reach this predicate at all, because `connected_at` is
/// an `Instant` and the compiler rejects a millisecond timestamp in its place;
/// what pins the anchor itself to the monotonic clock is
/// `wire_bookkeeping_reads_the_clock_only_where_a_value_is_used`.
#[test]
fn only_elapsed_time_opens_the_stability_window() {
    let connected_at = wacore::time::Instant::now();
    let a_moment_later = connected_at + Duration::from_secs(1);
    assert!(!should_reset_backoff(
        Some(connected_at),
        a_moment_later,
        false
    ));
    // Real elapsed time still resets it.
    assert!(should_reset_backoff(
        Some(connected_at),
        connected_at + Client::STABLE_CONNECTION_RESET,
        false
    ));
}

// ── stream error tests ─────────────────────────────────────────────

#[tokio::test]
async fn test_stream_error_401_disables_reconnect() {
    let client = create_offline_sync_test_client().await;
    let node = NodeBuilder::new("stream:error").attr("code", "401").build();
    client.handle_stream_error(&node.as_node_ref()).await;
    assert!(
        !client.session_state.load(Ordering::Relaxed),
        "401 should disable auto-reconnect"
    );
    assert_eq!(
        client
            .protocol_terminal_reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref(),
        Some(&ProtocolTerminalReason::StreamErrorCode(401))
    );
}

#[tokio::test]
async fn test_stream_error_409_disables_reconnect() {
    let client = create_offline_sync_test_client().await;
    let node = NodeBuilder::new("stream:error").attr("code", "409").build();
    client.handle_stream_error(&node.as_node_ref()).await;
    assert!(
        !client.session_state.load(Ordering::Relaxed),
        "409 should disable auto-reconnect"
    );
}

#[tokio::test]
async fn test_stream_error_429_keeps_reconnect_with_backoff() {
    let client = create_offline_sync_test_client().await;
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    let before = client.reconnect_errors(Ordering::Relaxed);
    let node = NodeBuilder::new("stream:error").attr("code", "429").build();
    client.handle_stream_error(&node.as_node_ref()).await;
    assert!(
        client.session_state.load(Ordering::Relaxed),
        "429 should keep auto-reconnect enabled"
    );
    assert!(
        !client.is_logged_in(),
        "429 must clear is_logged_in so sends bail before the server flags abuse"
    );
    assert!(
        !client.expected_session_disconnect(Ordering::Relaxed),
        "429 must not mark the disconnect as expected (auto-reconnect path)"
    );
    assert!(
        client.connection_shutdown_signal().is_fired(),
        "429 must retire the rate-limited socket itself, not wait for a peer \
         that may keep answering pings on the logged-out session"
    );
    assert_eq!(
        client.stream_error_code(),
        Some(Some(429)),
        "429 must report as an unexpected disconnect so the reconnect owes its backoff"
    );
    let after = client.reconnect_errors(Ordering::Relaxed);
    assert_eq!(
        after,
        before + 5,
        "429 should increase backoff by exactly 5: before={before}, after={after}"
    );
}

/// A rate-limited session parks the client for minutes; without an event the
/// only trace is the missing connection. WA Web has no 429 arm to copy here
/// (only 500..600 is special-cased), so this is our own `StreamError` contract
/// applied consistently, and the neighbours must keep their own events.
#[tokio::test]
async fn test_stream_error_429_dispatches_stream_error_event() {
    use wacore::types::events::{Event, EventHandler};

    let client = create_offline_sync_test_client().await;
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    let collector = Arc::new(crate::test_utils::TestEventCollector::default());
    client
        .subscribe_handler(collector.clone() as Arc<dyn EventHandler>)
        .detach();

    let node = NodeBuilder::new("stream:error")
        .attr("code", "429")
        .children([NodeBuilder::new("text")
            .attr("text", "rate-overlimit")
            .build()])
        .build();
    client.handle_stream_error(&node.as_node_ref()).await;

    let events = collector.events();
    let stream_errors: Vec<_> = events
        .iter()
        .filter_map(|event| match &**event {
            Event::StreamError(stream_error) => Some(stream_error),
            _ => None,
        })
        .collect();
    assert_eq!(
        stream_errors.len(),
        1,
        "429 must dispatch exactly one StreamError, got {events:?}"
    );
    assert_eq!(stream_errors[0].code, "429");
    let raw = stream_errors[0]
        .raw
        .as_ref()
        .expect("the stanza must ride along so the reason survives");
    assert_eq!(raw.tag, "stream:error");
    assert!(
        raw.get_optional_child("text").is_some(),
        "the raw stanza must keep the server's children, not just the code"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(**event, Event::LoggedOut(_) | Event::StreamReplaced(_))),
        "429 is not a logout or a replacement"
    );
}

/// The branches either side of 429 keep dispatching what they always did — a
/// regression here would look like the 429 event working while 516/409 lost
/// theirs.
#[tokio::test]
async fn test_stream_error_neighbours_keep_their_events() {
    use wacore::types::events::{Event, EventHandler};

    for (code, expect_logged_out) in [("516", true), ("401", true), ("409", false)] {
        let client = create_offline_sync_test_client().await;
        let collector = Arc::new(crate::test_utils::TestEventCollector::default());
        client
            .subscribe_handler(collector.clone() as Arc<dyn EventHandler>)
            .detach();

        let node = NodeBuilder::new("stream:error").attr("code", code).build();
        client.handle_stream_error(&node.as_node_ref()).await;

        let events = collector.events();
        let matched = events.iter().any(|event| {
            if expect_logged_out {
                matches!(**event, Event::LoggedOut(_))
            } else {
                matches!(**event, Event::StreamReplaced(_))
            }
        });
        assert!(matched, "{code} lost its event, got {events:?}");
        assert!(
            !events
                .iter()
                .any(|event| matches!(**event, Event::StreamError(_))),
            "{code} must not also report as a generic StreamError"
        );
    }
}

#[tokio::test]
async fn test_stream_error_503_keeps_reconnect() {
    use wacore::types::events::{Event, EventHandler};

    let client = create_offline_sync_test_client().await;
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    let collector = Arc::new(crate::test_utils::TestEventCollector::default());
    client
        .subscribe_handler(collector.clone() as Arc<dyn EventHandler>)
        .detach();

    let node = NodeBuilder::new("stream:error").attr("code", "503").build();
    client.handle_stream_error(&node.as_node_ref()).await;
    assert!(
        client.session_state.load(Ordering::Relaxed),
        "503 should keep auto-reconnect enabled"
    );
    assert!(
        !client.is_logged_in(),
        "503 must clear is_logged_in so sends bail against the dying socket"
    );
    assert!(
        !client.expected_session_disconnect(Ordering::Relaxed),
        "503 must not mark the disconnect as expected (auto-reconnect path)"
    );
    assert!(
        client.connection_shutdown_signal().is_fired(),
        "503 must close the socket itself (WA Web CLOSE_SOCKET for 500..600), \
         not wait for a teardown that may never come"
    );
    assert_eq!(
        client.stream_error_code(),
        Some(Some(503)),
        "503 must report as an unexpected disconnect, not swallow the event"
    );
    let events = collector.events();
    let stream_errors: Vec<_> = events
        .iter()
        .filter_map(|event| match &**event {
            Event::StreamError(stream_error) => Some(stream_error),
            _ => None,
        })
        .collect();
    assert_eq!(
        stream_errors.len(),
        1,
        "503 must dispatch exactly one StreamError, got {events:?}"
    );
    assert_eq!(stream_errors[0].code, "503");
    let raw = stream_errors[0]
        .raw
        .as_ref()
        .expect("503 StreamError must include the raw stanza");
    assert_eq!(raw.tag, "stream:error");
}

/// Every 5xx outside 515/516 closes the socket; the penalty for a repeated
/// 429 on one connection is paid once.
#[tokio::test]
async fn test_stream_error_500_closes_and_429_penalty_dedupes_per_generation() {
    let client = create_offline_sync_test_client().await;
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    let node = NodeBuilder::new("stream:error").attr("code", "500").build();
    client.handle_stream_error(&node.as_node_ref()).await;
    assert!(
        client.connection_shutdown_signal().is_fired(),
        "500 must close the socket"
    );
    assert!(
        !client.expected_session_disconnect(Ordering::Relaxed),
        "500 reconnect owes its backoff, not the expected-disconnect fast path"
    );

    let client = create_offline_sync_test_client().await;
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    let before = client.reconnect_errors(Ordering::Relaxed);
    let node = NodeBuilder::new("stream:error").attr("code", "429").build();
    client.handle_stream_error(&node.as_node_ref()).await;
    client.handle_stream_error(&node.as_node_ref()).await;
    client.handle_stream_error(&node.as_node_ref()).await;
    assert_eq!(
        client.reconnect_errors(Ordering::Relaxed),
        before + 5,
        "repeated 429 on one connection pays the penalty once"
    );
    // The next attempt re-arms the rate-limit steps (begin_attempt).
    client.set_backoff_penalty_for_test(false, Ordering::Relaxed);
    client.handle_stream_error(&node.as_node_ref()).await;
    assert_eq!(
        client.reconnect_errors(Ordering::Relaxed),
        before + 10,
        "a 429 on the next connection pays again"
    );
}

/// A desynced read counter fails every frame, ping replies included. One
/// failure must not disconnect (injected garbage is not a disconnect
/// button, and the counter not advancing lets the next legitimate frame
/// through), but a run of them recycles the connection instead of leaving
/// a zombie that sends fine and decrypts nothing. Unauthenticated bytes
/// also must not stamp receive activity, or the dead-socket watchdog
/// never fires.
#[tokio::test]
async fn test_consecutive_decrypt_failures_recycle_the_connection() {
    use crate::socket::NoiseSocket;
    use wacore::handshake::NoiseCipher;

    let client = create_offline_sync_test_client().await;
    let key = [0u8; 32];
    let noise_socket = NoiseSocket::new(
        Arc::new(crate::runtime_impl::TokioRuntime),
        Arc::new(crate::transport::mock::MockTransport),
        NoiseCipher::new(&key).unwrap(),
        NoiseCipher::new(&key).unwrap(),
    );
    let shutdown = client.connection_shutdown_signal();
    let mut decoder = wacore::framing::FrameDecoder::new();
    let mut failures = 0u32;
    let garbage = |count: usize| {
        let mut wire = Vec::new();
        for _ in 0..count {
            wire.extend(wacore::framing::encode_frame(&[0xDE, 0xAD], None).unwrap());
        }
        bytes::Bytes::from(wire)
    };

    // Four in a row: still connected, and no activity was stamped.
    let outcome = client
        .process_received_data(
            &mut decoder,
            &noise_socket,
            &shutdown,
            &mut failures,
            garbage(4),
        )
        .await;
    assert!(matches!(outcome, Ok(None)), "below the threshold");
    assert_eq!(failures, 4);
    assert!(
        client.stats.last_data_received().is_none(),
        "unauthenticated bytes must not cancel the dead-socket watchdog"
    );

    // A legitimate frame resets the run and stamps activity. Its plaintext
    // need not decode as a node; authentication is the proof of sync.
    let cipher = NoiseCipher::new(&key).unwrap();
    let mut packed = vec![0u8; 4];
    cipher
        .encrypt_in_place_with_counter(0, &mut packed)
        .unwrap();
    let outcome = client
        .process_received_data(
            &mut decoder,
            &noise_socket,
            &shutdown,
            &mut failures,
            bytes::Bytes::from(wacore::framing::encode_frame(&packed, None).unwrap()),
        )
        .await;
    assert!(matches!(outcome, Ok(None)), "legitimate frame");
    assert_eq!(failures, 0, "a success resets the consecutive run");
    assert!(client.stats.last_data_received().is_some());

    // Five in a row now declare the desync.
    let outcome = client
        .process_received_data(
            &mut decoder,
            &noise_socket,
            &shutdown,
            &mut failures,
            garbage(5),
        )
        .await;
    assert!(
        matches!(outcome, Err(node_io::ReadLoopError::DecryptDesync(5))),
        "threshold declares desync"
    );
}

#[tokio::test]
async fn test_stream_error_unknown_keeps_connection_alive() {
    // Unknown stream:error (no `code` attribute) must mirror whatsmeow's
    // default branch: log + dispatch event, but NOT mark this as an
    // expected disconnect. Setting that flag silently swallows the next
    // real disconnect and races the read loop into shutdown.
    let client = create_offline_sync_test_client().await;
    // Simulate an authenticated session before the stream error arrives.
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    let node = NodeBuilder::new("stream:error").build();
    client.handle_stream_error(&node.as_node_ref()).await;
    assert!(
        client.is_logged_in(),
        "unknown stream:error must NOT log the client out"
    );
    assert!(
        !client.expected_session_disconnect(Ordering::Relaxed),
        "unknown stream:error must not mark the disconnect as expected"
    );
    assert!(
        client.session_state.load(Ordering::Relaxed),
        "unknown stream:error must keep auto-reconnect enabled"
    );
}

#[tokio::test]
async fn test_stream_error_ack_shaped_does_not_force_shutdown() {
    // Server wraps per-stanza routing failures in `<stream:error><ack/>`
    // with no `code` attribute. Treat as informational, not as a fatal
    // stream teardown.
    let client = create_offline_sync_test_client().await;
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    let ack_child = NodeBuilder::new("ack")
        .attr("class", "message")
        .attr("type", "text")
        .attr("id", "2A32F960553696093D99")
        .build();
    let node = NodeBuilder::new("stream:error")
        .children([ack_child])
        .build();
    client.handle_stream_error(&node.as_node_ref()).await;
    assert!(
        client.is_logged_in(),
        "ack-shaped stream:error must NOT log the client out"
    );
    assert!(
        !client.expected_session_disconnect(Ordering::Relaxed),
        "ack-shaped stream:error must not mark the disconnect as expected"
    );
}

#[tokio::test]
async fn test_custom_cache_config_is_respected() {
    use crate::cache_config::{CacheConfig, CacheEntryConfig};
    use std::time::Duration;

    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );

    let custom_config = CacheConfig {
        group_cache: CacheEntryConfig::new(Some(Duration::from_secs(60)), 10),
        device_registry_cache: CacheEntryConfig::new(Some(Duration::from_secs(60)), 10),
        ..CacheConfig::default()
    };

    // Verify that constructing a client with a custom config does not panic
    // and the client is usable.
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .with_cache_config(custom_config)
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    assert!(!client.is_logged_in());
}

#[tokio::test]
async fn runtime_cache_config_propagates_nondefault_settings() {
    use crate::cache_config::{CacheEntryConfig, CacheStores, MsgSecretPolicy, MsgSecretRetention};
    use std::time::Duration;

    struct StubStore;
    #[async_trait::async_trait]
    impl crate::cache_store::CacheStore for StubStore {
        async fn get(&self, _: &str, _: &str) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
            Ok(None)
        }
        async fn set(
            &self,
            _: &str,
            _: &str,
            _: &[u8],
            _: Option<Duration>,
        ) -> crate::cache_store::CacheResult<()> {
            Ok(())
        }
        async fn delete(&self, _: &str, _: &str) -> crate::cache_store::CacheResult<()> {
            Ok(())
        }
        async fn clear(&self, _: &str) -> crate::cache_store::CacheResult<()> {
            Ok(())
        }
    }

    struct StubResolver;
    #[async_trait::async_trait]
    impl crate::cache_config::OriginalMessageResolver for StubResolver {
        async fn resolve_msg_secret(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Option<crate::MessageSecret> {
            Some(crate::MessageSecret::from_bytes([0xABu8; 32]))
        }
    }

    let store: Arc<dyn crate::cache_store::CacheStore> = Arc::new(StubStore);
    let resolver: Arc<dyn crate::cache_config::OriginalMessageResolver> = Arc::new(StubResolver);
    let config = CacheConfig {
        group_cache: CacheEntryConfig::new(Some(Duration::from_secs(60)), 10),
        recent_messages: CacheEntryConfig::new(Some(Duration::from_secs(300)), 64),
        sent_message_ttl_secs: 60,
        msg_secret_policy: MsgSecretPolicy::Full,
        msg_secret_retention: MsgSecretRetention {
            text: Duration::from_secs(7 * 86_400),
            poll_event: Duration::from_secs(7 * 86_400),
            bot: Duration::from_secs(7 * 86_400),
        },
        seed_msg_secrets_from_history: false,
        original_message_resolver: Some(Arc::clone(&resolver)),
        msg_secret_resolver_timeout: Duration::from_secs(1),
        cache_stores: CacheStores {
            group_cache: Some(Arc::clone(&store)),
            ..Default::default()
        },
        ..CacheConfig::default()
    };
    let client = crate::test_utils::create_test_client_with_config(
        "runtime_config_propagates",
        Arc::new(MockHttpClient),
        config,
    )
    .await;

    assert_eq!(client.cache_config.group_cache.capacity, 10);
    assert_eq!(
        client.cache_config.group_cache.timeout,
        Some(Duration::from_secs(60))
    );
    assert!(
        client.cache_config.group_cache_store.is_some(),
        "custom group-cache store must be retained for lazy init"
    );
    assert!(client.cache_config.recent_messages_enabled);
    assert_eq!(client.cache_config.sent_message_ttl_secs, 60);
    assert_eq!(client.cache_config.msg_secret_policy, MsgSecretPolicy::Full);
    assert_eq!(
        client.cache_config.msg_secret_retention.text,
        Duration::from_secs(7 * 86_400)
    );
    assert!(!client.cache_config.seed_msg_secrets_from_history);
    assert!(client.cache_config.original_message_resolver.is_some());
    assert_eq!(
        client.cache_config.msg_secret_resolver_timeout,
        Duration::from_secs(1)
    );
    // Lazy init must reuse the retained store, not build a local cache.
    let _ = client.get_group_cache();
    assert!(client.initialized_group_cache().is_some());
}

#[tokio::test]
async fn runtime_cache_config_honors_disabled_recent_cache() {
    let client = crate::test_utils::create_test_client_with_config(
        "runtime_config_recent_disabled",
        Arc::new(MockHttpClient),
        CacheConfig::default(),
    )
    .await;
    assert!(
        !client.cache_config.recent_messages_enabled,
        "default capacity 0 must surface as disabled"
    );
    let chat: Jid = "120363000000000099@g.us".parse().unwrap();
    assert!(
        client.peek_recent_message(&chat, "MISSING").await.is_none(),
        "disabled L1 must fall through to the DB miss path"
    );
}

/// Pin the saving from retaining only `RuntimeCacheConfig` in the whole test
/// client. Comparing the config types alone misses padding between fields.
/// See [layout budgets](../../agent_docs/testing.md) before changing the base.
#[test]
fn client_size_pins_runtime_cache_config_saving() {
    use std::mem::size_of;

    fn mutex_overhead<T>() -> usize {
        size_of::<std::sync::Mutex<T>>() - size_of::<T>()
    }

    // The old Linux base of 3208 B included two 32 B waiter registries and
    // 80 B of mutex overhead. Keep the protected data in the fixed budget.
    let mut expected = 3064
        + size_of::<Arc<NodeWaiterEntries<OwnedNodeRef>>>()
        + size_of::<Arc<NodeWaiterEntries<Node>>>()
        + size_of::<std::sync::Mutex<HashMap<String, crate::features::MediaReuploadInFlight>>>()
        + size_of::<subsystem::Subsystems>()
        + size_of::<crate::handlers::call::pending_offers::PendingOffers>()
        + size_of::<crate::retry::HistoryPayloadRegistryCell>()
        + size_of::<Option<Arc<dyn crate::ConnectAdmission>>>();
    // Eight word-aligned payloads share the same mutex overhead in
    // connection_shutdown, message_processing_semaphore, offline_receipt_buffer,
    // inbound_commit_batch, dispatched_messages, pending_device_sync,
    // pending_group_device_resync and saver_handle. The two 4-byte-aligned
    // payloads below cost less to wrap on Windows. The pending_device_sync
    // slot stays at its old Mutex<HashSet<Jid>> size in the base and is
    // converted to the current representation by the derived term below.
    expected += 8 * mutex_overhead::<usize>()
        + mutex_overhead::<Option<ProtocolTerminalReason>>()
        + mutex_overhead::<Option<wacore::types::events::AppVersionFallback>>();
    expected = expected
        .checked_add_signed(
            size_of::<crate::pending_device_sync::PendingDeviceSync>() as isize
                - size_of::<std::sync::Mutex<HashSet<Jid>>>() as isize,
        )
        .unwrap();
    assert_eq!(
        size_of::<Option<Arc<dyn crate::ConnectAdmission>>>(),
        2 * size_of::<usize>(),
    );
    // The dedicated notifier `reconnect_immediately()` wakes a parked
    // reconnect backoff through (#1903).
    expected += size_of::<event_listener::Event>();
    // The offline receipt buffer slot shrinks below its base
    // `Mutex<Vec<_>>`: the entries sit behind a pointer that is `None`
    // outside the offline window, and the requeue epoch word beside it
    // still leaves the pair one word under the base slot.
    expected -= size_of::<usize>();
    if cfg!(feature = "client-lifecycle") {
        expected += size_of::<std::sync::Mutex<()>>() + size_of::<Option<Arc<()>>>();
    }
    if cfg!(feature = "plugins") {
        expected += size_of::<Option<Arc<()>>>();
    }
    #[cfg(feature = "mobile-core")]
    {
        // Count the primary/companion discriminant together with its session handle.
        expected += size_of::<Option<crate::mobile_session::MobileSession>>();
        // Either reader_drain_owners or mobile_handshake_attempts fits in
        // existing padding. Together they occupy another aligned word.
        expected += size_of::<[AtomicU32; 2]>();
    }
    #[cfg(feature = "bench-harness")]
    {
        // Only the benchmark carries this one-pointer attachment.
        expected += size_of::<Arc<bench_startup::StartupTasks>>();
    }
    expected += size_of::<AppStateDownloads>();
    expected += size_of::<std::sync::OnceLock<Arc<dyn crate::HistorySyncCaptureHook>>>();
    // Opt-in history recovery keeps one additional immutable hook cell.
    // Derive its cost from the representation; do not loosen the fixed base.
    expected += size_of::<
        std::sync::OnceLock<
            Box<crate::types::history_sync_durability::HistoryDurabilityRegistration>,
        >,
    >();
    // Independent group capture adds one immutable hook cell; keep the fixed base.
    expected += size_of::<std::sync::OnceLock<Arc<dyn crate::GroupNotificationDurabilityHook>>>();
    #[cfg(feature = "generated-group-notifications")]
    {
        // Contextual group parsing retains its own immutable provider cell.
        expected += size_of::<
            std::sync::OnceLock<
                Arc<dyn crate::types::group_notification_facts::GroupNotificationFactsProvider>,
            >,
        >();
    }
    // Immutable retry policies and handler map replace their synchronization cells.
    // Account for the actual representations without changing the fixed base.
    expected += size_of::<Option<Arc<dyn crate::DecryptFailureAdmission>>>();
    expected -= size_of::<std::sync::OnceLock<Arc<dyn crate::RetryAdmission>>>()
        - size_of::<Option<Arc<dyn crate::RetryAdmission>>>();

    expected -= size_of::<std::sync::OnceLock<HashMap<String, Arc<dyn EncHandler>>>>()
        - size_of::<Option<HashMap<String, Arc<dyn EncHandler>>>>();
    // Snapshot recovery state is built on the first recovery reply, so the
    // client carries only its cell; count it rather than raising the base.
    expected += size_of::<std::sync::OnceLock<Box<crate::pdo::SnapshotRecoveryState>>>();
    expected += size_of::<std::sync::OnceLock<Box<Mutex<Option<CatalogOwnerToken>>>>>();
    // The detached storage owner now also owns the reusable arena, replacing
    // its former inline async mutex. Account for the actual attachment rather
    // than raising the fixed Client base; retention includes test-only gates.
    expected = expected
        .checked_add_signed(
            crate::message::commit_batch::InboundCommitBatcher::storage_layout_delta(),
        )
        .unwrap();

    // These locks have no independent owner, so they live in Client itself.
    expected += size_of::<RwLock<Option<crate::mediaconn::MediaConn>>>()
        - size_of::<Arc<RwLock<Option<crate::mediaconn::MediaConn>>>>();
    expected += size_of::<std::sync::Mutex<HashSet<Jid>>>()
        - size_of::<Arc<std::sync::Mutex<HashSet<Jid>>>>();

    expected += size_of::<Mutex<HashMap<Vec<u8>, wacore::time::Instant>>>()
        - size_of::<Arc<Mutex<HashMap<Vec<u8>, wacore::time::Instant>>>>();
    expected += 2 * (size_of::<Mutex<()>>() - size_of::<Arc<Mutex<()>>>());
    expected += 2
        * (size_of::<Mutex<Option<async_channel::Sender<()>>>>()
            - size_of::<Arc<Mutex<Option<async_channel::Sender<()>>>>>());
    expected += size_of::<Mutex<wacore::pair_code::PairCodeState>>()
        - size_of::<Arc<Mutex<wacore::pair_code::PairCodeState>>>();

    // The lifecycle model replaces ten flags, its timer/counter and the old Arc.
    // Keep the fixed base and total retained-memory budget independent of this inline move.
    let legacy_status = size_of::<Arc<AtomicU8>>()
        + 10 * size_of::<AtomicBool>()
        + size_of::<AtomicU32>()
        + size_of::<wacore::time::AtomicInstant>();
    // Six of the legacy bytes occupied padding shared with neighboring fields.
    let legacy_status = legacy_status / align_of::<SessionState>() * align_of::<SessionState>();
    expected = expected
        .checked_add_signed(size_of::<SessionState>() as isize - legacy_status as isize)
        .unwrap();
    #[cfg(feature = "instance-clock")]
    {
        expected += size_of::<Option<Arc<dyn wacore::time::Clock>>>();
    }
    #[cfg(feature = "metrics")]
    {
        expected += size_of::<std::sync::OnceLock<crate::diag::RecoveryTracker>>();
    }

    // The static-media allowlist is an empty boxed slice by default. Its two
    // inline words are independent of feature-sensitive cache attachments.
    expected += size_of::<Box<[wacore::download::MediaHost]>>();
    let retry_slot = size_of::<Option<Arc<dyn crate::RetryAdmission>>>();
    let decrypt_slot = size_of::<Option<Arc<dyn crate::DecryptFailureAdmission>>>();
    let handler_slot = size_of::<Option<HashMap<String, Arc<dyn EncHandler>>>>();
    let legacy_slots = size_of::<std::sync::OnceLock<Arc<dyn crate::RetryAdmission>>>()
        + size_of::<std::sync::OnceLock<Arc<dyn crate::DecryptFailureAdmission>>>()
        + size_of::<std::sync::OnceLock<HashMap<String, Arc<dyn EncHandler>>>>();
    let slots = retry_slot + decrypt_slot + handler_slot;
    assert_eq!(retry_slot, 2 * size_of::<usize>());
    assert_eq!(decrypt_slot, 2 * size_of::<usize>());
    assert!(slots < legacy_slots);
    // Pool coordination lives behind an Arc; only the resolved width adds
    // a word to Client compared with the original single-permit design.
    expected += size_of::<usize>();
    expected += size_of::<std::sync::OnceLock<Box<wasa::WasaRootManager>>>();
    // This checkpoint exists only in test builds and must not raise the production base.
    expected += size_of::<std::sync::Mutex<Option<oneshot::Sender<()>>>>();
    // The fatal-sync outcome gate is test-only too; charge its cell by
    // representation rather than raising the fixed base.
    expected += size_of::<std::sync::Mutex<Option<Arc<FatalSyncOutcomeGate>>>>();
    // Retry admission carries its semaphore and saturation counter inline;
    // derive their cost from the representations rather than raising the base.
    expected += size_of::<Arc<async_lock::Semaphore>>() + size_of::<AtomicUsize>();
    // With ureq-client the typed slot keeps the old 16 B size and the erased
    // accessor handle adds another 16 B; charge that handle rather than
    // raising the base. Without the feature there is no direct arm and no
    // erased handle field, and the enum occupies the old slot exactly.
    if cfg!(feature = "ureq-client") {
        expected += size_of::<crate::http::AnyHttpClient>();
    }
    eprintln!(
        "Client={} B; retry/decrypt/handler slots={retry_slot}/{decrypt_slot}/{handler_slot} B; previous slots={legacy_slots} B; current slots={slots} B",
        size_of::<Client>()
    );

    assert_eq!(
        size_of::<Client>(),
        expected,
        "Client layout moved; if a field was added or removed on purpose, \
         re-measure with `cargo test -p whatsapp-rust --lib \
         client_size_pins_runtime_cache_config_saving` under default, \
         `--features client-lifecycle,plugins`, and the CI feature set, \
         then update the base",
    );
}

#[tokio::test]
async fn non_group_cache_stores_are_owned_by_live_caches_only() {
    use crate::cache_config::CacheStores;
    use std::time::Duration;

    struct StubStore;
    #[async_trait::async_trait]
    impl crate::cache_store::CacheStore for StubStore {
        async fn get(&self, _: &str, _: &str) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
            Ok(None)
        }
        async fn set(
            &self,
            _: &str,
            _: &str,
            _: &[u8],
            _: Option<Duration>,
        ) -> crate::cache_store::CacheResult<()> {
            Ok(())
        }
        async fn delete(&self, _: &str, _: &str) -> crate::cache_store::CacheResult<()> {
            Ok(())
        }
        async fn clear(&self, _: &str) -> crate::cache_store::CacheResult<()> {
            Ok(())
        }
    }

    let lid_store: Arc<dyn crate::cache_store::CacheStore> = Arc::new(StubStore);
    let registry_store: Arc<dyn crate::cache_store::CacheStore> = Arc::new(StubStore);
    let group_store: Arc<dyn crate::cache_store::CacheStore> = Arc::new(StubStore);
    let config = CacheConfig {
        cache_stores: CacheStores {
            group_cache: Some(Arc::clone(&group_store)),
            device_registry_cache: Some(Arc::clone(&registry_store)),
            lid_pn_cache: Some(Arc::clone(&lid_store)),
        },
        ..CacheConfig::default()
    };
    let client = crate::test_utils::create_test_client_with_config(
        "non_group_store_lifetime",
        Arc::new(MockHttpClient),
        config,
    )
    .await;

    // Device-registry store: same allocation, held once by the test plus once
    // by the live cache.
    let retained_registry = client
        .device_registry_cache
        .custom_store_for_tests()
        .expect("device-registry cache must retain its custom store");
    assert!(
        Arc::ptr_eq(&registry_store, &retained_registry),
        "device-registry cache must reuse the configured store allocation"
    );
    drop(retained_registry);
    assert_eq!(
        Arc::strong_count(&registry_store),
        2,
        "device-registry store must be owned by the test handle plus the live cache only"
    );

    // LID-PN store: same allocation in both direction maps, held once by the
    // test plus twice by the cache.
    let retained_lid = client.lid_pn_cache.custom_stores_for_tests();
    assert_eq!(
        retained_lid.len(),
        2,
        "LID-PN cache must back both direction maps with the custom store"
    );
    for store in &retained_lid {
        assert!(
            Arc::ptr_eq(&lid_store, store),
            "LID-PN cache must reuse the configured store allocation"
        );
    }
    drop(retained_lid);
    assert_eq!(
        Arc::strong_count(&lid_store),
        3,
        "LID-PN store must be owned by the test handle plus the two live direction maps only"
    );

    // Control: the group store stays pinned by the runtime config for lazy init.
    let retained_group = client
        .cache_config
        .group_cache_store
        .clone()
        .expect("group-cache store must be retained for lazy init");
    assert!(
        Arc::ptr_eq(&group_store, &retained_group),
        "group cache must reuse the configured store allocation"
    );
    drop(retained_group);
    assert_eq!(
        Arc::strong_count(&group_store),
        2,
        "group store must be owned by the test handle plus the runtime config only"
    );
}

#[tokio::test]
async fn held_group_distribution_lane_survives_capacity_pressure() {
    let config = CacheConfig {
        group_distribution_locks_capacity: 1,
        ..Default::default()
    };
    let client = crate::test_utils::create_test_client_with_config(
        "group_distribution_eviction",
        Arc::new(MockHttpClient),
        config,
    )
    .await;

    let first: Jid = "120363000000000011@g.us".parse().unwrap();
    let second: Jid = "120363000000000012@g.us".parse().unwrap();
    let third: Jid = "120363000000000013@g.us".parse().unwrap();
    let held = client.group_distribution_lock(&first).await;

    drop(client.group_distribution_lock(&second).await);
    drop(client.group_distribution_lock(&third).await);

    let first_again = client
        .group_distribution_locks
        .get(&first)
        .await
        .expect("held lane must remain cached");
    assert!(
        first_again.try_lock().is_none(),
        "capacity pressure must not mint a second live lane"
    );
    let report = client.memory_report().await;
    assert_eq!(report.group_distribution_locks, 2);
    assert_eq!(report.group_distribution_lock_evictions, 1);
    assert_eq!(report.group_distribution_lock_eviction_blocks, 2);
    drop(held);
    assert!(first_again.try_lock().is_some());
}

#[tokio::test]
async fn active_chat_lane_survives_capacity_pressure() {
    fn test_lane() -> (ChatLane, async_channel::Receiver<QueuedChatMessage>) {
        let (queue_tx, queue_rx) = async_channel::unbounded();
        (
            ChatLane {
                generation: 0,
                enqueue_lock: Arc::new(Mutex::new(())),
                queue_tx: queue_tx.into(),
                byte_budget: Arc::new(crate::inbound_queue::ByteBudget::new(
                    crate::inbound_queue::CHAT_BYTES,
                )),
                worker_running: Arc::new(Mutex::new(())),
            },
            queue_rx,
        )
    }

    let config = CacheConfig {
        chat_lanes_capacity: 1,
        ..Default::default()
    };
    let client = crate::test_utils::create_test_client_with_config(
        "chat_lane_eviction",
        Arc::new(MockHttpClient),
        config,
    )
    .await;

    let first: Jid = "120363000000000021@g.us".parse().unwrap();
    let second: Jid = "120363000000000022@g.us".parse().unwrap();
    let (first_lane, first_rx) = test_lane();
    let first_tx_probe = first_lane.queue_tx.clone();
    client.chat_lanes.insert(first.clone(), first_lane).await;

    let first_lane = client.chat_lanes.get(&first).await.unwrap();
    let node = NodeBuilder::new("message")
        .attr("from", first.clone())
        .attr("id", "ACTIVE-LANE-1")
        .build();
    first_lane
        .try_enqueue(client.inbound_queues(), node_to_owned_ref(node))
        .unwrap();
    drop(first_lane);
    let active_message = first_rx.recv().await.unwrap();

    let (second_lane, _second_rx) = test_lane();
    client.chat_lanes.insert(second, second_lane).await;

    let first_again = client
        .chat_lanes
        .get(&first)
        .await
        .expect("an active lane must remain cached");
    assert!(first_again.queue_tx.same_channel(&first_tx_probe));

    let next_node = NodeBuilder::new("message")
        .attr("from", first.clone())
        .attr("id", "ACTIVE-LANE-2")
        .build();
    first_again
        .try_enqueue(client.inbound_queues(), node_to_owned_ref(next_node))
        .unwrap();
    drop(first_again);
    drop(active_message);
    let next_active_message = first_rx.recv().await.unwrap();

    let third: Jid = "120363000000000023@g.us".parse().unwrap();
    let (third_lane, _third_rx) = test_lane();
    client.chat_lanes.insert(third, third_lane).await;
    assert!(
        client.chat_lanes.get(&first).await.is_some(),
        "a lane with an in-flight message must not be evicted"
    );

    drop(next_active_message);
    let fourth: Jid = "120363000000000024@g.us".parse().unwrap();
    let (fourth_lane, _fourth_rx) = test_lane();
    client.chat_lanes.insert(fourth, fourth_lane).await;
    assert!(
        client.chat_lanes.get(&first).await.is_none(),
        "an idle lane must become evictable again"
    );
}

/// Proves that `is_socket_connected()` no longer gives false negatives under mutex
/// contention. Before the fix, `try_lock()` would fail when another task held
/// the noise_socket mutex, causing `is_socket_connected()` to return `false` even
/// though the connection was alive — silently dropping receipt acks.
///
/// This test sets up a real NoiseSocket (same as socket unit tests) so it
/// accurately models the pre-fix scenario: socket is Some + mutex is held
/// by another task = old is_socket_connected() returned false.
#[tokio::test]
async fn test_is_socket_connected_not_affected_by_mutex_contention() {
    use crate::socket::NoiseSocket;
    use wacore::handshake::NoiseCipher;

    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Initially not connected
    assert!(!client.is_socket_connected(), "should start disconnected");

    // Simulate a real connection: create a NoiseSocket and store it
    let transport: Arc<dyn crate::transport::Transport> =
        Arc::new(crate::transport::mock::MockTransport);
    let key = [0u8; 32];
    let write_key = NoiseCipher::new(&key).expect("valid key");
    let read_key = NoiseCipher::new(&key).expect("valid key");
    let noise_socket = NoiseSocket::new(
        Arc::new(crate::runtime_impl::TokioRuntime),
        transport,
        write_key,
        read_key,
    );
    *client.noise_socket.lock().unwrap() = Some(Arc::new(noise_socket));
    client.set_connected_for_test(true);

    assert!(client.is_socket_connected(), "should report connected");

    // Hold the noise_socket mutex — this used to make is_socket_connected() return
    // false via try_lock() even though the socket was Some(...)
    let _guard = client.noise_socket.lock().unwrap();
    assert!(
        client.is_socket_connected(),
        "is_socket_connected() must return true even while noise_socket mutex is held"
    );
}

#[tokio::test]
async fn disconnect_does_not_signal_connection_cleanup_before_outbound_flush() {
    assert_teardown_flush_order(None).await;
}

#[tokio::test]
async fn reconnect_modes_flush_before_signalling_cleanup() {
    assert_teardown_flush_order(Some(false)).await;
    assert_teardown_flush_order(Some(true)).await;
}

async fn assert_teardown_flush_order(reconnect_immediately: Option<bool>) {
    use crate::socket::NoiseSocket;
    use async_trait::async_trait;
    use bytes::Bytes;
    use wacore::handshake::NoiseCipher;

    struct BlockingTransport {
        send_started: async_channel::Sender<()>,
        release_send: async_channel::Receiver<()>,
        send_done: Arc<AtomicBool>,
        disconnect_called: Arc<AtomicBool>,
        disconnect_before_send_done: Arc<AtomicBool>,
    }

    #[async_trait]
    impl crate::transport::Transport for BlockingTransport {
        async fn send(&self, _data: Bytes) -> Result<(), crate::transport::TransportError> {
            let _ = self.send_started.try_send(());
            let _ = self.release_send.recv().await;
            self.send_done.store(true, Ordering::Release);
            Ok(())
        }

        async fn disconnect(&self) {
            if !self.send_done.load(Ordering::Acquire) {
                self.disconnect_before_send_done
                    .store(true, Ordering::Release);
            }
            self.disconnect_called.store(true, Ordering::Release);
        }
    }

    let client = crate::test_utils::create_test_client().await;
    let (send_started_tx, send_started_rx) = async_channel::bounded(1);
    let (release_send_tx, release_send_rx) = async_channel::bounded(1);
    let send_done = Arc::new(AtomicBool::new(false));
    let disconnect_called = Arc::new(AtomicBool::new(false));
    let disconnect_before_send_done = Arc::new(AtomicBool::new(false));

    let transport_impl = Arc::new(BlockingTransport {
        send_started: send_started_tx,
        release_send: release_send_rx,
        send_done: Arc::clone(&send_done),
        disconnect_called: Arc::clone(&disconnect_called),
        disconnect_before_send_done: Arc::clone(&disconnect_before_send_done),
    });
    let transport: Arc<dyn crate::transport::Transport> = transport_impl;

    let key = [0u8; 32];
    let write_key = NoiseCipher::new(&key).expect("valid key");
    let read_key = NoiseCipher::new(&key).expect("valid key");
    let noise_socket = NoiseSocket::new(
        client.runtime.clone(),
        Arc::clone(&transport),
        write_key,
        read_key,
    );

    *client.transport.lock().await = Some(transport);
    *client.noise_socket.lock().unwrap() = Some(Arc::new(noise_socket));
    client.set_connected_for_test(true);

    let cleanup_signal = client.connection_shutdown_signal();
    let cleanup_client = Arc::clone(&client);
    let cleanup_task = tokio::spawn(async move {
        wacore::runtime::wait_for_shutdown(&cleanup_signal).await;
        cleanup_client.cleanup_connection_state().await;
    });

    let send_client = Arc::clone(&client);
    client.outbound_flush.spawn(&*client.runtime, async move {
        let receipt = NodeBuilder::new("receipt")
            .attr("id", "TEST-FLUSH-ORDER")
            .attr("to", "1234567890@s.whatsapp.net")
            .build();
        let _ = send_client.send_node(receipt).await;
    });

    tokio::time::timeout(Duration::from_secs(1), send_started_rx.recv())
        .await
        .expect("tracked send should start")
        .expect("send_started sender should stay open");

    let disconnect_client = Arc::clone(&client);
    let disconnect_task = tokio::spawn(async move {
        match reconnect_immediately {
            None => {
                let _ = disconnect_client.shutdown().await;
            }
            Some(false) => disconnect_client.reconnect().await,
            Some(true) => disconnect_client.reconnect_immediately().await,
        }
    });

    // disconnect() closes the scope and then parks in `outbound_flush.flush`; the
    // parked flusher is what proves it got that far and is stuck there.
    crate::test_utils::poll_until("disconnect to park on the outbound flush", || {
        client.outbound_flush.flush_waiters() >= 1
    })
    .await;
    assert!(
        !client.connection_shutdown_signal().is_fired(),
        "connection cleanup must not fire while outbound flush is blocked"
    );
    assert!(
        !disconnect_called.load(Ordering::Acquire),
        "transport must stay open while outbound flush is blocked"
    );

    release_send_tx
        .send(())
        .await
        .expect("blocked send should still be waiting");

    tokio::time::timeout(Duration::from_secs(1), disconnect_task)
        .await
        .expect("disconnect should finish")
        .expect("disconnect task should not panic");
    tokio::time::timeout(Duration::from_secs(1), cleanup_task)
        .await
        .expect("cleanup should finish")
        .expect("cleanup task should not panic");

    assert!(send_done.load(Ordering::Acquire));
    assert!(disconnect_called.load(Ordering::Acquire));
    assert!(
        !disconnect_before_send_done.load(Ordering::Acquire),
        "cleanup closed the transport before the tracked send completed"
    );
}

async fn install_test_noise_socket(
    client: &Arc<Client>,
    transport: Arc<dyn crate::transport::Transport>,
    runtime: Arc<dyn Runtime>,
) {
    use crate::socket::NoiseSocket;
    use wacore::handshake::NoiseCipher;

    let key = TEST_NOISE_KEY;
    // Wired to the client's own observers, like the real socket: a test that
    // watches its sends needs the same plumbing production has.
    let noise_socket = NoiseSocket::with_observers(
        runtime,
        transport,
        NoiseCipher::new(&key).expect("valid key"),
        NoiseCipher::new(&key).expect("valid key"),
        crate::socket::noise_socket::SendObservers::with_stats(client.stats.clone())
            .with_sent_frames(client.sent_frame_tap.clone()),
    );
    *client.noise_socket.lock().unwrap() = Some(Arc::new(noise_socket));
    client.set_connected_for_test(true);
}

/// The key `install_test_noise_socket` builds its socket with, so a test can
/// decrypt what the client wrote.
const TEST_NOISE_KEY: [u8; 32] = [0u8; 32];

/// Every distinct way a stanza leaves the client, driven end to end, with the
/// observer's view compared against the transport's.
///
/// `send_node` marshals and resolves sent-node waiters; the ack, receipt and
/// direct-encoded IQ paths hand pre-marshaled bytes straight to the socket and
/// were invisible to those waiters; the ack and receipt workers reach the wire
/// only through the burst. All of them cross the noise sender, which is why one
/// observation point covers the lot.
#[tokio::test]
async fn every_send_path_is_observed_exactly_as_it_reached_the_wire() {
    use crate::transport::mock::CapturingMockTransport;

    let client = crate::test_utils::create_test_client().await;
    let transport = Arc::new(CapturingMockTransport::new());
    install_test_noise_socket(
        &client,
        transport.clone(),
        Arc::new(crate::runtime_impl::TokioRuntime),
    )
    .await;

    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();

    // 1. send_node: the only path that builds a Node the caller could inspect.
    let presence = NodeBuilder::new("presence")
        .attr("type", "available")
        .attr("name", "observer")
        .build();
    client
        .send_node(presence.clone())
        .await
        .expect("presence must send");

    // 2. send_raw_bytes, through a real caller of it: the ack path documents
    //    that it bypasses node logging and sent-node waiters.
    let incoming = NodeBuilder::new("notification")
        .attr("id", "OBSERVED-1")
        .attr("type", "w:gp2")
        .attr("from", "5550000@g.us")
        .build();
    client
        .send_ack_for(&incoming.as_node_ref(), None)
        .await
        .expect("ack must send");

    // 3. send_raw_bytes_burst, the shape the ack and receipt workers use: two
    //    frames coalesced into a single transport write.
    let mut frames = vec![
        wacore_binary::marshal::marshal_exact(
            &NodeBuilder::new("iq").attr("id", "BURST-1").build(),
        )
        .expect("marshal"),
        wacore_binary::marshal::marshal_exact(
            &NodeBuilder::new("iq").attr("id", "BURST-2").build(),
        )
        .expect("marshal"),
    ];
    let mut results = Vec::new();
    client
        .send_raw_bytes_burst(&mut frames, &mut results)
        .await
        .expect("burst must send");
    assert!(results.iter().all(|result| result.is_ok()));

    let wire = crate::test_utils::decrypt_wire_frames(&transport.sent(), &TEST_NOISE_KEY);
    assert_eq!(wire.len(), 4, "four frames must have reached the transport");
    let observed: Vec<Vec<u8>> = recorder
        .frames()
        .iter()
        .map(|frame| frame.to_vec())
        .collect();
    assert_eq!(
        observed, wire,
        "every send path must be observed, byte for byte and in wire order"
    );

    // The bytes are the stanza, not a rendering of it: the first frame decodes
    // back to the node that was sent.
    let decoded = wacore_binary::marshal::unmarshal_packed_ref(&observed[0])
        .expect("an observed frame must decode as the stanza it carried");
    assert_eq!(decoded.tag.as_ref(), "presence");
    assert_eq!(
        decoded.attrs().optional_string("name").as_deref(),
        Some("observer")
    );
}

/// While nobody holds a lease the send path publishes nothing and builds
/// nothing, and releasing the last lease puts it back to that state.
#[tokio::test]
async fn sends_are_unobserved_until_a_consumer_asks() {
    use crate::transport::mock::CapturingMockTransport;

    let client = crate::test_utils::create_test_client().await;
    let transport = Arc::new(CapturingMockTransport::new());
    install_test_noise_socket(
        &client,
        transport.clone(),
        Arc::new(crate::runtime_impl::TokioRuntime),
    )
    .await;

    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());

    assert!(
        !client.sent_frame_forwarding_enabled(),
        "forwarding must be off until a consumer acquires it"
    );
    client
        .send_node(NodeBuilder::new("presence").build())
        .await
        .expect("presence must send");
    assert_eq!(client.sent_frame_tap.published(), 0);
    assert!(recorder.frames().is_empty());

    let lease = client.acquire_sent_frame_forwarding();
    assert!(client.sent_frame_forwarding_enabled());
    client
        .send_node(NodeBuilder::new("presence").build())
        .await
        .expect("presence must send");
    assert_eq!(recorder.frames().len(), 1);

    drop(lease);
    assert!(
        !client.sent_frame_forwarding_enabled(),
        "the last lease dropping must disable forwarding again"
    );
    client
        .send_node(NodeBuilder::new("presence").build())
        .await
        .expect("presence must send");
    assert_eq!(
        recorder.frames().len(),
        1,
        "no frame may be observed after the lease is gone"
    );
    assert_eq!(client.sent_frame_tap.published(), 1);
}

/// An observer that panics must not cost the client its send path: the dispatch
/// runs on the noise sender task, and an unwinding panic there would end every
/// send on the connection.
#[tokio::test]
async fn a_panicking_observer_leaves_the_client_sending() {
    use crate::transport::mock::CapturingMockTransport;

    struct PanickingObserver;
    impl wacore::types::events::EventHandler for PanickingObserver {
        fn handle_event(&self, _event: Arc<Event>) {
            panic!("observer panics on every frame");
        }
        fn interest(&self) -> wacore::types::events::EventInterest {
            wacore::types::events::EventInterest::of(&[wacore::types::events::EventKind::SentFrame])
        }
    }

    let client = crate::test_utils::create_test_client().await;
    let transport = Arc::new(CapturingMockTransport::new());
    install_test_noise_socket(
        &client,
        transport.clone(),
        Arc::new(crate::runtime_impl::TokioRuntime),
    )
    .await;

    let _subscription = client.subscribe_handler(Arc::new(PanickingObserver));
    let _lease = client.acquire_sent_frame_forwarding();

    for attempt in 0..3 {
        client
            .send_node(NodeBuilder::new("presence").attr("t", attempt).build())
            .await
            .unwrap_or_else(|e| panic!("send {attempt} must survive the observer: {e:?}"));
    }
    assert_eq!(
        transport.sent_count(),
        3,
        "every stanza must still reach the wire"
    );
}

fn receipt_test_info(id: &str) -> Arc<crate::types::message::MessageInfo> {
    Arc::new(crate::types::message::MessageInfo {
        id: id.into(),
        source: crate::types::message::MessageSource {
            chat: "15550001111@s.whatsapp.net".parse().unwrap(),
            sender: "15550001111@s.whatsapp.net".parse().unwrap(),
            ..Default::default()
        },
        ..Default::default()
    })
}

#[derive(Debug)]
struct DropSpawnRuntime;

#[async_trait::async_trait]
impl Runtime for DropSpawnRuntime {
    #[cfg(not(target_arch = "wasm32"))]
    fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
        self.spawn_detached(future);
        true
    }
    fn spawn(
        &self,
        _future: std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
    ) -> wacore::runtime::AbortHandle {
        // Dropping the sender future closes its receiver synchronously.
        wacore::runtime::AbortHandle::noop()
    }

    fn sleep(&self, _duration: Duration) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }

    fn spawn_blocking(
        &self,
        operation: Box<dyn FnOnce() + Send + 'static>,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move { operation() })
    }

    fn yield_now(&self) -> Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>> {
        None
    }
}

#[tokio::test]
async fn raw_bytes_burst_drains_and_reuses_input_on_happy_paths() {
    use crate::transport::mock::CapturingMockTransport;

    let client = crate::test_utils::create_test_client().await;
    let transport = Arc::new(CapturingMockTransport::new());
    install_test_noise_socket(
        &client,
        transport.clone(),
        Arc::new(crate::runtime_impl::TokioRuntime),
    )
    .await;

    let mut frames = Vec::with_capacity(4);
    let retained_capacity = frames.capacity();
    frames.push(vec![0x11; 32]);
    // Sized for the largest burst below, so a reallocation here would mean the
    // callee replaced the buffer rather than filling it.
    let mut results = Vec::with_capacity(4);
    // Captured before the first call, not between the two: taken after it, a
    // replacement made on the single-frame path would already be the buffer
    // this compares against and would go unnoticed.
    let results_ptr = results.as_ptr();
    client
        .send_raw_bytes_burst(&mut frames, &mut results)
        .await
        .expect("installed socket");
    assert_eq!(results.len(), 1);
    assert!(results.iter().all(|result| result.is_ok()));
    assert_eq!(
        results.as_ptr(),
        results_ptr,
        "the single-frame path must fill the caller's buffer, not replace it"
    );
    assert!(frames.is_empty(), "the single-frame fast path must drain");
    assert_eq!(frames.capacity(), retained_capacity);

    frames.extend((0..4).map(|index| vec![index; 32]));
    client
        .send_raw_bytes_burst(&mut frames, &mut results)
        .await
        .expect("installed socket");
    assert_eq!(results.len(), 4);
    assert!(results.iter().all(|result| result.is_ok()));
    // Identity, not capacity: a fresh Vec of the same capacity would satisfy a
    // capacity check while defeating the whole point of the out-parameter. The
    // buffer is preallocated above so the second burst cannot legitimately
    // reallocate it.
    assert_eq!(
        results.as_ptr(),
        results_ptr,
        "the caller's results buffer must be the same allocation, not an equal one"
    );
    assert!(frames.is_empty(), "the joined path must drain");
    assert_eq!(frames.capacity(), retained_capacity);
    assert_eq!(transport.sent_count(), 5, "every frame must reach the wire");
    assert_eq!(
        transport.write_count(),
        2,
        "the four-frame call must remain one coalesced transport write"
    );
}

#[tokio::test]
async fn raw_bytes_burst_drains_input_when_disconnected() {
    let client = crate::test_utils::create_test_client().await;
    let mut frames = Vec::with_capacity(4);
    let retained_capacity = frames.capacity();
    frames.extend([vec![0x21; 32], vec![0x22; 32]]);

    let mut results = Vec::new();
    let result = client.send_raw_bytes_burst(&mut frames, &mut results).await;
    assert!(
        matches!(result, Err(ClientError::NotConnected)),
        "a missing socket must remain an outer NotConnected error: {result:?}"
    );
    assert!(frames.is_empty(), "the outer-error path must also drain");
    assert_eq!(frames.capacity(), retained_capacity);
}

#[tokio::test]
async fn raw_bytes_burst_surfaces_transport_then_poisoned_per_frame() {
    use crate::socket::error::EncryptSendErrorKind;
    use crate::transport::mock::CapturingMockTransport;

    let client = crate::test_utils::create_test_client().await;
    let transport = Arc::new(CapturingMockTransport::new());
    transport.fail_next_sends(1);
    install_test_noise_socket(
        &client,
        transport.clone(),
        Arc::new(crate::runtime_impl::TokioRuntime),
    )
    .await;

    let mut frames = Vec::with_capacity(4);
    let retained_capacity = frames.capacity();
    frames.push(vec![0x31; 32]);
    let mut results = Vec::new();
    client
        .send_raw_bytes_burst(&mut frames, &mut results)
        .await
        .expect("the socket lookup itself succeeds");
    let transport_error = results
        .pop()
        .expect("one result")
        .expect_err("the transport is configured to fail");
    assert!(matches!(
        transport_error.kind(),
        EncryptSendErrorKind::Transport
    ));
    assert!(transport_error.is_transport_unavailable());
    assert!(frames.is_empty());
    assert_eq!(frames.capacity(), retained_capacity);

    frames.push(vec![0x32; 32]);
    client
        .send_raw_bytes_burst(&mut frames, &mut results)
        .await
        .expect("the installed socket remains reachable");
    let poisoned_error = results
        .pop()
        .expect("one result")
        .expect_err("the sender must reject work after an ambiguous write");
    assert!(matches!(
        poisoned_error.kind(),
        EncryptSendErrorKind::Poisoned
    ));
    assert!(poisoned_error.is_transport_unavailable());
    assert!(frames.is_empty());
    assert_eq!(frames.capacity(), retained_capacity);
    assert_eq!(transport.failed_sends(), 1);
    assert_eq!(
        transport.write_count(),
        0,
        "a poisoned sender must not attempt another transport write"
    );
}

/// A burst hands every frame to the sender before awaiting any of them, which
/// is what lets them coalesce into one transport write. Awaiting each before
/// enqueueing the next would still deliver all four, in order, and produce four
/// writes instead of one -- so the write count is the assertion that separates
/// the two, and the ciphertext order is what pins the counter sequence the peer
/// will decrypt against.
#[tokio::test]
async fn a_multi_frame_burst_stays_one_ordered_write() {
    use crate::transport::mock::CapturingMockTransport;

    let client = crate::test_utils::create_test_client().await;
    let transport = Arc::new(CapturingMockTransport::new());
    install_test_noise_socket(
        &client,
        transport.clone(),
        Arc::new(crate::runtime_impl::TokioRuntime),
    )
    .await;

    // Distinct lengths, so a reordering is visible in the frame sizes even
    // though the payloads are encrypted on the way out.
    let mut frames: Vec<Vec<u8>> = (1..=4).map(|n| vec![n as u8; 16 * n]).collect();
    let mut results = Vec::new();
    client
        .send_raw_bytes_burst(&mut frames, &mut results)
        .await
        .expect("installed socket");

    assert_eq!(results.len(), 4);
    assert!(results.iter().all(|result| result.is_ok()));
    assert!(
        frames.is_empty(),
        "the burst must drain its input, which the workers rely on to refill it"
    );
    assert_eq!(
        transport.write_count(),
        1,
        "the whole burst must reach the transport as one write"
    );

    let sent = transport.sent();
    assert_eq!(sent.len(), 4, "every frame must reach the wire");
    // Each wire frame is its plaintext plus the AEAD tag and the length prefix,
    // a fixed function of the plaintext length, so the sizes identify which
    // plaintext landed where.
    const TAG_AND_PREFIX: usize = 16 + wacore::framing::FRAME_LENGTH_SIZE;
    let lengths: Vec<usize> = sent.iter().map(|frame| frame.len()).collect();
    assert_eq!(
        lengths,
        (1..=4)
            .map(|n| 16 * n + TAG_AND_PREFIX)
            .collect::<Vec<usize>>(),
        "frames must reach the wire in the order they were given"
    );
}

#[tokio::test]
async fn raw_bytes_burst_surfaces_a_closed_sender_per_frame() {
    use crate::socket::error::EncryptSendErrorKind;

    let client = crate::test_utils::create_test_client().await;
    install_test_noise_socket(
        &client,
        Arc::new(crate::transport::mock::MockTransport),
        Arc::new(DropSpawnRuntime),
    )
    .await;

    let mut frames = Vec::with_capacity(4);
    let retained_capacity = frames.capacity();
    frames.push(vec![0x41; 32]);
    let mut results = Vec::new();
    client
        .send_raw_bytes_burst(&mut frames, &mut results)
        .await
        .expect("the installed socket remains reachable");
    let error = results
        .pop()
        .expect("one result")
        .expect_err("the sender receiver was dropped at construction");
    assert!(matches!(error.kind(), EncryptSendErrorKind::ChannelClosed));
    assert!(error.is_transport_unavailable());
    assert!(frames.is_empty());
    assert_eq!(frames.capacity(), retained_capacity);
}

/// Live delivery receipts flow through the persistent worker: the receipt
/// reaches the transport and the flush counter returns to zero afterwards.
#[tokio::test]
async fn delivery_receipt_worker_sends_and_releases_flush() {
    use crate::socket::NoiseSocket;
    use async_trait::async_trait;
    use bytes::Bytes;
    use wacore::handshake::NoiseCipher;

    struct CountingTransport {
        sends: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl crate::transport::Transport for CountingTransport {
        async fn send(&self, _data: Bytes) -> Result<(), crate::transport::TransportError> {
            self.sends.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn disconnect(&self) {}
    }

    let client = crate::test_utils::create_test_client().await;
    let sends = Arc::new(AtomicUsize::new(0));
    let transport: Arc<dyn crate::transport::Transport> = Arc::new(CountingTransport {
        sends: Arc::clone(&sends),
    });
    let key = [0u8; 32];
    let noise_socket = NoiseSocket::new(
        client.runtime.clone(),
        Arc::clone(&transport),
        NoiseCipher::new(&key).expect("valid key"),
        NoiseCipher::new(&key).expect("valid key"),
    );
    *client.transport.lock().await = Some(transport);
    *client.noise_socket.lock().unwrap() = Some(Arc::new(noise_socket));
    client.set_connected_for_test(true);

    client.ack_received_message(&receipt_test_info("RCPT-WORKER-1"));

    let deadline = wacore::time::Instant::now() + Duration::from_secs(2);
    while sends.load(Ordering::SeqCst) == 0 {
        assert!(
            wacore::time::Instant::now() < deadline,
            "delivery receipt was never sent by the worker"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sends.load(Ordering::SeqCst), 1);

    client
        .outbound_flush
        .flush(&*client.runtime, Duration::from_secs(1))
        .await;
    assert_eq!(
        client.outbound_flush.pending(),
        0,
        "worker must release the flush guard after the send"
    );
}

/// Transport loss and the poisoned follow-up are reconnect signals, not
/// receipt-worker stalls: both must release their flush guards without a
/// second write attempt.
#[tokio::test]
async fn delivery_receipt_worker_releases_flush_after_transport_and_poisoned_failures() {
    use crate::transport::mock::CapturingMockTransport;

    let client = crate::test_utils::create_test_client().await;
    let transport = Arc::new(CapturingMockTransport::new());
    transport.fail_next_sends(1);
    install_test_noise_socket(
        &client,
        transport.clone(),
        Arc::new(crate::runtime_impl::TokioRuntime),
    )
    .await;

    client.ack_received_message(&receipt_test_info("RCPT-FAIL-1"));
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(client.outbound_flush.pending(), 0);
    assert_eq!(transport.failed_sends(), 1);

    client.ack_received_message(&receipt_test_info("RCPT-POISONED-2"));
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(client.outbound_flush.pending(), 0);
    assert_eq!(
        transport.failed_sends(),
        1,
        "the poisoned sender must reject locally instead of touching transport"
    );
    assert_eq!(transport.write_count(), 0);
}

/// A closed flush scope (disconnect in progress) drops live receipts without
/// leaking the flush counter — mirroring the previous spawn-per-receipt path.
#[tokio::test]
async fn delivery_receipt_dropped_when_flush_scope_closed() {
    let client = crate::test_utils::create_test_client().await;
    client.outbound_flush.close();

    client.ack_received_message(&receipt_test_info("RCPT-CLOSED-1"));

    assert_eq!(
        client.outbound_flush.pending(),
        0,
        "closed scope must not track new receipts"
    );
    // The drop happens before the queue: with the scope closed nothing may be
    // enqueued, so the lazy worker queue is never even created.
    assert!(
        client.delivery_receipt_queue.get().is_none(),
        "a dropped receipt must not reach the worker queue"
    );
    // Finishing well under the 5s flush timeout proves nothing was tracked;
    // the generous bound keeps this stable on oversubscribed CI runners.
    tokio::time::timeout(
        Duration::from_secs(2),
        client
            .outbound_flush
            .flush(&*client.runtime, Duration::from_secs(5)),
    )
    .await
    .expect("flush must not wait when nothing was queued");
}

/// Issue #571 under the worker model: `flush()` must wait for receipts that
/// are queued to the worker but not yet sent, including one queued behind an
/// in-flight blocked send.
#[tokio::test]
async fn flush_waits_for_queued_delivery_receipts() {
    use crate::socket::NoiseSocket;
    use async_trait::async_trait;
    use bytes::Bytes;
    use wacore::handshake::NoiseCipher;

    struct BlockingTransport {
        send_started: async_channel::Sender<()>,
        release_send: async_channel::Receiver<()>,
    }

    #[async_trait]
    impl crate::transport::Transport for BlockingTransport {
        async fn send(&self, _data: Bytes) -> Result<(), crate::transport::TransportError> {
            let _ = self.send_started.try_send(());
            let _ = self.release_send.recv().await;
            Ok(())
        }
        async fn disconnect(&self) {}
    }

    let client = crate::test_utils::create_test_client().await;
    let (send_started_tx, send_started_rx) = async_channel::bounded(2);
    let (release_send_tx, release_send_rx) = async_channel::bounded(2);
    let transport: Arc<dyn crate::transport::Transport> = Arc::new(BlockingTransport {
        send_started: send_started_tx,
        release_send: release_send_rx,
    });
    let key = [0u8; 32];
    let noise_socket = NoiseSocket::new(
        client.runtime.clone(),
        Arc::clone(&transport),
        NoiseCipher::new(&key).expect("valid key"),
        NoiseCipher::new(&key).expect("valid key"),
    );
    *client.transport.lock().await = Some(transport);
    *client.noise_socket.lock().unwrap() = Some(Arc::new(noise_socket));
    client.set_connected_for_test(true);

    client.ack_received_message(&receipt_test_info("RCPT-QUEUE-1"));
    tokio::time::timeout(Duration::from_secs(1), send_started_rx.recv())
        .await
        .expect("first receipt send should start")
        .expect("send_started sender should stay open");

    // Second receipt queues behind the blocked one and must also be tracked.
    client.ack_received_message(&receipt_test_info("RCPT-QUEUE-2"));
    assert_eq!(
        client.outbound_flush.pending(),
        2,
        "both the in-flight and the queued receipt must hold flush guards"
    );

    let flush_client = Arc::clone(&client);
    let flush_task = tokio::spawn(async move {
        flush_client
            .outbound_flush
            .flush(&*flush_client.runtime, Duration::from_secs(5))
            .await;
    });
    crate::test_utils::poll_until("the flusher to park on the outbound scope", || {
        client.outbound_flush.flush_waiters() >= 1
    })
    .await;
    assert!(
        !flush_task.is_finished(),
        "flush must wait while receipts are queued or in flight"
    );

    release_send_tx.send(()).await.expect("release first send");
    release_send_tx.send(()).await.expect("release second send");

    tokio::time::timeout(Duration::from_secs(2), flush_task)
        .await
        .expect("flush should finish once the queue drains")
        .expect("flush task should not panic");
    assert_eq!(client.outbound_flush.pending(), 0);
}

/// Verifies that `send_ack_for` returns an error (not silent Ok) when
/// disconnected. This ensures the caller's `warn!` fires so dropped acks
/// are visible in logs.
#[tokio::test]
async fn test_send_ack_for_returns_error_when_disconnected() {
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Not connected — send_ack_for should return Err, not Ok
    let receipt = NodeBuilder::new("receipt")
        .attr("from", "120363040237990503@g.us")
        .attr("id", "TEST-RECEIPT-ID")
        .attr("participant", "236395184570386@lid")
        .build();

    let result = client.send_ack_for(&receipt.as_node_ref(), None).await;
    assert!(
        matches!(result, Err(ClientError::NotConnected)),
        "send_ack_for must return Err(NotConnected) when disconnected, got: {result:?}"
    );
}

/// The gate that `send_ack_for` applies per ack, and that the burst path
/// applies once per burst, must agree on what counts as teardown. A burst that
/// missed it would write stale acks into a socket that is being torn down and
/// hold the outbound flush open until its timeout.
#[tokio::test]
async fn outbound_teardown_gate_covers_both_disconnect_signals() {
    let client = crate::test_utils::create_test_client().await;

    client.set_connected_for_test(true);
    client.clear_expected_session_disconnect();
    assert!(
        !client.outbound_teardown_in_progress(),
        "a live connection must not be treated as tearing down"
    );

    client.expect_session_disconnect();
    assert!(
        client.outbound_teardown_in_progress(),
        "an expected disconnect (an intentional close, or a 515) must gate sends"
    );

    client.clear_expected_session_disconnect();
    client.set_connected_for_test(false);
    assert!(
        client.outbound_teardown_in_progress(),
        "a disconnected client must gate sends even without the expected flag"
    );
}

/// Exercise the actual deferred-ack worker, not only its predicate. Dropped
/// teardown batches must release guards, and reusing the batch buffer must not
/// leak either dropped ack into the next live burst.
#[tokio::test]
async fn deferred_ack_worker_drops_teardown_batches_and_recovers_cleanly() {
    use crate::transport::mock::CapturingMockTransport;

    let client = crate::test_utils::create_test_client().await;
    let transport = Arc::new(CapturingMockTransport::new());
    install_test_noise_socket(
        &client,
        transport.clone(),
        Arc::new(crate::runtime_impl::TokioRuntime),
    )
    .await;
    let receipt = |id| {
        let node = NodeBuilder::new("receipt")
            .attr("from", "15550001111@s.whatsapp.net")
            .attr("id", id)
            .build();
        crate::test_utils::node_to_owned_ref(&node)
    };

    client.expect_session_disconnect();
    client
        .process_node(receipt("ACK-EXPECTED-DISCONNECT"))
        .await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(transport.sent_count(), 0);

    client.clear_expected_session_disconnect();
    client.set_connected_for_test(false);
    client.process_node(receipt("ACK-DISCONNECTED")).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(transport.sent_count(), 0);

    client.set_connected_for_test(true);
    client.process_node(receipt("ACK-LIVE")).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(
        transport.sent_count(),
        1,
        "only the live ack may survive into the reusable batch"
    );
    assert_eq!(client.outbound_flush.pending(), 0);
}

/// Verifies that `send_ack_for` returns Ok when expected_disconnect is set,
/// since this is an intentional shutdown path.
#[tokio::test]
async fn test_send_ack_for_returns_ok_on_expected_disconnect() {
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();

    // Set expected disconnect — send_ack_for should gracefully return Ok
    client.expect_session_disconnect();

    let receipt = NodeBuilder::new("receipt")
        .attr("from", "120363040237990503@g.us")
        .attr("id", "TEST-RECEIPT-ID")
        .build();

    let result = client.send_ack_for(&receipt.as_node_ref(), None).await;
    assert!(
        result.is_ok(),
        "send_ack_for should return Ok during expected disconnect"
    );
}

// Per-connection notify must NOT set the terminal sticky flag; if it did,
// every reconnect would instantly abort subscribers registered on the
// terminal signal. Regression guard for the CI breakage observed on PR #560.
#[tokio::test]
async fn per_connection_notify_leaves_terminal_signal_untouched() {
    let client = crate::test_utils::create_test_client().await;

    client.notify_connection_shutdown();

    assert!(
        !client.shutdown_signal().is_fired(),
        "terminal shutdown must stay clean when only per-connection fires"
    );
}

// Subscribers registered AFTER a reset must not see the previous
// notifier's fired state. This is the core property that makes reconnect
// work: after cleanup_connection_state notifies the per-connection
// signal, the next connection replaces it with a fresh one.
#[tokio::test]
async fn reset_gives_fresh_per_connection_notifier() {
    let client = crate::test_utils::create_test_client().await;

    client.notify_connection_shutdown();
    assert!(
        client.connection_shutdown_signal().is_fired(),
        "subscriber BEFORE reset sees the notify on the current notifier"
    );

    client.reset_connection_shutdown();

    assert!(
        !client.connection_shutdown_signal().is_fired(),
        "subscribers AFTER reset must NOT see the previous notifier's state"
    );
}

// Capture-once regression guard: a ShutdownSignal captured before a reset
// must keep observing the pre-reset fired state. Without this, a
// reconnect after the old notifier is replaced in the Mutex would
// strand long-lived tasks (e.g. keepalive) on a new notifier they
// never registered for. See keepalive_loop which captures its signal
// once at task startup.
#[tokio::test]
async fn captured_signal_keeps_observing_old_notifier_after_reset() {
    let client = crate::test_utils::create_test_client().await;

    let captured = client.connection_shutdown_signal();
    client.notify_connection_shutdown();
    client.reset_connection_shutdown();

    assert!(
        captured.is_fired(),
        "captured signal must retain the pre-reset notifier's fired state"
    );
}

// Terminal disconnect() must also wake per-connection subscribers via
// cleanup_connection_state, so keepalive/request/read loop exit promptly.
#[tokio::test]
async fn terminal_disconnect_propagates_to_per_connection_signal() {
    let client = crate::test_utils::create_test_client().await;
    let conn_signal = client.connection_shutdown_signal();

    let _ = client.shutdown().await;

    assert!(
        conn_signal.is_fired(),
        "disconnect must fire per-connection via cleanup_connection_state"
    );
    assert!(
        client.shutdown_signal().is_fired(),
        "disconnect must also fire terminal"
    );
}

/// Dropping the last owner must release persistence handles promptly.
#[tokio::test]
async fn dropping_fresh_client_releases_it_without_shutdown() {
    let client = crate::test_utils::create_test_client().await;
    let weak = Arc::downgrade(&client);

    drop(client);

    tokio::time::timeout(Duration::from_secs(5), async {
        while weak.strong_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "client is still retained by a background task (strong_count={})",
            weak.strong_count()
        )
    });
}

/// Locks the zero-allocation property of the ack miss path: id resolution and
/// the waiter probe must borrow from the node buffer. An `into_owned()` here
/// costs one String per received ack, which the e2e dhat profile caught live.
#[tokio::test]
async fn ack_miss_path_does_not_heap_allocate() {
    let client = crate::test_utils::create_test_client().await;

    let node = Arc::new(owned_ack_node("3EB0A9252A8F12B7E2"));

    // A per-call String shows up in every window, so the minimum only reaches 0
    // when the path is clean.
    let min_delta = crate::test_alloc::min_allocs(0, || {
        let handled = client.handle_ack_response_arc(&node);
        assert!(!handled, "no waiter is registered for this id");
    });
    assert_eq!(min_delta, 0, "ack miss path must not allocate");
}

/// The public stats snapshot must reflect the client's counters plus the
/// client-level fields (reconnect errors, throttled resends) it fills in.
#[tokio::test]
async fn stats_snapshot_reflects_counters() {
    let client = crate::test_utils::create_test_client().await;

    client.stats.record_frame_sent(150);
    client.stats.record_recv_batch(300, 2);
    client.stats.record_message_sent();
    client.set_reconnect_errors_for_test(3, Ordering::Relaxed);

    let snap = client.stats();
    assert_eq!(snap.bytes_sent, 150);
    assert_eq!(snap.frames_sent, 1);
    assert_eq!(snap.bytes_received, 300);
    assert_eq!(snap.frames_received, 2);
    assert_eq!(snap.messages_sent, 1);
    assert_eq!(snap.reconnect_errors, 3);
    assert_eq!(snap.resends_throttled, 0);
}

/// A clock read leaves the module on wasm32/embedded, so the wire path owes a
/// budget: only the send that arms the dead-socket anchor may date itself, and
/// only one stamp may be spent per received transport event.
///
/// It also owes a *clock*. Every stamp here anchors a deadline the keepalive
/// measures elapsed time against, so all of them are monotonic: a wall-clock
/// read on this path is a timeout a system-clock adjustment can fire, which is
/// what killed a healthy socket in issue #1376.
#[test]
fn wire_bookkeeping_reads_the_clock_only_where_a_value_is_used() {
    use wacore::time::clock_reads;

    let stats = wacore::stats::SessionStats::new();

    let arming = clock_reads::snapshot();
    stats.record_frame_sent(10);
    assert_eq!(
        clock_reads::since(arming).monotonic,
        1,
        "the send that arms the anchor dates it"
    );

    let armed = clock_reads::snapshot();
    for _ in 0..16 {
        stats.record_frame_sent(10);
    }
    assert_eq!(
        clock_reads::since(armed).monotonic,
        0,
        "sends under an already-armed anchor have nothing to date"
    );

    let recv = clock_reads::snapshot();
    stats.mark_recv_activity();
    stats.record_recv_batch(100, 1);
    assert_eq!(
        clock_reads::since(recv).monotonic,
        1,
        "a single-frame batch is stamped once, at arrival"
    );

    let long_batch = clock_reads::snapshot();
    stats.mark_recv_activity();
    stats.record_recv_batch(100, 4);
    assert_eq!(
        clock_reads::since(long_batch).monotonic,
        2,
        "a long batch re-stamps on completion so a slow drain is not read as silence"
    );

    let rearm = clock_reads::snapshot();
    stats.record_frame_sent(10);
    assert_eq!(
        clock_reads::since(rearm).monotonic,
        1,
        "the receive cancelled the anchor, so this send arms it again"
    );

    let whole_path = clock_reads::snapshot();
    stats.record_frame_sent(10);
    stats.mark_recv_activity();
    stats.record_recv_batch(100, 4);
    stats.record_frame_sent(10);
    assert_eq!(
        clock_reads::since(whole_path).wall,
        0,
        "a wall-clock stamp here is a watchdog deadline a clock adjustment can move"
    );
}

/// The public snapshot still answers "last seen at T" in the wall-clock frame a
/// consumer reads it in, even though the field behind it is monotonic.
#[test]
fn the_snapshot_still_reports_last_receive_as_a_wall_clock_instant() {
    let stats = wacore::stats::SessionStats::new();
    assert_eq!(
        stats.snapshot().last_data_received_ms,
        0,
        "nothing received yet"
    );

    let before = wacore::time::now_millis().max(0) as u64;
    stats.mark_recv_activity();
    let reported = stats.snapshot().last_data_received_ms;
    let after = wacore::time::now_millis().max(0) as u64;

    assert!(
        (before..=after).contains(&reported),
        "expected a wall-clock instant inside [{before}, {after}], got {reported}"
    );
}

/// Handling a received stanza must not ask for the time: the read loop already
/// stamped arrival, and nothing downstream of it dates anything.
#[tokio::test]
async fn received_stanza_handling_reads_no_clock() {
    use wacore::time::clock_reads;

    let client = crate::test_utils::create_test_client().await;
    let receipt = || {
        to_owned_node(
            &NodeBuilder::new("receipt")
                .attr("id", "3EB0AABBCCDDEEFF001122")
                .attr("from", "5511900000001@s.whatsapp.net")
                .attr("t", "1780000000")
                .build(),
        )
    };

    client.process_decrypted_node(receipt()).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;

    let base = clock_reads::snapshot();
    client.process_decrypted_node(receipt()).await;
    let reads = clock_reads::since(base);

    assert_eq!(reads.wall, 0, "receipt handling reads no wall clock");
    assert_eq!(
        reads.monotonic, 0,
        "receipt handling reads no monotonic clock"
    );
}

/// memory_report must be callable on a fresh client and internally
/// consistent: empty collections report zero entries and zero bytes.
/// The Display sections are sliced by hard-coded boundaries over
/// `collections()`, so adding a cache without moving the boundary silently
/// prints it under the wrong heading and drops the last one of the next
/// section. This pins the layout instead of the individual counts.
#[tokio::test]
async fn memory_report_display_sections_stay_aligned() {
    let client = crate::test_utils::create_test_client_with_name("memory_report_sections").await;
    let report = client.memory_report().await;
    assert_eq!(
        (report.mobile_session.entries, report.mobile_session.bytes),
        (0, 0)
    );
    assert_eq!(
        (
            report.mobile_session_binding.entries,
            report.mobile_session_binding.bytes
        ),
        (0, 0)
    );
    let rendered = report.to_string();

    let ttl_start = rendered
        .find("--- TTL-bounded caches ---")
        .expect("ttl section");
    let lid_pn_start = rendered.find("--- LID/PN maps").expect("lid/pn section");
    let signal_start = rendered.find("--- Signal store").expect("signal section");
    let ttl_block = &rendered[ttl_start..lid_pn_start];
    let lid_pn_block = &rendered[lid_pn_start..signal_start];

    for name in [
        "group_cache:",
        "device_registry_cache:",
        "recent_messages:",
        "group_devices_memo:",
        "dm_devices_memo:",
    ] {
        assert!(
            ttl_block.contains(name),
            "{name} must render under the TTL-bounded heading, got:\n{rendered}"
        );
    }
    // No TTL bounds these; a contact-list-sized map rendered as a TTL-bounded
    // cache would make sustained growth read as normal cache activity.
    for name in [
        "lid_pn (lid):",
        "lid_pn (pn):",
        "lid_pn (hash):",
        "lid_pn (persisted):",
    ] {
        assert!(
            lid_pn_block.contains(name),
            "{name} must render under the LID/PN heading, got:\n{rendered}"
        );
        assert!(
            !ttl_block.contains(name),
            "{name} must not render as a TTL-bounded cache, got:\n{rendered}"
        );
    }
    for name in [
        "signal_sessions:",
        "signal_identities:",
        "signal_sender_keys:",
    ] {
        assert!(
            rendered[signal_start..].contains(name),
            "{name} must render under the Signal heading, got:\n{rendered}"
        );
    }

    let bounded_start = rendered
        .find("--- Byte-bounded receive queues ---")
        .unwrap();
    let unbounded_start = rendered.find("--- Unbounded collections ---").unwrap();
    assert!(rendered[bounded_start..unbounded_start].contains("chat_lane_backlog:"));
    assert!(!rendered[unbounded_start..signal_start].contains("chat_lane_backlog:"));

    // scheduled_cancel_records is bounded at 64 entries, so it renders
    // under Capacity-only caches and stays out of unbounded_counts, whose
    // soak growth check would otherwise flag healthy growth toward the cap.
    let capacity_start = rendered
        .find("--- Capacity-only caches ---")
        .expect("capacity-only section");
    assert_eq!(rendered.matches("scheduled_cancels:").count(), 1);
    assert!(
        rendered[capacity_start..bounded_start].contains("scheduled_cancels:"),
        "scheduled_cancels must render under the capacity-only heading, got:\n{rendered}"
    );
    assert!(
        !rendered[unbounded_start..signal_start].contains("scheduled_cancels:"),
        "scheduled_cancels must not render under the unbounded heading, got:\n{rendered}"
    );
    assert!(
        report
            .unbounded_counts()
            .iter()
            .all(|(name, _)| *name != "scheduled_cancel_records"),
        "a capacity-bounded count must not enter the unbounded growth check"
    );

    // The last two `collections()` entries are transient retention, one section
    // each. Their order is what the two boundary constants encode, so a cache
    // appended to `collections()` without moving them lands here.
    let history_start = rendered
        .find("--- In-flight history sync ---")
        .expect("history sync section");
    let drain_start = rendered
        .find("--- Transient retention ---")
        .expect("transient-retention section");
    assert!(
        history_start < drain_start,
        "sections must render in `collections()` order, got:\n{rendered}"
    );
    assert!(
        rendered[history_start..drain_start].contains("history_sync_tasks:"),
        "history_sync_tasks must render under its own heading, got:\n{rendered}"
    );
    // Bounded to the section, not "somewhere after its heading": an unbounded
    // slice would keep passing if one of these moved into `Plugins` or `Misc`,
    // which is exactly the drift this test exists to catch.
    let drain_end = rendered[drain_start + 1..]
        .find("\n--- ")
        .map_or(rendered.len(), |at| drain_start + 1 + at);
    for name in [
        "inbound_commit_batch:",
        "msg_secret_buffer:",
        "pending_device_sync:",
    ] {
        assert!(
            rendered[drain_start..drain_end].contains(name),
            "{name} must render under the transient-retention heading, got:\n{rendered}"
        );
    }
}

#[cfg(feature = "mobile-core")]
#[tokio::test]
async fn memory_report_attributes_mobile_configuration_and_persisted_buffer_capacity() {
    let client = crate::test_utils::primary_startup_client().await;
    let before = client.memory_report().await;
    assert_eq!(before.mobile_session.entries, 1);
    assert!(before.mobile_session.bytes >= size_of::<crate::RegisteredMobileSession>() as u64);
    assert_eq!(before.mobile_session_binding.entries, 1);

    let snapshot = client.persistence_manager.get_device_snapshot();
    let mut binding = snapshot.mobile_session.as_ref().unwrap().as_ref().clone();
    drop(snapshot);
    let prior_capacity = binding.registration_context.capacity();
    binding.registration_context.reserve(4096);
    let added_capacity = binding.registration_context.capacity() - prior_capacity;
    assert!(added_capacity >= 4096);
    client
        .persistence_manager
        .process_command(DeviceCommand::SetMobileSessionBinding(binding))
        .await;

    let after = client.memory_report().await;
    assert_eq!(
        (after.mobile_session.entries, after.mobile_session.bytes),
        (before.mobile_session.entries, before.mobile_session.bytes)
    );
    assert_eq!(after.mobile_session_binding.entries, 1);
    assert_eq!(
        after.mobile_session_binding.bytes,
        before.mobile_session_binding.bytes + added_capacity as u64
    );
    assert!(
        after.total_estimated_bytes() >= before.total_estimated_bytes() + added_capacity as u64
    );
    let rendered = after.to_string();
    assert!(rendered.contains("mobile_session:"));
    assert!(rendered.contains("mobile_session_binding:"));
}

/// The offline unknown-device queue has no capacity cap: its bound is the drain
/// that empties it, since dropping a user would leave sends to them addressed to
/// a stale device list. That makes the count the only warning a consumer gets,
/// so it has to reach the report.
#[tokio::test]
async fn memory_report_counts_the_offline_device_sync_queue() {
    let client =
        crate::test_utils::create_test_client_with_name("pending_device_sync_report").await;
    assert_eq!(client.memory_report().await.pending_device_sync, 0);

    let jid: Jid = "559980000002@s.whatsapp.net".parse().expect("a test jid");
    assert!(
        client
            .pending_device_sync
            .add_offline(&jid, None, 0, || (None, 0))
    );
    assert!(
        !client
            .pending_device_sync
            .add_offline(&jid, None, 0, || (None, 0)),
        "the queue dedups per user, so a retry storm from one sender adds one entry"
    );
    assert_eq!(client.memory_report().await.pending_device_sync, 1);

    let (queued, epoch, revision) = client
        .pending_device_sync
        .queued_binding()
        .expect("one queued");
    client
        .pending_device_sync
        .take_offline_scoped(queued.as_ref(), epoch, revision, || (None, revision));
    assert_eq!(client.memory_report().await.pending_device_sync, 0);
}

#[tokio::test]
async fn memory_report_counts_lid_pn_hashes_and_persisted_pairs() {
    let client = crate::test_utils::create_test_client_with_name("lid_pn_side_maps").await;
    let before = client.memory_report().await;
    assert_eq!(before.lid_pn_contact_hash_entries.entries, 0);
    assert_eq!(before.lid_pn_persisted_entries.entries, 0);

    let entry = crate::lid_pn_cache::LidPnEntry::new(
        "100000000000002".to_string(),
        "19045550180".to_string(),
        LearningSource::Usync,
    );
    client.lid_pn_cache.add(&entry).await;
    client
        .lid_pn_cache
        .mark_persisted(&entry.phone_number, &entry.lid)
        .await;

    let report = client.memory_report().await;
    assert_eq!(
        report.lid_pn_contact_hash_entries.entries, 2,
        "both sides of a pair are hash-indexed"
    );
    assert_eq!(report.lid_pn_persisted_entries.entries, 1);
    assert!(report.lid_pn_contact_hash_entries.bytes > 0);
    assert_eq!(report.lid_pn_persisted_entries.bytes, 0);
    assert!(
        report.lid_pn_contact_hash_entries.bytes < report.lid_pn_lid_entries.bytes,
        "a side map must not re-charge the payload the entry map already counts"
    );
    let names: Vec<&str> = report
        .unbounded_counts()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert!(names.contains(&"lid_pn_contact_hash_entries"));
    assert!(names.contains(&"lid_pn_persisted_entries"));
}

/// Backlog remains visible even though admission is now structurally bounded.
#[tokio::test]
async fn memory_report_sums_chat_lane_backlog() {
    let client = crate::test_utils::create_test_client_with_name("chat_lane_backlog").await;
    assert_eq!(client.memory_report().await.chat_lane_backlog, 0);

    // A lane with no worker: nothing drains what is enqueued.
    let chat: Jid = "120363000000000042@g.us".parse().unwrap();
    let (queue_tx, _queue_rx) = async_channel::unbounded();
    let lane = ChatLane {
        generation: 0,
        enqueue_lock: Arc::new(Mutex::new(())),
        queue_tx: queue_tx.into(),
        byte_budget: Arc::new(crate::inbound_queue::ByteBudget::new(
            crate::inbound_queue::CHAT_BYTES,
        )),
        worker_running: Arc::new(Mutex::new(())),
    };
    client.chat_lanes.insert(chat.clone(), lane.clone()).await;
    for id in ["A", "B", "C"] {
        let node = NodeBuilder::new("message")
            .attr("from", chat.clone())
            .attr("id", id)
            .build();
        lane.try_enqueue(client.inbound_queues(), node_to_owned_ref(node))
            .expect("three messages fit the bounded lane");
    }

    let report = client.memory_report().await;
    assert_eq!(report.chat_lanes, 1);
    assert_eq!(report.chat_lane_backlog, 3);
    assert!(
        !report
            .unbounded_counts()
            .contains(&("chat_lane_backlog", 3)),
        "a byte-bounded backlog is excluded from unbounded growth checks"
    );
}

/// An online device refresh releases its dedup entry when it finishes. Left
/// in place, the entry outlived the refresh by the whole connection: the user
/// was retained until teardown, and a later unknown device from them never
/// triggered another refresh.
#[tokio::test]
async fn online_device_sync_releases_its_dedup_entry() {
    let (client, runtime) = online_device_sync::fixture("online_device_sync").await;
    let jid: Jid = "19045550180@s.whatsapp.net".parse().unwrap();

    // Not connected, so the refresh fails; the release must not depend on it
    // succeeding. Observe before scheduling, then join the actual future/guard
    // drop instead of assuming 1000 scheduler yields completed SQLite work.
    let completion = runtime.observe_next(None);
    client
        .schedule_unknown_device_sync(jid.clone(), false)
        .await;
    online_device_sync::wait(completion).await;
    assert_eq!(
        client.pending_device_sync.len(),
        0,
        "the dedup entry must leave with the refresh that took it"
    );
    let live_generation = client.connection_generation.load(Ordering::SeqCst);
    assert!(
        client
            .pending_device_sync
            .add_online(&jid, live_generation, None, 0, || (
                None,
                0,
                live_generation
            ),)
            .is_some(),
        "a later unknown device from the same user triggers a refresh again"
    );
}

/// A runtime may drop a spawned future before its first poll. The release
/// guard is built before the spawn and moved into the task, so even then the
/// dedup entry leaves with the work it was deduplicating.
#[tokio::test]
async fn online_device_sync_releases_its_dedup_entry_when_never_polled() {
    let pm = Arc::new(
        PersistenceManager::new(crate::test_utils::create_test_backend().await)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(DropSpawnRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .with_cache_config(CacheConfig::default())
        .build()
        .await
        .expect("test client should build")
        .into_parts();
    let jid: Jid = "19045550180@s.whatsapp.net".parse().unwrap();

    client
        .schedule_unknown_device_sync(jid.clone(), false)
        .await;
    assert_eq!(
        client.pending_device_sync.len(),
        0,
        "a task dropped before its first poll must still release its entry"
    );
    let live_generation = client.connection_generation.load(Ordering::SeqCst);
    assert!(
        client
            .pending_device_sync
            .add_online(&jid, live_generation, None, 0, || (
                None,
                0,
                live_generation
            ),)
            .is_some()
    );
}

/// Expired entries leave a quiet cache only when something sweeps: nothing
/// accesses them and nothing inserts, so without the maintenance tick the
/// dedup gates hold five-minute-old keys for weeks.
#[tokio::test]
async fn cache_maintenance_sweeps_expired_entries() {
    let mut cache_config = CacheConfig::default();
    cache_config.dispatched_messages =
        crate::cache_config::CacheEntryConfig::new(Some(Duration::from_millis(20)), 64);
    let client = crate::test_utils::create_test_client_with_config(
        "cache_maintenance",
        Arc::new(MockHttpClient),
        cache_config,
    )
    .await;

    let chat: Jid = "19045550180@s.whatsapp.net".parse().unwrap();
    let info = Arc::new(crate::types::message::MessageInfo {
        id: "3EB0EXPIRING".into(),
        source: crate::types::message::MessageSource {
            chat: chat.clone(),
            sender: chat,
            ..Default::default()
        },
        ..Default::default()
    });
    client
        .mark_message_dispatched(&info, &wa::Message::default())
        .await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(
        client.dispatched_messages.entry_count(),
        1,
        "a quiet cache keeps its expired entry until swept"
    );

    client.run_cache_maintenance().await;
    assert_eq!(client.dispatched_messages.entry_count(), 0);
    assert_eq!(client.memory_report().await.dispatched_messages, 0);
}

/// Startup reaps what expired while the process was closed, without waiting for
/// a connection to reach the keepalive tick. `expires_at = 0` (never) and
/// future deadlines must survive.
#[tokio::test]
async fn startup_maintenance_sweeps_expired_secrets_without_a_connection() {
    use wacore::store::traits::MsgSecretEntry;

    let now = wacore::time::now_secs();
    let backend = crate::test_utils::create_test_backend().await;
    backend
        .put_msg_secrets(vec![
            MsgSecretEntry {
                chat: "19045550180@s.whatsapp.net".into(),
                sender: "19045550180@s.whatsapp.net".into(),
                msg_id: "STARTUP_NEVER".into(),
                secret: crate::MessageSecret::from_bytes([1u8; 32]),
                expires_at: 0,
                message_ts: 0,
            },
            MsgSecretEntry {
                chat: "19045550180@s.whatsapp.net".into(),
                sender: "19045550180@s.whatsapp.net".into(),
                msg_id: "STARTUP_FUTURE".into(),
                secret: crate::MessageSecret::from_bytes([2u8; 32]),
                expires_at: now + 86_400,
                message_ts: 0,
            },
            MsgSecretEntry {
                chat: "19045550180@s.whatsapp.net".into(),
                sender: "19045550180@s.whatsapp.net".into(),
                msg_id: "STARTUP_EXPIRED".into(),
                secret: crate::MessageSecret::from_bytes([3u8; 32]),
                expires_at: now - 86_400,
                message_ts: 0,
            },
        ])
        .await
        .expect("seed secrets");

    let client = crate::test_utils::create_test_client_with_backend(Arc::clone(&backend)).await;
    // Construction spawns the sweep detached; run the startup body directly so
    // the test is deterministic instead of racing a task.
    client.run_startup_retention_cleanup().await;

    let present = |id: &'static str| {
        let backend = Arc::clone(&backend);
        async move {
            backend
                .get_msg_secret(
                    "19045550180@s.whatsapp.net",
                    "19045550180@s.whatsapp.net",
                    id,
                )
                .await
                .expect("lookup")
                .is_some()
        }
    };
    assert!(
        present("STARTUP_NEVER").await,
        "expires_at = 0 must survive"
    );
    assert!(
        present("STARTUP_FUTURE").await,
        "a future deadline must survive"
    );
    assert!(
        !present("STARTUP_EXPIRED").await,
        "the startup pass must reap a passed deadline"
    );
}

/// The startup pass must not touch the pending-inbound durability buffer: a
/// message whose hook has not committed is still replayable, and deleting its
/// buffered copy before the server redelivers it turns the redelivery into an
/// acked duplicate that never reaches the hook.
#[tokio::test]
async fn startup_maintenance_leaves_the_pending_inbound_buffer_alone() {
    use crate::store::SqliteStore;
    use portable_atomic::AtomicU64;
    use std::sync::atomic::Ordering;

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let unique_id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db_name = format!(
        "file:startup_pending_{}_{}?mode=memory&cache=shared",
        std::process::id(),
        unique_id
    );
    let sqlite = SqliteStore::open(&db_name)
        .await
        .expect("backend initializes");
    let shared = sqlite.shared();
    let store: Arc<dyn crate::store::traits::Backend> = Arc::new(sqlite);
    let chat = "19045550180@s.whatsapp.net";
    store
        .store_pending_inbound(chat, chat, "STARTUP_PENDING", b"plaintext")
        .await
        .expect("seed pending inbound");

    // Age the row past the 7-day pending-inbound TTL so a full sweep would
    // delete it. The backend trait has no UPDATE, so this goes through the
    // store's own query handle.
    shared
        .run(|conn| {
            use diesel::RunQueryDsl;
            diesel::sql_query(
                "UPDATE pending_inbound_messages SET inserted_at = 0 WHERE id = 'STARTUP_PENDING';",
            )
            .execute(conn)
            .map_err(|e| crate::store::error::StoreError::Database(Box::new(e)))?;
            Ok(())
        })
        .await
        .expect("age the row");

    let client = crate::test_utils::create_test_client_with_backend(Arc::clone(&store)).await;
    client.run_startup_retention_cleanup().await;

    assert!(
        store
            .get_pending_inbound(chat, chat, "STARTUP_PENDING")
            .await
            .expect("lookup")
            .is_some(),
        "the startup pass must preserve a buffered message awaiting redelivery"
    );

    // The control: the full sweep does prune it, so the assertion above is
    // about the scope, not about a row that could never be deleted.
    client.run_retention_cleanup(7200).await;
    assert!(
        store
            .get_pending_inbound(chat, chat, "STARTUP_PENDING")
            .await
            .expect("lookup")
            .is_none(),
        "the keepalive sweep must still prune an expired pending-inbound row"
    );
}

#[tokio::test]
async fn memory_report_on_fresh_client() {
    // recent_messages is capacity-0 (disabled) by default; enable it so the
    // byte-attribution assertion below has a collection to land in.
    let mut cache_config = CacheConfig::default();
    cache_config.recent_messages =
        crate::cache_config::CacheEntryConfig::new(Some(Duration::from_secs(300)), 64);
    let client = crate::test_utils::create_test_client_with_config(
        "memory_report",
        Arc::new(MockHttpClient),
        cache_config,
    )
    .await;

    let report = client.memory_report().await;
    assert_eq!(report.recent_messages.entries, 0);
    assert_eq!(report.recent_messages.bytes, 0);
    assert_eq!(report.group_distribution_locks, 0);
    assert_eq!(report.group_distribution_lock_evictions, 0);
    assert_eq!(report.group_distribution_lock_eviction_blocks, 0);
    assert_eq!(report.signal_sessions.entries, 0);
    assert_eq!(report.response_waiters, 0);

    // Retained bytes must appear once something is cached.
    let key = ChatMessageId::new(
        "559980000001@s.whatsapp.net".parse().unwrap(),
        "3EB0TESTMSGID".into(),
    );
    client
        .recent_messages
        .insert(key, Arc::new(vec![0u8; 2048]))
        .await;
    let report = client.memory_report().await;
    assert_eq!(report.recent_messages.entries, 1);
    assert!(
        report.recent_messages.bytes >= 2048,
        "cached payload bytes must be attributed (got {})",
        report.recent_messages.bytes
    );
    assert!(report.total_estimated_bytes() >= 2048);
    // Display must render without panicking.
    let _ = report.to_string();
}

#[tokio::test]
async fn memory_report_tracks_core_event_handler_table() {
    let client = crate::test_utils::create_test_client_with_name("memory_event_handlers").await;
    assert_eq!(client.memory_report().await.core_event_handlers.entries, 0);

    let (handler, _events) = wacore::types::events::ChannelEventHandler::new();
    let subscription = client.subscribe_handler(handler);
    let retained = client.memory_report().await.core_event_handlers;
    assert_eq!(retained.entries, 1);
    assert!(retained.bytes > 0);

    assert!(subscription.unsubscribe());
    let released = client.memory_report().await.core_event_handlers;
    assert_eq!(released.entries, 0);
    assert_eq!(released.bytes, 0);
}

/// resource_report (workstream F) composes the client's own memory_report with
/// the out-of-client components, folds in an AllocMeter snapshot when installed,
/// and is Display-able.
#[tokio::test]
async fn resource_report_composes_client_and_out_of_client_components() {
    use wacore::stats::{AllocMeter, TaskInstrument};

    let client = crate::test_utils::create_test_client().await;

    let report = client.resource_report().await;

    // The client sub-report equals memory_report's total.
    let mem = client.memory_report().await;
    assert_eq!(
        report.client.total_estimated_bytes(),
        mem.total_estimated_bytes()
    );

    // The SQLite backend is intentionally best-effort and uses a non-blocking pool checkout.
    // A concurrently held single connection may therefore report no storage sample; when a sample
    // is available, its two SQLite-derived fields must remain coherent. The backend's dedicated
    // resource-report test deterministically verifies the concrete page-cache calculation.
    assert_eq!(
        report.storage.memory_bytes.is_some(),
        report.storage.pages.is_some()
    );

    // No transport is connected and the mock HTTP client reports nothing.
    assert!(report.transport.is_none());
    assert!(report.http.is_none());
    assert!(report.alloc.is_none(), "no alloc meter installed yet");

    // The total includes the storage estimate on top of client collections.
    assert!(report.total_estimated_bytes() >= report.storage.total_bytes());
    let _ = report.to_string();

    // Install an alloc meter and charge a known allocation inside a poll scope;
    // the next report folds in its snapshot.
    let meter = Arc::new(AllocMeter::new());
    meter.on_poll_start();
    AllocMeter::on_alloc(4096);
    meter.on_poll_end();
    let _ = client.alloc_meter.set(meter);

    let report = client.resource_report().await;
    let alloc = report
        .alloc
        .expect("alloc snapshot folded in once installed");
    assert_eq!(alloc.allocated_bytes, 4096);
    assert_eq!(alloc.allocations, 1);
}

/// InstrumentedRuntime must invoke the TaskInstrument around polls of spawned
/// futures and blocking closures, and CpuMeter must accumulate them.
#[tokio::test]
async fn instrumented_runtime_reports_to_cpu_meter() {
    use wacore::runtime::Runtime as _;
    use wacore::stats::{CpuMeter, InstrumentedRuntime};

    let meter = Arc::new(CpuMeter::new());
    let runtime =
        InstrumentedRuntime::new(Arc::new(crate::runtime_impl::TokioRuntime), meter.clone());

    let (tx, rx) = oneshot::channel::<()>();
    runtime
        .spawn(Box::pin(async move {
            let _ = tx.send(());
        }))
        .detach();
    rx.await.expect("spawned future ran");

    let after_spawn = meter.snapshot();
    assert!(after_spawn.polls >= 1, "spawned future polls are metered");

    runtime.spawn_blocking(Box::new(|| {})).await;
    let after_blocking = meter.snapshot();
    assert!(
        after_blocking.polls > after_spawn.polls,
        "blocking work is metered too"
    );
}

/// `spawn_detached` is the fire-and-forget path most of the read loop uses. The
/// decorator forwards it instead of falling back to `spawn`, so it must still
/// meter every poll of the task.
#[tokio::test]
async fn instrumented_runtime_meters_detached_spawns() {
    use wacore::runtime::Runtime as _;
    use wacore::stats::{CpuMeter, InstrumentedRuntime};

    let meter = Arc::new(CpuMeter::new());
    let runtime =
        InstrumentedRuntime::new(Arc::new(crate::runtime_impl::TokioRuntime), meter.clone());

    let (tx, rx) = oneshot::channel::<()>();
    runtime.spawn_detached(Box::pin(async move {
        tokio::task::yield_now().await;
        let _ = tx.send(());
    }));
    rx.await.expect("detached future ran");

    assert!(
        meter.snapshot().polls >= 2,
        "a detached task is metered on every poll, got {}",
        meter.snapshot().polls
    );
}

/// Cancellation through the decorator: aborting a metered task mid-flight must
/// leave the meter balanced, so work that runs afterwards is still attributed
/// to whoever actually did it.
#[tokio::test]
async fn aborting_a_metered_task_keeps_the_meter_balanced() {
    use wacore::runtime::Runtime as _;
    use wacore::stats::{AllocMeter, InstrumentedRuntime, TaskInstrument};

    let meter = AllocMeter::new();
    let instrument: Arc<dyn TaskInstrument> = Arc::new(meter.clone());
    let runtime = InstrumentedRuntime::new(
        Arc::new(crate::runtime_impl::TokioRuntime),
        Arc::clone(&instrument),
    );

    let (started_tx, started_rx) = oneshot::channel::<()>();
    let handle = runtime.spawn(Box::pin(async move {
        let _ = started_tx.send(());
        std::future::pending::<()>().await;
    }));
    started_rx.await.expect("task started");
    handle.abort();
    tokio::task::yield_now().await;

    // `#[tokio::test]` drives a current-thread runtime, so the aborted task ran
    // on this very thread: a scope it failed to close would charge this probe.
    let after_abort = meter.snapshot();
    AllocMeter::on_alloc(4096);
    assert_eq!(
        meter.snapshot().allocations,
        after_abort.allocations,
        "the aborted task must not still be the active scope"
    );

    // And the meter still attributes work that follows.
    let (tx, rx) = oneshot::channel::<()>();
    runtime.spawn_detached(Box::pin(async move {
        AllocMeter::on_alloc(512);
        let _ = tx.send(());
    }));
    rx.await.expect("follow-up task ran");
    assert!(
        meter.snapshot().allocated_bytes >= after_abort.allocated_bytes + 512,
        "the follow-up task is still charged"
    );
}

/// A status@broadcast stanza feeds the same per-chat queue a `<message>` does,
/// so its enqueue must keep the read loop's arrival order.
#[tokio::test]
async fn status_broadcast_stanzas_are_dispatched_inline() {
    use wacore_binary::builder::NodeBuilder;

    let client = create_offline_sync_test_client().await;

    let status = NodeBuilder::new("status")
        .attr("from", "status@broadcast")
        .attr("id", "INLINE-1")
        .build();
    assert!(
        client.processes_inline(&status.as_node_ref()),
        "a status@broadcast stanza must keep the read loop's arrival order"
    );

    let message = NodeBuilder::new("message")
        .attr("from", "status@broadcast")
        .attr("id", "INLINE-2")
        .build();
    assert!(
        client.processes_inline(&message.as_node_ref()),
        "the pre-existing <message> form is unchanged"
    );

    let newsletter_status = NodeBuilder::new("status")
        .attr("from", "120363298765432100@newsletter")
        .attr("id", "INLINE-3")
        .build();
    assert!(
        !client.processes_inline(&newsletter_status.as_node_ref()),
        "a newsletter <status> has no per-chat queue to order"
    );

    for from in [
        "15550000002@s.whatsapp.net",
        "100000000000002@lid",
        "120363000000000001@g.us",
    ] {
        let status = NodeBuilder::new("status")
            .attr("from", from)
            .attr("id", "INLINE-4")
            .build();
        assert!(
            client.processes_inline(&status.as_node_ref()),
            "status ACK admission must preserve arrival order"
        );
    }
}

/// The server counts status updates and calls separately, so a preview that
/// only reports messages/notifications/receipts leaves part of the backlog
/// unaccounted for.
#[tokio::test]
async fn offline_preview_reports_status_and_call_counts() {
    use wacore::types::events::{Event, EventHandler};

    #[derive(Default)]
    struct PreviewRecorder {
        previews: std::sync::Mutex<Vec<wacore::types::events::OfflineSyncPreview>>,
    }

    impl EventHandler for PreviewRecorder {
        fn handle_event(&self, event: Arc<Event>) {
            if let Event::OfflineSyncPreview(preview) = &*event {
                self.previews.lock().unwrap().push(preview.clone());
            }
        }
    }

    let client = create_offline_sync_test_client().await;
    let recorder = Arc::new(PreviewRecorder::default());
    client
        .core
        .event_bus
        .subscribe_handler(recorder.clone())
        .detach();

    let node = NodeBuilder::new("ib")
        .children([NodeBuilder::new("offline_preview")
            .attr("count", "9")
            .attr("message", "2")
            .attr("notification", "1")
            .attr("receipt", "1")
            .attr("appdata", "1")
            .attr("call", "1")
            .attr("status", "3")
            .build()])
        .build();

    client.process_node(node_to_owned_ref(node)).await;

    let previews = recorder.previews.lock().unwrap();
    let preview = previews
        .first()
        .expect("a preview event must be dispatched");
    assert_eq!(preview.total, 9);
    assert_eq!(preview.messages, 2);
    assert_eq!(preview.notifications, 1);
    assert_eq!(preview.receipts, 1);
    assert_eq!(preview.app_data_changes, 1);
    assert_eq!(preview.calls, 1);
    assert_eq!(preview.statuses, 3);
}

/// A preview from a server that never sends the newer counts still parses.
#[tokio::test]
async fn offline_preview_defaults_absent_counts_to_zero() {
    use wacore::types::events::{Event, EventHandler};

    #[derive(Default)]
    struct PreviewRecorder {
        previews: std::sync::Mutex<Vec<wacore::types::events::OfflineSyncPreview>>,
    }

    impl EventHandler for PreviewRecorder {
        fn handle_event(&self, event: Arc<Event>) {
            if let Event::OfflineSyncPreview(preview) = &*event {
                self.previews.lock().unwrap().push(preview.clone());
            }
        }
    }

    let client = create_offline_sync_test_client().await;
    let recorder = Arc::new(PreviewRecorder::default());
    client
        .core
        .event_bus
        .subscribe_handler(recorder.clone())
        .detach();

    let node = NodeBuilder::new("ib")
        .children([NodeBuilder::new("offline_preview")
            .attr("count", "1")
            .attr("message", "1")
            .build()])
        .build();

    client.process_node(node_to_owned_ref(node)).await;

    let previews = recorder.previews.lock().unwrap();
    let preview = previews
        .first()
        .expect("a preview event must be dispatched");
    assert_eq!(preview.total, 1);
    assert_eq!(preview.calls, 0);
    assert_eq!(preview.statuses, 0);
}

/// A phash waiter is resolved by an ack that may never arrive, and nothing
/// polls it. The sweep has to drop the stale one, or a non-empty map reads as
/// "IQ pending" and silences pings for the life of the connection.
#[test]
fn phash_waiter_sweep_drops_only_entries_that_lived_through_a_sweep() {
    use crate::client::{PhashWaiter, ResponseWaiter, ResponseWaiterMap};
    use futures::channel::oneshot;

    use std::mem::{align_of, size_of};
    type GroupSnapshot = crate::send::group_repair::GroupSendSnapshot;
    assert!(
        size_of::<ResponseWaiter>()
            <= size_of::<(PhashWaiter, Box<GroupSnapshot>)>() + align_of::<ResponseWaiter>()
    );
    let mut map = ResponseWaiterMap::default();
    let waiter = |registered_epoch: u64| {
        ResponseWaiter::Phash(PhashWaiter {
            expected: wacore_binary::CompactString::from("hash"),
            jid: "13135550100@s.whatsapp.net".parse().expect("valid jid"),
            invalidate_group_cache: false,
            dm_devices: None,
            ack_devices: Vec::new(),
            registered_epoch,
        })
    };

    let epoch = map.current_epoch();
    map.insert("first".to_string(), waiter(epoch));
    let (iq_tx, _iq_rx) = oneshot::channel();
    map.insert("iq".to_string(), ResponseWaiter::Iq(iq_tx));

    // One sweep is not enough: the waiter registered in the current epoch is
    // still within its window, so an ack in flight is not discarded early.
    map.drop_expired_ack_waiters();
    assert!(
        map.remove("first").is_some(),
        "a waiter must survive the sweep of the epoch it registered in"
    );

    // Registered before a sweep, then swept again: now it is stale.
    let epoch = map.current_epoch();
    map.insert("stale".to_string(), waiter(epoch));
    map.drop_expired_ack_waiters();
    map.drop_expired_ack_waiters();
    assert!(
        map.remove("stale").is_none(),
        "a waiter that lived through a full sweep must be dropped"
    );
    assert!(
        map.remove("iq").is_some(),
        "the sweep must never touch IQ waiters, which have their own cleanup"
    );
}

/// A non-reconnectable connect failure releases work parked in
/// `await_connection`, having decided the session is over.
///
/// What this pins is the outcome, and only that. It does **not** pin the order
/// of the stores and the notify inside `handle_connect_failure`, and no test at
/// this level can: nothing awaits between them, so the waiter is never
/// scheduled into the gap and the assertions below hold either way. Reordering
/// them keeps this test green.
///
/// That order is held by the comment at the notify, not from here. It is worth
/// holding because the announcement is what wakes the wait, and the wait
/// answers by reading state — announcing first offers it a client that has not
/// yet decided. Pinning it would mean a pause hook between the two, in
/// production code, to catch a race that `cleanup_connection_state` and the run
/// loop's exit both go on to correct. Not worth the hook.
#[tokio::test]
async fn a_terminal_connect_failure_releases_a_parked_wait() {
    let client = create_offline_sync_test_client().await;
    client.set_driver_running_for_test(true, Ordering::Relaxed);

    let waiter = {
        let client = Arc::clone(&client);
        tokio::spawn(async move { client.await_connection().await })
    };
    crate::test_utils::poll_until("the waiter to park on the notifier", || {
        client.session_state_notifier.total_listeners() >= 1
    })
    .await;

    // 403 is REASON_LOCKED: not transient, so no replacement is coming.
    let failure = NodeBuilder::new("failure").attr("reason", "403").build();
    client.handle_connect_failure(&failure.as_node_ref()).await;

    assert!(
        client.is_terminal(),
        "the failure decided the session is over"
    );
    assert!(
        !tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("and the wait must end on that decision")
            .expect("the waiter should not panic"),
        "reporting that no connection arrived"
    );
}

/// The write-once cells (`group_cache`, `app_state_processor`) are read on the
/// send and app-state paths on the strength of never being rebuilt. These prove
/// the three ways that could break: a second call, a reconnect cleanup, and a
/// racing first call.
#[tokio::test]
async fn write_once_cells_return_the_same_instance_across_calls() {
    let client = crate::test_utils::create_test_client().await;

    let group_cache = client.get_group_cache().clone();
    let processor = client.get_app_state_processor().clone();

    assert!(
        Arc::ptr_eq(&group_cache, client.get_group_cache()),
        "the group cache must not be rebuilt on a second read"
    );
    assert!(
        Arc::ptr_eq(&processor, client.get_app_state_processor()),
        "the app-state processor must not be rebuilt on a second read"
    );
}

#[tokio::test]
async fn reconnect_cleanup_leaves_the_write_once_cells_installed() {
    let client = crate::test_utils::create_test_client().await;

    let group_cache = client.get_group_cache().clone();
    let processor = client.get_app_state_processor().clone();

    client.cleanup_connection_state().await;

    assert!(
        Arc::ptr_eq(&group_cache, client.get_group_cache()),
        "cleanup must not drop the group cache"
    );
    assert!(
        Arc::ptr_eq(&processor, client.get_app_state_processor()),
        "cleanup clears the processor's key cache in place, it does not replace it"
    );
    assert!(
        client.initialized_group_cache().is_some() && client.app_state_processor.get().is_some(),
        "and neither cell may fall back to uninitialized"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_first_readers_agree_on_one_instance() {
    let client = crate::test_utils::create_test_client().await;

    // OS threads and a blocking barrier, not tasks on a worker pool: the
    // getters are synchronous now, so every reader can be inside `get_or_init`
    // at once instead of at most `worker_threads` of them, and none can be
    // spawned late enough to find the cell already warm.
    const READERS: usize = 16;
    let results = tokio::task::spawn_blocking(move || {
        let start = std::sync::Barrier::new(READERS);
        std::thread::scope(|scope| {
            let readers: Vec<_> = (0..READERS)
                .map(|_| {
                    let client = &client;
                    let start = &start;
                    scope.spawn(move || {
                        start.wait();
                        (
                            client.get_group_cache().clone(),
                            client.get_app_state_processor().clone(),
                        )
                    })
                })
                .collect();
            readers
                .into_iter()
                .map(|reader| reader.join().expect("reader thread should not panic"))
                .collect::<Vec<_>>()
        })
    })
    .await
    .expect("blocking scope should not panic");

    let (first_cache, first_processor) = &results[0];
    for (cache, processor) in &results {
        assert!(
            Arc::ptr_eq(first_cache, cache),
            "every racing reader must observe the same group cache"
        );
        assert!(
            Arc::ptr_eq(first_processor, processor),
            "every racing reader must observe the same app-state processor"
        );
    }
}

fn test_chatstate_stanza() -> wacore::iq::chatstate::ChatstateStanza {
    use wacore::iq::chatstate::{ChatstateSource, ChatstateStanza};
    use wacore::types::presence::ChatActivity;

    ChatstateStanza {
        source: ChatstateSource::User {
            from: "15550001111@s.whatsapp.net".parse().expect("valid jid"),
        },
        state: ChatActivity::Typing,
    }
}

#[tokio::test]
async fn chatstate_dispatch_skips_the_event_build_with_no_handlers() {
    let client = crate::test_utils::create_test_client().await;

    client
        .dispatch_chatstate_event(test_chatstate_stanza())
        .await;

    assert_eq!(
        client.chatstate_events_built.load(Ordering::Acquire),
        0,
        "the default registers no handler, so nothing should read the event"
    );
}

#[tokio::test]
async fn chatstate_dispatch_reaches_every_registered_handler() {
    let client = crate::test_utils::create_test_client().await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));

    let subscriptions: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|tag| {
            let seen = seen.clone();
            client.subscribe_chatstate_handler(Arc::new(move |event| {
                seen.lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((tag, event.chat.to_string()));
            }))
        })
        .collect();

    client
        .dispatch_chatstate_event(test_chatstate_stanza())
        .await;

    crate::test_utils::poll_until("both chatstate handlers ran", || {
        seen.lock().unwrap_or_else(|p| p.into_inner()).len() == 2
    })
    .await;

    let mut seen = seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
    seen.sort();
    assert_eq!(
        seen,
        vec![
            ("first", "15550001111@s.whatsapp.net".to_string()),
            ("second", "15550001111@s.whatsapp.net".to_string()),
        ]
    );
    assert_eq!(
        client.chatstate_events_built.load(Ordering::Acquire),
        1,
        "the event is built once and cloned per handler"
    );
    drop(subscriptions);
    assert_eq!(client.chatstate_handler_count.load(Ordering::Relaxed), 0);
    client
        .dispatch_chatstate_event(test_chatstate_stanza())
        .await;
    assert_eq!(client.chatstate_events_built.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn chatstate_bus_adapter_preserves_parsed_states_and_subscription_lifetime() {
    use crate::handlers::chatstate::ChatstateHandler;
    use crate::handlers::traits::StanzaHandler;
    use wacore::types::events::{ChannelEventHandler, EventInterest, EventKind};
    use wacore::types::presence::ChatActivity;
    let client = crate::test_utils::create_test_client().await;
    let (tx, rx) = async_channel::unbounded();
    let subscription = client.subscribe_chatstate_handler(Arc::new(move |event| {
        tx.try_send(event).unwrap();
    }));
    let (bus, events) = ChannelEventHandler::with_capacity(8);
    let _bus_subscription = client.subscribe(EventInterest::of(&[EventKind::ChatPresence]), bus);
    for group in [false, true] {
        for (tag, media, expected) in [
            ("composing", None, ChatActivity::Typing),
            ("composing", Some("audio"), ChatActivity::RecordingAudio),
            ("paused", None, ChatActivity::Idle),
        ] {
            let chat = if group {
                "120363000001@g.us"
            } else {
                "12025550102@s.whatsapp.net"
            };
            let mut state = NodeBuilder::new(tag);
            if let Some(media) = media {
                state = state.attr("media", media);
            }
            let mut stanza = NodeBuilder::new("chatstate")
                .attr("from", chat)
                .children([state.build()]);
            if group {
                stanza = stanza.attr("participant", "12025550103@s.whatsapp.net");
            }
            assert!(
                ChatstateHandler
                    .handle(
                        client.clone(),
                        crate::test_utils::node_to_owned_ref(&stanza.build()),
                        &mut false
                    )
                    .await
            );
            let legacy_view = rx.recv().await.unwrap();
            assert_eq!(legacy_view.chat.to_string(), chat);
            assert_eq!(legacy_view.state, expected);
            assert_eq!(
                legacy_view.participant.as_ref().map(ToString::to_string),
                group.then(|| "12025550103@s.whatsapp.net".to_string())
            );
            let Event::ChatPresence(update) = &*events.recv().await.unwrap() else {
                panic!("chat presence")
            };
            let equivalent = ChatStateEvent::from_presence(update);
            assert_eq!(equivalent.chat, legacy_view.chat);
            assert_eq!(equivalent.participant, legacy_view.participant);
            assert_eq!(equivalent.state, legacy_view.state);
            assert!(
                rx.try_recv().is_err(),
                "one fact per registration, no second dispatcher"
            );
            assert!(events.try_recv().is_err(), "one shared bus fact");
        }
    }
    drop(subscription);
    client
        .dispatch_chatstate_event(test_chatstate_stanza())
        .await;
    assert!(rx.try_recv().is_err());
    assert_eq!(client.chatstate_handler_count.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn slow_callback_does_not_hold_chatstate_protocol_dispatch() {
    use crate::bot::{CallbackEventHandler, EventDelivery};
    use crate::handlers::{chatstate::ChatstateHandler, traits::StanzaHandler};
    use wacore::types::events::{ChannelEventHandler, EventInterest, EventKind};
    let client = crate::test_utils::create_test_client().await;
    let (started_tx, started_rx) = async_channel::bounded(1);
    let callback = CallbackEventHandler::from_callback(
        &client,
        EventInterest::of(&[EventKind::ChatPresence]),
        EventDelivery::Ordered { capacity: 1 },
        move |_, _| {
            let tx = started_tx.clone();
            async move {
                tx.send(()).await.unwrap();
                std::future::pending::<()>().await;
            }
        },
    );
    let _callback_subscription = client.subscribe_handler(callback.clone());
    let (bus, events) = ChannelEventHandler::with_capacity(8);
    let _bus_subscription = client.subscribe_handler(bus);
    let node = crate::test_utils::node_to_owned_ref(
        &NodeBuilder::new("chatstate")
            .attr("from", "12025550102@s.whatsapp.net")
            .children([NodeBuilder::new("composing").build()])
            .build(),
    );
    ChatstateHandler
        .handle(client.clone(), node.clone(), &mut false)
        .await;
    started_rx.recv().await.unwrap();
    // The actual stanza handler keeps dispatching while the consumer is parked.
    for _ in 0..3 {
        ChatstateHandler
            .handle(client.clone(), node.clone(), &mut false)
            .await;
    }
    assert_eq!(events.len(), 4);
    assert_eq!(callback.stats().dropped_full, 2);
    assert_eq!(callback.stats().callbacks_active, 1);
    let _ = client.shutdown().await;
    crate::test_utils::poll_until("slow callback cancelled", || {
        callback.stats().callbacks_active == 0
    })
    .await;
}

/// Exercise encrypted transport frames and the central reader, not just direct
/// bus dispatch. A parked observer must not delay an unrelated IQ response.
#[tokio::test]
async fn central_reader_resolves_iq_while_event_callback_is_pending() {
    use crate::bot::{CallbackEventHandler, EventDelivery};
    use crate::transport::TransportEvent;
    use wacore::handshake::NoiseCipher;
    use wacore::net::DisconnectReason;
    use wacore::types::events::{EventInterest, EventKind};

    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    let (tx, receiver) = async_channel::bounded(8);
    *client.transport_events.lock().await = Some(receiver);
    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let callback = CallbackEventHandler::from_callback(
        &client,
        EventInterest::of(&[EventKind::ChatPresence]),
        EventDelivery::Ordered { capacity: 1 },
        move |_, _| {
            let entered = entered_tx.clone();
            async move {
                entered.send(()).await.unwrap();
                std::future::pending::<()>().await;
            }
        },
    );
    let _subscription = client.subscribe_handler(callback.clone());
    let reader_client = client.clone();
    let reader = tokio::spawn(async move {
        reader_client
            .connection_for_test()
            .read_until_disconnected()
            .await;
    });
    let cipher = NoiseCipher::new(&[0u8; 32]).unwrap();
    let frame = |node: Node, counter| {
        let mut packed = wacore_binary::marshal::marshal(&node).unwrap();
        cipher
            .encrypt_in_place_with_counter(counter, &mut packed)
            .unwrap();
        TransportEvent::DataReceived(wacore::framing::encode_frame(&packed, None).unwrap().into())
    };
    let chatstate = || {
        NodeBuilder::new("chatstate")
            .attr("from", "12025550102@s.whatsapp.net")
            .children([NodeBuilder::new("composing").build()])
            .build()
    };
    tx.send(frame(chatstate(), 0)).await.unwrap();
    entered_rx.recv().await.unwrap(); // Trigger: callback has reached Pending.
    // Saturate the observer mailbox. These frames still reach the reader/handler.
    for counter in 1..4 {
        tx.send(frame(chatstate(), counter)).await.unwrap();
    }
    let (response_tx, response_rx) = oneshot::channel();
    assert!(
        client
            .response_waiters_guard()
            .try_insert_guarded(
                "observer-progress".to_string(),
                ResponseWaiter::Iq(response_tx),
            )
            .is_some()
    );
    tx.send(frame(
        NodeBuilder::new("iq")
            .attr("from", "s.whatsapp.net")
            .attr("id", "observer-progress")
            .attr("type", "result")
            .build(),
        4,
    ))
    .await
    .unwrap();
    // Falsifier: this cannot complete if callback delivery blocks the reader.
    let response = tokio::time::timeout(Duration::from_secs(5), response_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.tag(), "iq");
    // IQ resolution is inline, but chatstate dispatch runs on independent tasks.
    // Synchronize their counters only after reader progress has been proved.
    crate::test_utils::poll_until("observer mailbox saturated", || {
        callback.stats().dropped_full == 2
    })
    .await;
    assert_eq!(callback.stats().callbacks_active, 1);
    assert_eq!(callback.stats().dropped_full, 2);
    assert_eq!(client.stats().events_dropped, 2);
    tx.send(TransportEvent::Disconnected(DisconnectReason::StreamEnded))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), reader)
        .await
        .unwrap()
        .unwrap();
    let _ = client.shutdown().await;
    crate::test_utils::poll_until("observer released after reader exit", || {
        callback.stats().callbacks_active == 0
    })
    .await;
}

// --- stanza interceptors ---------------------------------------------------

use crate::client::interceptor::{Interception, StanzaInterceptor};
use wacore_binary::OwnedNodeRef;

/// Builds a client with no transport, which is enough: interception happens
/// before anything is sent.
async fn create_interceptor_test_client() -> Arc<Client> {
    create_offline_sync_test_client().await
}

/// Records which stanzas it saw and claims the ones whose tag matches.
struct Recorder {
    claim: &'static str,
    seen: Arc<std::sync::Mutex<Vec<String>>>,
}

impl StanzaInterceptor for Recorder {
    fn intercept(&self, node: &OwnedNodeRef) -> Interception {
        self.seen
            .lock()
            .expect("recorder lock")
            .push(node.tag().to_string());
        if node.tag() == self.claim {
            Interception::Handled
        } else {
            Interception::Pass
        }
    }
}

fn recorder(claim: &'static str) -> (Arc<Recorder>, Arc<std::sync::Mutex<Vec<String>>>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    (
        Arc::new(Recorder {
            claim,
            seen: Arc::clone(&seen),
        }),
        seen,
    )
}

#[tokio::test]
async fn interceptors_cost_nothing_until_one_is_registered() {
    let client = create_interceptor_test_client().await;
    assert!(!client.has_stanza_interceptors());

    let (interceptor, _seen) = recorder("nothing");
    let handle = client.add_stanza_interceptor(interceptor);
    assert!(client.has_stanza_interceptors());

    drop(handle);
    assert!(
        !client.has_stanza_interceptors(),
        "dropping the handle unregisters it"
    );
}

#[tokio::test]
async fn an_interceptor_sees_every_decoded_stanza() {
    let client = create_interceptor_test_client().await;
    let (interceptor, seen) = recorder("nothing-matches");
    let _handle = client.add_stanza_interceptor(interceptor);

    for tag in ["ib", "receipt", "notification"] {
        client
            .process_node(node_to_owned_ref(NodeBuilder::new(tag).build()))
            .await;
    }

    assert_eq!(
        *seen.lock().expect("recorder lock"),
        ["ib", "receipt", "notification"]
    );
}

/// A `<receipt>` the client dispatches, and the event that proves it did.
fn receipt_stanza() -> Node {
    NodeBuilder::new("receipt")
        .attr("from", "5511999998888@s.whatsapp.net")
        .attr("id", "RCPT-INTERCEPT")
        .build()
}

#[tokio::test]
async fn passing_leaves_the_stanza_to_the_client() {
    use wacore::types::events::ChannelEventHandler;
    let client = create_interceptor_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    client.subscribe_handler(handler).detach();

    let (interceptor, seen) = recorder("nothing-matches");
    let _handle = client.add_stanza_interceptor(interceptor);

    client
        .process_node(node_to_owned_ref(receipt_stanza()))
        .await;

    assert_eq!(seen.lock().expect("recorder lock").len(), 1, "it ran");
    assert!(
        events.try_recv().is_ok(),
        "and the built-in handler dispatched its event"
    );
}

#[tokio::test]
async fn claiming_a_stanza_skips_the_built_in_pipeline() {
    use wacore::types::events::ChannelEventHandler;
    let client = create_interceptor_test_client().await;
    let (handler, events) = ChannelEventHandler::new();
    client.subscribe_handler(handler).detach();

    let (interceptor, seen) = recorder("receipt");
    let _handle = client.add_stanza_interceptor(interceptor);

    client
        .process_node(node_to_owned_ref(receipt_stanza()))
        .await;

    assert_eq!(seen.lock().expect("recorder lock").len(), 1);
    assert!(
        events.try_recv().is_err(),
        "the built-in receipt handler must not have dispatched"
    );
}

#[tokio::test]
async fn interception_does_not_touch_connection_bookkeeping() {
    // Offline-sync tracking runs before dispatch, and must keep running: it is
    // what tells the client the drain finished. An interceptor exists to take
    // over *handling* a stanza, not to opt out of staying connected.
    let client = create_interceptor_test_client().await;
    client
        .offline_sync_metrics
        .active
        .store(true, Ordering::Release);

    let (interceptor, seen) = recorder("ib");
    let _handle = client.add_stanza_interceptor(interceptor);

    let node = NodeBuilder::new("ib")
        .children([NodeBuilder::new("offline").attr("count", "0").build()])
        .build();
    client.process_node(node_to_owned_ref(node)).await;

    assert_eq!(seen.lock().expect("recorder lock").len(), 1, "it ran");
    assert!(
        !client.offline_sync_metrics.active.load(Ordering::Acquire),
        "offline-sync tracking still ran, claimed or not"
    );
}

#[tokio::test]
async fn the_first_interceptor_to_claim_a_stanza_wins() {
    let client = create_interceptor_test_client().await;
    let (first, first_seen) = recorder("receipt");
    let (second, second_seen) = recorder("receipt");

    let _a = client.add_stanza_interceptor(first);
    let _b = client.add_stanza_interceptor(second);

    client
        .process_node(node_to_owned_ref(NodeBuilder::new("receipt").build()))
        .await;

    assert_eq!(first_seen.lock().expect("lock").len(), 1);
    assert!(
        second_seen.lock().expect("lock").is_empty(),
        "registration order is priority order"
    );
}

#[tokio::test]
async fn a_passing_interceptor_does_not_stop_the_next_one() {
    let client = create_interceptor_test_client().await;
    let (first, first_seen) = recorder("nothing");
    let (second, second_seen) = recorder("receipt");

    let _a = client.add_stanza_interceptor(first);
    let _b = client.add_stanza_interceptor(second);

    client
        .process_node(node_to_owned_ref(NodeBuilder::new("receipt").build()))
        .await;

    assert_eq!(first_seen.lock().expect("lock").len(), 1);
    assert_eq!(second_seen.lock().expect("lock").len(), 1);
}

#[tokio::test]
async fn an_unregistered_interceptor_stops_seeing_stanzas() {
    let client = create_interceptor_test_client().await;
    let (interceptor, seen) = recorder("nothing");
    let handle = client.add_stanza_interceptor(interceptor);

    client
        .process_node(node_to_owned_ref(NodeBuilder::new("receipt").build()))
        .await;
    assert_eq!(seen.lock().expect("lock").len(), 1);

    drop(handle);
    client
        .process_node(node_to_owned_ref(NodeBuilder::new("receipt").build()))
        .await;
    assert_eq!(
        seen.lock().expect("lock").len(),
        1,
        "no further stanzas after unregistering"
    );
}

#[tokio::test]
async fn a_claimed_unknown_stanza_is_acked_rather_than_nacked() {
    // The reason this exists. A tag the client does not model is nacked, which
    // tells the server this client cannot act on it. An interceptor that *can*
    // act on it says the opposite — but it must still say something: answering
    // nothing leaves the stanza in the offline queue and keeps the stream
    // recycling.
    let (client, transport) = crate::test_utils::create_iq_test_client().await;
    let (interceptor, seen) = recorder("vendor:thing");
    let _handle = client.add_stanza_interceptor(interceptor);

    let node = NodeBuilder::new("vendor:thing")
        .attr("id", "V-1")
        .attr("from", "s.whatsapp.net")
        .build();
    // `should_ack` covers only the tags the client models, so this stanza takes
    // the claimed-stanza ack path rather than the deferred one.
    assert!(
        !client.should_ack(&node.as_node_ref()),
        "fixture must exercise the path should_ack does not cover"
    );
    client.process_node(node_to_owned_ref(node)).await;
    assert_eq!(seen.lock().expect("lock").len(), 1, "the interceptor ran");

    // What the server actually receives, which is the whole point: an ack, and
    // not the nack this tag would otherwise have drawn.
    let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let sent = sent.get();
    assert_eq!(sent.tag.as_ref(), "ack");
    assert!(
        sent.get_attr("class")
            .is_some_and(|class| *class == "vendor:thing")
    );
    assert!(sent.get_attr("id").is_some_and(|id| *id == "V-1"));
    assert_eq!(
        transport.sent_count(),
        1,
        "one answer, so no nack followed the ack"
    );
}

#[tokio::test]
async fn claimed_stanza_ack_matrix_preserves_each_response_class() {
    // These cases exercise the claim branch through the encrypted test
    // transport. They assert SDK output, not server delivery or redelivery.
    for (tag, from, expected_ack) in [
        ("message", "100000000001@s.whatsapp.net", false),
        ("message", "120363000000001@g.us", false),
        ("iq", "s.whatsapp.net", false),
        ("message", "120363000000001@newsletter", true),
        ("message", "status@broadcast", true),
        ("status", "status@broadcast", true),
        ("receipt", "100000000001@s.whatsapp.net", true),
        ("notification", "s.whatsapp.net", true),
        ("call", "100000000001@s.whatsapp.net", true),
        ("vendor:thing", "s.whatsapp.net", true),
    ] {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        // Message/status ACKs stamp the local device identity. The bare IQ
        // fixture has none, so configure it through snapshot-safe commands.
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(Jid::pn_device("15550000001", 3))))
            .await;
        let (interceptor, seen) = recorder(tag);
        let _handle = client.add_stanza_interceptor(interceptor);
        let node = NodeBuilder::new(tag)
            .attr("id", "CLAIM-1")
            .attr("from", from)
            .build();
        client.process_node(node_to_owned_ref(node)).await;
        assert_eq!(seen.lock().expect("lock").len(), 1, "{tag} from {from}");
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert_eq!(
            transport.sent_count(),
            usize::from(expected_ack),
            "{tag} from {from}"
        );
        if expected_ack {
            let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let sent = sent.get();
            assert_eq!(sent.tag.as_ref(), "ack", "{tag} from {from}");
            assert!(
                sent.get_attr("class")
                    .is_some_and(|class| class.as_str() == tag)
            );
            assert!(
                sent.get_attr("id")
                    .is_some_and(|id| id.as_str() == "CLAIM-1")
            );
            assert!(sent.get_attr("error").is_none(), "a claim is not a NACK");
            if matches!(tag, "message" | "status") {
                assert_eq!(
                    sent.attrs().optional_jid("from"),
                    Some(Jid::pn_device("15550000001", 3)),
                    "message/status ACKs must stamp the configured local device"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_claimed_stanza_without_identity_is_left_alone() {
    // An ack has nothing to address without `id` and `from`, which is the same
    // condition the nack path checks.
    let client = create_interceptor_test_client().await;
    let (interceptor, seen) = recorder("vendor:thing");
    let _handle = client.add_stanza_interceptor(interceptor);

    client
        .process_node(node_to_owned_ref(NodeBuilder::new("vendor:thing").build()))
        .await;

    assert_eq!(seen.lock().expect("lock").len(), 1);
}

#[tokio::test]
async fn connection_critical_stanzas_are_never_offered_to_an_interceptor() {
    // An interceptor exists to extend a client, not to leave it
    // authenticated-but-unaware, never reconnecting, or waiting forever on a
    // send that already completed. These four settle connection state, so they
    // do not reach an interceptor at all — an interceptor that tried to claim
    // one never gets the chance.
    let client = create_interceptor_test_client().await;
    let (interceptor, seen) = recorder("claims-everything-it-sees");
    let _handle = client.add_stanza_interceptor(interceptor);

    for tag in ["success", "failure", "stream:error", "ack"] {
        client
            .process_node(node_to_owned_ref(NodeBuilder::new(tag).build()))
            .await;
    }

    assert!(
        seen.lock().expect("lock").is_empty(),
        "a connection-critical stanza must not reach an interceptor"
    );

    // A neighbouring tag is still offered, so the guard is a list and not a
    // switch that turned interception off.
    client
        .process_node(node_to_owned_ref(NodeBuilder::new("notification").build()))
        .await;
    assert_eq!(seen.lock().expect("lock").len(), 1);
}

#[tokio::test]
async fn a_server_ping_is_never_offered_to_an_interceptor() {
    // A claimed ping is a pong never sent, and the server closes the connection
    // over it — the same class of harm as claiming `success` or `ack`, so the
    // same protection. Every other <iq> stays offered: that is the traffic an
    // interceptor exists to extend.
    let client = create_interceptor_test_client().await;
    let (interceptor, seen) = recorder("claims-everything-it-sees");
    let _handle = client.add_stanza_interceptor(interceptor);

    for node in [
        NodeBuilder::new("iq")
            .attr("from", "s.whatsapp.net")
            .attr("id", "PING-1")
            .attr("type", "get")
            .children([NodeBuilder::new("ping").build()])
            .build(),
        // WA Web's handleIq is type-agnostic, so an absent type is a ping too.
        NodeBuilder::new("iq")
            .attr("from", "s.whatsapp.net")
            .attr("id", "PING-2")
            .attr("xmlns", "urn:xmpp:ping")
            .build(),
    ] {
        client.process_node(node_to_owned_ref(node)).await;
    }
    assert!(
        seen.lock().expect("lock").is_empty(),
        "a server ping must not reach an interceptor"
    );

    // A ping *response* is ours, not the server's, so it carries no pong
    // obligation and stays offered.
    let response = NodeBuilder::new("iq")
        .attr("from", "s.whatsapp.net")
        .attr("id", "PING-3")
        .attr("type", "result")
        .children([NodeBuilder::new("ping").build()])
        .build();
    client.process_node(node_to_owned_ref(response)).await;

    let other = NodeBuilder::new("iq")
        .attr("from", "s.whatsapp.net")
        .attr("id", "IQ-1")
        .attr("type", "get")
        .children([NodeBuilder::new("query").build()])
        .build();
    client.process_node(node_to_owned_ref(other)).await;
    assert_eq!(
        seen.lock().expect("lock").len(),
        2,
        "a ping result and an ordinary <iq> are both still offered"
    );
}

#[tokio::test]
async fn a_closure_can_be_an_interceptor() {
    let client = create_interceptor_test_client().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);

    let _handle = client.add_stanza_interceptor(Arc::new(move |_node: &OwnedNodeRef| {
        counter.fetch_add(1, Ordering::Relaxed);
        Interception::Pass
    }));

    client
        .process_node(node_to_owned_ref(NodeBuilder::new("receipt").build()))
        .await;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_handle_outliving_its_client_does_not_keep_it_alive() {
    // The handle holds a weak reference, so a forgotten one cannot pin a
    // client — and dropping it afterwards must not panic either.
    let handle = {
        let client = create_interceptor_test_client().await;
        let (interceptor, _seen) = recorder("nothing");
        let owners = Arc::strong_count(&client);
        let handle = client.add_stanza_interceptor(interceptor);
        assert_eq!(
            Arc::strong_count(&client),
            owners,
            "registering must not make the handle an owner"
        );
        handle
    };
    drop(handle);
}

/// A stanza that arrived can be sent back out as it stands: pack what the
/// decoder holds and the bytes reaching the transport are the ones the marshal
/// produced, no re-encode involved. This is the round trip a forwarding or
/// replay consumer performs, asserted at the point the frame leaves.
#[tokio::test]
async fn a_received_stanza_forwards_as_the_bytes_it_arrived_as() {
    use wacore::handshake::NoiseCipher;

    let (client, transport) = crate::test_utils::create_iq_test_client().await;

    let node = NodeBuilder::new("message")
        .attr("to", "15551234567@s.whatsapp.net")
        .attr("id", "FORWARD-1")
        .children([NodeBuilder::new("enc")
            .attr("type", "msg")
            .bytes(vec![0xAB; 64])
            .build()])
        .build();
    let marshaled = wacore_binary::marshal::marshal(&node).expect("marshal");
    let received = to_owned_node(&node);

    client
        .send_raw_bytes(wacore_binary::util::pack(&received.backing_bytes()))
        .await
        .expect("installed socket");

    crate::test_utils::poll_until("the forwarded frame to reach the transport", || {
        !transport.sent().is_empty()
    })
    .await;
    let cipher = NoiseCipher::new(&[0u8; 32]).expect("32-byte key");
    let mut sent = transport.sent()[0][3..].to_vec();
    cipher
        .decrypt_in_place_with_counter(0, &mut sent)
        .expect("captured frame should decrypt");

    assert_eq!(
        sent, marshaled,
        "the forwarded frame must carry the original marshal output"
    );
}

/// The other half: node bytes handed to the send path are refused here rather
/// than accepted and answered by the server closing the connection.
#[tokio::test]
async fn send_raw_bytes_refuses_a_payload_without_its_format_byte() {
    let (client, transport) = crate::test_utils::create_iq_test_client().await;

    let node = NodeBuilder::new("iq").attr("id", "REJECT-1").build();
    let node_bytes = to_owned_node(&node).backing_bytes().to_vec();

    let error = client
        .send_raw_bytes(node_bytes.clone())
        .await
        .expect_err("node bytes are not a packed payload");
    assert!(
        matches!(
            error,
            ClientError::Socket(SocketError::Marshal(
                wacore_binary::BinaryError::UnexpectedFormatByte(byte)
            )) if byte == node_bytes[0]
        ),
        "unexpected error: {error:?}"
    );
    for empty in [Vec::new(), vec![wacore_binary::util::FORMAT_PLAIN]] {
        assert!(
            matches!(
                client.send_raw_bytes(empty).await,
                Err(ClientError::Socket(SocketError::Marshal(
                    wacore_binary::BinaryError::EmptyData
                )))
            ),
            "a payload with no stanza in it carries nothing to send"
        );
    }
    assert!(
        transport.sent().is_empty(),
        "a refused payload must not reach the transport"
    );

    // The same stanza, packed, goes out.
    client
        .send_raw_bytes(wacore_binary::util::pack(&node_bytes))
        .await
        .expect("installed socket");
    assert_eq!(transport.sent().len(), 1);
}

/// Concurrent `ensure_e2e_sessions` for one address.
///
/// Production shape (offline-sync drain): a burst of undecryptable group
/// messages from one peer emits one PDO placeholder resend per message, and
/// each of those ensures a session with that same peer. Nine identical
/// `<iq><key>` requests went out in 130 ms, and the five bundles that came back
/// were each installed over the last.
#[cfg(test)]
mod ensure_sessions_concurrency {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wacore::libsignal::protocol::{IdentityKeyPair, KeyPair, SessionRecord};
    use wacore::types::jid::JidExt;
    use wacore_binary::builder::NodeBuilder;
    use wacore_binary::{Jid, Node};

    const CONCURRENT_CALLS: usize = 6;

    /// One peer identity, reused across every bundle a test hands out, so each
    /// response is a legitimate answer for the same address rather than a
    /// different peer wearing the same jid.
    struct PeerKeys {
        identity: IdentityKeyPair,
        signed: KeyPair,
        signature: Vec<u8>,
    }

    impl PeerKeys {
        fn generate() -> Self {
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            let identity = IdentityKeyPair::generate(&mut rng);
            let signed = KeyPair::generate(&mut rng);
            // `process_prekey_bundle` verifies this signature, so a filler byte
            // pattern would fail before the behaviour under test is reached.
            let signature = identity
                .private_key()
                .calculate_signature(&signed.public_key.serialize(), &mut rng)
                .expect("signature over the signed prekey")
                .to_vec();
            Self {
                identity,
                signed,
                signature,
            }
        }

        fn certificate(&self) -> Vec<u8> {
            let pair = KeyPair::new(
                *self.identity.identity_key().public_key(),
                self.identity.private_key().clone(),
            );
            waproto::codec::adv_signed_device_identity_to_vec(
                &wacore::adv::test_util::signed_identity(
                    &pair,
                    &pair,
                    b"\x18\x01",
                    &[6, 0],
                    Some(&[6, 1]),
                    true,
                ),
            )
        }

        /// A `<user>` bundle response. The one-time prekey id varies per call,
        /// as the server's does: each fetch burns one of the peer's prekeys.
        fn bundle_response(&self, jid: &Jid, request_id: &str, one_time_id: u32) -> Node {
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            let one_time = KeyPair::generate(&mut rng);
            let id_bytes = |id: u32| id.to_be_bytes()[1..].to_vec();

            NodeBuilder::new("iq")
                .attr("type", "result")
                .attr("from", "s.whatsapp.net")
                .attr("id", request_id)
                .children([NodeBuilder::new("list")
                    .children([NodeBuilder::new("user")
                        .attr("jid", jid.to_string())
                        .children([
                            NodeBuilder::new("device-identity")
                                .bytes(self.certificate())
                                .build(),
                            NodeBuilder::new("registration")
                                .bytes(1234u32.to_be_bytes().to_vec())
                                .build(),
                            NodeBuilder::new("type").bytes(vec![5]).build(),
                            NodeBuilder::new("identity")
                                .bytes(self.identity.public_key().public_key_bytes().to_vec())
                                .build(),
                            NodeBuilder::new("skey")
                                .children([
                                    NodeBuilder::new("id").bytes(id_bytes(1)).build(),
                                    NodeBuilder::new("value")
                                        .bytes(self.signed.public_key.public_key_bytes().to_vec())
                                        .build(),
                                    NodeBuilder::new("signature")
                                        .bytes(self.signature.clone())
                                        .build(),
                                ])
                                .build(),
                            NodeBuilder::new("key")
                                .children([
                                    NodeBuilder::new("id").bytes(id_bytes(one_time_id)).build(),
                                    NodeBuilder::new("value")
                                        .bytes(one_time.public_key.public_key_bytes().to_vec())
                                        .build(),
                                ])
                                .build(),
                        ])
                        .build()])
                    .build()])
                .build()
        }
    }

    /// Explicitly requested primaries must bootstrap companion trust before
    /// fanout validation, independent of request or response order.
    #[tokio::test]
    async fn cold_explicit_primary_is_saved_before_companion_validation() {
        for (primary_first, explicit_primary) in [(true, true), (false, true), (false, false)] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let primary = Jid::pn("12025550126");
            let companion = primary.with_device(2);
            let second_companion = primary.with_device(3);
            let requested = if primary_first {
                vec![primary.clone(), companion.clone(), second_companion.clone()]
            } else if explicit_primary {
                vec![companion.clone(), second_companion.clone(), primary.clone()]
            } else {
                vec![companion.clone(), second_companion.clone()]
            };
            let running = client.clone();
            let task = tokio::spawn(async move { running.fetch_pre_keys(&requested, None).await });
            let iq = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
            let requested: Vec<_> = iq
                .get()
                .get_optional_child("key")
                .unwrap()
                .children()
                .unwrap()
                .iter()
                .map(|user| user.attrs().optional_jid("jid").unwrap())
                .collect();
            assert_eq!(requested.len(), 3);
            assert_eq!(requested.iter().filter(|jid| **jid == primary).count(), 1);
            let keys = PeerKeys::generate();
            let primary_user = keys
                .bundle_response(&primary, &id, 1)
                .get_optional_child("list")
                .unwrap()
                .children()
                .unwrap()[0]
                .clone();
            let companion_user = keys
                .bundle_response(&companion, &id, 2)
                .get_optional_child("list")
                .unwrap()
                .children()
                .unwrap()[0]
                .clone();
            let second_companion_user = keys
                .bundle_response(&second_companion, &id, 3)
                .get_optional_child("list")
                .unwrap()
                .children()
                .unwrap()[0]
                .clone();
            let users = if primary_first {
                vec![primary_user, companion_user, second_companion_user]
            } else {
                vec![companion_user, second_companion_user, primary_user]
            };
            let response = NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("list").children(users).build()])
                .build();
            crate::test_utils::answer_iq(&client, &id, &response).await;
            let outcome = task.await.unwrap().unwrap();
            assert_eq!(outcome.bundles.len(), if explicit_primary { 3 } else { 2 });
            let expected =
                crate::IdentityKeyBytes::from_bytes(*keys.identity.public_key().public_key_bytes());
            assert_eq!(
                client.cached_adv_account_identity(&primary).await.unwrap(),
                Some(expected)
            );
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend
                    .load_identity(primary.to_protocol_address().as_str())
                    .await
                    .unwrap(),
                Some(expected)
            );
            assert!(
                !client
                    .signal_cache
                    .has_session(&primary.to_protocol_address(), backend.as_ref())
                    .await
                    .unwrap()
            );
            for companion in [&companion, &second_companion] {
                wacore::client::context::SendContextResolver::validate_prekey_account_identity(
                    client.as_ref(),
                    companion,
                    outcome.bundles.get(companion).unwrap(),
                    &wacore::client::context::SessionLockGuard::none(),
                )
                .await
                .unwrap();
            }
            assert_eq!(transport.sent().len(), 1);
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn cold_companions_share_one_primary_request_and_bootstrap_write() {
        use crate::store::release::tests::ProbeBackend;
        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let (release, gate) = async_channel::unbounded();
        let (entered, writes) = async_channel::unbounded();
        probe.gate = Some(gate);
        probe.entered = Some(entered);
        probe.gate_method = "put_identity";
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let primary = Jid::pn("12025550127");
        let companions = [primary.with_device(2), primary.with_device(7)];
        let task = {
            let client = client.clone();
            let requested = companions.to_vec();
            tokio::spawn(async move { client.fetch_pre_keys(&requested, None).await })
        };
        let iq = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let requested = iq
            .get()
            .get_optional_child("key")
            .unwrap()
            .children()
            .unwrap();
        assert_eq!(requested.len(), 3);
        assert_eq!(
            requested
                .iter()
                .filter(|node| node.attrs().jid("jid") == primary)
                .count(),
            1
        );
        let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
        let keys = PeerKeys::generate();
        let users: Vec<_> = [&companions[1], &primary, &companions[0]]
            .into_iter()
            .map(|jid| {
                keys.bundle_response(jid, &id, u32::from(jid.device))
                    .get_optional_child("list")
                    .unwrap()
                    .children()
                    .unwrap()[0]
                    .clone()
            })
            .collect();
        crate::test_utils::answer_iq(
            &client,
            &id,
            &NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("list").children(users).build()])
                .build(),
        )
        .await;
        tokio::time::timeout(Duration::from_secs(5), writes.recv())
            .await
            .unwrap()
            .unwrap();
        release.send(()).await.unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            writes.try_recv().is_err(),
            "the primary bootstrap must write exactly once"
        );
        assert_eq!(outcome.bundles.len(), 2);
        for companion in &companions {
            wacore::client::context::SendContextResolver::validate_prekey_account_identity(
                client.as_ref(),
                companion,
                outcome.bundles.get(companion).unwrap(),
                &wacore::client::context::SessionLockGuard::none(),
            )
            .await
            .unwrap();
        }
        assert_eq!(
            raw.load_identity(primary.to_protocol_address().as_str())
                .await
                .unwrap(),
            Some(crate::IdentityKeyBytes::from_bytes(
                *keys.identity.public_key().public_key_bytes()
            ))
        );
        assert_eq!(transport.sent().len(), 1);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn fetched_primary_cannot_rollback_an_identity_published_while_it_waited() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let primary = Jid::pn("12025550128");
        let keys = PeerKeys::generate();
        let old = *keys.identity.public_key().public_key_bytes();
        client
            .signal_cache
            .put_identity(&primary.to_protocol_address(), &old)
            .await;
        let task = {
            let client = client.clone();
            let primary = primary.clone();
            tokio::spawn(async move { client.fetch_pre_keys(&[primary], None).await })
        };
        let iq = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
        crate::test_utils::answer_iq(&client, &id, &keys.bundle_response(&primary, &id, 1)).await;
        let outcome = task.await.unwrap().unwrap();
        let newer = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        client
            .signal_cache
            .put_identity(
                &primary.to_protocol_address(),
                newer.public_key.public_key_bytes(),
            )
            .await;
        let result = client
            .install_prekey_bundle_cached(
                &primary,
                outcome.bundles.get(&primary).unwrap(),
                &mut client.signal_adapter(),
                &mut rand::make_rng::<rand::rngs::StdRng>(),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(
            client.cached_adv_account_identity(&primary).await.unwrap(),
            Some(crate::IdentityKeyBytes::from_bytes(
                *newer.public_key.public_key_bytes()
            ))
        );
        assert!(
            !client
                .signal_cache
                .has_session(
                    &primary.to_protocol_address(),
                    client.persistence_manager.backend().as_ref()
                )
                .await
                .unwrap()
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn cold_companion_cannot_omit_requested_primary_even_with_embedded_account_key() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let peer = Jid::pn("12025550129").with_device(2);
        let running = client.clone();
        let requested = peer.clone();
        let task = tokio::spawn(async move { running.fetch_pre_keys(&[requested], None).await });
        let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let keys = PeerKeys::generate();
        crate::test_utils::answer_iq(&client, &id, &keys.bundle_response(&peer, &id, 1)).await;
        assert!(task.await.unwrap().unwrap().bundles.is_empty());
        assert!(
            client
                .cached_adv_account_identity(&peer)
                .await
                .unwrap()
                .is_none()
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn cold_companion_only_fetch_authenticates_trimmed_certificate() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let primary = Jid::pn("12025550128");
        let companion = primary.with_device(2);
        client.inbound_commit_batch.reset();
        client.swap_message_semaphore(1);
        let processing_permit = client.acquire_message_processing_permit().await;
        let running = client.clone();
        let requested = companion.clone();
        let task = tokio::spawn(async move {
            let lock = running
                .session_lock_for(requested.to_protocol_address().as_str())
                .await;
            let _session = lock.lock().await;
            running.fetch_pre_keys(&[requested], None).await
        });
        let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let requested: Vec<_> = request
            .get()
            .get_optional_child("key")
            .unwrap()
            .children()
            .unwrap()
            .iter()
            .map(|user| user.attrs().optional_jid("jid").unwrap())
            .collect();
        assert!(requested.contains(&primary));
        assert!(requested.contains(&companion));
        let keys = PeerKeys::generate();
        let mut companion_user = keys.bundle_response(&companion, &id, 1).children().unwrap()[0]
            .children()
            .unwrap()[0]
            .clone();
        let mut certificate =
            waproto::codec::adv_signed_device_identity_decode(&keys.certificate()).unwrap();
        certificate.account_signature_key = None;
        if let Some(wacore_binary::NodeContent::Nodes(children)) = &mut companion_user.content {
            children
                .iter_mut()
                .find(|node| node.tag == "device-identity")
                .unwrap()
                .content = Some(wacore_binary::NodeContent::Bytes(
                waproto::codec::adv_signed_device_identity_to_vec(&certificate),
            ));
        }
        let primary_user = keys.bundle_response(&primary, &id, 2).children().unwrap()[0]
            .children()
            .unwrap()[0]
            .clone();
        let unsolicited = Jid::pn("12025550130");
        let unsolicited_user = keys
            .bundle_response(&unsolicited, &id, 4)
            .children()
            .unwrap()[0]
            .children()
            .unwrap()[0]
            .clone();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id.as_str())
            .children([NodeBuilder::new("list")
                .children([companion_user, primary_user, unsolicited_user])
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &id, &response).await;
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("bootstrap must not acquire the held processing permit")
            .unwrap()
            .unwrap();
        drop(processing_permit);
        assert!(
            client
                .cached_adv_account_identity(&unsolicited)
                .await
                .unwrap()
                .is_none(),
            "unsolicited primary keys must never become trusted"
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .load_identity(unsolicited.to_protocol_address().as_str())
                .await
                .unwrap()
                .is_none()
        );
        assert!(result.bundles.contains_key(&companion));
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .load_identity(primary.to_protocol_address().as_str())
                .await
                .unwrap(),
            Some(crate::IdentityKeyBytes::from_bytes(
                *keys.identity.public_key().public_key_bytes()
            ))
        );
        let next = primary.with_device(3);
        let running = client.clone();
        let task = tokio::spawn(async move { running.fetch_pre_keys(&[next], None).await });
        let request = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let next_id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let replacement = PeerKeys::generate();
        crate::test_utils::answer_iq(
            &client,
            &next_id,
            &replacement.bundle_response(&primary.with_device(3), &next_id, 3),
        )
        .await;
        let second = task.await.unwrap().unwrap();
        assert!(
            second.bundles.is_empty(),
            "a different primary key cannot authenticate a later companion"
        );

        assert!(
            !result.bundles.contains_key(&primary),
            "bootstrap keys must not expand the requested outcome"
        );
        client.signal_shutdown_sync();
    }

    /// Runs `CONCURRENT_CALLS` ensures for `peer` while answering every prekey
    /// IQ the client writes, and reports how many it had to answer.
    ///
    /// Frames are read by index because `decode_sent_iq` decrypts each one
    /// under the counter its position implies.
    async fn ensure_concurrently(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        peer: &Jid,
    ) -> usize {
        let keys = PeerKeys::generate();

        let done = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::with_capacity(CONCURRENT_CALLS);
        for _ in 0..CONCURRENT_CALLS {
            let client = client.clone();
            let peer = peer.clone();
            let done = done.clone();
            tasks.push(tokio::spawn(async move {
                let result = client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&peer))
                    .await;
                done.fetch_add(1, Ordering::Release);
                result
            }));
        }

        let mut next_frame = 0usize;
        let mut served = 0usize;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut timed_out = false;
        while done.load(Ordering::Acquire) < CONCURRENT_CALLS {
            if tokio::time::Instant::now() >= deadline {
                timed_out = true;
                break;
            }
            if transport.sent().len() <= next_frame {
                tokio::task::yield_now().await;
                continue;
            }
            let node = crate::test_utils::decode_sent_iq(transport, next_frame).await;
            next_frame += 1;

            let node_ref = node.get();
            if node_ref.tag != "iq" || node_ref.get_optional_child("key").is_none() {
                continue;
            }
            let request_id = node_ref
                .attrs()
                .optional_string("id")
                .expect("an IQ carries an id")
                .to_string();
            served += 1;
            let response = keys.bundle_response(peer, &request_id, 100 + served as u32);
            crate::test_utils::answer_iq(client, &request_id, &response).await;
        }

        // Reported before the results are checked: a timeout would otherwise
        // surface as a fetch count of zero, which reads like a coalescing
        // regression rather than a hang.
        assert!(
            !timed_out,
            "the ensures did not finish in time; served {served} prekey fetch(es)"
        );
        for task in tasks {
            task.await
                .expect("ensure task should not panic")
                .expect("every ensure must succeed once the bundle arrives");
        }
        served
    }

    /// The request id of the prekey IQ at `index`, once it reaches the wire.
    ///
    /// Frames are addressed by index because `decode_sent_iq` decrypts each one
    /// under the counter its position implies.
    async fn pending_prekey_request(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> String {
        let node = crate::test_utils::decode_sent_iq(transport, index).await;
        let node_ref = node.get();
        assert!(
            node_ref.tag == "iq" && node_ref.get_optional_child("key").is_some(),
            "frame {index} should be a prekey fetch"
        );
        node_ref
            .attrs()
            .optional_string("id")
            .expect("an IQ carries an id")
            .to_string()
    }

    /// The jids a prekey fetch asks for, in wire order.
    async fn fetch_targets(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> Vec<String> {
        let node = crate::test_utils::decode_sent_iq(transport, index).await;
        let node_ref = node.get();
        node_ref
            .get_optional_child("key")
            .expect("a prekey fetch carries <key>")
            .children()
            .iter()
            .flat_map(|children| children.iter())
            .filter(|child| child.tag == "user")
            .map(|child| {
                child
                    .attrs()
                    .optional_string("jid")
                    .expect("a <user> carries a jid")
                    .to_string()
            })
            .collect()
    }

    /// Give a spawned ensure the chance to reach its claim.
    ///
    /// The claim is taken synchronously right after an await that resolves
    /// immediately on this client, so yielding is enough to get there. What
    /// makes it observable is the frame count: a caller that failed to defer
    /// would have put its own fetch on the wire, which the assertion after this
    /// call catches.
    async fn let_the_waiter_park(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        expected_frames: usize,
    ) {
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            transport.sent().len(),
            expected_frames,
            "the second caller must defer to the claim in flight, not fetch"
        );
    }

    /// A device the first chunk actually asked for.
    ///
    /// The probe runs `buffer_unordered`, so which devices land in which chunk
    /// does not follow the order they were passed in. A test that assumed it
    /// would put its waiter's address in the *second* chunk half the time.
    async fn first_chunk_member(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        devices: &[Jid],
    ) -> Jid {
        let asked = fetch_targets(transport, 0).await;
        devices
            .iter()
            .find(|jid| asked.contains(&jid.to_string()))
            .cloned()
            .expect("the first chunk asks for at least one of the devices")
    }

    /// How many prekey fetches reached the wire so far.
    async fn prekey_requests(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    ) -> usize {
        let total = transport.sent().len();
        let mut fetches = 0;
        for index in 0..total {
            let node = crate::test_utils::decode_sent_iq(transport, index).await;
            let node_ref = node.get();
            if node_ref.tag == "iq" && node_ref.get_optional_child("key").is_some() {
                fetches += 1;
            }
        }
        fetches
    }

    /// The cause: one address, one fetch, however many callers ask at once.
    ///
    /// Every redundant fetch burns one of the peer's one-time prekeys, so the
    /// cost of getting this wrong is paid on the other side of the wire too.
    #[tokio::test]
    async fn concurrent_ensure_for_one_address_fetches_prekeys_once() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let peer = Jid::lid_device("111111111111111".to_string(), 0);

        let served = ensure_concurrently(&client, &transport, &peer).await;

        assert_eq!(
            served, 1,
            "concurrent ensures for one address must share a single prekey fetch, \
             not one per caller"
        );
    }

    /// The damage: each installed bundle retires the state before it, so N
    /// concurrent ensures leave N sessions where one belongs.
    ///
    /// Every retired state is a session the peer may still be encrypting under
    /// and a candidate the decrypt path has to try; in production this is what
    /// left one peer with five states and no usable one.
    #[tokio::test]
    async fn concurrent_ensure_leaves_exactly_one_session_state() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let peer = Jid::lid_device("222222222222222".to_string(), 0);

        ensure_concurrently(&client, &transport, &peer).await;
        client
            .flush_signal_cache_batch_safe()
            .await
            .expect("flush the established session");

        let address = peer.to_protocol_address();
        let stored = client
            .persistence_manager
            .get_device_snapshot()
            .backend
            .get_session(address.as_str())
            .await
            .expect("session read")
            .expect("concurrent ensures must establish a session");
        let record = SessionRecord::deserialize(&stored).expect("stored session decodes");
        let archived = record.previous_session_states().count();

        assert_eq!(
            archived, 0,
            "concurrent ensures for one address must leave a single session state; \
             each extra one is a bundle installed over a session that was already good"
        );
    }

    /// A waiter whose leader failed must fetch for itself, not report a
    /// session that was never established.
    ///
    /// Sharing the leader's outcome would be wrong here: a timeout on one
    /// caller is not evidence about the address, and a waiter that swallowed it
    /// would hand the send an address with no session behind it.
    #[tokio::test]
    async fn a_waiter_whose_leader_failed_establishes_the_session_itself() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let peer = Jid::lid_device("333333333333333".to_string(), 0);
        let keys = PeerKeys::generate();

        let leader = {
            let client = client.clone();
            let peer = peer.clone();
            tokio::spawn(async move {
                client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&peer))
                    .await
            })
        };
        // The claim is taken before the leader's first await, so its IQ
        // reaching the wire means the address is registered.
        let leader_id = pending_prekey_request(&transport, 0).await;

        let waiter = {
            let client = client.clone();
            let peer = peer.clone();
            tokio::spawn(async move {
                client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&peer))
                    .await
            })
        };

        let refusal = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("from", "s.whatsapp.net")
            .attr("id", &leader_id)
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "internal-server-error")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &leader_id, &refusal).await;
        assert!(
            leader.await.expect("leader task").is_err(),
            "the leader reports its own fetch failure"
        );

        // The waiter's own attempt: without it, the failed leader would have
        // left this caller with nothing and no way to know.
        let waiter_id = pending_prekey_request(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &waiter_id,
            &keys.bundle_response(&peer, &waiter_id, 200),
        )
        .await;
        waiter
            .await
            .expect("waiter task")
            .expect("a waiter must establish the session its leader failed to");
    }

    /// A batch that overlaps an in-flight address still resolves the rest of
    /// its devices, and does not re-fetch the one already being established.
    #[tokio::test]
    async fn a_batch_overlapping_an_inflight_address_fetches_only_the_rest() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let shared = Jid::lid_device("444444444444444".to_string(), 0);
        let extra = Jid::lid_device("444444444444444".to_string(), 3);
        let keys = PeerKeys::generate();
        // This test isolates session-fetch coalescing with existing account
        // trust. The cold trimmed-certificate test covers primary bootstrap.
        client
            .signal_cache
            .put_identity(
                &shared.to_protocol_address(),
                keys.identity.public_key().public_key_bytes(),
            )
            .await;

        let leader = {
            let client = client.clone();
            let shared = shared.clone();
            tokio::spawn(async move {
                client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&shared))
                    .await
            })
        };
        // Registered only once the leader has claimed it, which it does before
        // its first await — so waiting for its IQ is waiting for the claim.
        let leader_id = pending_prekey_request(&transport, 0).await;

        let overlapping = {
            let client = client.clone();
            let batch = vec![shared.clone(), extra.clone()];
            tokio::spawn(async move { client.ensure_e2e_sessions_resolved(&batch).await })
        };

        let second_id = pending_prekey_request(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &second_id,
            &keys.bundle_response(&extra, &second_id, 301),
        )
        .await;
        crate::test_utils::answer_iq(
            &client,
            &leader_id,
            &keys.bundle_response(&shared, &leader_id, 302),
        )
        .await;

        leader.await.expect("leader task").expect("leader ensure");
        overlapping
            .await
            .expect("overlapping task")
            .expect("overlapping ensure");

        // The count alone would not tell the two behaviours apart: without
        // coalescing the second fetch is still one IQ, it just names the
        // claimed address again. What it asks for is the discriminating fact.
        assert_eq!(
            prekey_requests(&transport).await,
            2,
            "one fetch each, with nothing left over"
        );
        assert_eq!(
            fetch_targets(&transport, 1).await,
            vec![extra.to_string()],
            "the overlapping batch must ask only for the address nobody claimed"
        );
    }

    /// A leader that got an answer with no bundle for the device has asked the
    /// question. Its waiters must not ask it again.
    ///
    /// Without this, coalescing would hold for the happy path and quietly give
    /// way for exactly the device that is most expensive to keep asking about:
    /// one the server has no prekeys for.
    #[tokio::test]
    async fn a_leader_that_found_no_bundle_is_not_re_fetched_by_its_waiters() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let peer = Jid::lid_device("555555555555555".to_string(), 0);

        let leader = {
            let client = client.clone();
            let peer = peer.clone();
            tokio::spawn(async move {
                client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&peer))
                    .await
            })
        };
        let leader_id = pending_prekey_request(&transport, 0).await;

        let waiter = {
            let client = client.clone();
            let peer = peer.clone();
            tokio::spawn(async move {
                client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&peer))
                    .await
            })
        };

        // A result the server did answer, carrying no user for this device.
        let empty = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("from", "s.whatsapp.net")
            .attr("id", &leader_id)
            .children([NodeBuilder::new("list").build()])
            .build();
        crate::test_utils::answer_iq(&client, &leader_id, &empty).await;

        leader
            .await
            .expect("leader task")
            .expect("an answered fetch with no bundle is not an error");
        waiter
            .await
            .expect("waiter task")
            .expect("the waiter inherits the answered question");

        assert_eq!(
            prekey_requests(&transport).await,
            1,
            "a waiter must not re-ask a question its leader already got an answer to"
        );
    }

    /// A fetch is chunked, and a chunk the server answered stays answered even
    /// if a later one fails. Waiters for an address in the answered chunk must
    /// not be sent back to re-ask it.
    #[tokio::test]
    async fn an_answered_chunk_stays_answered_when_a_later_one_fails() {
        // Two chunks: one address over the batch size.
        let batch = crate::session::SESSION_CHECK_BATCH_SIZE;
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let devices: Vec<Jid> = (0..=batch)
            .map(|i| Jid::lid_device("666666666666666".to_string(), i as u16))
            .collect();
        let leader = {
            let client = client.clone();
            let devices = devices.clone();
            tokio::spawn(async move { client.ensure_e2e_sessions_resolved(&devices).await })
        };

        // First chunk: answered, with no bundle for anyone in it.
        let first_id = pending_prekey_request(&transport, 0).await;
        // Taken from the frame rather than assumed: the probe is
        // `buffer_unordered`, so the chunk split does not follow input order.
        let answered = first_chunk_member(&transport, &devices).await;

        // A waiter for an address the first chunk covers, joining while the
        // claim is still held — a completed claim is retired, so a caller
        // arriving after the answer would rightly become a leader instead.
        let waiter = {
            let client = client.clone();
            let answered = answered.clone();
            tokio::spawn(async move {
                client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&answered))
                    .await
            })
        };
        let_the_waiter_park(&transport, 1).await;

        let empty = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("from", "s.whatsapp.net")
            .attr("id", &first_id)
            .children([NodeBuilder::new("list").build()])
            .build();
        crate::test_utils::answer_iq(&client, &first_id, &empty).await;

        // Second chunk: refused, which fails the leader as a whole.
        let second_id = pending_prekey_request(&transport, 1).await;
        let refusal = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("from", "s.whatsapp.net")
            .attr("id", &second_id)
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "internal-server-error")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &second_id, &refusal).await;

        assert!(
            leader.await.expect("leader task").is_err(),
            "a failed chunk fails the call that owned it"
        );
        waiter
            .await
            .expect("waiter task")
            .expect("the waiter inherits the chunk that was answered");

        assert_eq!(
            prekey_requests(&transport).await,
            2,
            "one fetch per chunk; the waiter must not add a third for an address \
             the first chunk already covered"
        );
    }

    /// A waiter is released by its own address finishing, not by the whole
    /// batch. A later chunk stalling must not hold it.
    #[tokio::test]
    async fn a_waiter_is_released_when_its_own_chunk_lands() {
        let batch = crate::session::SESSION_CHECK_BATCH_SIZE;
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let devices: Vec<Jid> = (0..=batch)
            .map(|i| Jid::lid_device("777777777777777".to_string(), i as u16))
            .collect();
        let leader = {
            let client = client.clone();
            let devices = devices.clone();
            tokio::spawn(async move { client.ensure_e2e_sessions_resolved(&devices).await })
        };

        let first_id = pending_prekey_request(&transport, 0).await;
        let answered = first_chunk_member(&transport, &devices).await;
        let waiter = {
            let client = client.clone();
            let answered = answered.clone();
            tokio::spawn(async move {
                client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&answered))
                    .await
            })
        };
        let_the_waiter_park(&transport, 1).await;

        let empty = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("from", "s.whatsapp.net")
            .attr("id", &first_id)
            .children([NodeBuilder::new("list").build()])
            .build();
        crate::test_utils::answer_iq(&client, &first_id, &empty).await;

        // The second chunk is deliberately left unanswered: the waiter must
        // finish anyway, since nothing it asked for is in that chunk.
        pending_prekey_request(&transport, 1).await;
        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("a waiter must not be held by a chunk it has no address in")
            .expect("waiter task")
            .expect("the waiter inherits the chunk that answered its address");

        leader.abort();
    }

    /// A claim is retired the moment its work lands, so a caller arriving
    /// afterwards leads its own fetch instead of inheriting an answer.
    ///
    /// This is what lets retry recovery delete a session and immediately
    /// re-establish it: joining the finished claim would hand it a verdict
    /// about the session it had just deleted.
    #[tokio::test]
    async fn a_finished_claim_is_retired_so_the_next_caller_leads() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let peer = Jid::lid_device("888888888888888".to_string(), 0);
        let keys = PeerKeys::generate();

        let first = {
            let client = client.clone();
            let peer = peer.clone();
            tokio::spawn(async move {
                client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&peer))
                    .await
            })
        };
        let first_id = pending_prekey_request(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &first_id,
            &keys.bundle_response(&peer, &first_id, 400),
        )
        .await;
        first.await.expect("first task").expect("first ensure");

        assert_eq!(
            client.ensure_inflight.len(),
            0,
            "a finished claim must not stay registered"
        );

        // Whatever established that session is gone again: the next ensure has
        // to do the work itself.
        client
            .signal_cache
            .delete_session(&peer.to_protocol_address())
            .await;
        client
            .flush_signal_cache_batch_safe()
            .await
            .expect("flush the deletion");

        let second = {
            let client = client.clone();
            let peer = peer.clone();
            tokio::spawn(async move {
                client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&peer))
                    .await
            })
        };
        let second_id = pending_prekey_request(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &second_id,
            &keys.bundle_response(&peer, &second_id, 401),
        )
        .await;
        second
            .await
            .expect("second task")
            .expect("a caller after the claim retired must establish the session itself");
    }

    /// The invariant behind the retirement ordering: a caller can never find a
    /// slot that is registered and already complete.
    ///
    /// That state is what lets a caller which just deleted a session join a
    /// finished claim and inherit a verdict about it, so the registry must
    /// publish completion and unregister under one lock.
    #[tokio::test]
    async fn a_registered_claim_is_never_already_complete() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let peer = Jid::lid_device("999999999999999".to_string(), 0);
        let keys = PeerKeys::generate();

        let leader = {
            let client = client.clone();
            let peer = peer.clone();
            tokio::spawn(async move {
                client
                    .ensure_e2e_sessions_resolved(std::slice::from_ref(&peer))
                    .await
            })
        };
        let request_id = pending_prekey_request(&transport, 0).await;

        // Sampled while the claim is held, and again once it is answered: the
        // pair (registered, complete) must never both hold.
        assert!(
            !client.ensure_inflight.any_completed_still_registered(),
            "a claim in flight must not be complete"
        );
        crate::test_utils::answer_iq(
            &client,
            &request_id,
            &keys.bundle_response(&peer, &request_id, 500),
        )
        .await;
        leader.await.expect("leader task").expect("leader ensure");

        assert!(
            !client.ensure_inflight.any_completed_still_registered(),
            "a completed claim must be unregistered by the same lock that completed it"
        );
        assert_eq!(client.ensure_inflight.len(), 0);
    }
}

/// Reproduction: a client between connections and a client that is finished
/// refuse the same public call with the same error, so nothing in what the
/// caller gets back separates "this comes back on its own" from "stop trying".
///
/// The two clients differ only in the state the reconnect loop reads, which is
/// exactly what [`Client::reachability`] reports and the error does not.
#[tokio::test]
async fn a_reconnecting_client_and_a_finished_one_refuse_a_call_identically() {
    let reconnecting = crate::test_utils::create_test_client().await;
    reconnecting.set_driver_running_for_test(true, Ordering::Relaxed);

    let finished = crate::test_utils::create_test_client().await;
    finished.set_driver_running_for_test(true, Ordering::Relaxed);
    finished.session_state.store(false, Ordering::Relaxed);
    finished.expect_session_disconnect();

    let jid = Jid::pn("12025550111");
    let transient = reconnecting
        .contacts()
        .get_user_info(std::slice::from_ref(&jid))
        .await
        .expect_err("a client with no socket cannot answer a usync");
    let terminal = finished
        .contacts()
        .get_user_info(std::slice::from_ref(&jid))
        .await
        .expect_err("nor can one that is finished");

    assert_eq!(
        transient.to_string(),
        terminal.to_string(),
        "the error is the same on both, which is the gap being closed"
    );

    assert_eq!(
        reconnecting.reachability(),
        Reachability::Reconnecting,
        "a client whose loop is still trying is worth waiting for"
    );
    assert_eq!(
        finished.reachability(),
        Reachability::Finished,
        "a finished one never is"
    );
}

/// A client whose flags say `<success>` finished publishing: connected,
/// authenticated, and with a reader running.
async fn create_reachable_wait_test_client(name: &str) -> Arc<Client> {
    let client = crate::test_utils::create_test_client_with_name(name).await;
    client.set_driver_running_for_test(true, Ordering::Relaxed);
    client.set_connected_for_test(true);
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    client.authenticated_generation.store(
        client.connection_generation.load(Ordering::SeqCst),
        Ordering::SeqCst,
    );
    assert_eq!(client.reachability(), Reachability::Reachable);
    client
}

/// The other half of the reproduction: the call the reconnecting client refused
/// is one the caller can wait out, and the wait ends the moment the replacement
/// connection finishes authenticating.
#[tokio::test]
async fn the_wait_ends_when_the_replacement_connection_authenticates() {
    let client = crate::test_utils::create_test_client_with_name("wait-release").await;
    client.set_driver_running_for_test(true, Ordering::Relaxed);
    assert_eq!(client.reachability(), Reachability::Reconnecting);

    let waiter = {
        let client = Arc::clone(&client);
        tokio::spawn(async move { client.wait_until_reachable().await })
    };
    crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;

    // What `handle_success` publishes, in its order: the session, then the
    // generation it is authenticated under, then the announcement.
    client.set_connected_for_test(true);
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    client.authenticated_generation.store(
        client.connection_generation.load(Ordering::SeqCst),
        Ordering::SeqCst,
    );
    client.notify_session_state();

    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("the wait must end on the new connection")
            .expect("the waiter should not panic"),
        Reachability::Reachable
    );
}

/// Terminal beats reachability. Every one of these sets its terminal flags
/// before it clears the session and closes the transport, so a wait that asked
/// about the socket first would be handed a connection that is already ending.
///
/// The ordering is asserted on a client that is still connected and still
/// authenticated, because that is the window it exists for. The release is
/// asserted from a wait that is already parked, so what ends it is the terminal
/// transition and not the state the waiter happened to start in.
#[tokio::test]
async fn a_terminal_session_ends_the_wait_however_it_became_terminal() {
    for code in ["401", "409", "516"] {
        let client = create_reachable_wait_test_client(&format!("terminal-{code}")).await;
        let error = NodeBuilder::new("stream:error").attr("code", code).build();
        client.handle_stream_error(&error.as_node_ref()).await;

        assert!(client.is_terminal(), "{code} ends the session for good");
        assert_eq!(
            client.reachability(),
            Reachability::Finished,
            "and that outranks whatever the socket still says"
        );
    }

    // Parked first, on a client that is merely between connections, so the only
    // thing that can end this wait is the transition under test.
    let client = crate::test_utils::create_test_client_with_name("terminal-parked").await;
    client.set_driver_running_for_test(true, Ordering::Relaxed);
    let waiter = {
        let client = Arc::clone(&client);
        tokio::spawn(async move { client.wait_until_reachable().await })
    };
    crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
    assert!(!waiter.is_finished(), "parked, with no verdict yet");

    // A shutdown is terminal without any stream error, and reaches the parked
    // wait through the same notifier.
    client.signal_shutdown_sync();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("a shutdown must release the wait")
            .expect("the waiter should not panic"),
        Reachability::Finished,
        "reporting that no connection is coming, rather than that none arrived yet"
    );
}

/// A 429 clears the session and retires its socket: reading the session as
/// ready would send the very traffic the server just penalised straight back
/// down the same connection.
#[tokio::test]
async fn a_rate_limited_session_is_not_a_reachable_one() {
    let client = create_reachable_wait_test_client("rate-limited").await;

    let error = NodeBuilder::new("stream:error").attr("code", "429").build();
    client.handle_stream_error(&error.as_node_ref()).await;

    assert!(
        client.connection_shutdown_signal().is_fired(),
        "the socket the rate limit arrived on is retired, not left answering pings"
    );
    assert!(!client.is_terminal(), "and the session is not over");
    assert_eq!(
        client.reachability(),
        Reachability::Reconnecting,
        "but nothing sent on it is worth sending"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), client.wait_until_reachable())
            .await
            .is_err(),
        "so the wait carries on to the connection that follows the penalty"
    );
}

/// A client nothing is reading answers no IQ and reconnects from nothing, so
/// the wait says that instead of parking for the life of the process. Its
/// caller holds the `Arc` whose drop would have been the only other way out.
#[tokio::test]
async fn a_client_with_no_reader_is_told_rather_than_parked() {
    let client = crate::test_utils::create_test_client_with_name("no-reader").await;
    client.set_connected_for_test(true);
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    client.authenticated_generation.store(
        client.connection_generation.load(Ordering::SeqCst),
        Ordering::SeqCst,
    );

    assert!(
        !client.is_terminal(),
        "a connection nobody drives is not a finished session"
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), client.wait_until_reachable())
            .await
            .expect("waiting cannot be what fixes this, so it must not wait"),
        Reachability::Unsupervised
    );
}

/// The two waits differ by exactly one policy. Work the client re-issues for
/// itself sits through a pause, because nothing on the next connection asks for
/// it again; a caller waiting on its own behalf is the side that calls
/// `resume`, so it is told and can decide.
#[tokio::test]
async fn a_pause_ends_the_public_wait_and_not_the_internal_one() {
    let client = create_reachable_wait_test_client("paused").await;

    // Paused before the internal waiter starts, so it parks on the pause rather
    // than racing the connection this call tears down.
    client.pause().await;
    assert_eq!(client.reachability(), Reachability::Paused);

    let internal = {
        let client = Arc::clone(&client);
        tokio::spawn(async move { client.await_connection().await })
    };
    crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;

    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), client.wait_until_reachable())
            .await
            .expect("the public wait must not sit through an offline the caller asked for"),
        Reachability::Paused
    );
    assert!(
        !internal.is_finished(),
        "while the internal one waits for the connection the resume brings back"
    );

    client.resume();
    client.set_connected_for_test(true);
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    client.authenticated_generation.store(
        client.connection_generation.load(Ordering::SeqCst),
        Ordering::SeqCst,
    );
    client.notify_session_state();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), internal)
            .await
            .expect("and ends on it")
            .expect("the waiter should not panic"),
        "reporting the connection it was waiting for"
    );
}

/// The wait ends on the state, never on one event. A notification that does not
/// settle the question loops, so a wake that lands just before a teardown does
/// not hand the caller the connection that teardown is taking away.
#[tokio::test]
async fn a_wake_that_settles_nothing_leaves_the_wait_parked() {
    let client = crate::test_utils::create_test_client_with_name("relooping-wait").await;
    client.set_driver_running_for_test(true, Ordering::Relaxed);

    let waiter = {
        let client = Arc::clone(&client);
        tokio::spawn(async move { client.wait_until_reachable().await })
    };
    crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;

    // The socket is up, which is what `socket_ready_notifier` announces, and
    // `<success>` has not arrived: a one-shot wait would return here, on a
    // connection that answers nothing.
    client.set_connected_for_test(true);
    client.socket_ready_notifier.notify(usize::MAX);
    // Yielded rather than polled for a condition, because the condition being
    // proved is that nothing happens: the waiter has to be given the chance to
    // run and to have taken it before "still parked" means anything.
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(
        !waiter.is_finished(),
        "a socket with no session behind it is not something to release work onto"
    );

    // And the teardown that follows is what it ends on.
    client.signal_shutdown_sync();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("the teardown must release the wait")
            .expect("the waiter should not panic"),
        Reachability::Finished
    );
}

/// The happy path pays nothing: a reachable client resolves the wait on its
/// first poll, without yielding and without registering the two listeners a
/// park costs.
#[tokio::test]
async fn a_reachable_client_completes_the_wait_without_parking() {
    use futures::FutureExt;

    let client = create_reachable_wait_test_client("no-park").await;

    let allocations = crate::test_alloc::min_allocs(0, || {
        assert_eq!(
            client
                .wait_until_reachable()
                .now_or_never()
                .expect("a ready client must not yield"),
            Reachability::Reachable
        );
    });
    assert_eq!(
        allocations, 0,
        "and must not register a listener on the way through"
    );
}

/// Reproduction: the two clients [`Reachability`] does not separate are one
/// whose first connection has not landed and one restoring a session it lost.
/// Every marker that could tell them apart is set on the second and not the
/// first, and both report the same state, so a caller holding work until the
/// client is reachable holds both the same way.
#[tokio::test]
async fn a_first_connection_and_a_restored_one_report_the_same_state() {
    let first = crate::test_utils::create_test_client_with_name("never-connected").await;
    first.set_driver_running_for_test(true, Ordering::Relaxed);

    let restoring = crate::test_utils::create_test_client_with_name("lost-session").await;
    restoring.set_driver_running_for_test(true, Ordering::Relaxed);
    // What one authenticated-then-lost cycle leaves standing: the persistent
    // record of a login, and the generations `<success>` and the teardown bump.
    restoring
        .persistence_manager
        .process_command(DeviceCommand::IncrementLoginCounter)
        .await;
    restoring.advance_generation_for_test(2, Ordering::SeqCst);

    assert_eq!(first.connection_generation.load(Ordering::SeqCst), 0);
    assert_eq!(
        first
            .persistence_manager
            .get_device_snapshot()
            .login_counter,
        0,
        "the first client has never authenticated, in this process or any other"
    );
    assert!(restoring.connection_generation.load(Ordering::SeqCst) > 0);
    assert!(
        restoring
            .persistence_manager
            .get_device_snapshot()
            .login_counter
            > 0,
        "and the second has, which is the whole of the difference between them"
    );

    assert_eq!(
        first.reachability(),
        restoring.reachability(),
        "yet nothing reachability reads separates them"
    );
    assert_eq!(first.reachability(), Reachability::Reconnecting);
    assert!(first.reachability().recovers_on_its_own());
    assert!(restoring.reachability().recovers_on_its_own());

    for client in [&first, &restoring] {
        assert!(
            tokio::time::timeout(Duration::from_millis(50), client.wait_until_reachable())
                .await
                .is_err(),
            "so a wait sits through both alike"
        );
    }
}

/// A client that has never connected is the state every healthy start passes
/// through, so it is waited out like any other and ends on the connection
/// rather than on a verdict about the past. A state that reported "no
/// connection has ever landed" and settled the wait would hand that verdict to
/// every caller that waits right after starting the loop.
#[tokio::test]
async fn a_first_connection_is_waited_out_like_any_other() {
    let client = crate::test_utils::create_test_client_with_name("first-connect-wait").await;
    client.set_driver_running_for_test(true, Ordering::Relaxed);
    assert_eq!(
        client.connection_generation.load(Ordering::SeqCst),
        0,
        "no connection of this client was ever driven or torn down"
    );

    let waiter = {
        let client = Arc::clone(&client);
        tokio::spawn(async move { client.wait_until_reachable().await })
    };
    crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
    assert!(
        !waiter.is_finished(),
        "having never connected is not a reason to stop waiting"
    );

    client.set_connected_for_test(true);
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    client.authenticated_generation.store(
        client.connection_generation.load(Ordering::SeqCst),
        Ordering::SeqCst,
    );
    client.notify_session_state();

    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("the first connection must end the wait")
            .expect("the waiter should not panic"),
        Reachability::Reachable
    );
}

/// The gate an embedder reads before every call stays flag loads and a match,
/// on the path that is taken most: no store read, and nothing to allocate.
#[tokio::test]
async fn reading_reachability_costs_nothing_on_the_reachable_path() {
    let client = create_reachable_wait_test_client("reachability-cost").await;

    let allocations = crate::test_alloc::min_allocs(0, || {
        assert_eq!(client.reachability(), Reachability::Reachable);
        assert!(!client.reachability().recovers_on_its_own());
    });
    assert_eq!(allocations, 0);
}

// ── Interrupted offline resume (issue #1377) ────────────────────────────────

async fn offline_resume_test_client() -> Arc<Client> {
    let backend = crate::test_utils::create_test_backend().await;
    let pm = Arc::new(
        PersistenceManager::new(backend)
            .await
            .expect("persistence manager should initialize"),
    );
    let (client, _rx) = Client::builder()
        .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
        .with_persistence_manager(pm)
        .with_transport_factory_arc(Arc::new(crate::transport::mock::MockTransportFactory::new()))
        .with_http_client_arc(Arc::new(MockHttpClient))
        .build()
        .await
        .expect("test client should build")
        .into_parts();
    client
}

/// Put the client in the state the log in issue #1377 shows: a preview
/// announced `total`, the resume armed, and `delivered` stanzas arrived.
async fn arm_offline_drain(client: &Arc<Client>, total: usize, delivered: usize) {
    client
        .offline_sync_metrics
        .total_messages
        .store(total, Ordering::Release);
    client
        .offline_sync_metrics
        .processed_messages
        .store(delivered, Ordering::Release);
    client
        .offline_sync_metrics
        .active
        .store(true, Ordering::Release);
    // The send fails (no socket) and is logged; the arming that precedes it is
    // what this helper is after.
    offline_resume::send_first_batch(Arc::clone(client), total).await;
}

/// Stand in for the next connection opening, after a fixture has torn the
/// previous one down by hand.
///
/// `connect_internal` resets the per-connection shutdown notifier before it
/// publishes a socket, and that notifier is sticky: without this step the
/// teardown's fired signal still stands on the "new" connection, and everything
/// that watches it — the offline-delivery wait, the inactivity watchdog —
/// correctly stands down on sight.
fn open_next_connection_for_test(client: &Arc<Client>) {
    client.reset_connection_shutdown();
}

fn drain_offline_sync_events(
    rx: &async_channel::Receiver<Arc<Event>>,
) -> (Vec<(i32, i32)>, Vec<i32>) {
    let mut interrupted = Vec::new();
    let mut completed = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match &*event {
            Event::OfflineSyncInterrupted(e) => {
                interrupted.push((e.total, e.delivered));
            }
            Event::OfflineSyncCompleted(e) => completed.push(e.count),
            _ => {}
        }
    }
    (interrupted, completed)
}

/// Regression for issue #1377: a connection that dies mid-drain used to end the
/// resume in total silence — no completion, no anything — and the consumer had
/// only the absence of an event to go on.
#[tokio::test]
async fn interrupted_offline_resume_reports_a_terminal_event() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    arm_offline_drain(&client, 711, 5).await;
    client.cleanup_connection_state().await;

    let (interrupted, completed) = drain_offline_sync_events(&rx);
    assert_eq!(
        interrupted,
        vec![(711, 5)],
        "a teardown mid-drain must report exactly one OfflineSyncInterrupted carrying both counts"
    );
    assert!(
        completed.is_empty(),
        "an interrupted drain must not claim completion, got {completed:?}"
    );
}

/// The event is the *end* of one resume, not a per-teardown tick: the reset in
/// `connect()` runs over the same state and must stay silent.
#[tokio::test]
async fn interrupted_offline_resume_reports_once() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    arm_offline_drain(&client, 711, 5).await;
    client.cleanup_connection_state().await;
    client
        .abandon_offline_sync_if_interrupted(client.connection_generation.load(Ordering::Acquire));
    client
        .abandon_offline_sync_if_interrupted(client.connection_generation.load(Ordering::Acquire));

    let (interrupted, _) = drain_offline_sync_events(&rx);
    assert_eq!(interrupted.len(), 1, "got {interrupted:?}");
}

/// The happy path is untouched: a drain that reaches its end marker completes
/// once with its count, and the teardown that follows adds nothing.
#[tokio::test]
async fn completed_offline_resume_is_not_reported_as_interrupted() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    arm_offline_drain(&client, 711, 711).await;
    client.complete_offline_sync(711).await;
    client.wait_for_offline_delivery_end().await;
    assert!(client.offline_sync_completed.load(Ordering::Acquire));

    client.cleanup_connection_state().await;

    let (interrupted, completed) = drain_offline_sync_events(&rx);
    assert_eq!(
        completed,
        vec![711],
        "completion fires once, with its count"
    );
    assert!(
        interrupted.is_empty(),
        "a completed drain is never interrupted, got {interrupted:?}"
    );
}

/// One resume produces one terminal event, never both.
///
/// The finisher runs detached and can pass its generation check just before a
/// teardown bumps it, so the two publications can be in flight for the same
/// drain. This drives that interleaving directly: the teardown reports the
/// interruption while `offline_sync_completed` is still false, and the
/// finisher then arrives with its completion.
#[tokio::test]
async fn one_resume_never_reports_both_terminal_events() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    arm_offline_drain(&client, 711, 700).await;
    client
        .abandon_offline_sync_if_interrupted(client.connection_generation.load(Ordering::Acquire));
    client.complete_offline_sync(711).await;

    let (interrupted, completed) = drain_offline_sync_events(&rx);
    assert_eq!(
        interrupted.len() + completed.len(),
        1,
        "exactly one terminal event per resume, got interrupted={interrupted:?} completed={completed:?}"
    );
    assert!(
        !client.offline_sync_completed.load(Ordering::Acquire),
        "the loser publishes nothing at all: the winner's teardown owns this state"
    );
}

/// The teardown reports the interruption under the generation it is retiring,
/// which is what silences that drain's own finisher afterwards.
///
/// Stamping the generation it just installed instead would leave the stale
/// finisher free to contradict the interruption, and would claim the slot the
/// next drain needs.
#[tokio::test]
async fn a_teardown_reports_under_the_generation_it_retires() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    arm_offline_drain(&client, 711, 700).await;
    let retired = client.connection_generation.load(Ordering::Acquire);
    client.cleanup_connection_state().await;

    assert!(
        !client.claim_offline_terminal_report(retired),
        "the retired drain's finisher finds its slot taken by its own teardown"
    );

    let (interrupted, completed) = drain_offline_sync_events(&rx);
    assert_eq!(
        (interrupted.len(), completed.len()),
        (1, 0),
        "the interruption stands; got interrupted={interrupted:?} completed={completed:?}"
    );
}

/// And the next drain still reports its own outcome: nothing has to reopen the
/// guard, the newer generation's higher stamp does it.
#[tokio::test]
async fn a_later_drain_still_reports_its_own_outcome() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    arm_offline_drain(&client, 711, 700).await;
    client.cleanup_connection_state().await;
    open_next_connection_for_test(&client);

    // The real path: an `<ib><offline_preview count>` on the next connection,
    // processed inline like any other stanza.
    let preview = NodeBuilder::new("ib")
        .children([NodeBuilder::new("offline_preview")
            .attr("count", "25")
            .build()])
        .build();
    client
        .process_node(crate::test_utils::node_to_owned_ref(&preview))
        .await;
    // The preview handler arms the coordinator from a spawned task; wait for
    // that rather than racing it, so this really does cover the preview path.
    crate::test_utils::poll_until("the new preview arms a drain", || {
        client.offline_batch.is_armed()
    })
    .await;
    client.complete_offline_sync(25).await;
    client.wait_for_offline_delivery_end().await;

    let (interrupted, completed) = drain_offline_sync_events(&rx);
    assert_eq!(interrupted.len(), 1, "the first drain's interruption");
    assert_eq!(completed, vec![25], "the second drain's own completion");
}

/// A finisher descheduled past its own connection can neither contradict the
/// interruption its teardown reported nor steal the slot a later drain needs.
///
/// This is the interleaving that ruled out a boolean guard something has to
/// clear: whoever cleared it handed the stale finisher its slot back.
#[tokio::test]
async fn a_finisher_left_behind_by_two_connections_reports_nothing() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    // The drain that will be interrupted, and the teardown that reports it.
    arm_offline_drain(&client, 711, 5).await;
    let stale_generation = client.connection_generation.load(Ordering::Acquire);
    client.cleanup_connection_state().await;

    // A whole new connection and a new drain, which reports its own outcome.
    open_next_connection_for_test(&client);
    let live_generation = client.connection_generation.load(Ordering::Acquire);
    arm_offline_drain(&client, 25, 25).await;
    client
        .complete_offline_sync_for_generation(25, live_generation)
        .await;
    client.wait_for_offline_delivery_end().await;

    // Only now does the finisher from the first drain get to run.
    assert!(
        !client.claim_offline_terminal_report(stale_generation),
        "a finisher two connections behind must not publish"
    );

    let (interrupted, completed) = drain_offline_sync_events(&rx);
    assert_eq!(interrupted.len(), 1, "the first drain's interruption");
    assert_eq!(completed, vec![25], "the second drain's own completion");
}

/// A completion descheduled past its own connection must not consume the
/// finisher guard the next connection needs.
///
/// With a plain boolean the stale call claimed it after the teardown cleared
/// it, and the next drain's completion then found the guard taken and never
/// started a finisher, so that drain reported nothing at all.
#[tokio::test]
async fn a_stale_completion_does_not_consume_the_next_connection_finisher() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    arm_offline_drain(&client, 711, 5).await;
    let stale_generation = client.connection_generation.load(Ordering::Acquire);
    client.cleanup_connection_state().await;

    // The stale completion runs late, against a connection that is gone.
    client
        .complete_offline_sync_for_generation(711, stale_generation)
        .await;

    // The next connection's drain still gets its own finisher and its own event.
    open_next_connection_for_test(&client);
    let live_generation = client.connection_generation.load(Ordering::Acquire);
    arm_offline_drain(&client, 25, 25).await;
    client
        .complete_offline_sync_for_generation(25, live_generation)
        .await;
    client.wait_for_offline_delivery_end().await;

    let (interrupted, completed) = drain_offline_sync_events(&rx);
    assert_eq!(interrupted.len(), 1, "the first drain's interruption");
    assert_eq!(completed, vec![25], "the second drain still completes");
}

/// The wait belongs to a connection, so it must end when that connection does
/// — and it must not mark the sync complete on the way out.
///
/// Every caller of this helper (the post-login task, the prekey-low top-up, the
/// dirty-bits handler, the send path's session pre-flight) was otherwise parked
/// here for the full timeout after the socket was already gone. Over a month of
/// reconnects that is one such task per reconnect, each holding the client and
/// each waiting on a connection that no longer exists.
#[tokio::test(start_paused = true)]
async fn wait_for_offline_delivery_end_returns_when_its_connection_ends() {
    let client = offline_resume_test_client().await;
    arm_offline_drain(&client, 711, 5).await;

    let started = tokio::time::Instant::now();
    let waiter = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .wait_for_offline_delivery_end_with_timeout(Duration::from_secs(60))
                .await;
        })
    };

    // Sticky, so this cannot lose the race against the waiter's subscription:
    // a signal fired first is still observed by a later subscriber.
    client.notify_connection_shutdown();

    tokio::time::timeout(Duration::from_secs(600), waiter)
        .await
        .expect("the wait must end with its connection")
        .expect("the waiting task must not panic");

    assert!(
        started.elapsed() < Duration::from_secs(60),
        "the wait ran for {:?}; a teardown must release it rather than let it \
         serve out the timeout",
        started.elapsed()
    );
    assert!(
        !client.offline_sync_completed.load(Ordering::Relaxed),
        "a sync belonging to a connection that ended must not be marked complete"
    );
}

/// The inactivity watchdog waits a minute at a time, and its whole job is to
/// complete a drain the *server* stopped feeding. A drain the *connection*
/// stopped feeding is the other case — the backlog was never acked and the
/// server redelivers it — so a teardown has to stop the watchdog rather than
/// let it wake a minute later and declare the resume finished.
#[tokio::test(start_paused = true)]
async fn the_inactivity_watchdog_stops_with_its_connection() {
    let client = offline_resume_test_client().await;
    // Arms the coordinator and spawns the production watchdog.
    arm_offline_drain(&client, 711, 5).await;

    client.notify_connection_shutdown();

    // Well past the window the watchdog would otherwise have completed in.
    tokio::time::sleep(Duration::from_secs(600)).await;

    assert!(
        !client.offline_sync_completed.load(Ordering::Acquire),
        "a resume whose connection ended is reported as interrupted, not \
         completed by a watchdog that outlived it"
    );
}

/// The startup waiter reports a teardown as soon as it happens.
///
/// A teardown ends this wait's answer but never notifies
/// `offline_sync_notifier`, so a single await on that notifier sat out the
/// caller's whole timeout before reporting a connection that had been gone the
/// entire time.
#[tokio::test]
async fn wait_for_startup_sync_reports_a_teardown_without_waiting_out_its_timeout() {
    let client = offline_resume_test_client().await;

    let started = wacore::time::Instant::now();
    let waiter = tokio::spawn({
        let client = Arc::clone(&client);
        async move { client.wait_for_startup_sync(Duration::from_secs(30)).await }
    });
    crate::test_utils::wait_for_notifier_listeners(&client.offline_sync_notifier, 1).await;

    // The teardown lands under the parked waiter, and never notifies it.
    client.advance_generation_for_test(1, Ordering::SeqCst);

    let result = waiter.await.expect("waiter task must not panic");
    let waited = started.elapsed();

    assert!(result.is_err(), "a dead connection cannot have synced");
    assert!(
        waited < Duration::from_secs(5),
        "reported after {waited:?}, which means it sat out the timeout"
    );
}

/// `async_lock::Semaphore` does not report its count, so count how many
/// permits the current pool will give out at once.
fn available_permit_count(client: &Arc<Client>) -> usize {
    let semaphore = client.read_message_semaphore().1;
    let mut guards = Vec::new();
    while let Some(guard) = semaphore.try_acquire_arc() {
        guards.push(guard);
    }
    guards.len()
}

/// The live semaphore is the wide one.
fn live_sized_permits(client: &Arc<Client>) -> bool {
    available_permit_count(client) == node_io::MESSAGE_LIVE_PERMITS
}

/// The drain pool is the client's configured width, not a hard-coded one.
fn drain_sized_permits(client: &Arc<Client>) -> bool {
    available_permit_count(client) == client.offline_drain_permits
}

/// A finisher that arrives after its teardown cannot widen the semaphore the
/// next drain needs narrow.
///
/// This is the sequential half of the invariant: the finisher's own late
/// publication is refused. The contended half, that the reset itself sits
/// inside the lock, is [`the_permit_reset_is_inside_the_terminal_lock`].
#[tokio::test]
async fn a_late_finisher_cannot_widen_the_next_drains_semaphore() {
    let client = offline_resume_test_client().await;

    arm_offline_drain(&client, 711, 700).await;
    let stale_generation = client.connection_generation.load(Ordering::Acquire);
    client.enter_live_mode_for_tests();
    assert!(
        live_sized_permits(&client),
        "live mode is the wide semaphore"
    );

    client.cleanup_connection_state().await;

    // The finisher of the retired drain runs late and finds its slot taken.
    client
        .complete_offline_sync_for_generation(711, stale_generation)
        .await;

    assert!(
        drain_sized_permits(&client),
        "the next drain starts on its configured pool, whatever the old finisher does"
    );
}

/// The permit reset happens under `offline_terminal_lock`, not before it.
///
/// Holding the lock is the only way to observe that from outside: while it is
/// held, a teardown must not have narrowed the semaphore, because the reset is
/// on the far side of the same lock a publishing finisher holds. With the
/// reset moved back out, the teardown reaches it without waiting and the
/// assertion below fails.
///
/// Not vacuous, because it waits on `offline_terminal_gate_reached` rather
/// than on elapsed scheduler turns: that flag is set on the line above the
/// acquisition, so the teardown has provably arrived at the lock by the time
/// the assertion runs.
#[tokio::test]
async fn the_permit_reset_is_inside_the_terminal_lock() {
    let client = offline_resume_test_client().await;

    arm_offline_drain(&client, 711, 700).await;
    client.enter_live_mode_for_tests();

    let terminal_gate = client.offline_terminal_lock.lock().await;

    let teardown = tokio::spawn({
        let client = Arc::clone(&client);
        async move { client.cleanup_connection_state().await }
    });

    // Wait for the teardown to reach the lock itself, not for a guess at how
    // many scheduler turns that takes: the flag is set on the line above the
    // acquisition, so when it fires the reset is still ahead of the lock the
    // test holds. Move the reset back out and it has already run by then.
    crate::test_utils::poll_until("the teardown to reach the terminal lock", || {
        client.offline_terminal_gate_reached.load(Ordering::Acquire)
    })
    .await;

    assert!(
        live_sized_permits(&client),
        "the teardown narrowed the semaphore without the lock a finisher publishes under"
    );

    drop(terminal_gate);
    teardown.await.expect("teardown must not panic");
    assert!(
        drain_sized_permits(&client),
        "and once it has the lock, it does narrow it to the drain pool"
    );
}

/// A completion belongs to the connection whose drain it is.
///
/// The inactivity watchdog and the offline-delivery waiter both check the
/// generation and then call into completion, so a reconnect landing in between
/// would otherwise mark the replacement connection's backlog finished and
/// widen its semaphore mid-drain.
#[tokio::test]
async fn a_completion_for_a_retired_generation_is_ignored() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    arm_offline_drain(&client, 711, 5).await;
    let stale_generation = client.connection_generation.load(Ordering::Acquire);
    client.advance_generation_for_test(1, Ordering::SeqCst);

    client
        .complete_offline_sync_for_generation(711, stale_generation)
        .await;

    let (_, completed) = drain_offline_sync_events(&rx);
    assert!(
        completed.is_empty(),
        "a retired generation's completion must not be published, got {completed:?}"
    );
    assert!(
        !client.offline_sync_completed.load(Ordering::Acquire),
        "nor may it flip the live-state flag for the connection that replaced it"
    );
    assert!(
        client.offline_sync_metrics.active.load(Ordering::Acquire),
        "nor touch the drain state it no longer owns"
    );
}

/// WA Web's `ShiftTimer`: a drain the server stops feeding on a live
/// connection is completed by the client rather than left open.
#[tokio::test]
async fn offline_resume_inactivity_timeout_completes_the_drain() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    arm_offline_drain(&client, 5, 5).await;
    let generation = client.connection_generation.load(Ordering::Acquire);
    offline_resume::spawn_inactivity_watchdog(
        Arc::clone(&client),
        generation,
        Duration::from_millis(30),
    );

    let event = wait_for_offline_completion(&rx).await;
    assert_eq!(
        event, 5,
        "the timeout completes at the count actually processed"
    );
}

/// The other direction: progress shifts the deadline, so a drain that keeps
/// arriving is never completed behind the server's back.
#[tokio::test]
async fn offline_resume_inactivity_timer_is_rearmed_by_progress() {
    use wacore::types::events::ChannelEventHandler;

    let client = offline_resume_test_client().await;
    let (handler, rx) = ChannelEventHandler::new();
    client.core.event_bus.subscribe_handler(handler).detach();

    arm_offline_drain(&client, 5, 5).await;
    let generation = client.connection_generation.load(Ordering::Acquire);
    let timeout = Duration::from_millis(30);
    offline_resume::spawn_inactivity_watchdog(Arc::clone(&client), generation, timeout);

    // Ten ticks of traffic spanning several timeout windows. The watchdog may
    // observe up to two windows of silence before firing, so this covers it.
    for _ in 0..10 {
        client.offline_batch.note_stanza_activity();
        tokio::time::sleep(timeout / 2).await;
        assert!(
            !client.offline_sync_completed.load(Ordering::Acquire),
            "a drain that keeps making progress must not be completed by the timer"
        );
    }

    // Traffic stops: the same timer that stayed quiet now ends the drain.
    let count = wait_for_offline_completion(&rx).await;
    assert_eq!(count, 5);
}

/// Poll the event stream for the completion event. Bounded by the test
/// harness's own timeout rather than a sleep long enough to "probably" cover it.
async fn wait_for_offline_completion(rx: &async_channel::Receiver<Arc<Event>>) -> i32 {
    loop {
        let event = rx.recv().await.expect("event bus stays open");
        if let Event::OfflineSyncCompleted(e) = &*event {
            return e.count;
        }
    }
}

/// Regression sibling of #1377: `HistorySyncActivity::reset()` runs on every
/// teardown, zeroing the task count and notifying every listener, so a waiter
/// that only read the count reported a history sync that never finished.
#[tokio::test]
async fn wait_for_startup_sync_fails_when_the_connection_ends_mid_history_sync() {
    let client = offline_resume_test_client().await;

    client.offline_sync_completed.store(true, Ordering::Release);
    let _tracker = client.begin_history_sync_task(4096);
    assert_eq!(client.history_sync_activity.tasks(), 1);

    let waiter = tokio::spawn({
        let client = Arc::clone(&client);
        async move { client.wait_for_startup_sync(Duration::from_secs(5)).await }
    });
    crate::test_utils::wait_for_notifier_listeners(client.history_sync_activity.idle_notifier(), 1)
        .await;

    // Exactly what `cleanup_connection_state` does, in that order.
    client.advance_generation_for_test(1, Ordering::SeqCst);
    client.history_sync_activity.reset();

    let result = waiter.await.expect("waiter task must not panic");
    assert!(
        result.is_err(),
        "a teardown's zeroed task count is not a finished history sync"
    );
}

/// The same waiter still succeeds when the tasks genuinely drain.
#[tokio::test]
async fn wait_for_startup_sync_succeeds_when_history_tasks_finish() {
    let client = offline_resume_test_client().await;

    client.offline_sync_completed.store(true, Ordering::Release);
    let tracker = client.begin_history_sync_task(4096);
    drop(tracker);

    client
        .wait_for_startup_sync(Duration::from_secs(5))
        .await
        .expect("an idle activity tracker is a completed startup sync");
}

#[tokio::test]
async fn ready_waiters_do_not_require_initial_prekey_upload() {
    let client = offline_resume_test_client().await;
    client.set_connected_for_test(true);
    client.set_logged_in_for_test(true, Ordering::Relaxed);
    client.set_ready_for_test(true, Ordering::Relaxed);
    client.offline_sync_completed.store(true, Ordering::Release);
    client
        .persistence_manager
        .modify_device(|device| device.server_has_prekeys = false)
        .await;

    let guard = client.prekey_upload_lock.lock().await;
    let mut upload = std::pin::pin!(client.upload_pre_keys_at_login());
    assert!(futures::poll!(upload.as_mut()).is_pending());

    client.wait_for_session_ready(Duration::ZERO).await.unwrap();
    client.wait_for_startup_sync(Duration::ZERO).await.unwrap();
    assert!(
        !client
            .persistence_manager
            .get_device_snapshot()
            .server_has_prekeys
    );
    assert!(futures::poll!(upload.as_mut()).is_pending());
    drop(guard);
}

#[tokio::test]
async fn reconnect_success_publishes_connected_while_prekey_upload_is_blocked() {
    let client = offline_resume_test_client().await;
    client
        .persistence_manager
        .modify_device(|device| {
            device.pn = Some("15550001000@s.whatsapp.net".parse().unwrap());
            device.push_name = "Synthetic reconnect".into();
            device.server_has_prekeys = false;
        })
        .await;
    client.set_connected_for_test(true);
    client.offline_sync_completed.store(true, Ordering::Release);
    let guard = client.prekey_upload_lock.lock().await;
    let success = NodeBuilder::new("success").build();
    client.handle_success(&success.as_node_ref()).await;
    client
        .wait_for_session_ready(Duration::from_secs(2))
        .await
        .expect("post-login must publish Connected without awaiting the blocked upload");
    assert!(
        !client
            .persistence_manager
            .get_device_snapshot()
            .server_has_prekeys
    );
    client.signal_shutdown_sync();
    drop(guard);
}

/// A chat lane whose receiver the test owns: it decides when — or whether —
/// the queued messages are processed, which is the only way to hold a resume's
/// gate closed on purpose.
fn detached_chat_lane(
    client: &Arc<Client>,
    items: usize,
) -> (ChatLane, async_channel::Receiver<QueuedChatMessage>) {
    let (queue_tx, queue_rx) = async_channel::bounded(items);
    (
        ChatLane {
            generation: client.connection_generation.load(Ordering::Acquire),
            queue_tx: queue_tx.into(),
            enqueue_lock: Arc::default(),
            worker_running: Arc::default(),
            byte_budget: Arc::new(crate::inbound_queue::ByteBudget::new(
                crate::inbound_queue::CHAT_BYTES,
            )),
        },
        queue_rx,
    )
}

/// The `<ib><offline_batch count>` requests the client actually wrote, read
/// back from the frames the noise sender published: what the server saw, not
/// what the coordinator believes it asked for.
fn offline_batch_requests(recorder: &crate::test_utils::SentFrameRecorder) -> Vec<u32> {
    recorder
        .frames()
        .iter()
        .filter_map(|frame| {
            let node = wacore_binary::marshal::unmarshal_packed_ref(&frame[..]).ok()?;
            if node.tag.as_ref() != "ib" {
                return None;
            }
            let batch = node.get_optional_child("offline_batch")?;
            batch
                .attrs()
                .optional_u64("count")
                .map(|count| count as u32)
        })
        .collect()
}

fn offline_preview(total: usize) -> Node {
    NodeBuilder::new("ib")
        .children([NodeBuilder::new("offline_preview")
            .attr("count", total.to_string())
            .build()])
        .build()
}

/// One offline-delivered message. A kilobyte of payload keeps the chat byte
/// budget far from its limit, so the item limit is what a lane runs into.
fn offline_message(chat: &Jid, id: usize) -> Arc<OwnedNodeRef> {
    node_to_owned_ref(
        NodeBuilder::new("message")
            .attr("from", chat.clone())
            .attr("id", format!("OFFLINE-{id}"))
            .attr("offline", "1")
            .attr("type", "text")
            .bytes(vec![id as u8; 1024])
            .build(),
    )
}

#[tokio::test(start_paused = true)]
async fn offline_receipts_wait_for_ack_capacity_before_pulling_a_third_batch() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let (tx, rx) = async_channel::bounded(crate::inbound_queue::ACK_QUEUE_ITEMS);
    assert!(client.inbound_queues().ack_queue().set(tx).is_ok());
    let receipt = |id: usize| {
        const GROUPS: usize = 50;
        node_to_owned_ref(
            NodeBuilder::new("receipt")
                .attr("from", format!("1203630000000{:02}@g.us", id % GROUPS))
                .attr(
                    "participant",
                    format!("1555000{:04}@s.whatsapp.net", id / GROUPS),
                )
                .attr("id", format!("OFFLINE-RECEIPT-{id}"))
                .attr("offline", "1")
                .build(),
        )
    };

    const BATCH: usize = offline_resume::BATCH_SIZE as usize;
    client
        .process_node(node_to_owned_ref(offline_preview(3 * BATCH)))
        .await;
    crate::test_utils::poll_until("the first offline batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;
    for id in 0..BATCH {
        client.process_node(receipt(id)).await;
    }
    crate::test_utils::poll_until("the second offline batch request", || {
        offline_batch_requests(&recorder).len() == 2
    })
    .await;
    for id in BATCH..2 * BATCH {
        client.process_node(receipt(id)).await;
    }
    assert_eq!(rx.len(), 2 * BATCH);
    assert!(!client.inbound_queues().draining.load(Ordering::Acquire));
    crate::test_utils::poll_until("the third request to park behind ACK work", || {
        client.offline_batch.deferred()
    })
    .await;
    assert_eq!(offline_batch_requests(&recorder), vec![BATCH as u32; 2]);

    let in_flight = rx.try_recv().unwrap();
    for _ in 1..BATCH {
        drop(rx.try_recv().unwrap());
    }
    assert!(client.offline_batch.deferred());
    drop(in_flight);
    crate::test_utils::poll_until("ACK completion to release the third request", || {
        offline_batch_requests(&recorder).len() == 3
    })
    .await;
    for id in 2 * BATCH..3 * BATCH {
        client.process_node(receipt(id)).await;
    }
    assert_eq!(rx.len(), 2 * BATCH);
    assert!(!client.inbound_queues().draining.load(Ordering::Acquire));
}

/// The review case of whatsapp-rust#1814: a 1,000-item backlog pulled in
/// batches of 200 towards one chat whose worker never runs.
///
/// Two batches fit a lane (`2 * BATCH_SIZE <= CHAT_QUEUE_ITEMS`); the third
/// request may only leave once the lane is done with what it already holds, so
/// the overload the review reproduced with three captured requests is
/// unreachable.
#[tokio::test]
async fn a_blocked_lane_is_never_handed_more_than_two_pulled_batches() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    // A resume runs in drain mode; the fixture's default is the steady state.
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();

    let chat: Jid = "120363000000000042@g.us".parse().unwrap();
    // Nothing polls this lane, so nothing handed to it can finish.
    let (lane, queued) = detached_chat_lane(&client, crate::inbound_queue::CHAT_QUEUE_ITEMS);
    client.chat_lanes.insert(chat.clone(), lane.clone()).await;

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the resume's first batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;

    let mut deepest = 0;
    for id in 0..200 {
        client.process_node(offline_message(&chat, id)).await;
        deepest = deepest.max(lane.queue_tx.len());
    }
    crate::test_utils::poll_until("the first batch's continuation", || {
        offline_batch_requests(&recorder).len() == 2
    })
    .await;

    for id in 200..400 {
        client.process_node(offline_message(&chat, id)).await;
        deepest = deepest.max(lane.queue_tx.len());
    }
    // Longer than the continuation's 100 ms debounce: this batch's request may
    // only be deferred, never sent on top of two unprocessed ones.
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(
        offline_batch_requests(&recorder),
        vec![200, 200],
        "the first request and exactly one continuation; a third would land on a lane \
         that has processed neither batch"
    );
    assert_eq!(
        lane.queue_tx.len(),
        400,
        "both pulled batches are queued and neither is processed"
    );
    assert!(
        deepest <= 400,
        "a lane peaked at {deepest} items, past the two batches it is sized for"
    );
    assert!(
        !client.inbound_queues().draining.load(Ordering::Acquire),
        "no message was refused, so the overload drain must never start"
    );

    // The lane finishes with both batches: the request the debounce had to
    // defer leaves on the state that opens the gate, not on another stanza
    // arriving. Nothing else was asked for, so it stays at three.
    while let Ok(message) = queued.try_recv() {
        drop(message);
    }
    crate::test_utils::poll_until("the deferred third batch request", || {
        offline_batch_requests(&recorder).len() == 3
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        offline_batch_requests(&recorder).len(),
        3,
        "exactly one deferred request, released once"
    );
}

/// The other direction, and the behaviour that must not change: a lane that
/// keeps up still gets its continuation after the debounce.
#[tokio::test]
async fn a_lane_that_keeps_up_still_gets_its_continuation() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    // A resume runs in drain mode; the fixture's default is the steady state.
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();

    let chat: Jid = "120363000000000043@g.us".parse().unwrap();
    let (lane, queued) = detached_chat_lane(&client, crate::inbound_queue::CHAT_QUEUE_ITEMS);
    client.chat_lanes.insert(chat.clone(), lane).await;
    // A worker that keeps up: everything it is handed is finished at once.
    let worker = tokio::spawn(async move {
        while let Ok(message) = queued.recv().await {
            drop(message);
        }
    });

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the resume's first batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;

    for id in 0..200 {
        client.process_node(offline_message(&chat, id)).await;
    }

    crate::test_utils::poll_until("the continuation batch", || {
        offline_batch_requests(&recorder).len() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        offline_batch_requests(&recorder).len(),
        2,
        "one continuation for one batch, and no more once nothing else arrives"
    );
    worker.abort();
}

/// A repeated preview on one connection must not restart the pull: no second
/// first batch, no reset of the booked or processed counts. An early repeat
/// adds its count, a repeat after the offline end marker changes nothing, and
/// the next generation starts fresh.
#[tokio::test]
async fn repeated_offline_previews_do_not_restart_the_pull() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let chat: Jid = "120363000000000052@g.us".parse().unwrap();

    // A zero preview arms nothing and sends nothing.
    client
        .process_node(node_to_owned_ref(offline_preview(0)))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(offline_batch_requests(&recorder).is_empty());
    assert!(!client.offline_sync_metrics.active.load(Ordering::Acquire));

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the first offline batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;

    // One stanza of the first batch arrives. Its continuation is a legitimate
    // second request and must stay distinguishable from a preview restart.
    client.process_node(offline_receipt(&chat, 0)).await;
    crate::test_utils::poll_until("the first batch's continuation", || {
        offline_batch_requests(&recorder).len() == 2
    })
    .await;
    let booked = client.offline_batch.outstanding();
    assert_eq!(
        client
            .offline_sync_metrics
            .processed_messages
            .load(Ordering::Acquire),
        1
    );

    // The server repeats the preview with an added count. It adds to the
    // announcement and leaves the booked and processed counts alone, and it
    // sends no batch of its own.
    client
        .process_node(node_to_owned_ref(offline_preview(400)))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(offline_batch_requests(&recorder), vec![200, 200]);
    assert_eq!(
        client
            .offline_sync_metrics
            .total_messages
            .load(Ordering::Acquire),
        1_400
    );
    assert_eq!(
        client
            .offline_sync_metrics
            .processed_messages
            .load(Ordering::Acquire),
        1,
        "a repeated preview must not reset processed work"
    );
    assert_eq!(
        client.offline_batch.outstanding(),
        booked,
        "a repeated preview must not rebook the announcement"
    );

    // A preview after the offline end marker cannot restart the pull either.
    let end = NodeBuilder::new("ib")
        .children([NodeBuilder::new("offline").attr("count", "1").build()])
        .build();
    client.process_node(node_to_owned_ref(end)).await;
    crate::test_utils::poll_until("the offline sync to complete", || {
        client.offline_sync_completed.load(Ordering::Acquire)
    })
    .await;
    client
        .process_node(node_to_owned_ref(offline_preview(500)))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        offline_batch_requests(&recorder),
        vec![200, 200],
        "a preview after completion sends no batch"
    );

    // The next connection generation starts its own pull.
    let generation = client.connection_generation.load(Ordering::Acquire);
    client.offline_batch.reset();
    client.set_generation_for_test(generation + 1, Ordering::Release);
    client
        .offline_sync_completed
        .store(false, Ordering::Release);
    client
        .offline_sync_metrics
        .active
        .store(false, Ordering::Release);
    client
        .offline_sync_metrics
        .total_messages
        .store(0, Ordering::Release);
    client
        .offline_sync_metrics
        .processed_messages
        .store(0, Ordering::Release);
    if let Ok(mut start) = client.offline_sync_metrics.start_time.lock() {
        *start = None;
    }
    client
        .process_node(node_to_owned_ref(offline_preview(300)))
        .await;
    crate::test_utils::poll_until("the new generation's first batch request", || {
        offline_batch_requests(&recorder).len() == 3
    })
    .await;
    assert_eq!(
        client.offline_batch.outstanding(),
        200,
        "the new generation books its own first batch"
    );
}

/// A drain small enough to reach its first announced total stops counting
/// there. An incremental preview adds items whenever it lands, and counting
/// resumes for them without resetting what was already processed.
#[tokio::test]
async fn an_incremental_preview_extends_a_drain_that_reached_its_first_total() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let chat: Jid = "120363000000000053@g.us".parse().unwrap();

    client
        .process_node(node_to_owned_ref(offline_preview(1)))
        .await;
    crate::test_utils::poll_until("the first offline batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;
    client.process_node(offline_receipt(&chat, 0)).await;
    assert_eq!(
        client
            .offline_sync_metrics
            .processed_messages
            .load(Ordering::Acquire),
        1
    );
    assert!(
        !client.offline_sync_metrics.active.load(Ordering::Acquire),
        "reaching the announced total stops counting"
    );

    client
        .process_node(node_to_owned_ref(offline_preview(400)))
        .await;
    assert_eq!(
        client
            .offline_sync_metrics
            .total_messages
            .load(Ordering::Acquire),
        401
    );
    assert!(
        client.offline_sync_metrics.active.load(Ordering::Acquire),
        "the added items are counted again"
    );

    client.process_node(offline_receipt(&chat, 1)).await;
    assert_eq!(
        client
            .offline_sync_metrics
            .processed_messages
            .load(Ordering::Acquire),
        2,
        "counting resumes from the earlier total, not from zero"
    );
}

/// The preview event is dispatched before the first-batch claim. A callback
/// that retires the connection and replaces it must leave the claim with
/// nothing to book: the claim binds to the generation noted for this stanza
/// and never creates pacing for a generation nobody noted.
#[tokio::test]
async fn a_preview_callback_that_replaces_the_connection_cannot_start_the_old_pull() {
    use std::sync::Weak;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
    use wacore::types::events::{Event, EventHandler};

    struct RetireOnPreview {
        client: Weak<Client>,
        retired: Arc<AtomicBool>,
    }

    impl EventHandler for RetireOnPreview {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::OfflineSyncPreview(_))
                && !self.retired.swap(true, AtomicOrdering::AcqRel)
                && let Some(client) = self.client.upgrade()
            {
                let generation = client.connection_generation.load(AtomicOrdering::Acquire);
                client.offline_batch.reset();
                client.set_generation_for_test(generation + 1, AtomicOrdering::Release);
            }
        }
    }

    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let retired = Arc::new(AtomicBool::new(false));
    let _retiring = client.subscribe_handler(Arc::new(RetireOnPreview {
        client: Arc::downgrade(&client),
        retired: Arc::clone(&retired),
    }));

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    // Let every task queued by the preview run. The claim itself was
    // synchronous, so an empty recorder after the yields is the proof no
    // send task was spawned for the retired generation.
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }

    assert!(retired.load(AtomicOrdering::Acquire), "the callback ran");
    assert!(
        offline_batch_requests(&recorder).is_empty(),
        "no first batch left on either connection"
    );
    assert!(!client.offline_batch.is_armed());
    assert_eq!(client.offline_batch.outstanding(), 0);
}

/// Completion starting is not completion publishing. The finish stamp is
/// claimed before the tail commit flips the completed flag, and a preview
/// arriving in that window must neither note pacing nor claim a batch.
#[tokio::test]
async fn a_preview_after_completion_has_started_starts_no_pull() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let generation = client.connection_generation.load(Ordering::Acquire);
    client
        .offline_sync_finish_started
        .store(generation + 1, Ordering::Release);
    assert!(
        !client.offline_sync_completed.load(Ordering::Acquire),
        "only the finish has started"
    );

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    offline_resume::spawn_first_batch(Arc::clone(&client), generation, 1_000);
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }

    assert!(offline_batch_requests(&recorder).is_empty());
    assert!(!client.offline_batch.is_armed());
    assert_eq!(client.offline_batch.outstanding(), 0);
    assert_eq!(client.offline_batch.announced_total(), 0);
}

/// A continuation already debounced when completion starts finisher work
/// must not leave while the finisher runs. The completed flag alone does
/// not cover that window.
#[tokio::test]
async fn a_continuation_does_not_leave_while_completion_is_finishing() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let chat: Jid = "120363000000000055@g.us".parse().unwrap();

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the first batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;
    client.process_node(offline_receipt(&chat, 0)).await;
    assert!(
        client.offline_batch.continuation_pending(),
        "the first arrival scheduled the debounced continuation"
    );

    let generation = client.connection_generation.load(Ordering::Acquire);
    client
        .offline_sync_finish_started
        .store(generation + 1, Ordering::Release);
    assert!(
        !client.offline_sync_completed.load(Ordering::Acquire),
        "completion is finishing, not yet published"
    );

    // The debounce wakes inside this window. Its pending mark clearing is
    // the observable that it ran and decided.
    crate::test_utils::poll_until("the debounced continuation to decide", || {
        !client.offline_batch.continuation_pending()
    })
    .await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        offline_batch_requests(&recorder),
        vec![200],
        "no continuation frame left while finishing"
    );
    // The receipt guard settles asynchronously. 200 booked by the first
    // batch minus that one settlement is the level a suppressed debounce
    // leaves behind. A wrongly booked continuation would sit 200 higher.
    crate::test_utils::poll_until("the receipt guard to settle", || {
        client.offline_batch.outstanding() == 199
    })
    .await;
}

/// S3/S6(b): the pacing follows each queued message, so no path that ends one
/// — processed, cancelled, refused, or dropped with its queue — can leave the
/// resume waiting on a message its lane already let go.
#[tokio::test]
async fn offline_admissions_are_settled_by_every_way_a_queued_message_ends() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let chat: Jid = "120363000000000044@g.us".parse().unwrap();
    // Two slots, so the third message is refused at admission.
    let (lane, queued) = detached_chat_lane(&client, 2);
    client.chat_lanes.insert(chat.clone(), lane.clone()).await;

    client
        .process_node(node_to_owned_ref(offline_preview(10)))
        .await;
    crate::test_utils::poll_until("the resume to arm", || client.offline_batch.is_armed()).await;
    assert_eq!(
        client.offline_batch.outstanding(),
        10,
        "the first request booked the ten stanzas the preview announced"
    );

    // 1-2. Admitted: two messages own two of those stanzas until their lane is
    // done with them.
    for id in 0..2 {
        client.process_node(offline_message(&chat, id)).await;
        assert_eq!(client.offline_batch.admitted(), id + 1);
        assert_eq!(
            client.offline_batch.outstanding(),
            10,
            "arriving does not settle a message its lane now holds"
        );
    }

    // 3. Cancelled before a lane: the guard settles the stanza anyway, since
    // its arrival consumed one and the lane never will.
    client.notify_connection_shutdown();
    client.process_node(offline_message(&chat, 2)).await;
    assert_eq!(
        (
            client.offline_batch.admitted(),
            client.offline_batch.outstanding()
        ),
        (2, 9),
        "a cancelled message settles its own stanza and holds nothing"
    );
    client.reset_connection_shutdown();

    // 4. Cancelled after admission: a lane that drops a queued message without
    // processing it (a worker that outlived its connection does exactly this).
    drop(queued.try_recv().expect("the lane holds both messages"));
    assert_eq!(
        (
            client.offline_batch.admitted(),
            client.offline_batch.outstanding()
        ),
        (1, 8),
        "an admitted message settles when its queue entry is dropped"
    );

    // 5-6. Refused: the lane hands the message straight back, and dropping it
    // is what settles the gate.
    client.process_node(offline_message(&chat, 3)).await;
    assert_eq!(
        (
            client.offline_batch.admitted(),
            client.offline_batch.outstanding()
        ),
        (2, 8),
        "the lane is full again"
    );
    let generation = client.connection_generation.load(Ordering::Acquire);
    let node = offline_message(&chat, 4);
    let offline = client.offline_batch.admit(generation, &node);
    assert_eq!(client.offline_batch.admitted(), 3);
    let enqueue = lane.enqueue_lock.lock().await;
    match lane
        .enqueue_scoped(
            client.inbound_queues(),
            &enqueue,
            node,
            client.connection_shutdown_signal(),
            &*client.runtime,
            offline,
        )
        .await
    {
        Err(async_channel::TrySendError::Full(refused)) => drop(refused),
        Err(async_channel::TrySendError::Closed(_)) => panic!("the queue is still open"),
        Ok(()) => panic!("a full lane must refuse the message"),
    }
    drop(enqueue);
    assert_eq!(
        (
            client.offline_batch.admitted(),
            client.offline_batch.outstanding()
        ),
        (2, 7),
        "a refused message settles when the queue gives it back"
    );

    // 7. Dropped with its queue: a teardown settles every admission with it.
    client.chat_lanes.clear().await;
    drop(lane);
    drop(queued);
    assert_eq!(
        (
            client.offline_batch.admitted(),
            client.offline_batch.outstanding()
        ),
        (0, 5),
        "the teardown's dropped queue settles the admissions it still held"
    );
}

/// Verify round 1, blocker (1), as a named regression: a batch may take
/// longer to arrive than the continuation's 100 ms debounce.
///
/// One stanza of the first batch is all that arrives before the timer fires, so
/// the second request is sent with 199 stanzas of the first batch still owed.
/// The first stanza of the second batch must therefore not release a third
/// request: 201 queued plus 199 still owed already fill the 400 bound.
#[tokio::test]
async fn a_slow_batch_delivery_cannot_pull_a_third_batch_early() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let chat: Jid = "120363000000000045@g.us".parse().unwrap();
    let (lane, _queued) = detached_chat_lane(&client, crate::inbound_queue::CHAT_QUEUE_ITEMS);
    client.chat_lanes.insert(chat.clone(), lane.clone()).await;

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the resume's first batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;

    // Only the first stanza of batch one arrives before the timer fires.
    client.process_node(offline_message(&chat, 0)).await;
    crate::test_utils::poll_until("the first batch's continuation", || {
        offline_batch_requests(&recorder).len() == 2
    })
    .await;
    for id in 1..200 {
        client.process_node(offline_message(&chat, id)).await;
    }
    // Longer than the debounce, then the first stanza of batch two.
    tokio::time::sleep(Duration::from_millis(300)).await;
    client.process_node(offline_message(&chat, 200)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(
        offline_batch_requests(&recorder),
        vec![200, 200],
        "201 queued plus the 199 the last request still owed already fill the 400 bound"
    );
    assert_eq!(lane.queue_tx.len(), 201);
}

/// Verify round 1, blocker (4), as a named regression: a drain that is parked
/// by our own backpressure is not a drain the *server* stopped feeding.
///
/// The inactivity watchdog used to complete the resume after a minute of a
/// blocked lane, and the completion then suppressed the request that processing
/// would release — the third batch never left.
#[tokio::test(start_paused = true)]
async fn backpressure_outliving_the_watchdog_resumes_after_processing() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let chat: Jid = "120363000000000046@g.us".parse().unwrap();
    let (lane, queued) = detached_chat_lane(&client, crate::inbound_queue::CHAT_QUEUE_ITEMS);
    client.chat_lanes.insert(chat.clone(), lane).await;

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the resume's first batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;
    for id in 0..200 {
        client.process_node(offline_message(&chat, id)).await;
    }
    crate::test_utils::poll_until("the first batch's continuation", || {
        offline_batch_requests(&recorder).len() == 2
    })
    .await;
    for id in 200..400 {
        client.process_node(offline_message(&chat, id)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        offline_batch_requests(&recorder),
        vec![200, 200],
        "the third request is deferred while two batches are unprocessed"
    );

    // Two watchdog windows pass with the lane still blocked.
    tokio::time::sleep(Duration::from_secs(121)).await;
    assert!(
        !client.offline_sync_completed.load(Ordering::Acquire),
        "a drain we are holding back is not a drain the server stopped feeding"
    );
    assert_ne!(
        client.offline_batch.stanza_activity(),
        u64::MAX,
        "a drain held open by backpressure is not left claimed as inactive"
    );

    // Processing catches up: the deferred request leaves, and the resume is
    // still the one that was parked.
    while let Ok(message) = queued.try_recv() {
        drop(message);
    }
    crate::test_utils::poll_until("the deferred third batch request", || {
        offline_batch_requests(&recorder).len() == 3
    })
    .await;
    assert!(
        !client.offline_sync_completed.load(Ordering::Acquire),
        "the parked resume must not have been completed on the way"
    );
}

/// One offline receipt: a stanza no lane holds, finished as it is handled.
fn offline_receipt(chat: &Jid, id: usize) -> Arc<OwnedNodeRef> {
    node_to_owned_ref(
        NodeBuilder::new("receipt")
            .attr("from", chat.clone())
            .attr("id", format!("R-{id}"))
            .attr("offline", "1")
            .build(),
    )
}

/// Review of whatsapp-rust#1814: durable group notifications are queued in the
/// group's chat lane next to its messages, so they count against the same
/// two-batch bound and finish when the lane is done with them.
#[tokio::test]
async fn group_notifications_queued_in_a_lane_obey_the_same_bound() {
    struct Durable;
    #[async_trait::async_trait]
    impl crate::GroupNotificationDurabilityHook for Durable {
        async fn on_notification(
            &self,
            _: Arc<OwnedNodeRef>,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Ok(())
        }
    }
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    assert!(
        client
            .group_notification_durability_hook
            .set(Arc::new(Durable))
            .is_ok()
    );
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let chat: Jid = "120363000000000048@g.us".parse().unwrap();
    let (lane, queued) = detached_chat_lane(&client, crate::inbound_queue::CHAT_QUEUE_ITEMS);
    client.chat_lanes.insert(chat.clone(), lane.clone()).await;

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the resume's first batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;
    for batch in 0..2 {
        for id in batch * 200..(batch + 1) * 200 {
            let notification = node_to_owned_ref(
                NodeBuilder::new("notification")
                    .attr("from", chat.clone())
                    .attr("type", "w:gp2")
                    .attr("id", format!("N-{id}"))
                    .attr("offline", "1")
                    .build(),
            );
            client
                .process_decrypted_node(Arc::try_unwrap(notification).unwrap())
                .await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_eq!(lane.queue_tx.len(), 400, "both batches are in the lane");
    assert_eq!(
        offline_batch_requests(&recorder),
        vec![200, 200],
        "a lane holding two batches of group notifications must not pull a third"
    );

    while let Ok(notification) = queued.try_recv() {
        drop(notification);
    }
    crate::test_utils::poll_until("the third batch request", || {
        offline_batch_requests(&recorder).len() == 3
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn silence_with_unbooked_backlog_does_not_complete_the_drain() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let chat: Jid = "120363000000000049@g.us".parse().unwrap();
    let (lane, _queued) = detached_chat_lane(&client, crate::inbound_queue::CHAT_QUEUE_ITEMS);
    client.chat_lanes.insert(chat.clone(), lane.clone()).await;

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the resume's first batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;
    client.process_node(offline_receipt(&chat, 0)).await;
    crate::test_utils::poll_until("the first batch's continuation", || {
        offline_batch_requests(&recorder).len() == 2
    })
    .await;
    // The second batch's first stanza parks the third request: 398 are owed
    // and 600 are still unbooked.
    client.process_node(offline_receipt(&chat, 1)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(client.offline_batch.unbooked() > 0);

    tokio::time::sleep(Duration::from_secs(121)).await;
    assert!(
        !client.offline_sync_completed.load(Ordering::Acquire),
        "silence must not complete a drain with unbooked backlog"
    );
    assert_ne!(
        client.offline_batch.stanza_activity(),
        u64::MAX,
        "a drain held open by unbooked backlog is not claimed as inactive"
    );
    assert_eq!(
        offline_batch_requests(&recorder),
        vec![200, 200],
        "silence must not release a request while 398 stanzas are still owed"
    );

    // The late responses arrive after all; nothing else was asked for, and
    // the drain is still the one silence refused to complete.
    for id in 0..398 {
        client.process_node(offline_message(&chat, id)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(offline_batch_requests(&recorder), vec![200, 200]);
    assert_eq!(lane.queue_tx.len(), 398);
    assert!(!client.offline_sync_completed.load(Ordering::Acquire));
}

#[tokio::test(start_paused = true)]
async fn a_silent_watchdog_window_resends_a_failed_pull() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the resume's first batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;
    let booked = client.offline_batch.outstanding();
    client.offline_batch.mark_failed_pull();

    // Two watchdog windows of silence: the first resends the failed pull.
    tokio::time::sleep(Duration::from_secs(121)).await;
    crate::test_utils::poll_until("the watchdog's resend of the failed pull", || {
        offline_batch_requests(&recorder).len() == 2
    })
    .await;
    assert_eq!(
        client.offline_batch.outstanding(),
        booked,
        "the resend asks for the batch already booked"
    );
    assert_eq!(client.offline_batch.failed_pulls(), 0);
    assert!(
        !client.offline_sync_completed.load(Ordering::Acquire),
        "the watchdog resends instead of completing"
    );
}

/// Review of whatsapp-rust#1814: a message a stanza interceptor claims never
/// reaches a lane, so it finishes when it is claimed. Otherwise the resume
/// would wait on a guard that never exists until the watchdog gave up.
#[tokio::test]
async fn interceptor_claimed_offline_messages_finish_when_claimed() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let (interceptor, _seen) = self::recorder("message");
    let _interceptor = client.add_stanza_interceptor(interceptor);
    let chat: Jid = "120363000000000050@g.us".parse().unwrap();

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the resume's first batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;
    for id in 0..200 {
        client.process_node(offline_message(&chat, id)).await;
    }
    crate::test_utils::poll_until("the first batch's continuation", || {
        offline_batch_requests(&recorder).len() == 2
    })
    .await;
    for id in 200..400 {
        client.process_node(offline_message(&chat, id)).await;
    }
    crate::test_utils::poll_until("the second batch's continuation", || {
        offline_batch_requests(&recorder).len() == 3
    })
    .await;
    assert_eq!(offline_batch_requests(&recorder), vec![200, 200, 200]);
    assert_eq!(
        client.offline_batch.outstanding(),
        200,
        "only the third request is still owed"
    );
}

/// Greptile's review of whatsapp-rust#1814: a request released after a long
/// block starts a fresh inactivity window.
///
/// Without it, a release landing just before a watchdog tick lets the next
/// tick find an unchanged activity counter, complete the resume, and from then
/// on every continuation is suppressed — the third batch would never be
/// answered.
#[tokio::test(start_paused = true)]
async fn a_released_request_restarts_the_watchdog_window() {
    let (client, _transport) = crate::test_utils::create_iq_test_client().await;
    client.enter_drain_mode_for_tests();
    let recorder = Arc::new(crate::test_utils::SentFrameRecorder::default());
    let _subscription = client.subscribe_handler(recorder.clone());
    let _lease = client.acquire_sent_frame_forwarding();
    let chat: Jid = "120363000000000051@g.us".parse().unwrap();
    let (lane, queued) = detached_chat_lane(&client, crate::inbound_queue::CHAT_QUEUE_ITEMS);
    client.chat_lanes.insert(chat.clone(), lane).await;

    client
        .process_node(node_to_owned_ref(offline_preview(1_000)))
        .await;
    crate::test_utils::poll_until("the resume's first batch request", || {
        offline_batch_requests(&recorder).len() == 1
    })
    .await;
    for id in 0..200 {
        client.process_node(offline_message(&chat, id)).await;
    }
    crate::test_utils::poll_until("the first batch's continuation", || {
        offline_batch_requests(&recorder).len() == 2
    })
    .await;
    for id in 200..400 {
        client.process_node(offline_message(&chat, id)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(offline_batch_requests(&recorder), vec![200, 200]);

    // Two watchdog windows pass with the lane still blocked, then the lane
    // drains just before the third one fires.
    tokio::time::sleep(Duration::from_secs(179)).await;
    while let Ok(message) = queued.try_recv() {
        drop(message);
    }
    crate::test_utils::poll_until("the released third batch request", || {
        offline_batch_requests(&recorder).len() == 3
    })
    .await;
    tokio::time::sleep(Duration::from_secs(5)).await;

    assert!(
        !client.offline_sync_completed.load(Ordering::Acquire),
        "a tick right after the release must not complete a resume whose batch just left"
    );
    assert_eq!(
        client.offline_batch.outstanding(),
        200,
        "and the response it is waiting for is still owed"
    );
}

/// Two concurrent flushes must not partition a width-two pool and deadlock.
#[tokio::test]
async fn quiescence_collectors_cannot_split_the_drain_pool() {
    let client = crate::test_utils::create_test_client().await;
    *client.message_processing_semaphore.lock().unwrap() = MessagePermitSemaphore::drain(2);
    let first_stanza = client.acquire_message_processing_permit().await;
    let second_stanza = client.acquire_message_processing_permit().await;
    let mut first = std::pin::pin!(client.acquire_message_quiescence());
    let mut second = std::pin::pin!(client.acquire_message_quiescence());
    assert!(futures::poll!(first.as_mut()).is_pending());
    assert!(futures::poll!(second.as_mut()).is_pending());
    drop(first_stanza);
    assert!(futures::poll!(first.as_mut()).is_pending());
    assert!(futures::poll!(second.as_mut()).is_pending());
    drop(second_stanza);
    let first_guards = match futures::poll!(first.as_mut()) {
        std::task::Poll::Ready(guards) => guards,
        _ => panic!("first collector must own the complete pool"),
    };
    assert_eq!(first_guards.len(), 2);
    assert!(futures::poll!(second.as_mut()).is_pending());
    drop(first_guards);
    let second_guards = match futures::poll!(second.as_mut()) {
        std::task::Poll::Ready(guards) => guards,
        _ => panic!("second collector must progress after the first releases"),
    };
    assert_eq!(second_guards.len(), 2);
}

/// Cancelling a partial collector releases both its permit and coordination.
#[tokio::test]
async fn cancelled_quiescence_releases_partial_hold() {
    let client = crate::test_utils::create_test_client().await;
    *client.message_processing_semaphore.lock().unwrap() = MessagePermitSemaphore::drain(2);
    let stanza = client.acquire_message_processing_permit().await;
    let mut collector = Box::pin(client.acquire_message_quiescence());
    assert!(futures::poll!(collector.as_mut()).is_pending());
    drop(collector);
    drop(stanza);
    let guards = client.acquire_message_quiescence().await;
    assert_eq!(guards.len(), 2);
}

#[tokio::test]
async fn quiescence_retries_after_pool_replacement_during_collection() {
    let client = crate::test_utils::create_test_client().await;
    *client.message_processing_semaphore.lock().unwrap() = MessagePermitSemaphore::drain(2);
    let (_, old_pool) = client.read_message_semaphore();
    let stanza = client.acquire_message_processing_permit().await;
    let mut collector = Box::pin(client.acquire_message_quiescence());
    assert!(futures::poll!(collector.as_mut()).is_pending());
    client.swap_to_drain_semaphore();
    drop(stanza);
    let guards = collector.await;
    let (_, new_pool) = client.read_message_semaphore();
    assert_eq!(guards.len(), new_pool.quiesce_permits);
    let old_first = old_pool.semaphore.try_acquire_arc().unwrap();
    let old_second = old_pool.semaphore.try_acquire_arc().unwrap();
    assert!(old_pool.semaphore.try_acquire_arc().is_none());
    assert!(new_pool.semaphore.try_acquire_arc().is_none());
    drop((old_first, old_second));
}

/// A stale suspended stanza must not execute maintenance against a new drain.
#[tokio::test]
async fn stale_stanza_suspension_skips_work_on_the_replacement_pool() {
    let client = crate::test_utils::create_test_client().await;
    *client.message_processing_semaphore.lock().unwrap() = MessagePermitSemaphore::drain(2);
    let mut slot = Some(client.acquire_message_processing_permit().await);
    let other_stanza = client.acquire_message_processing_permit().await;
    let generation = client.connection_generation.load(Ordering::Acquire);
    let ran = AtomicBool::new(false);
    let mut suspended =
        Box::pin(
            client.with_stanza_permit_suspended(&mut slot, generation, || {
                ran.store(true, Ordering::Release);
                std::future::ready(true)
            }),
        );
    assert!(futures::poll!(suspended.as_mut()).is_pending());
    client.connection_generation.fetch_add(1, Ordering::AcqRel);
    client.swap_to_drain_semaphore();
    drop(other_stanza);
    let (suspension, _) = suspended.await;
    assert_eq!(suspension, PermitSuspension::Reconnected);
    assert!(!ran.load(Ordering::Acquire));
    assert!(slot.is_none());
}
