use super::{NotificationHandler, StanzaHandler};
use crate::GroupNotificationDurabilityHook;
use crate::test_utils::{
    TestEventCollector, create_iq_test_client, create_iq_test_client_with_backend,
    node_to_owned_ref,
};
use crate::types::events::Event;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use wacore_binary::{Jid, OwnedNodeRef, builder::NodeBuilder};

const GROUP: &str = "120363000000000000@g.us";

struct FirstCaptureBarrier {
    entered: Notify,
    release: Notify,
}

#[async_trait::async_trait]
impl GroupNotificationDurabilityHook for FirstCaptureBarrier {
    async fn on_notification(
        &self,
        node: Arc<OwnedNodeRef>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if node.get().attrs().optional_string("id").as_deref() == Some("first") {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(())
    }
}

fn participant_notification(id: &str, action: &'static str) -> OwnedNodeRef {
    participant_notification_for(GROUP, id, action)
}

fn participant_notification_for(group: &str, id: &str, action: &'static str) -> OwnedNodeRef {
    Arc::try_unwrap(node_to_owned_ref(
        &NodeBuilder::new("notification")
            .attr("type", "w:gp2")
            .attr("from", group)
            .attr("id", id)
            .attr("offline", "1")
            .children([NodeBuilder::new(action)
                .children([NodeBuilder::new("participant")
                    .attr("jid", "12025550102@s.whatsapp.net")
                    .build()])
                .build()])
            .build(),
    ))
    .unwrap()
}

/// One `<participant>`: roster JID, optional `phone_number`, optional `lid`.
type ParticipantSpec = (&'static str, Option<&'static str>, Option<&'static str>);

fn participant_action_notification(
    group: &str,
    id: &str,
    action: &'static str,
    participants: &[ParticipantSpec],
    addressing_mode: Option<&str>,
) -> OwnedNodeRef {
    let mut builder = NodeBuilder::new("notification")
        .attr("type", "w:gp2")
        .attr("from", group)
        .attr("id", id)
        .attr("t", "1773519041");
    if let Some(mode) = addressing_mode {
        builder = builder.attr("addressing_mode", mode);
    }
    Arc::try_unwrap(node_to_owned_ref(
        &builder
            .children([NodeBuilder::new(action)
                .children(participants.iter().map(|(jid, pn, lid)| {
                    let mut participant = NodeBuilder::new("participant").attr("jid", *jid);
                    if let Some(pn) = pn {
                        participant = participant.attr("phone_number", *pn);
                    }
                    if let Some(lid) = lid {
                        participant = participant.attr("lid", *lid);
                    }
                    participant.build()
                }))
                .build()])
            .build(),
    ))
    .unwrap()
}

const PN_PARTICIPANT: ParticipantSpec = ("12025550102@s.whatsapp.net", None, None);
const LID_PARTICIPANT: ParticipantSpec = ("987654321098765@lid", None, None);
const LID_WITH_PN: ParticipantSpec = (
    "987654321098765@lid",
    Some("12025550102@s.whatsapp.net"),
    None,
);

async fn wait_for_wire_frames(
    transport: &crate::transport::mock::CapturingMockTransport,
    expected: usize,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while transport.sent().len() < expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("wire frames must arrive");
}

fn wire_ack_ids(transport: &crate::transport::mock::CapturingMockTransport) -> Vec<String> {
    let plaintexts = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
    plaintexts
        .iter()
        .map(|plaintext| {
            let unpacked = wacore_binary::util::unpack(plaintext).unwrap();
            let node = OwnedNodeRef::new(unpacked.into_owned()).unwrap();
            assert_eq!(
                node.tag(),
                "ack",
                "only ACK frames may leave the notification handler"
            );
            node.get()
                .attrs()
                .optional_string("id")
                .expect("ack id")
                .into_owned()
        })
        .collect()
}

async fn seeded_client() -> (
    Arc<crate::Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Arc<TestEventCollector>,
) {
    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    (client, transport, collector)
}

async fn seed_roster_snapshot(
    client: &crate::Client,
    group: &Jid,
    mode: wacore::types::message::AddressingMode,
    warm_l1: bool,
) -> Jid {
    use wacore::client::context::GroupRoutingInfo;

    let seed: Jid = match mode {
        wacore::types::message::AddressingMode::Pn => "12025550101@s.whatsapp.net",
        wacore::types::message::AddressingMode::Lid => "987654321098760@lid",
    }
    .parse()
    .unwrap();
    let info = Arc::new(GroupRoutingInfo::new(vec![seed.clone()], mode));
    client
        .persistence_manager
        .backend()
        .put_group_metadata(
            &group.to_string(),
            &serde_json::to_vec(info.as_ref()).unwrap(),
        )
        .await
        .unwrap();
    if warm_l1 {
        client.get_group_cache().insert(group.clone(), info).await;
    }
    seed
}

async fn seed_two_member_snapshot(
    client: &crate::Client,
    group: &Jid,
    mode: wacore::types::message::AddressingMode,
) -> Jid {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (seed, departed): (Jid, Jid) = match mode {
        AddressingMode::Pn => (
            "12025550101@s.whatsapp.net".parse().unwrap(),
            PN_PARTICIPANT.0.parse().unwrap(),
        ),
        AddressingMode::Lid => (
            "987654321098760@lid".parse().unwrap(),
            LID_PARTICIPANT.0.parse().unwrap(),
        ),
    };
    let mut info = GroupRoutingInfo::new(vec![seed, departed.clone()], mode);
    if mode == AddressingMode::Lid {
        info.set_lid_to_pn_map(std::collections::HashMap::from([(
            departed.user.clone(),
            PN_PARTICIPANT.0.parse().unwrap(),
        )]));
    }
    let info = Arc::new(info);
    client
        .persistence_manager
        .backend()
        .put_group_metadata(
            &group.to_string(),
            &serde_json::to_vec(info.as_ref()).unwrap(),
        )
        .await
        .unwrap();
    client.get_group_cache().insert(group.clone(), info).await;
    departed
}

async fn assert_snapshot_absent(client: &crate::Client, group: &Jid) {
    assert!(client.get_group_cache().get(group).await.is_none());
    let persisted = client
        .persistence_manager
        .backend()
        .get_group_metadata(&group.to_string())
        .await
        .unwrap();
    assert!(persisted.is_none(), "snapshot blob must be gone");
}

async fn assert_sender_key_retired(client: &crate::Client) {
    let devices = client
        .persistence_manager
        .get_sender_key_devices(GROUP)
        .await
        .unwrap();
    assert!(
        devices.iter().all(|(_, warm)| !warm),
        "removal must retire the sender key even when the snapshot is skipped: {devices:?}"
    );
}

async fn assert_events_and_acks(
    collector: &TestEventCollector,
    transport: &crate::transport::mock::CapturingMockTransport,
    ack_id: &str,
    deliveries: usize,
) {
    assert_eq!(group_events(collector), deliveries);
    wait_for_wire_frames(transport, deliveries).await;
    assert_eq!(wire_ack_ids(transport), vec![ack_id; deliveries]);
}

#[tokio::test]
async fn queued_group_capture_keeps_remove_then_add_in_arrival_order() {
    use std::sync::atomic::Ordering;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, _) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    client
        .offline_sync_metrics
        .active
        .store(true, Ordering::Release);
    client
        .offline_sync_metrics
        .total_messages
        .store(3, Ordering::Release);
    let group: Jid = GROUP.parse().unwrap();
    let participant: Jid = "12025550102@s.whatsapp.net".parse().unwrap();
    client
        .get_group_cache()
        .insert(
            group.clone(),
            Arc::new(GroupRoutingInfo::new(
                vec![participant.clone()],
                AddressingMode::Pn,
            )),
        )
        .await;
    let hook = Arc::new(FirstCaptureBarrier {
        entered: Notify::new(),
        release: Notify::new(),
    });
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    assert!(client.processes_inline(participant_notification("first", "remove").get()));
    let first = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_decrypted_node(participant_notification("first", "remove"))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), hook.entered.notified())
        .await
        .unwrap();
    client
        .process_decrypted_node(participant_notification_for(
            "120363000000000099@g.us",
            "other-group",
            "add",
        ))
        .await;
    crate::test_utils::poll_until("unrelated group makes progress during capture", || {
        group_events(&collector) == 1
    })
    .await;
    client
        .process_decrypted_node(participant_notification("second", "add"))
        .await;
    assert_eq!(
        client
            .offline_sync_metrics
            .processed_messages
            .load(Ordering::Acquire),
        3,
        "arrival accounting must not wait behind durable capture"
    );
    hook.release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), first)
        .await
        .unwrap()
        .unwrap();
    crate::test_utils::poll_until("all group effects", || group_events(&collector) == 3).await;
    let ids: Vec<_> = collector
        .events()
        .iter()
        .filter_map(|event| match &**event {
            Event::GroupUpdate(update) if update.group_jid == group => {
                update.notification_id.clone()
            }
            _ => None,
        })
        .collect();
    assert_eq!(ids, ["first", "second"]);
    let info = client.get_group_cache().get(&group).await.unwrap();
    assert_eq!(info.participants, [participant]);
    assert_eq!(
        client
            .offline_sync_metrics
            .processed_messages
            .load(Ordering::Acquire),
        3,
        "the worker must not account for an arrival twice"
    );
}

#[tokio::test]
async fn retirement_while_waiting_for_group_metadata_preserves_current_state() {
    use std::sync::atomic::Ordering;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    for shutdown_only in [false, true] {
        let (client, transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let group: Jid = GROUP.parse().unwrap();
        let participant: Jid = "12025550102@s.whatsapp.net".parse().unwrap();
        let snapshot = Arc::new(GroupRoutingInfo::new(
            vec![participant.clone()],
            AddressingMode::Pn,
        ));
        client
            .get_group_cache()
            .insert(group.clone(), snapshot.clone())
            .await;
        client
            .set_sender_key_status_for_devices(GROUP, &[participant], true, false)
            .await
            .unwrap();
        let metadata = client.lock_group_metadata(&group).await;
        let lock = client.group_distribution_locks.get(&group).await.unwrap();
        let baseline = Arc::strong_count(&lock);
        let hook = Arc::new(RecordingHook::new(false));
        hook.release.notify_one();
        assert!(client.group_notification_durability_hook.set(hook).is_ok());
        let task = tokio::spawn({
            let client = client.clone();
            async move { client.process_node(multi_action_node()).await }
        });
        crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
        if shutdown_only {
            client.notify_connection_shutdown();
        } else {
            client.advance_generation_for_test(1, Ordering::AcqRel);
        }
        drop(metadata);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        let current = client
            .get_group_cache()
            .get(&group)
            .await
            .expect("retired handler must not invalidate current routing");
        assert!(Arc::ptr_eq(&current, &snapshot));
        assert!(
            !client
                .persistence_manager
                .get_sender_key_devices(GROUP)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(group_events(&collector), 0);
        assert!(transport.sent().is_empty());
    }
}

#[tokio::test]
async fn retirement_from_group_event_stops_remaining_actions_and_ack() {
    struct Retire(Arc<crate::Client>);
    impl wacore::types::events::EventHandler for Retire {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::GroupUpdate(_)) {
                self.0
                    .advance_generation_for_test(1, std::sync::atomic::Ordering::AcqRel);
            }
        }
    }
    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    let _collector = client.subscribe_handler(collector.clone());
    let _retire = client.subscribe_handler(Arc::new(Retire(client.clone())));
    let hook = Arc::new(RecordingHook::new(false));
    hook.release.notify_one();
    assert!(client.group_notification_durability_hook.set(hook).is_ok());
    client.process_node(multi_action_node()).await;
    assert_eq!(group_events(&collector), 1);
    assert!(
        !collector
            .events()
            .iter()
            .any(|event| matches!(&**event, Event::Notification(_)))
    );
    assert!(transport.sent().is_empty());
}

struct RecordingHook {
    nodes: Mutex<Vec<Arc<OwnedNodeRef>>>,
    entered: Notify,
    release: Notify,
    fail: bool,
}

impl RecordingHook {
    /// Hold capture at an explicit barrier, then choose commit success or
    /// failure without depending on socket timing or a real storage backend.
    fn new(fail: bool) -> Self {
        Self {
            nodes: Mutex::new(Vec::new()),
            entered: Notify::new(),
            release: Notify::new(),
            fail,
        }
    }
}

#[async_trait::async_trait]
impl GroupNotificationDurabilityHook for RecordingHook {
    async fn on_notification(
        &self,
        node: Arc<OwnedNodeRef>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.nodes.lock().unwrap().push(node);
        self.entered.notify_one();
        self.release.notified().await;
        if self.fail {
            return Err("durable commit rejected".into());
        }
        Ok(())
    }
}

/// One wire envelope with a sender-key invalidation and a visible rename:
/// capture must retain both before either independent effect becomes visible.
fn multi_action_node() -> Arc<OwnedNodeRef> {
    node_to_owned_ref(
        &NodeBuilder::new("notification")
            .attr("type", "w:gp2")
            .attr("from", GROUP)
            .attr("id", "group-durability-1")
            .attr("t", "1773519041")
            .children([
                NodeBuilder::new("modify")
                    .children([NodeBuilder::new("participant")
                        .attr("jid", "12025550102@s.whatsapp.net")
                        .build()])
                    .build(),
                NodeBuilder::new("subject")
                    .attr("subject", "renamed")
                    .build(),
            ])
            .build(),
    )
}

fn group_events(collector: &TestEventCollector) -> usize {
    collector
        .events()
        .iter()
        .filter(|event| matches!(&***event, Event::GroupUpdate(_)))
        .count()
}

#[tokio::test]
async fn failed_group_commit_withholds_wire_ack_and_preserves_sender_key_state() {
    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let participant: Jid = "12025550102@s.whatsapp.net".parse().unwrap();
    client
        .set_sender_key_status_for_devices(GROUP, &[participant], true, false)
        .await
        .unwrap();
    let before = client
        .persistence_manager
        .get_sender_key_devices(GROUP)
        .await
        .unwrap();
    assert!(!before.is_empty());
    let hook = Arc::new(RecordingHook::new(true));
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let node = multi_action_node();
    let processing = tokio::spawn({
        let client = client.clone();
        async move { client.process_node(node).await }
    });
    tokio::time::timeout(Duration::from_secs(5), hook.entered.notified())
        .await
        .unwrap();
    assert_eq!(group_events(&collector), 0);
    assert!(
        transport.sent().is_empty(),
        "no ACK while commit is pending"
    );
    hook.release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), processing)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(group_events(&collector), 0);
    assert!(
        transport.sent().is_empty(),
        "failed commit must not queue ACK or NACK"
    );
    let after = client
        .persistence_manager
        .get_sender_key_devices(GROUP)
        .await
        .unwrap();
    assert_eq!(
        before.len(),
        after.len(),
        "modify must not clear sender-key tracking"
    );
    assert_eq!(hook.nodes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn successful_multi_action_commit_is_once_before_events_and_wire_ack() {
    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let hook = Arc::new(RecordingHook::new(false));
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let node = multi_action_node();
    let original = node.clone();
    let processing = tokio::spawn({
        let client = client.clone();
        async move { client.process_node(node).await }
    });
    tokio::time::timeout(Duration::from_secs(5), hook.entered.notified())
        .await
        .unwrap();
    assert_eq!(group_events(&collector), 0);
    assert!(transport.sent().is_empty());
    {
        let recorded = hook.nodes.lock().unwrap();
        assert_eq!(
            recorded.len(),
            1,
            "one hook for the full multi-action envelope"
        );
        assert!(Arc::ptr_eq(&recorded[0], &original));
        assert_eq!(recorded[0].backing_bytes(), original.backing_bytes());
    }
    hook.release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), processing)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(group_events(&collector), 2);
    tokio::time::timeout(Duration::from_secs(5), async {
        while transport.sent().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let plaintexts = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
    let unpacked = wacore_binary::util::unpack(&plaintexts[0]).unwrap();
    let ack = OwnedNodeRef::new(unpacked.into_owned()).unwrap();
    assert_eq!(ack.tag(), "ack");
    assert_eq!(
        ack.get().attrs().optional_string("id").as_deref(),
        Some("group-durability-1")
    );
    assert_eq!(hook.nodes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn default_group_processing_dispatches_all_actions_and_keeps_ack_eligible() {
    let (client, _) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let mut cancelled = false;
    assert!(
        NotificationHandler
            .handle(client, multi_action_node(), &mut cancelled)
            .await
    );
    assert!(!cancelled);
    assert_eq!(group_events(&collector), 2);
}

#[tokio::test]
async fn idless_group_notification_reaches_hook_without_synthetic_identity() {
    let (client, _) = create_iq_test_client().await;
    let hook = Arc::new(RecordingHook::new(false));
    hook.release.notify_one();
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let node = node_to_owned_ref(
        &NodeBuilder::new("notification")
            .attr("type", "w:gp2")
            .attr("from", GROUP)
            .children([NodeBuilder::new("subject").attr("subject", "same").build()])
            .build(),
    );
    let mut cancelled = false;
    assert!(
        NotificationHandler
            .handle(client, node.clone(), &mut cancelled)
            .await
    );
    assert!(!cancelled);
    let captured = hook.nodes.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert!(captured[0].get().attrs().optional_string("id").is_none());
    assert!(captured[0].get().attrs().optional_string("t").is_none());
    assert_eq!(captured[0].backing_bytes(), node.backing_bytes());
}

#[tokio::test]
async fn non_group_notification_does_not_invoke_group_hook() {
    let (client, _) = create_iq_test_client().await;
    let hook = Arc::new(RecordingHook::new(true));
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let node = node_to_owned_ref(
        &NodeBuilder::new("notification")
            .attr("type", "mediaretry")
            .attr("id", "other")
            .build(),
    );
    let mut cancelled = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        assert!(
            NotificationHandler
                .handle(client, node, &mut cancelled)
                .await
        );
    })
    .await
    .unwrap();
    assert!(!cancelled);
    assert!(hook.nodes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn groups_dirty_failure_is_claimed_and_cancels_ack_before_raw_dispatch() {
    let (client, _) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let hook = Arc::new(RecordingHook::new(true));
    hook.release.notify_one();
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let node = node_to_owned_ref(
        &NodeBuilder::new("notification")
            .attr("type", "w:gp2")
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("groups_dirty").build()])
            .build(),
    );
    let mut cancelled = false;
    assert!(
        NotificationHandler
            .handle(client, node, &mut cancelled)
            .await
    );
    assert!(cancelled);
    assert!(collector.events().is_empty());
    assert_eq!(hook.nodes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn builder_group_hook_is_independent_and_last_registration_preserves_arc() {
    let hook: Arc<dyn GroupNotificationDurabilityHook> = Arc::new(RecordingHook::new(false));
    let bot = crate::bot::Bot::builder()
        .with_backend_arc(crate::test_utils::create_test_backend().await)
        .with_runtime(crate::TokioRuntime)
        .with_group_notification_durability_hook(RecordingHook::new(true))
        .with_group_notification_durability_hook_arc(hook.clone())
        .build()
        .await
        .unwrap();
    let client = bot.client();
    assert!(client.inbound_durability_hook.get().is_none());
    assert!(client.history_sync_capture_hook.get().is_none());
    assert!(Arc::ptr_eq(
        client.group_notification_durability_hook.get().unwrap(),
        &hook
    ));
}

#[tokio::test]
async fn canceled_pending_capture_has_no_group_effects_or_wire_ack() {
    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let hook = Arc::new(RecordingHook::new(false));
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let task = tokio::spawn({
        let client = client.clone();
        async move { client.process_node(multi_action_node()).await }
    });
    tokio::time::timeout(Duration::from_secs(5), hook.entered.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(group_events(&collector), 0);
    assert!(transport.sent().is_empty());
}

/// Exercise the claim path through the real dispatcher and encrypted wire
/// transport so an early or missing ACK cannot hide behind a handler mock.
async fn claimed_notification_waits_for_capture(fail: bool) {
    use crate::client::interceptor::Interception;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let hook = Arc::new(RecordingHook::new(fail));
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let _interceptor = client.add_stanza_interceptor(Arc::new({
        let calls = calls.clone();
        move |_node: &OwnedNodeRef| {
            calls.fetch_add(1, Ordering::SeqCst);
            Interception::Handled
        }
    }));
    let task = tokio::spawn({
        let client = client.clone();
        async move { client.process_node(multi_action_node()).await }
    });
    tokio::time::timeout(Duration::from_secs(5), hook.entered.notified())
        .await
        .unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "interceptors wait for durable capture"
    );
    assert!(transport.sent().is_empty());
    hook.release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hook.nodes.lock().unwrap().len(), 1);
    assert_eq!(
        group_events(&collector),
        0,
        "a claim skips built-in effects"
    );
    if fail {
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(
            transport.sent().is_empty(),
            "a failed capture cannot be ACKed by a claim"
        );
    } else {
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        tokio::time::timeout(Duration::from_secs(5), async {
            while transport.sent().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let plaintexts = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
        assert_eq!(plaintexts.len(), 1);
        let unpacked = wacore_binary::util::unpack(&plaintexts[0]).unwrap();
        let ack = OwnedNodeRef::new(unpacked.into_owned()).unwrap();
        assert_eq!(ack.tag(), "ack");
        assert_eq!(
            ack.get().attrs().optional_string("id").as_deref(),
            Some("group-durability-1")
        );
    }
}

#[tokio::test]
async fn interceptor_claim_cannot_bypass_failed_group_capture() {
    claimed_notification_waits_for_capture(true).await;
}

#[tokio::test]
async fn interceptor_claim_ack_follows_successful_group_capture() {
    claimed_notification_waits_for_capture(false).await;
}

#[tokio::test]
async fn passing_interceptor_does_not_capture_the_same_group_envelope_twice() {
    use crate::client::interceptor::Interception;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (client, _) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let hook = Arc::new(RecordingHook::new(false));
    hook.release.notify_one();
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let _interceptor = client.add_stanza_interceptor(Arc::new({
        let calls = calls.clone();
        move |_node: &OwnedNodeRef| {
            calls.fetch_add(1, Ordering::SeqCst);
            Interception::Pass
        }
    }));
    tokio::time::timeout(
        Duration::from_secs(5),
        client.process_node(multi_action_node()),
    )
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(hook.nodes.lock().unwrap().len(), 1);
    assert_eq!(group_events(&collector), 2);
}

#[tokio::test]
async fn retirement_during_group_capture_withholds_stale_effects_interceptors_and_ack() {
    use crate::client::interceptor::Interception;
    use std::sync::atomic::{AtomicUsize, Ordering};

    for (claim, shutdown_only) in [(false, false), (true, false), (false, true), (true, true)] {
        let (client, transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let participant: Jid = "12025550102@s.whatsapp.net".parse().unwrap();
        client
            .set_sender_key_status_for_devices(GROUP, &[participant], true, false)
            .await
            .unwrap();
        let before = client
            .persistence_manager
            .get_sender_key_devices(GROUP)
            .await
            .unwrap();
        assert!(!before.is_empty());
        let hook = Arc::new(RecordingHook::new(false));
        assert!(
            client
                .group_notification_durability_hook
                .set(hook.clone())
                .is_ok()
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let _interceptor = client.add_stanza_interceptor(Arc::new({
            let calls = calls.clone();
            move |_node: &OwnedNodeRef| {
                calls.fetch_add(1, Ordering::SeqCst);
                if claim {
                    Interception::Handled
                } else {
                    Interception::Pass
                }
            }
        }));
        let task = tokio::spawn({
            let client = client.clone();
            async move { client.process_node(multi_action_node()).await }
        });
        tokio::time::timeout(Duration::from_secs(5), hook.entered.notified())
            .await
            .unwrap();
        if shutdown_only {
            let generation = client.connection_generation.load(Ordering::Acquire);
            client.notify_connection_shutdown();
            assert_eq!(
                client.connection_generation.load(Ordering::Acquire),
                generation
            );
        } else {
            client.advance_generation_for_test(1, Ordering::AcqRel);
        }
        hook.release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            hook.nodes.lock().unwrap().len(),
            1,
            "the original envelope reached capture once"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(group_events(&collector), 0);
        assert!(transport.sent().is_empty());
        let after = client
            .persistence_manager
            .get_sender_key_devices(GROUP)
            .await
            .unwrap();
        assert_eq!(
            before.len(),
            after.len(),
            "old modify cannot clear current sender-key state"
        );
    }
}

#[tokio::test]
async fn interceptor_retiring_connection_after_capture_does_not_ack_old_notification() {
    use crate::client::interceptor::Interception;
    use std::sync::atomic::Ordering;

    let (client, transport) = create_iq_test_client().await;
    let hook = Arc::new(RecordingHook::new(false));
    hook.release.notify_one();
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let _interceptor = client.add_stanza_interceptor(Arc::new({
        let generation = client.connection_generation.clone();
        move |_node: &OwnedNodeRef| {
            generation.fetch_add(1, Ordering::AcqRel);
            Interception::Handled
        }
    }));
    tokio::time::timeout(
        Duration::from_secs(5),
        client.process_node(multi_action_node()),
    )
    .await
    .unwrap();
    assert_eq!(hook.nodes.lock().unwrap().len(), 1);
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn retired_queued_notification_keeps_enqueue_time_shutdown_after_reset() {
    use std::sync::atomic::Ordering;
    let (client, transport) = create_iq_test_client().await;
    let hook = Arc::new(RecordingHook::new(false));
    hook.release.notify_one();
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let generation = client.connection_generation.load(Ordering::Acquire);
    let shutdown = client.connection_shutdown_signal();
    client.notify_connection_shutdown();
    client.reset_connection_shutdown();
    assert_eq!(
        client.connection_generation.load(Ordering::Acquire),
        generation
    );
    client
        .process_queued_group_notification(multi_action_node(), generation, shutdown, None)
        .await;
    assert!(hook.nodes.lock().unwrap().is_empty());
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn metadata_commit_finishes_cache_publication_after_retirement() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::libsignal::protocol::{
        KeyPair, SENDERKEY_MESSAGE_CURRENT_VERSION, SenderKeyRecord,
    };
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    use wacore::types::jid::JidExt;
    use wacore::types::message::AddressingMode;
    for (shutdown_only, fail_response) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "after:put_group_metadata";
        probe.fail_after_method = fail_response.then_some("put_group_metadata");
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let group: Jid = GROUP.parse().unwrap();
        let participant: Jid = "12025550102@s.whatsapp.net".parse().unwrap();
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![participant.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;
        let own_lid: Jid = "888000888000888:3@lid".parse().unwrap();
        let own_pn: Jid = "12025550101:3@s.whatsapp.net".parse().unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                own_pn.clone(),
            )))
            .await;
        client
            .set_sender_key_status_for_devices(GROUP, &[participant], true, false)
            .await
            .unwrap();
        let mut names = Vec::new();
        for own in [own_lid, own_pn] {
            let name = SenderKeyName::from_parts(GROUP, own.to_protocol_address().as_str());
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            let key_pair = KeyPair::generate(&mut rng);
            let mut record = SenderKeyRecord::new_empty();
            record
                .add_sender_key_state(
                    SENDERKEY_MESSAGE_CURRENT_VERSION,
                    7,
                    0,
                    &[9; 32],
                    key_pair.public_key,
                    Some(key_pair.private_key),
                )
                .unwrap();
            raw.put_sender_key(name.cache_key(), &record.serialize().unwrap())
                .await
                .unwrap();
            client.signal_cache.put_sender_key(&name, record).await;
            names.push(name);
        }
        let hook = Arc::new(RecordingHook::new(false));
        hook.release.notify_one();
        assert!(client.group_notification_durability_hook.set(hook).is_ok());
        let task = tokio::spawn({
            let client = client.clone();
            async move {
                client
                    .process_node(Arc::new(participant_notification(
                        "remove-commit",
                        "remove",
                    )))
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let stored: GroupRoutingInfo =
            serde_json::from_slice(&raw.get_group_metadata(GROUP).await.unwrap().unwrap()).unwrap();
        assert!(
            stored.participants.is_empty(),
            "storage committed before retirement"
        );
        if shutdown_only {
            client.notify_connection_shutdown();
        } else {
            client.advance_generation_for_test(1, std::sync::atomic::Ordering::AcqRel);
        }
        release_tx.send(()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert!(
            client
                .get_group_cache()
                .get(&group)
                .await
                .unwrap()
                .participants
                .is_empty(),
            "routing must agree with the completed storage removal"
        );
        for name in names {
            assert!(
                raw.get_sender_key(name.cache_key())
                    .await
                    .unwrap()
                    .is_none(),
                "retired removal must durably delete both own identities"
            );
            assert!(
                client
                    .signal_cache
                    .get_sender_key(&name, &*raw)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        assert!(
            raw.get_sender_key_devices(GROUP)
                .await
                .unwrap()
                .iter()
                .all(|(_, warm)| !warm)
        );
        assert_eq!(group_events(&collector), 0);
        assert!(transport.sent().is_empty());
    }
}

#[tokio::test]
async fn redelivery_recaptures_original_bytes_and_repeats_non_durable_events() {
    let (client, _) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let hook = Arc::new(RecordingHook::new(false));
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let node = multi_action_node();
    for _ in 0..2 {
        hook.release.notify_one();
        client.process_node(node.clone()).await;
    }
    let records = hook.nodes.lock().unwrap();
    assert_eq!(records.len(), 2, "host idempotence must handle redelivery");
    assert_eq!(records[0].backing_bytes(), records[1].backing_bytes());
    assert_eq!(
        group_events(&collector),
        4,
        "typed events are not an exactly-once outbox"
    );
}

#[tokio::test]
async fn captured_generation_is_preserved_when_success_retires_it_without_shutdown() {
    use std::sync::atomic::Ordering;
    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let hook = Arc::new(RecordingHook::new(false));
    hook.release.notify_one();
    assert!(client.group_notification_durability_hook.set(hook).is_ok());
    let shutdown = client.connection_shutdown_signal();
    let node = multi_action_node();
    let captured = NotificationHandler::capture_group(
        &client,
        &node,
        &shutdown,
        client.connection_generation.load(Ordering::Acquire),
    )
    .await
    .unwrap();
    assert!(captured.is_some());
    client.advance_generation_for_test(1, Ordering::AcqRel);
    assert!(
        !shutdown.is_fired(),
        "success can advance generation on the same socket"
    );
    NotificationHandler::handle_scoped(&client, node, &shutdown, captured.unwrap()).await;
    assert_eq!(
        group_events(&collector),
        0,
        "effects must use the capture generation"
    );
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn admitted_key_retirement_does_not_wait_for_the_offline_message_permit() {
    use wacore::libsignal::protocol::SenderKeyRecord;
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    use wacore::types::jid::JidExt;
    let (client, _) = create_iq_test_client().await;
    let own: Jid = "888000888000888:3@lid".parse().unwrap();
    client
        .persistence_manager
        .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
            own.clone(),
        )))
        .await;
    let group: Jid = GROUP.parse().unwrap();
    let name = SenderKeyName::from_parts(GROUP, own.to_protocol_address().as_str());
    let record = SenderKeyRecord::new_empty();
    let backend = client.persistence_manager.backend();
    backend
        .put_sender_key(name.cache_key(), &record.serialize().unwrap())
        .await
        .unwrap();
    client.signal_cache.put_sender_key(&name, record).await;
    client.enter_drain_mode_for_tests();
    let permit = client.acquire_message_processing_permit().await;
    let metadata = client.lock_group_metadata(&group).await;
    tokio::time::timeout(
        Duration::from_secs(2),
        metadata.force_rotate_own_sender_key(),
    )
    .await
    .expect("own-key retirement must not wait for a message holder that can need this group lock")
    .expect("own-key retirement must commit");
    assert!(
        backend
            .get_sender_key(name.cache_key())
            .await
            .unwrap()
            .is_none()
    );
    drop(metadata);
    drop(permit);
}

#[tokio::test]
async fn sender_key_storage_error_withholds_group_events_and_ack() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use wacore::libsignal::protocol::SenderKeyRecord;
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    use wacore::types::jid::JidExt;
    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    probe.fail_after_method = Some("delete_sender_key");
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let lid: Jid = "888000888000888:3@lid".parse().unwrap();
    let pn: Jid = "12025550101:3@s.whatsapp.net".parse().unwrap();
    client
        .persistence_manager
        .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
            lid.clone(),
        )))
        .await;
    client
        .persistence_manager
        .process_command(crate::store::commands::DeviceCommand::SetId(Some(
            pn.clone(),
        )))
        .await;
    let mut names = Vec::new();
    for own in [lid, pn] {
        let name = SenderKeyName::from_parts(GROUP, own.to_protocol_address().as_str());
        let record = SenderKeyRecord::new_empty();
        raw.put_sender_key(name.cache_key(), &record.serialize().unwrap())
            .await
            .unwrap();
        client.signal_cache.put_sender_key(&name, record).await;
        names.push(name);
    }
    let hook = Arc::new(RecordingHook::new(false));
    hook.release.notify_one();
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    client.process_node(multi_action_node()).await;
    assert_eq!(
        hook.nodes.lock().unwrap().len(),
        1,
        "raw capture succeeded before key storage failed"
    );
    for name in names {
        assert!(
            raw.get_sender_key(name.cache_key())
                .await
                .unwrap()
                .is_none(),
            "both deletes must be attempted despite one error"
        );
    }
    assert_eq!(group_events(&collector), 0);
    assert!(
        transport.sent().is_empty(),
        "an indeterminate key retirement must not be ACKed"
    );
}

#[tokio::test]
async fn capture_rejects_enqueue_generation_retired_before_shutdown_fires() {
    use std::sync::atomic::Ordering;
    let (client, transport) = create_iq_test_client().await;
    let hook = Arc::new(RecordingHook::new(false));
    hook.release.notify_one();
    assert!(
        client
            .group_notification_durability_hook
            .set(hook.clone())
            .is_ok()
    );
    let generation = client.connection_generation.load(Ordering::Acquire);
    let shutdown = client.connection_shutdown_signal();
    client.advance_generation_for_test(1, Ordering::AcqRel);
    assert!(
        !shutdown.is_fired(),
        "cleanup can advance generation before firing shutdown"
    );
    assert!(
        NotificationHandler::capture_group(&client, &multi_action_node(), &shutdown, generation)
            .await
            .is_err()
    );
    assert!(
        hook.nodes.lock().unwrap().is_empty(),
        "an old queued envelope must not be labeled with the new generation"
    );
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn failed_key_delete_preserves_remove_retry_admission() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::libsignal::protocol::SenderKeyRecord;
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    use wacore::types::jid::JidExt;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("delete_sender_key", failing.clone()));
    let (client, _) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let own: Jid = "888000888000888:3@lid".parse().unwrap();
    client
        .persistence_manager
        .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
            own.clone(),
        )))
        .await;
    let name = SenderKeyName::from_parts(GROUP, own.to_protocol_address().as_str());
    let record = SenderKeyRecord::new_empty();
    raw.put_sender_key(name.cache_key(), &record.serialize().unwrap())
        .await
        .unwrap();
    client.signal_cache.put_sender_key(&name, record).await;
    let participant: Jid = "12025550102:0@s.whatsapp.net".parse().unwrap();
    client
        .set_sender_key_status_for_devices(GROUP, &[participant], true, false)
        .await
        .unwrap();
    let group = GROUP.parse().unwrap();
    let guard = client.lock_group_metadata(&group).await;
    assert!(
        guard
            .rotate_sender_key_on_participant_remove(&["12025550102"])
            .await
            .is_err()
    );
    assert!(
        raw.get_sender_key(name.cache_key())
            .await
            .unwrap()
            .is_some(),
        "delete failed before commit"
    );
    assert!(
        client
            .persistence_manager
            .get_sender_key_devices(GROUP)
            .await
            .unwrap()
            .iter()
            .any(|(_, warm)| *warm),
        "failed delete must remain eligible for remove retry"
    );
    failing.store(false, Ordering::Relaxed);
    guard
        .rotate_sender_key_on_participant_remove(&["12025550102"])
        .await
        .unwrap();
    assert!(
        raw.get_sender_key(name.cache_key())
            .await
            .unwrap()
            .is_none(),
        "redelivery must retry persisted deletion despite cached tombstone"
    );
    assert!(
        client
            .persistence_manager
            .get_sender_key_devices(GROUP)
            .await
            .unwrap()
            .iter()
            .all(|(_, warm)| !warm)
    );
}

#[tokio::test]
async fn test_membership_approval_mode_does_not_invalidate_cached_group() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, transport) = create_iq_test_client().await;
    let group: Jid = GROUP.parse().unwrap();
    let participant: Jid = "12025550102@s.whatsapp.net".parse().unwrap();
    let info = Arc::new(GroupRoutingInfo::new(
        vec![participant.clone()],
        AddressingMode::Pn,
    ));

    // Save to both SQLite persistence and memory cache
    let blob = serde_json::to_vec(info.as_ref()).unwrap();
    client
        .persistence_manager
        .backend()
        .put_group_metadata(&group.to_string(), &blob)
        .await
        .unwrap();
    client
        .get_group_cache()
        .insert(group.clone(), Arc::clone(&info))
        .await;

    // Send membership_approval_mode notification (state="off")
    let notif = NodeBuilder::new("notification")
        .attr("type", "w:gp2")
        .attr("from", GROUP)
        .attr("id", "mam-off-1")
        .attr("t", "1773519041")
        .children([NodeBuilder::new("membership_approval_mode")
            .children([NodeBuilder::new("group_join").attr("state", "off").build()])
            .build()])
        .build();

    client.process_node(node_to_owned_ref(&notif)).await;

    // In-memory cache must still exist
    let cached = client.get_group_cache().get(&group).await;
    assert!(
        cached.is_some(),
        "Group cache must not be invalidated by membership_approval_mode"
    );

    // SQLite persisted metadata must still exist
    let persisted = client
        .persistence_manager
        .backend()
        .get_group_metadata(&group.to_string())
        .await
        .unwrap();
    assert!(
        persisted.is_some(),
        "Persisted group metadata must not be deleted by membership_approval_mode"
    );

    // Only transport acks should be sent, no IQ queries
    tokio::time::timeout(Duration::from_secs(5), async {
        while transport.sent().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let plaintexts = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
    assert_eq!(
        plaintexts.len(),
        1,
        "Expected exactly 1 ACK for membership notification"
    );
    let unpacked = wacore_binary::util::unpack(&plaintexts[0]).unwrap();
    let node = OwnedNodeRef::new(unpacked.into_owned()).unwrap();
    assert_eq!(node.tag(), "ack");
    assert_eq!(
        node.attrs().optional_string("id").as_deref(),
        Some("mam-off-1")
    );
}

#[tokio::test]
async fn test_group_settings_notifications_do_not_invalidate_cache() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, transport) = create_iq_test_client().await;
    let group: Jid = GROUP.parse().unwrap();
    let participant: Jid = "12025550102@s.whatsapp.net".parse().unwrap();
    let info = Arc::new(GroupRoutingInfo::new(
        vec![participant.clone()],
        AddressingMode::Pn,
    ));

    let blob = serde_json::to_vec(info.as_ref()).unwrap();
    client
        .persistence_manager
        .backend()
        .put_group_metadata(&group.to_string(), &blob)
        .await
        .unwrap();
    client
        .get_group_cache()
        .insert(group.clone(), Arc::clone(&info))
        .await;

    for action in ["locked", "unlocked", "announcement", "not_announcement"] {
        let notif = NodeBuilder::new("notification")
            .attr("type", "w:gp2")
            .attr("from", GROUP)
            .attr("id", format!("setting-{action}"))
            .attr("t", "1773519041")
            .children([NodeBuilder::new(action).build()])
            .build();
        client.process_node(node_to_owned_ref(&notif)).await;
    }

    assert!(client.get_group_cache().get(&group).await.is_some());
    assert!(
        client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_some()
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while transport.sent().len() < 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let plaintexts = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
    assert_eq!(
        plaintexts.len(),
        4,
        "Expected exactly 4 ACKs for settings notifications"
    );
    let expected_ids = [
        "setting-locked",
        "setting-unlocked",
        "setting-announcement",
        "setting-not_announcement",
    ];
    for (i, pt) in plaintexts.iter().enumerate() {
        let unpacked = wacore_binary::util::unpack(pt).unwrap();
        let node = OwnedNodeRef::new(unpacked.into_owned()).unwrap();
        assert_eq!(node.tag(), "ack");
        assert_eq!(
            node.attrs().optional_string("id").as_deref(),
            Some(expected_ids[i])
        );
    }
}

#[tokio::test]
async fn test_add_and_remove_patch_inplace_on_cold_cache() {
    check_cold_participant_patch("add").await;
}

#[tokio::test]
async fn promote_and_remove_patch_in_place_on_cold_cache() {
    check_cold_participant_patch("promote").await;
}

async fn seed_corrupt_blob(client: &crate::Client, group: &Jid) {
    client
        .persistence_manager
        .backend()
        .put_group_metadata(&group.to_string(), b"not-json")
        .await
        .unwrap();
    assert!(client.get_group_cache().get(group).await.is_none());
}

#[tokio::test]
async fn corrupt_blob_add_recovers_once_under_the_lane() {
    let (client, transport, collector) = seeded_client().await;
    let group: Jid = GROUP.parse().unwrap();
    seed_corrupt_blob(&client, &group).await;

    for delivery in 1..=2 {
        client
            .process_node(Arc::new(participant_notification("corrupt-add", "add")))
            .await;
        assert_snapshot_absent(&client, &group).await;
        assert_events_and_acks(&collector, &transport, "corrupt-add", delivery).await;
    }
}

#[tokio::test]
async fn corrupt_blob_remove_recovers_and_still_retires_sender_key() {
    let (client, transport, collector) = seeded_client().await;
    let group: Jid = GROUP.parse().unwrap();
    seed_corrupt_blob(&client, &group).await;
    let departed: Jid = PN_PARTICIPANT.0.parse().unwrap();
    client
        .set_sender_key_status_for_devices(GROUP, &[departed], true, false)
        .await
        .unwrap();

    client
        .process_node(Arc::new(participant_notification(
            "corrupt-remove",
            "remove",
        )))
        .await;

    assert_snapshot_absent(&client, &group).await;
    assert_sender_key_retired(&client).await;
    assert_events_and_acks(&collector, &transport, "corrupt-remove", 1).await;
}

#[tokio::test]
async fn transient_metadata_read_failure_withholds_ack_until_redelivery_patches() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("get_group_metadata", failing.clone()));
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    seed_roster_snapshot(&client, &group, AddressingMode::Pn, false).await;
    let blob_before = raw.get_group_metadata(&group.to_string()).await.unwrap();

    client
        .process_node(Arc::new(participant_notification("transient-add", "add")))
        .await;

    assert!(
        transport.sent().is_empty(),
        "transient read must withhold ACK"
    );
    assert_eq!(group_events(&collector), 0);
    assert_eq!(
        raw.get_group_metadata(&group.to_string()).await.unwrap(),
        blob_before,
        "a transient read failure must not delete the blob"
    );
    assert!(client.get_group_cache().get(&group).await.is_none());

    failing.store(false, Ordering::Relaxed);
    client
        .process_node(Arc::new(participant_notification("transient-add", "add")))
        .await;

    // The snapshot was disk-only, so the patch persists without warming L1.
    assert!(client.get_group_cache().get(&group).await.is_none());
    assert!(
        persisted_participants(&client, &group)
            .await
            .contains(&PN_PARTICIPANT.0.parse::<Jid>().unwrap())
    );
    assert_events_and_acks(&collector, &transport, "transient-add", 1).await;
}

#[tokio::test]
async fn addressing_evidence_decides_patch_or_invalidate() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    use AddressingMode::{Lid, Pn};
    type ModeRow = (
        &'static str,
        &'static str,
        AddressingMode,
        bool,
        &'static [ParticipantSpec],
        Option<&'static str>,
        bool,
    );
    let cases: [ModeRow; 16] = [
        (
            "lid-add>pn",
            "add",
            Pn,
            true,
            &[LID_WITH_PN],
            Some("lid"),
            false,
        ),
        (
            "lid-promote>pn",
            "promote",
            Pn,
            true,
            &[LID_PARTICIPANT],
            Some("lid"),
            false,
        ),
        (
            "pn-remove>lid",
            "remove",
            Lid,
            true,
            &[PN_PARTICIPANT],
            Some("pn"),
            false,
        ),
        (
            "absent-lid-add",
            "add",
            Lid,
            true,
            &[LID_WITH_PN],
            None,
            true,
        ),
        (
            "absent-lid-add>pn",
            "add",
            Pn,
            true,
            &[LID_PARTICIPANT],
            None,
            false,
        ),
        (
            "absent-pn-remove>lid",
            "remove",
            Lid,
            true,
            &[PN_PARTICIPANT],
            None,
            false,
        ),
        (
            "pn-mode-lid-add",
            "add",
            Pn,
            true,
            &[LID_PARTICIPANT],
            Some("pn"),
            false,
        ),
        (
            "lid-mode-pn-add",
            "add",
            Lid,
            true,
            &[PN_PARTICIPANT],
            Some("lid"),
            false,
        ),
        (
            "pn-add-cold",
            "add",
            Pn,
            false,
            &[PN_PARTICIPANT],
            Some("pn"),
            true,
        ),
        (
            "mixed-add",
            "add",
            Pn,
            true,
            &[PN_PARTICIPANT, LID_PARTICIPANT],
            None,
            false,
        ),
        (
            "mixed-remove",
            "remove",
            Lid,
            true,
            &[LID_PARTICIPANT, PN_PARTICIPANT],
            None,
            false,
        ),
        (
            "bot-add",
            "add",
            Pn,
            true,
            &[("867051314767696@bot", None, None)],
            None,
            true,
        ),
        (
            "pn-lidmap-add",
            "add",
            Pn,
            true,
            &[(PN_PARTICIPANT.0, None, Some("987654321098765@lid"))],
            None,
            true,
        ),
        (
            "pn-badlidmap",
            "add",
            Pn,
            true,
            &[(PN_PARTICIPANT.0, None, Some("12025550109@s.whatsapp.net"))],
            None,
            false,
        ),
        (
            "lid-badpnmap",
            "add",
            Lid,
            true,
            &[("987654321098765@lid", Some("987654321098766@lid"), None)],
            None,
            false,
        ),
        (
            "absent-lid-remove",
            "remove",
            Lid,
            true,
            &[LID_WITH_PN],
            None,
            true,
        ),
    ];
    for &(name, action, snapshot_mode, warm_l1, participants, addressing_mode, expect_patched) in
        &cases
    {
        let (client, transport, collector) = seeded_client().await;
        let group: Jid = GROUP.parse().unwrap();
        let seed = seed_roster_snapshot(&client, &group, snapshot_mode, warm_l1).await;
        if action == "remove" {
            for (jid, _, _) in participants {
                client
                    .set_sender_key_status_for_devices(
                        GROUP,
                        &[jid.parse::<Jid>().unwrap()],
                        true,
                        false,
                    )
                    .await
                    .unwrap();
            }
        }
        let ack_id = format!("mode-{}", name);
        client
            .process_node(Arc::new(participant_action_notification(
                GROUP,
                &ack_id,
                action,
                participants,
                addressing_mode,
            )))
            .await;
        assert_events_and_acks(&collector, &transport, &ack_id, 1).await;

        if expect_patched {
            let persisted = client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .expect("patched snapshot must persist");
            let persisted_info: GroupRoutingInfo = serde_json::from_slice(&persisted).unwrap();
            assert_eq!(
                persisted_info.addressing_mode, snapshot_mode,
                "case {}",
                name
            );
            assert!(persisted_info.participants.contains(&seed), "case {}", name);
            for (jid, _, _) in participants {
                let participant: Jid = jid.parse().unwrap();
                if action == "remove" {
                    assert!(
                        !persisted_info.participants.contains(&participant),
                        "case {} must drop the removed participant",
                        name
                    );
                } else {
                    assert!(
                        persisted_info.participants.contains(&participant),
                        "case {} must add the participant",
                        name
                    );
                }
            }
            if warm_l1 {
                let cached = client
                    .get_group_cache()
                    .get(&group)
                    .await
                    .unwrap_or_else(|| panic!("case {} must patch in place", name));
                assert_eq!(cached.addressing_mode, snapshot_mode, "case {}", name);
                assert_eq!(
                    cached.participants, persisted_info.participants,
                    "case {}",
                    name
                );
            } else {
                assert!(
                    client.get_group_cache().get(&group).await.is_none(),
                    "case {} disk-only patch must stay cold",
                    name
                );
            }
        } else {
            assert!(
                client.get_group_cache().get(&group).await.is_none(),
                "case {} must invalidate instead of patching",
                name
            );
            assert_snapshot_absent(&client, &group).await;
        }
        if action == "remove" {
            assert_sender_key_retired(&client).await;
        }
    }
}

#[tokio::test]
async fn failed_delete_during_corrupt_recovery_withholds_ack_until_redelivery() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};

    const FAILED_DELETE_GROUP: &str = "120363000000000991@g.us";
    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("delete_group_metadata", failing.clone()));
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    raw.put_group_metadata(FAILED_DELETE_GROUP, b"not-json")
        .await
        .unwrap();
    let notification = || {
        Arc::new(participant_action_notification(
            FAILED_DELETE_GROUP,
            "corrupt-delete-add",
            "add",
            &[PN_PARTICIPANT],
            None,
        ))
    };

    tokio::time::timeout(Duration::from_secs(5), client.process_node(notification()))
        .await
        .unwrap();

    assert!(
        transport.sent().is_empty(),
        "a failed durable recovery must withhold the ACK"
    );
    assert_eq!(group_events(&collector), 0);
    assert_eq!(
        raw.get_group_metadata(FAILED_DELETE_GROUP).await.unwrap(),
        Some(b"not-json".to_vec()),
        "the failed delete must leave the corrupt blob for the redelivery retry"
    );

    failing.store(false, Ordering::Relaxed);
    client.process_node(notification()).await;

    assert_eq!(
        raw.get_group_metadata(FAILED_DELETE_GROUP).await.unwrap(),
        None,
        "the redelivery must finish the durable recovery"
    );
    assert_events_and_acks(&collector, &transport, "corrupt-delete-add", 1).await;
}

#[tokio::test]
async fn retirement_after_recovery_delete_starts_lets_it_finish_but_withholds_ack() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::Ordering;

    const GATED_DELETE_GROUP: &str = "120363000000000993@g.us";
    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let (release_tx, release_rx) = async_channel::bounded(1);
    probe.gate_method = "delete_group_metadata";
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    raw.put_group_metadata(GATED_DELETE_GROUP, b"not-json")
        .await
        .unwrap();

    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_node(Arc::new(participant_action_notification(
                    GATED_DELETE_GROUP,
                    "gated-delete-add",
                    "add",
                    &[PN_PARTICIPANT],
                    None,
                )))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("recovery delete must start")
        .unwrap();
    client.advance_generation_for_test(1, Ordering::AcqRel);
    release_tx.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        raw.get_group_metadata(GATED_DELETE_GROUP).await.unwrap(),
        None,
        "a started recovery delete must finish under the lane after retirement"
    );
    assert!(
        transport.sent().is_empty(),
        "retirement must withhold the ACK"
    );
    assert_eq!(group_events(&collector), 0);
}

#[tokio::test]
async fn scope_retirement_while_waiting_for_lane_leaves_corrupt_blob_untouched() {
    use std::sync::atomic::Ordering;

    const RETIRED_GROUP: &str = "120363000000000992@g.us";
    let (client, transport, collector) = seeded_client().await;
    let group: Jid = RETIRED_GROUP.parse().unwrap();
    seed_corrupt_blob(&client, &group).await;
    let guard = client.lock_group_metadata(&group).await;
    let lock = client.group_distribution_locks.get(&group).await.unwrap();
    let baseline = Arc::strong_count(&lock);
    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_node(Arc::new(participant_action_notification(
                    RETIRED_GROUP,
                    "retired-corrupt-add",
                    "add",
                    &[PN_PARTICIPANT],
                    None,
                )))
                .await
        }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client.advance_generation_for_test(1, Ordering::AcqRel);
    drop(guard);
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();

    let persisted = client
        .persistence_manager
        .backend()
        .get_group_metadata(&group.to_string())
        .await
        .unwrap();
    assert_eq!(
        persisted,
        Some(b"not-json".to_vec()),
        "a retired scope must not run recovery against the new generation"
    );
    assert!(client.get_group_cache().get(&group).await.is_none());
    assert_eq!(group_events(&collector), 0);
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn pn_remove_over_lid_roster_rotates_warm_lid_row() {
    use wacore::types::message::AddressingMode;

    let (client, transport, collector) = seeded_client().await;
    let group: Jid = GROUP.parse().unwrap();
    let departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    client
        .set_sender_key_status_for_devices(GROUP, &[departed_lid], true, false)
        .await
        .unwrap();

    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-lid-roster",
            "remove",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;

    assert_snapshot_absent(&client, &group).await;
    assert_sender_key_retired(&client).await;
    assert_events_and_acks(&collector, &transport, "pn-remove-lid-roster", 1).await;
}

#[tokio::test]
async fn lid_remove_over_pn_roster_rotates_warm_pn_row() {
    use wacore::types::message::AddressingMode;

    let (client, transport, collector) = seeded_client().await;
    let group: Jid = GROUP.parse().unwrap();
    let departed_pn = seed_two_member_snapshot(&client, &group, AddressingMode::Pn).await;
    client
        .set_sender_key_status_for_devices(GROUP, &[departed_pn], true, false)
        .await
        .unwrap();

    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "lid-remove-pn-roster",
            "remove",
            &[LID_PARTICIPANT],
            None,
        )))
        .await;

    assert_snapshot_absent(&client, &group).await;
    assert_sender_key_retired(&client).await;
    assert_events_and_acks(&collector, &transport, "lid-remove-pn-roster", 1).await;
}

#[tokio::test]
async fn failed_recovery_delete_on_remove_rotates_but_withholds_ack() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("delete_group_metadata", failing.clone()));
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    client
        .set_sender_key_status_for_devices(GROUP, &[departed_lid], true, false)
        .await
        .unwrap();
    let notification = || {
        Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-failed-delete",
            "remove",
            &[PN_PARTICIPANT],
            None,
        ))
    };

    tokio::time::timeout(Duration::from_secs(5), client.process_node(notification()))
        .await
        .unwrap();

    assert!(
        transport.sent().is_empty(),
        "failed recovery must withhold ACK"
    );
    assert_eq!(group_events(&collector), 0);
    assert!(
        raw.get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_some(),
        "the failed delete must leave the blob for the redelivery retry"
    );
    assert_sender_key_retired(&client).await;

    failing.store(false, Ordering::Relaxed);
    client.process_node(notification()).await;

    assert_snapshot_absent(&client, &group).await;
    assert_sender_key_retired(&client).await;
    assert_events_and_acks(&collector, &transport, "pn-remove-failed-delete", 1).await;
}

#[tokio::test]
async fn scope_retirement_while_waiting_for_lane_leaves_mismatched_remove_untouched() {
    use std::sync::atomic::Ordering;
    use wacore::types::message::AddressingMode;

    let (client, transport, collector) = seeded_client().await;
    let group: Jid = GROUP.parse().unwrap();
    let departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    client
        .set_sender_key_status_for_devices(GROUP, &[departed_lid], true, false)
        .await
        .unwrap();
    let guard = client.lock_group_metadata(&group).await;
    let lock = client.group_distribution_locks.get(&group).await.unwrap();
    let baseline = Arc::strong_count(&lock);
    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_node(Arc::new(participant_action_notification(
                    GROUP,
                    "pn-remove-retired",
                    "remove",
                    &[PN_PARTICIPANT],
                    None,
                )))
                .await
        }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client.advance_generation_for_test(1, Ordering::AcqRel);
    drop(guard);
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();

    let cached = client.get_group_cache().get(&group).await.unwrap();
    assert_eq!(cached.addressing_mode, AddressingMode::Lid);
    let devices = client
        .persistence_manager
        .get_sender_key_devices(GROUP)
        .await
        .unwrap();
    assert!(
        devices.iter().any(|(_, warm)| *warm),
        "a scope retired before the lane must not rotate: {devices:?}"
    );
    assert_eq!(group_events(&collector), 0);
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn retirement_after_remove_recovery_delete_starts_rotates_but_withholds_ack() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::Ordering;
    use wacore::types::message::AddressingMode;

    const GATED_REMOVE_GROUP: &str = "120363000000000994@g.us";
    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let (release_tx, release_rx) = async_channel::bounded(1);
    probe.gate_method = "delete_group_metadata";
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GATED_REMOVE_GROUP.parse().unwrap();
    let departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    client
        .set_sender_key_status_for_devices(GATED_REMOVE_GROUP, &[departed_lid], true, false)
        .await
        .unwrap();
    assert!(
        client
            .persistence_manager
            .get_sender_key_devices(GATED_REMOVE_GROUP)
            .await
            .unwrap()
            .iter()
            .any(|(_, warm)| *warm),
        "the departed LID row starts warm"
    );

    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_node(Arc::new(participant_action_notification(
                    GATED_REMOVE_GROUP,
                    "pn-remove-gated-delete",
                    "remove",
                    &[PN_PARTICIPANT],
                    None,
                )))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("recovery delete must start")
        .unwrap();
    client.advance_generation_for_test(1, Ordering::AcqRel);
    release_tx.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();

    assert!(
        raw.get_group_metadata(GATED_REMOVE_GROUP)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        transport.sent().is_empty(),
        "retirement must withhold the ACK"
    );
    assert_eq!(group_events(&collector), 0);
    assert_sender_key_retired_for(&client, GATED_REMOVE_GROUP).await;

    client
        .process_node(Arc::new(participant_action_notification(
            GATED_REMOVE_GROUP,
            "pn-remove-gated-delete",
            "remove",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;
    assert_events_and_acks(&collector, &transport, "pn-remove-gated-delete", 1).await;
    assert_sender_key_retired_for(&client, GATED_REMOVE_GROUP).await;
}

async fn assert_sender_key_retired_for(client: &crate::Client, group: &str) {
    let devices = client
        .persistence_manager
        .get_sender_key_devices(group)
        .await
        .unwrap();
    assert!(
        devices.iter().all(|(_, warm)| !warm),
        "sender key must be retired: {devices:?}"
    );
}

async fn seed_local_sender_key(client: &crate::Client) -> String {
    use wacore::libsignal::protocol::SenderKeyRecord;
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    use wacore::types::jid::JidExt;

    let own: Jid = "888000888000888:3@lid".parse().unwrap();
    client
        .persistence_manager
        .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
            own.clone(),
        )))
        .await;
    let name = SenderKeyName::from_parts(GROUP, own.to_protocol_address().as_str());
    let record = SenderKeyRecord::new_empty();
    client
        .persistence_manager
        .backend()
        .put_sender_key(name.cache_key(), &record.serialize().unwrap())
        .await
        .unwrap();
    client.signal_cache.put_sender_key(&name, record).await;
    name.cache_key().to_string()
}

#[tokio::test]
async fn failed_force_rotation_on_mismatch_remove_retries_on_redelivery() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    for disk_only in [false, true] {
        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let failing = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("delete_sender_key", failing.clone()));
        let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let group: Jid = GROUP.parse().unwrap();
        let departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
        let own_key = seed_local_sender_key(&client).await;
        client
            .set_sender_key_status_for_devices(GROUP, &[departed_lid], true, false)
            .await
            .unwrap();
        let notification = || {
            Arc::new(participant_action_notification(
                GROUP,
                "pn-remove-failed-force",
                "remove",
                &[PN_PARTICIPANT],
                None,
            ))
        };

        client.process_node(notification()).await;

        assert!(
            transport.sent().is_empty(),
            "failed rotation must withhold ACK"
        );
        assert_eq!(group_events(&collector), 0);
        assert_snapshot_absent(&client, &group).await;
        assert!(raw.get_sender_key(&own_key).await.unwrap().is_some());

        // A fresh compatible PN roster excluding the departed member lands
        // before the retry. Publishing it must not flush the stale chain.
        let fresh = Arc::new(GroupRoutingInfo::new(
            vec!["12025550101@s.whatsapp.net".parse().unwrap()],
            AddressingMode::Pn,
        ));
        let guard = client.lock_group_metadata(&group).await;
        if disk_only {
            guard
                .publish_patch_scoped(crate::features::LoadedGroupMetadata::DiskOnly(fresh), None)
                .await
                .unwrap();
        } else {
            guard.publish(fresh).await;
        }
        drop(guard);
        assert!(
            raw.get_sender_key(&own_key).await.unwrap().is_some(),
            "republish must not flush the stale chain"
        );
        assert!(
            client
                .persistence_manager
                .get_sender_key_devices(GROUP)
                .await
                .unwrap()
                .iter()
                .any(|(_, warm)| *warm),
            "failed key deletion keeps warm rows for the retry"
        );
        if disk_only {
            assert!(client.get_group_cache().get(&group).await.is_none());
        } else {
            assert!(client.get_group_cache().get(&group).await.is_some());
        }

        failing.store(false, Ordering::Relaxed);
        client.process_node(notification()).await;

        assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
        assert_sender_key_retired(&client).await;
        assert_events_and_acks(&collector, &transport, "pn-remove-failed-force", 1).await;
    }
}

#[tokio::test]
async fn failed_device_clear_on_mismatch_remove_retries_on_redelivery() {
    use wacore::types::message::AddressingMode;

    let (client, transport, collector) = seeded_client().await;
    let group: Jid = GROUP.parse().unwrap();
    let departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    let own_key = seed_local_sender_key(&client).await;
    client
        .set_sender_key_status_for_devices(GROUP, &[departed_lid], true, false)
        .await
        .unwrap();
    // The clear failure alone falls back to marking rows cold. Failing the
    // status write too makes the fallback fail, so rotation returns an error.
    client
        .persistence_manager
        .fail_sender_key_device_clears_for_tests(true);
    client
        .persistence_manager
        .fail_sender_key_device_status_writes_for_tests(true);

    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-failed-clear",
            "remove",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;

    assert!(
        transport.sent().is_empty(),
        "failed rotation must withhold ACK"
    );
    assert_eq!(group_events(&collector), 0);
    assert_snapshot_absent(&client, &group).await;
    assert!(
        client
            .persistence_manager
            .backend()
            .get_sender_key(&own_key)
            .await
            .unwrap()
            .is_none(),
        "the key delete committed, only the tracker clear failed"
    );

    client
        .persistence_manager
        .fail_sender_key_device_clears_for_tests(false);
    client
        .persistence_manager
        .fail_sender_key_device_status_writes_for_tests(false);
    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-failed-clear",
            "remove",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;

    assert_sender_key_retired(&client).await;
    assert_events_and_acks(&collector, &transport, "pn-remove-failed-clear", 1).await;
}

#[tokio::test]
async fn absent_remove_with_same_family_warm_rows_keeps_conditional_path() {
    let (client, transport, collector) = seeded_client().await;
    let other_member: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
    client
        .set_sender_key_status_for_devices(GROUP, &[other_member], true, false)
        .await
        .unwrap();

    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-absent",
            "remove",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;

    assert_events_and_acks(&collector, &transport, "pn-remove-absent", 1).await;
    let devices = client
        .persistence_manager
        .get_sender_key_devices(GROUP)
        .await
        .unwrap();
    assert!(
        devices.iter().any(|(_, warm)| *warm),
        "same-family warm rows stay on the conditional path: {devices:?}"
    );
}

#[tokio::test]
async fn failed_force_rotation_with_bad_alias_retries_on_redelivery() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("delete_sender_key", failing.clone()));
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    let own_key = seed_local_sender_key(&client).await;
    client
        .set_sender_key_status_for_devices(GROUP, &[departed_lid], true, false)
        .await
        .unwrap();
    let notification = || {
        Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-bad-alias",
            "remove",
            &[(PN_PARTICIPANT.0, None, Some("12025550109@s.whatsapp.net"))],
            None,
        ))
    };

    client.process_node(notification()).await;

    assert!(
        transport.sent().is_empty(),
        "failed rotation must withhold ACK"
    );
    assert_eq!(group_events(&collector), 0);
    assert_snapshot_absent(&client, &group).await;
    assert!(raw.get_sender_key(&own_key).await.unwrap().is_some());

    failing.store(false, Ordering::Relaxed);
    client.process_node(notification()).await;

    assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
    assert_sender_key_retired(&client).await;
    assert_events_and_acks(&collector, &transport, "pn-remove-bad-alias", 1).await;
}

#[tokio::test]
async fn absent_remove_rotates_when_the_only_device_read_fails() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing = Arc::new(AtomicBool::new(false));
    probe.fail_before_method = Some(("get_sender_key_devices", failing.clone()));
    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let (release_tx, release_rx) = async_channel::bounded(1);
    let gate_enabled = Arc::new(AtomicBool::new(false));
    probe.gate_method = "get_sender_key_devices";
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let own_key = seed_local_sender_key(&client).await;
    let departed_lid: Jid = LID_PARTICIPANT.0.parse().unwrap();
    client
        .set_sender_key_status_for_devices(GROUP, &[departed_lid], true, false)
        .await
        .unwrap();

    gate_enabled.store(true, Ordering::Relaxed);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_node(Arc::new(participant_action_notification(
                    GROUP,
                    "pn-remove-read-fails",
                    "remove",
                    &[PN_PARTICIPANT],
                    None,
                )))
                .await;
            let _ = done_tx.send(());
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("first device-row read must park at the gate")
        .unwrap();
    failing.store(true, Ordering::Relaxed);
    release_tx.send(()).await.unwrap();
    tokio::pin!(done_rx);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::select! {
                entered = entered_rx.recv() => {
                    entered.unwrap();
                    failing.store(false, Ordering::Relaxed);
                    release_tx.send(()).await.unwrap();
                }
                _done = done_rx.as_mut() => break,
            }
        }
    })
    .await
    .expect("absent remove must finish");
    failing.store(false, Ordering::Relaxed);
    gate_enabled.store(false, Ordering::Relaxed);
    task.await.unwrap();

    assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
    assert_sender_key_retired(&client).await;
    assert_events_and_acks(&collector, &transport, "pn-remove-read-fails", 1).await;
}

async fn persisted_participants(client: &Arc<crate::client::Client>, group: &Jid) -> Vec<Jid> {
    use wacore::client::context::GroupRoutingInfo;

    let persisted = client
        .persistence_manager
        .backend()
        .get_group_metadata(&group.to_string())
        .await
        .unwrap()
        .expect("Persisted blob must exist");
    serde_json::from_slice::<GroupRoutingInfo>(&persisted)
        .unwrap()
        .participants
}

/// The first routing read after a disk-only patch must send one conditional
/// query with the patched phash. The not-modified answer then warms L1 from
/// the persisted roster.
async fn validate_cold_routing(
    client: &Arc<crate::client::Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    group: &Jid,
    expected: &[Jid],
    frame_index: usize,
) {
    let query = {
        let client = Arc::clone(client);
        let group = group.clone();
        tokio::spawn(async move { client.groups().routing_info(&group).await })
    };
    let sent = crate::test_utils::decode_sent_iq(transport, frame_index).await;
    let sent = sent.get();
    assert_eq!(
        sent.get_optional_child("query")
            .unwrap()
            .attrs()
            .optional_string("phash")
            .as_deref(),
        Some(
            wacore::messages::MessageUtils::participant_list_hash(expected)
                .unwrap()
                .as_str()
        ),
        "the first routing read must send the patched roster phash"
    );
    let id = sent.attrs().optional_string("id").unwrap().into_owned();
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .attr("id", &id)
        .attr("from", group)
        .build();
    crate::test_utils::answer_iq(client, &id, &response).await;
    let info = query.await.unwrap().unwrap();
    assert_eq!(info.participants, expected);
}

async fn check_cold_participant_patch(action: &'static str) {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, transport) = create_iq_test_client().await;
    let group: Jid = GROUP.parse().unwrap();
    let p1: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
    let p2: Jid = "12025550102@s.whatsapp.net".parse().unwrap();

    let info = Arc::new(GroupRoutingInfo::new(vec![p1.clone()], AddressingMode::Pn));

    // Seed SQLite backend only, memory cache is COLD (empty)
    let blob = serde_json::to_vec(info.as_ref()).unwrap();
    client
        .persistence_manager
        .backend()
        .put_group_metadata(&group.to_string(), &blob)
        .await
        .unwrap();
    assert!(client.get_group_cache().get(&group).await.is_none());

    client
        .process_node(Arc::new(participant_notification("patch-p2", action)))
        .await;

    // A disk-only patch updates the persisted bytes and leaves L1 cold.
    assert!(client.get_group_cache().get(&group).await.is_none());
    assert_eq!(
        persisted_participants(&client, &group).await,
        vec![p1.clone(), p2.clone()]
    );
    // Frame 0 is the notification ACK; the routing query follows it.
    validate_cold_routing(&client, &transport, &group, &[p1.clone(), p2.clone()], 1).await;
    assert_eq!(transport.sent().len(), 2);

    // Invalidate L1 cache again to make it cold before remove
    client.get_group_cache().invalidate(&group).await;
    assert!(client.get_group_cache().get(&group).await.is_none());

    client
        .process_node(Arc::new(participant_notification("remove-p2", "remove")))
        .await;

    assert!(client.get_group_cache().get(&group).await.is_none());
    assert_eq!(
        persisted_participants(&client, &group).await,
        vec![p1.clone()]
    );
    validate_cold_routing(&client, &transport, &group, std::slice::from_ref(&p1), 3).await;
    assert_eq!(transport.sent().len(), 4);

    let warm = client.groups().routing_info(&group).await.unwrap();
    assert_eq!(warm.participants, vec![p1]);
    assert_eq!(transport.sent().len(), 4);
}
