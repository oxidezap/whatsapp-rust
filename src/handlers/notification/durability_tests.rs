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

async fn seed_only_warm_sender_row(client: &crate::Client, row: &Jid) {
    client
        .persistence_manager
        .backend()
        .clear_sender_key_devices(GROUP)
        .await
        .unwrap();
    client
        .set_sender_key_status_for_devices(GROUP, std::slice::from_ref(row), true, false)
        .await
        .unwrap();
    assert_eq!(
        client
            .persistence_manager
            .get_sender_key_devices(GROUP)
            .await
            .unwrap(),
        vec![(row.to_string(), true)],
        "only the seeded row may be warm"
    );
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

/// Deliver a notification on an unrelated group and wait for its ACK frame.
/// ACKs share one queued writer, so once the witness frame is written every
/// ACK admitted before it has been written too. Checks after this call can
/// distinguish a withheld ACK from one still queued.
async fn drain_ack_witness(
    client: &Arc<crate::Client>,
    transport: &crate::transport::mock::CapturingMockTransport,
) {
    client
        .process_node(Arc::new(participant_action_notification(
            "120363000000000099@g.us",
            "witness-ack",
            "add",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;
    crate::test_utils::poll_until("witness ack written", || {
        wire_ack_ids(transport).iter().any(|id| id == "witness-ack")
    })
    .await;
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
async fn restricted_chat_updates_invalidate_only_explicit_companion_changes() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, _, collector) = seeded_client().await;
    let group: Jid = GROUP.parse().unwrap();
    let notify = async |settings: serde_json::Value| {
        let body = serde_json::json!({"data": {"xwa2_notify_group_on_prop_change": {
            "properties": {"limit_sharing": settings}
        }}});
        let node = NodeBuilder::new("notification")
            .attr("type", "mex")
            .attr("from", GROUP)
            .children([NodeBuilder::new("update")
                .attr("op_name", "NotificationGroupLimitSharingPropertyUpdate")
                .string_content(body.to_string())
                .build()])
            .build();
        super::handle_notification_impl(&client, node_to_owned_ref(&node)).await;
    };
    for enabled in [true, false] {
        let mut info = GroupRoutingInfo::new(vec![Jid::pn("12025550101")], AddressingMode::Pn);
        info.is_limit_companion_sharing_enabled = Some(!enabled);
        let guard = client.lock_group_metadata(&group).await;
        assert!(guard.publish(Arc::new(info)).await);
        notify(serde_json::json!({"limit_sharing_enabled": true})).await;
        assert!(client.groups().routing_snapshot(&group).await.is_some());
        notify(serde_json::json!({"limit_companion_sharing_enabled": enabled})).await;
        assert!(client.groups().routing_snapshot(&group).await.is_none());
        drop(guard);
        crate::test_utils::poll_until("group invalidation", || {
            !client
                .group_metadata_inflight
                .has_outstanding_groups_dirty()
        })
        .await;
        assert_snapshot_absent(&client, &group).await;
    }
    let events = collector.events();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.as_ref(), Event::MexNotification(_)))
            .count(),
        4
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

fn participant_1() -> Jid {
    "12025550101@s.whatsapp.net".parse().unwrap()
}

fn participant_2() -> Jid {
    "12025550102@s.whatsapp.net".parse().unwrap()
}

fn group_query_full_result(
    request_id: &str,
    group: &Jid,
    participants: &[Jid],
) -> wacore_binary::Node {
    NodeBuilder::new("iq")
        .attr("type", "result")
        .attr("id", request_id)
        .attr("from", group)
        .children([NodeBuilder::new("group")
            .attr("id", group.to_string())
            .attr("subject", "Test Group")
            .attr("addressing_mode", "pn")
            .children(
                participants
                    .iter()
                    .map(|jid| NodeBuilder::new("participant").attr("jid", jid).build()),
            )
            .build()])
        .build()
}

async fn pending_query_id(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    index: usize,
) -> String {
    // Notification processing can put an ACK frame ahead of the query, so
    // scan frames in wire order for the first group query at or after the
    // caller's index instead of assuming the query owns a fixed slot.
    // Frames decode in that same order, starting at `index`. The scan is
    // bounded by one total deadline, not by a frame count. A fixed count
    // either stops before a query that arrives after many frames or
    // waits through frames that will never be sent.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut frame_index = index;
    let mut received = 0usize;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            panic!(
                "no w:g2 query at or after index {index} within the deadline \
                 after {received} frame(s) received"
            );
        }
        let sent = tokio::time::timeout(
            remaining,
            crate::test_utils::decode_sent_iq(transport, frame_index),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "no w:g2 query at or after index {index} within the deadline \
                 after {received} frame(s) received"
            )
        });
        received += 1;
        let node = sent.get();
        if node.attrs().optional_string("xmlns").as_deref() == Some("w:g2") {
            return node
                .attrs()
                .optional_string("id")
                .expect("an IQ carries an id")
                .to_string();
        }
        frame_index += 1;
    }
}

async fn seed_warm_snapshot(client: &crate::Client, group: &Jid, participants: Vec<Jid>) {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    client
        .get_group_cache()
        .insert(
            group.clone(),
            Arc::new(GroupRoutingInfo::new(participants, AddressingMode::Pn)),
        )
        .await;
}

fn spawn_refresh(
    client: &Arc<crate::Client>,
    group: &Jid,
) -> tokio::task::JoinHandle<
    Result<Arc<wacore::client::context::GroupRoutingInfo>, crate::features::GroupError>,
> {
    let client = client.clone();
    let group = group.clone();
    tokio::spawn(async move {
        client
            .groups()
            .routing_info_with_freshness(&group, crate::cache::Freshness::Refresh)
            .await
    })
}

async fn assert_group_gone(client: &crate::Client, group: &Jid) {
    assert!(
        client.get_group_cache().get(group).await.is_none(),
        "the drain must invalidate the group's cached snapshot"
    );
    assert!(
        client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_none(),
        "the drain must invalidate the group's persisted snapshot"
    );
}

#[tokio::test]
async fn a_refresh_begun_after_groups_dirty_survives_the_drain() {
    use wacore::client::context::GroupRoutingInfo;

    let (client, transport) = create_iq_test_client().await;
    let group: Jid = GROUP.parse().unwrap();
    seed_warm_snapshot(&client, &group, vec![participant_1()]).await;

    // The checkpoint the handler records at notice receipt, before the
    // detached drain starts. The query below begins after it.
    let notice_seq = client.note_groups_dirty();

    let query = spawn_refresh(&client, &group);
    let id = pending_query_id(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &id,
        &group_query_full_result(&id, &group, &[participant_1(), participant_2()]),
    )
    .await;
    let fresh = query.await.unwrap().unwrap();
    assert_eq!(fresh.participants, [participant_1(), participant_2()]);
    assert!(client.get_group_cache().get(&group).await.is_some());

    // The group's drain turn, awaited directly after the publish it races.
    client
        .lock_group_metadata(&group)
        .await
        .invalidate_for_groups_dirty(notice_seq)
        .await;
    client
        .group_metadata_inflight
        .finish_groups_dirty(notice_seq);

    let cached = client
        .get_group_cache()
        .get(&group)
        .await
        .expect("a refresh begun after the notice must survive that notice's drain");
    assert_eq!(cached.participants, [participant_1(), participant_2()]);
    let blob = client
        .persistence_manager
        .backend()
        .get_group_metadata(&group.to_string())
        .await
        .unwrap()
        .expect("the persisted refresh must survive the drain");
    let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
    assert_eq!(persisted.participants, [participant_1(), participant_2()]);

    let sent_before = transport.sent().len();
    let again = client.groups().routing_info(&group).await.unwrap();
    assert!(Arc::ptr_eq(&again, &cached));
    assert_eq!(
        transport.sent().len(),
        sent_before,
        "surviving the drain must not cost a second group query"
    );
}

#[tokio::test]
async fn a_refresh_begun_before_groups_dirty_is_invalidated_by_the_drain() {
    let (client, transport) = create_iq_test_client().await;
    let group: Jid = GROUP.parse().unwrap();
    seed_warm_snapshot(&client, &group, vec![participant_1()]).await;

    // The query is on the wire before the notice checkpoint is recorded.
    // Its answer lands after the checkpoint and publishes before the drain.
    let query = spawn_refresh(&client, &group);
    let id = pending_query_id(&transport, 0).await;
    let notice_seq = client.note_groups_dirty();

    crate::test_utils::answer_iq(
        &client,
        &id,
        &group_query_full_result(&id, &group, &[participant_1(), participant_2()]),
    )
    .await;
    let published = query.await.unwrap().unwrap();
    assert_eq!(published.participants, [participant_1(), participant_2()]);
    assert!(client.get_group_cache().get(&group).await.is_some());

    client
        .lock_group_metadata(&group)
        .await
        .invalidate_for_groups_dirty(notice_seq)
        .await;
    client
        .group_metadata_inflight
        .finish_groups_dirty(notice_seq);
    assert_group_gone(&client, &group).await;
}

#[tokio::test]
async fn a_second_groups_dirty_invalidates_a_refresh_from_between_notices() {
    let (client, transport) = create_iq_test_client().await;
    let group: Jid = GROUP.parse().unwrap();
    seed_warm_snapshot(&client, &group, vec![participant_1()]).await;

    let first_notice = client.note_groups_dirty();

    let query = spawn_refresh(&client, &group);
    let id = pending_query_id(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &id,
        &group_query_full_result(&id, &group, &[participant_1(), participant_2()]),
    )
    .await;
    let published = query.await.unwrap().unwrap();
    assert_eq!(published.participants, [participant_1(), participant_2()]);

    // The first notice's drain spares the refresh that answered it. A second
    // notice, recorded after that query began, invalidates it.
    client
        .lock_group_metadata(&group)
        .await
        .invalidate_for_groups_dirty(first_notice)
        .await;
    client
        .group_metadata_inflight
        .finish_groups_dirty(first_notice);
    assert!(client.get_group_cache().get(&group).await.is_some());

    let second_notice = client.note_groups_dirty();
    client
        .lock_group_metadata(&group)
        .await
        .invalidate_for_groups_dirty(second_notice)
        .await;
    client
        .group_metadata_inflight
        .finish_groups_dirty(second_notice);
    assert_group_gone(&client, &group).await;
}

#[tokio::test]
async fn a_local_patch_after_groups_dirty_does_not_protect_the_snapshot() {
    let (client, _) = create_iq_test_client().await;
    let group: Jid = GROUP.parse().unwrap();
    seed_warm_snapshot(&client, &group, vec![participant_1()]).await;

    let notice_seq = client.note_groups_dirty();

    client
        .process_node(Arc::new(participant_notification(
            "patch-after-dirty",
            "add",
        )))
        .await;
    let patched = client
        .get_group_cache()
        .get(&group)
        .await
        .expect("the participant patch must publish before the drain runs");
    assert_eq!(patched.participants, [participant_1(), participant_2()]);

    client
        .lock_group_metadata(&group)
        .await
        .invalidate_for_groups_dirty(notice_seq)
        .await;
    client
        .group_metadata_inflight
        .finish_groups_dirty(notice_seq);
    assert_group_gone(&client, &group).await;
}

#[tokio::test]
async fn a_patch_after_a_proven_refresh_does_not_keep_the_proof() {
    let (client, transport) = create_iq_test_client().await;
    let group: Jid = GROUP.parse().unwrap();
    seed_warm_snapshot(&client, &group, vec![participant_1()]).await;

    let notice_seq = client.note_groups_dirty();

    let query = spawn_refresh(&client, &group);
    let id = pending_query_id(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &id,
        &group_query_full_result(&id, &group, &[participant_1(), participant_2()]),
    )
    .await;
    let published = query.await.unwrap().unwrap();
    assert_eq!(published.participants, [participant_1(), participant_2()]);

    // The patch publishes a new snapshot allocation for the same roster.
    // The proof recorded for the refresh allocation must not spare it.
    client
        .process_node(Arc::new(participant_notification(
            "patch-after-proof",
            "add",
        )))
        .await;
    let patched = client
        .get_group_cache()
        .get(&group)
        .await
        .expect("the participant patch must publish before the drain runs");
    assert!(!Arc::ptr_eq(&patched, &published));
    assert_eq!(patched.participants, [participant_1(), participant_2()]);

    client
        .lock_group_metadata(&group)
        .await
        .invalidate_for_groups_dirty(notice_seq)
        .await;
    client
        .group_metadata_inflight
        .finish_groups_dirty(notice_seq);
    assert_group_gone(&client, &group).await;
}

#[tokio::test]
async fn a_duplicate_drain_turn_for_one_notice_spares_the_same_refresh() {
    let (client, transport) = create_iq_test_client().await;
    let group: Jid = GROUP.parse().unwrap();
    seed_warm_snapshot(&client, &group, vec![participant_1()]).await;

    let notice_seq = client.note_groups_dirty();

    let query = spawn_refresh(&client, &group);
    let id = pending_query_id(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &id,
        &group_query_full_result(&id, &group, &[participant_1(), participant_2()]),
    )
    .await;
    let published = query.await.unwrap().unwrap();
    assert_eq!(published.participants, [participant_1(), participant_2()]);

    // A notice that names the group twice drains it twice. Both turns see
    // the same proof, which lives until the notice finishes.
    for _ in 0..2 {
        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice_seq)
            .await;
        assert!(
            client.get_group_cache().get(&group).await.is_some(),
            "duplicate drain turns must not discard a proven refresh"
        );
    }
    client
        .group_metadata_inflight
        .finish_groups_dirty(notice_seq);
    assert!(client.get_group_cache().get(&group).await.is_some());
}

#[tokio::test]
async fn a_failed_put_records_no_proof_and_the_drain_drops_the_stale_blob() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(AtomicBool::new(false));
    probe.fail_before_method = Some(("put_group_metadata", failing.clone()));
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let group: Jid = GROUP.parse().unwrap();

    // An older valid blob is already persisted when the notice lands.
    let old_blob = serde_json::to_vec(&GroupRoutingInfo::new(
        vec![participant_1()],
        AddressingMode::Pn,
    ))
    .unwrap();
    client
        .persistence_manager
        .backend()
        .put_group_metadata(&group.to_string(), &old_blob)
        .await
        .unwrap();

    let notice_seq = client.note_groups_dirty();
    failing.store(true, Ordering::Release);

    let query = spawn_refresh(&client, &group);
    let id = pending_query_id(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &id,
        &group_query_full_result(&id, &group, &[participant_1(), participant_2()]),
    )
    .await;
    // Best-effort publication still serves the fresh snapshot in memory.
    let published = query.await.unwrap().unwrap();
    assert_eq!(published.participants, [participant_1(), participant_2()]);
    assert!(client.get_group_cache().get(&group).await.is_some());

    failing.store(false, Ordering::Release);
    client
        .lock_group_metadata(&group)
        .await
        .invalidate_for_groups_dirty(notice_seq)
        .await;
    client
        .group_metadata_inflight
        .finish_groups_dirty(notice_seq);

    // No proof was recorded for the unstored refresh, so the drain drops
    // both the cache entry and the older persisted blob it left behind.
    assert_group_gone(&client, &group).await;
}

/// Two notices land before a valid full refresh begins. Both drain turns
/// must spare the snapshot it publishes, in whichever order the turns run,
/// and a third notice recorded after the query still invalidates it.
async fn refresh_after_two_notices_survives_both_drains(reverse: bool) {
    let (client, transport) = create_iq_test_client().await;
    let group: Jid = GROUP.parse().unwrap();
    seed_warm_snapshot(&client, &group, vec![participant_1()]).await;

    let first = client.note_groups_dirty();
    let second = client.note_groups_dirty();

    let query = spawn_refresh(&client, &group);
    let id = pending_query_id(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &id,
        &group_query_full_result(&id, &group, &[participant_1(), participant_2()]),
    )
    .await;
    let published = query.await.unwrap().unwrap();
    assert_eq!(published.participants, [participant_1(), participant_2()]);

    let (earlier_turn, later_turn) = if reverse {
        (second, first)
    } else {
        (first, second)
    };
    for turn in [earlier_turn, later_turn] {
        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(turn)
            .await;
        assert!(
            client.get_group_cache().get(&group).await.is_some(),
            "both drains must spare a refresh that began after both notices"
        );
        client.group_metadata_inflight.finish_groups_dirty(turn);
    }

    let third = client.note_groups_dirty();
    client
        .lock_group_metadata(&group)
        .await
        .invalidate_for_groups_dirty(third)
        .await;
    client.group_metadata_inflight.finish_groups_dirty(third);
    assert_group_gone(&client, &group).await;
}

#[tokio::test]
async fn a_refresh_after_two_notices_survives_drains_in_notice_order() {
    refresh_after_two_notices_survives_both_drains(false).await;
}

#[tokio::test]
async fn a_refresh_after_two_notices_survives_drains_in_reverse_order() {
    refresh_after_two_notices_survives_both_drains(true).await;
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
    let cases: [ModeRow; 19] = [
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
        (
            "unknown-lid-add",
            "add",
            Lid,
            true,
            &[LID_WITH_PN],
            Some("unknown"),
            true,
        ),
        (
            "unknown-pn-remove-over-lid",
            "remove",
            Lid,
            true,
            &[PN_PARTICIPANT],
            Some("unknown"),
            false,
        ),
        (
            "unknown-badmap-add",
            "add",
            Pn,
            true,
            &[(PN_PARTICIPANT.0, None, Some("12025550109@s.whatsapp.net"))],
            Some("unknown"),
            false,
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
    let notification = |id: &str| {
        Arc::new(participant_action_notification(
            FAILED_DELETE_GROUP,
            id,
            "add",
            &[PN_PARTICIPANT],
            None,
        ))
    };

    tokio::time::timeout(
        Duration::from_secs(5),
        client.process_node(notification("corrupt-delete-add")),
    )
    .await
    .unwrap();

    // The witness ACK can only be written after every ACK admitted before
    // it, so a withheld first attempt is proven by its absence here.
    drain_ack_witness(&client, &transport).await;
    assert_eq!(wire_ack_ids(&transport), ["witness-ack"]);
    assert_eq!(group_events(&collector), 1);
    assert_eq!(
        raw.get_group_metadata(FAILED_DELETE_GROUP).await.unwrap(),
        Some(b"not-json".to_vec()),
        "the failed delete must leave the corrupt blob for the redelivery retry"
    );

    failing.store(false, Ordering::Relaxed);
    client
        .process_node(notification("corrupt-delete-add-retry"))
        .await;

    assert_eq!(
        raw.get_group_metadata(FAILED_DELETE_GROUP).await.unwrap(),
        None,
        "the redelivery must finish the durable recovery"
    );
    wait_for_wire_frames(&transport, 2).await;
    assert_eq!(
        wire_ack_ids(&transport),
        ["witness-ack", "corrupt-delete-add-retry"]
    );
    assert_eq!(group_events(&collector), 2);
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
        let _departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
        let own_key = seed_local_sender_key(&client).await;
        // Only a nonmatching same-family row is warm. Nothing in the rows
        // alone proves the departed identity after a roster refresh.
        let nonmatching_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
        seed_only_warm_sender_row(&client, &nonmatching_pn).await;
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

        drain_ack_witness(&client, &transport).await;
        assert_eq!(wire_ack_ids(&transport), ["witness-ack"]);
        assert_eq!(group_events(&collector), 1);
        assert!(client.get_group_cache().get(&group).await.is_none());
        assert!(
            raw.get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_some()
        );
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
        wait_for_wire_frames(&transport, 2).await;
        assert_eq!(
            wire_ack_ids(&transport),
            ["witness-ack", "pn-remove-failed-force"]
        );
        assert_eq!(group_events(&collector), 2);
    }
}

#[tokio::test]
async fn failed_device_clear_on_mismatch_remove_retries_on_redelivery() {
    use wacore::types::message::AddressingMode;

    let (client, transport, collector) = seeded_client().await;
    let group: Jid = GROUP.parse().unwrap();
    let _departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    let own_key = seed_local_sender_key(&client).await;
    // Only a nonmatching same-family row is warm.
    let nonmatching_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
    seed_only_warm_sender_row(&client, &nonmatching_pn).await;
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

    drain_ack_witness(&client, &transport).await;
    assert_eq!(wire_ack_ids(&transport), ["witness-ack"]);
    assert_eq!(group_events(&collector), 1);
    assert!(client.get_group_cache().get(&group).await.is_none());
    assert!(
        client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_some()
    );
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

    // A fresh compatible PN roster lands before the retry. The owed
    // tracking reset must survive it.
    let fresh = Arc::new(wacore::client::context::GroupRoutingInfo::new(
        vec![nonmatching_pn],
        AddressingMode::Pn,
    ));
    let guard = client.lock_group_metadata(&group).await;
    guard.publish(fresh).await;
    drop(guard);
    assert!(
        client
            .persistence_manager
            .get_sender_key_devices(GROUP)
            .await
            .unwrap()
            .iter()
            .any(|(_, warm)| *warm),
        "republish must not flush the owed tracking reset"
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
    wait_for_wire_frames(&transport, 2).await;
    assert_eq!(
        wire_ack_ids(&transport),
        ["witness-ack", "pn-remove-failed-clear"]
    );
    assert_eq!(group_events(&collector), 2);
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

    drain_ack_witness(&client, &transport).await;
    assert_eq!(wire_ack_ids(&transport), ["witness-ack"]);
    assert_eq!(group_events(&collector), 1);
    assert!(client.get_group_cache().get(&group).await.is_none());
    assert!(
        raw.get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_some()
    );
    assert!(raw.get_sender_key(&own_key).await.unwrap().is_some());

    failing.store(false, Ordering::Relaxed);
    client.process_node(notification()).await;

    assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
    assert_sender_key_retired(&client).await;
    wait_for_wire_frames(&transport, 2).await;
    assert_eq!(
        wire_ack_ids(&transport),
        ["witness-ack", "pn-remove-bad-alias"]
    );
    assert_eq!(group_events(&collector), 2);
}

#[tokio::test]
async fn absent_remove_rotates_when_the_only_device_read_fails() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Only a nonmatching warm PN row exists. The unified decision reads
    // the rows once: a failed read forces retirement, a successful read
    // proves the conditional path sound and preserves the key.
    for read_fails in [true, false] {
        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let failing = Arc::new(AtomicBool::new(read_fails));
        probe.fail_before_method = Some(("get_sender_key_devices", failing.clone()));
        let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let own_key = seed_local_sender_key(&client).await;
        let nonmatching_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
        client
            .set_sender_key_status_for_devices(GROUP, &[nonmatching_pn], true, false)
            .await
            .unwrap();

        client
            .process_node(Arc::new(participant_action_notification(
                GROUP,
                "pn-remove-read-fails",
                "remove",
                &[PN_PARTICIPANT],
                None,
            )))
            .await;
        failing.store(false, Ordering::Relaxed);

        if read_fails {
            assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
            assert_sender_key_retired(&client).await;
        } else {
            assert!(
                raw.get_sender_key(&own_key).await.unwrap().is_some(),
                "a successful read with only a nonmatching same-family row preserves the key"
            );
            assert!(
                client
                    .persistence_manager
                    .get_sender_key_devices(GROUP)
                    .await
                    .unwrap()
                    .iter()
                    .any(|(_, warm)| *warm),
                "same-family warm row stays warm on the successful-read path"
            );
        }
        assert_events_and_acks(&collector, &transport, "pn-remove-read-fails", 1).await;
    }
}

#[tokio::test]
async fn warm_compatible_remove_patches_retained_and_departing_precisely() {
    use wacore::types::message::AddressingMode;

    for disk_only in [false, true] {
        let (client, transport, collector) = seeded_client().await;
        let group: Jid = GROUP.parse().unwrap();
        let departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
        let own_key = seed_local_sender_key(&client).await;
        if disk_only {
            client.get_group_cache().invalidate(&group).await;
        }
        client
            .set_sender_key_status_for_devices(GROUP, &[departed_lid], true, false)
            .await
            .unwrap();

        client
            .process_node(Arc::new(participant_action_notification(
                GROUP,
                "lid-remove-compatible",
                "remove",
                &[LID_PARTICIPANT],
                None,
            )))
            .await;

        let retained: Jid = "987654321098760@lid".parse().unwrap();
        assert_eq!(
            persisted_participants(&client, &group).await,
            vec![retained.clone()]
        );
        if disk_only {
            assert!(client.get_group_cache().get(&group).await.is_none());
        } else {
            let cached = client.get_group_cache().get(&group).await.unwrap();
            assert_eq!(cached.participants, vec![retained]);
        }
        assert!(
            client
                .persistence_manager
                .backend()
                .get_sender_key(&own_key)
                .await
                .unwrap()
                .is_none(),
            "the own chain must be deleted from the backend"
        );
        assert_sender_key_retired(&client).await;
        assert_events_and_acks(&collector, &transport, "lid-remove-compatible", 1).await;
    }
}

#[tokio::test]
async fn recovery_delete_that_leaves_blob_withholds_ack_until_confirmed_gone() {
    use crate::store::release::tests::ProbeBackend;

    const SURVIVE_GROUP: &str = "120363000000000995@g.us";
    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let (release_tx, release_rx) = async_channel::bounded(1);
    probe.gate_method = "after:delete_group_metadata";
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    raw.put_group_metadata(SURVIVE_GROUP, b"not-json")
        .await
        .unwrap();
    let notification = |id: &str| {
        Arc::new(participant_action_notification(
            SURVIVE_GROUP,
            id,
            "add",
            &[PN_PARTICIPANT],
            None,
        ))
    };

    for (id, revive) in [
        ("corrupt-survive-add", true),
        ("corrupt-survive-retry", false),
    ] {
        let task = tokio::spawn({
            let client = client.clone();
            async move { client.process_node(notification(id)).await }
        });
        tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("recovery delete must park after executing")
            .unwrap();
        if revive {
            // The delete reports success, but the blob is still there.
            raw.put_group_metadata(SURVIVE_GROUP, b"not-json")
                .await
                .unwrap();
        }
        release_tx.send(()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        if revive {
            drain_ack_witness(&client, &transport).await;
            assert_eq!(wire_ack_ids(&transport), ["witness-ack"]);
            assert_eq!(group_events(&collector), 1);
            assert_eq!(
                raw.get_group_metadata(SURVIVE_GROUP).await.unwrap(),
                Some(b"not-json".to_vec()),
                "the surviving blob must block the ACK"
            );
        }
    }

    wait_for_wire_frames(&transport, 2).await;
    assert_eq!(
        wire_ack_ids(&transport),
        ["witness-ack", "corrupt-survive-retry"]
    );
    assert_eq!(group_events(&collector), 2);
    assert!(
        raw.get_group_metadata(SURVIVE_GROUP)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn recovery_readback_failure_withholds_ack_until_confirmed_gone() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};

    const READBACK_GROUP: &str = "120363000000000996@g.us";
    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing_get = Arc::new(AtomicBool::new(false));
    probe.fail_before_method = Some(("get_group_metadata", failing_get.clone()));
    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let (release_tx, release_rx) = async_channel::bounded(1);
    probe.gate_method = "after:delete_group_metadata";
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    raw.put_group_metadata(READBACK_GROUP, b"not-json")
        .await
        .unwrap();
    let notification = |id: &str| {
        Arc::new(participant_action_notification(
            READBACK_GROUP,
            id,
            "add",
            &[PN_PARTICIPANT],
            None,
        ))
    };

    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_node(notification("corrupt-readback-add"))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("recovery delete must park after executing")
        .unwrap();
    failing_get.store(true, Ordering::Relaxed);
    release_tx.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    failing_get.store(false, Ordering::Relaxed);

    assert!(
        raw.get_group_metadata(READBACK_GROUP)
            .await
            .unwrap()
            .is_none()
    );
    drain_ack_witness(&client, &transport).await;
    assert_eq!(wire_ack_ids(&transport), ["witness-ack"]);
    assert_eq!(group_events(&collector), 1);

    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_node(notification("corrupt-readback-retry"))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("redelivery must retry the recovery delete")
        .unwrap();
    release_tx.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();

    wait_for_wire_frames(&transport, 2).await;
    assert_eq!(
        wire_ack_ids(&transport),
        ["witness-ack", "corrupt-readback-retry"]
    );
    assert_eq!(group_events(&collector), 2);
}

type FailingCacheEntries = Arc<Mutex<std::collections::HashMap<(String, String), Vec<u8>>>>;

struct FailingDeleteGroupCacheStore {
    entries: FailingCacheEntries,
    failing: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl crate::cache_store::CacheStore for FailingDeleteGroupCacheStore {
    async fn get(
        &self,
        namespace: &str,
        key: &str,
    ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .get(&(namespace.to_string(), key.to_string()))
            .cloned())
    }

    async fn set(
        &self,
        namespace: &str,
        key: &str,
        value: &[u8],
        _ttl: Option<Duration>,
    ) -> crate::cache_store::CacheResult<()> {
        self.entries
            .lock()
            .unwrap()
            .insert((namespace.to_string(), key.to_string()), value.to_vec());
        Ok(())
    }

    async fn delete(&self, namespace: &str, key: &str) -> crate::cache_store::CacheResult<()> {
        if self.failing.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(crate::cache_store::CacheError::new(std::io::Error::other(
                "synthetic cache secret 12025550111",
            )));
        }
        self.entries
            .lock()
            .unwrap()
            .remove(&(namespace.to_string(), key.to_string()));
        Ok(())
    }

    async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
        self.entries
            .lock()
            .unwrap()
            .retain(|(ns, _), _| ns != namespace);
        Ok(())
    }
}

struct FailingSetGroupCacheStore {
    entries: FailingCacheEntries,
    failing: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl crate::cache_store::CacheStore for FailingSetGroupCacheStore {
    async fn get(
        &self,
        namespace: &str,
        key: &str,
    ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .get(&(namespace.to_string(), key.to_string()))
            .cloned())
    }

    async fn set(
        &self,
        namespace: &str,
        key: &str,
        value: &[u8],
        _ttl: Option<Duration>,
    ) -> crate::cache_store::CacheResult<()> {
        if self.failing.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(crate::cache_store::CacheError::new(std::io::Error::other(
                "synthetic cache set failure",
            )));
        }
        self.entries
            .lock()
            .unwrap()
            .insert((namespace.to_string(), key.to_string()), value.to_vec());
        Ok(())
    }

    async fn delete(&self, namespace: &str, key: &str) -> crate::cache_store::CacheResult<()> {
        self.entries
            .lock()
            .unwrap()
            .remove(&(namespace.to_string(), key.to_string()));
        Ok(())
    }

    async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
        self.entries
            .lock()
            .unwrap()
            .retain(|(ns, _), _| ns != namespace);
        Ok(())
    }
}

#[tokio::test]
async fn recovery_eviction_failure_withholds_ack_until_confirmed() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::types::message::AddressingMode;

    const EVICT_GROUP: &str = "120363000000000997@g.us";
    let failing = Arc::new(AtomicBool::new(true));
    let store = Arc::new(FailingDeleteGroupCacheStore {
        entries: Arc::new(Mutex::new(std::collections::HashMap::new())),
        failing: failing.clone(),
    });
    let config = crate::cache_config::CacheConfig::default()
        .with_cache_stores(crate::cache_config::CacheStores::default().with_group_cache(store));
    let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        crate::test_utils::create_test_backend().await,
        Arc::new(crate::runtime_impl::TokioRuntime),
        config,
    )
    .await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = EVICT_GROUP.parse().unwrap();
    seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    let notification = |id: &str| {
        Arc::new(participant_action_notification(
            EVICT_GROUP,
            id,
            "remove",
            &[PN_PARTICIPANT],
            None,
        ))
    };

    client
        .process_node(notification("pn-remove-evict-fails"))
        .await;

    drain_ack_witness(&client, &transport).await;
    assert_eq!(wire_ack_ids(&transport), ["witness-ack"]);
    assert_eq!(group_events(&collector), 1);
    assert!(
        client.get_group_cache().get(&group).await.is_some(),
        "failed eviction leaves the entry in the broken cache until the retry"
    );
    assert!(
        client
            .lock_group_metadata(&group)
            .await
            .current()
            .await
            .is_none(),
        "the recovery-marked warm roster must not be served after a failed eviction"
    );
    assert!(
        client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_some(),
        "the persisted blob survives the failed eviction attempt"
    );

    failing.store(false, Ordering::Relaxed);
    client
        .process_node(notification("pn-remove-evict-retry"))
        .await;

    wait_for_wire_frames(&transport, 2).await;
    assert_eq!(
        wire_ack_ids(&transport),
        ["witness-ack", "pn-remove-evict-retry"]
    );
    assert_eq!(group_events(&collector), 2);
    assert_snapshot_absent(&client, &group).await;
}

#[tokio::test]
async fn add_recovery_absent_blob_keeps_warm_roster_suppressed_until_checked_eviction() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    const ABSENT_BLOB_GROUP: &str = "120363000000000995@g.us";
    let failing = Arc::new(AtomicBool::new(true));
    let store = Arc::new(FailingDeleteGroupCacheStore {
        entries: Arc::new(Mutex::new(std::collections::HashMap::new())),
        failing: failing.clone(),
    });
    let config = crate::cache_config::CacheConfig::default()
        .with_cache_stores(crate::cache_config::CacheStores::default().with_group_cache(store));
    let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        crate::test_utils::create_test_backend().await,
        Arc::new(crate::runtime_impl::TokioRuntime),
        config,
    )
    .await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = ABSENT_BLOB_GROUP.parse().unwrap();
    // Warm-only LID roster: the durable write behind it failed, so no blob
    // exists for the preservation read to find.
    client
        .get_group_cache()
        .insert(
            group.clone(),
            Arc::new(GroupRoutingInfo::new(
                vec![Jid::lid("100000000000101"), Jid::lid("100000000000102")],
                AddressingMode::Lid,
            )),
        )
        .await;
    assert!(
        client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_none(),
        "no persisted blob exists behind the warm roster"
    );

    client
        .process_node(Arc::new(participant_action_notification(
            ABSENT_BLOB_GROUP,
            "pn-add-absent-blob",
            "add",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;

    drain_ack_witness(&client, &transport).await;
    assert_eq!(wire_ack_ids(&transport), ["witness-ack"]);
    assert!(
        client.get_group_cache().get(&group).await.is_some(),
        "the failed eviction leaves the warm entry physically in place"
    );
    assert!(
        client
            .lock_group_metadata(&group)
            .await
            .current()
            .await
            .is_none(),
        "the absent-blob preservation read must not clear warm rejection \
         before a checked eviction succeeds"
    );

    failing.store(false, Ordering::Relaxed);
    client.lock_group_metadata(&group).await.invalidate().await;
    assert!(
        client.get_group_cache().get(&group).await.is_none(),
        "the healed checked eviction removes the entry"
    );
}

#[tokio::test]
async fn shared_custom_store_rejection_suppresses_sibling_client() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    const SHARED_GROUP: &str = "120363000000000994@g.us";
    let failing = Arc::new(AtomicBool::new(true));
    let store = Arc::new(FailingDeleteGroupCacheStore {
        entries: Arc::new(Mutex::new(std::collections::HashMap::new())),
        failing: failing.clone(),
    });
    async fn make_client(
        backend: Arc<dyn wacore::store::traits::Backend>,
        store: Arc<FailingDeleteGroupCacheStore>,
    ) -> (
        Arc<crate::Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let config = crate::cache_config::CacheConfig::default()
            .with_cache_stores(crate::cache_config::CacheStores::default().with_group_cache(store));
        crate::test_utils::create_iq_test_client_with_runtime_and_config(
            backend,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await
    }
    let backend = crate::test_utils::create_test_backend().await;
    let (client_a, transport_a) = make_client(backend.clone(), store.clone()).await;
    let (client_b, _transport_b) = make_client(backend, store).await;
    let group: Jid = SHARED_GROUP.parse().unwrap();
    client_a
        .get_group_cache()
        .insert(
            group.clone(),
            Arc::new(GroupRoutingInfo::new(
                vec![Jid::lid("100000000000101"), Jid::lid("100000000000102")],
                AddressingMode::Lid,
            )),
        )
        .await;
    assert!(
        client_b.get_group_cache().get(&group).await.is_some(),
        "both wrappers serve the same bytes from the shared custom store"
    );

    // Client A's contradictory PN Add fails its cache eviction and marks
    // the roster rejected in the shared store.
    client_a
        .process_node(Arc::new(participant_action_notification(
            SHARED_GROUP,
            "pn-add-shared-store",
            "add",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;
    drain_ack_witness(&client_a, &transport_a).await;
    assert_eq!(wire_ack_ids(&transport_a), ["witness-ack"]);

    assert!(
        client_b.get_group_cache().get(&group).await.is_some(),
        "the rejected bytes are still physically served by the shared store"
    );
    assert!(
        client_b
            .lock_group_metadata(&group)
            .await
            .current()
            .await
            .is_none(),
        "client B must suppress the roster client A rejected in the shared store"
    );
    assert!(
        client_a
            .lock_group_metadata(&group)
            .await
            .current()
            .await
            .is_none(),
        "client A suppresses its own rejected roster"
    );

    failing.store(false, Ordering::Relaxed);
    client_b
        .lock_group_metadata(&group)
        .await
        .invalidate()
        .await;
    assert!(
        client_a.get_group_cache().get(&group).await.is_none(),
        "the healed checked eviction from B removes the shared entry for A too"
    );
}

#[tokio::test]
async fn publish_cache_set_failure_keeps_superseded_warm_roster_suppressed() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    const PUBLISH_GROUP: &str = "120363000000000996@g.us";
    let failing = Arc::new(AtomicBool::new(false));
    let store = Arc::new(FailingSetGroupCacheStore {
        entries: Arc::new(Mutex::new(std::collections::HashMap::new())),
        failing: failing.clone(),
    });
    let config = crate::cache_config::CacheConfig::default()
        .with_cache_stores(crate::cache_config::CacheStores::default().with_group_cache(store));
    let (client, _transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        crate::test_utils::create_test_backend().await,
        Arc::new(crate::runtime_impl::TokioRuntime),
        config,
    )
    .await;
    let group: Jid = PUBLISH_GROUP.parse().unwrap();
    let old_participants = vec![Jid::lid("100000000000101"), Jid::lid("100000000000102")];
    let old = Arc::new(GroupRoutingInfo::new(
        old_participants.clone(),
        AddressingMode::Lid,
    ));
    client
        .persistence_manager
        .backend()
        .put_group_metadata(
            &group.to_string(),
            &serde_json::to_vec(old.as_ref()).unwrap(),
        )
        .await
        .unwrap();
    client.get_group_cache().insert(group.clone(), old).await;
    let fresh_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
    let fresh = Arc::new(GroupRoutingInfo::new(
        vec![fresh_pn.clone()],
        AddressingMode::Pn,
    ));

    failing.store(true, Ordering::Relaxed);
    let guard = client.lock_group_metadata(&group).await;
    guard.publish(Arc::clone(&fresh)).await;
    drop(guard);

    assert_eq!(
        persisted_participants(&client, &group).await,
        vec![fresh_pn.clone()],
        "the durable write of the fresh roster succeeded"
    );
    assert_eq!(
        client
            .get_group_cache()
            .get(&group)
            .await
            .unwrap()
            .participants,
        old_participants,
        "the failed cache set leaves the old entry physically in place"
    );
    assert!(
        client
            .lock_group_metadata(&group)
            .await
            .current()
            .await
            .is_none(),
        "the superseded warm roster stays suppressed until a cache \
         replacement is confirmed"
    );

    failing.store(false, Ordering::Relaxed);
    let guard = client.lock_group_metadata(&group).await;
    guard.publish(fresh).await;
    drop(guard);
    assert_eq!(
        client
            .lock_group_metadata(&group)
            .await
            .current()
            .await
            .unwrap()
            .participants,
        vec![fresh_pn],
        "the healed replacement clears the warm suppression"
    );
}

#[tokio::test]
async fn cancellation_during_forced_retirement_keeps_duty_after_refresh() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    for gate_method in ["delete_sender_key", "clear_sender_key_devices"] {
        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (_release_tx, release_rx) = async_channel::bounded(1);
        let gate_enabled = Arc::new(AtomicBool::new(false));
        probe.gate_method = match gate_method {
            "delete_sender_key" => "delete_sender_key",
            _ => "clear_sender_key_devices",
        };
        probe.gate_enabled = Some(gate_enabled.clone());
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let group: Jid = GROUP.parse().unwrap();
        let _departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
        let own_key = seed_local_sender_key(&client).await;
        let nonmatching_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
        seed_only_warm_sender_row(&client, &nonmatching_pn).await;

        gate_enabled.store(true, Ordering::Relaxed);
        let task = tokio::spawn({
            let client = client.clone();
            async move {
                client
                    .process_node(Arc::new(participant_action_notification(
                        GROUP,
                        "pn-remove-cancelled",
                        "remove",
                        &[PN_PARTICIPANT],
                        None,
                    )))
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("forced retirement must park at the gated operation")
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        gate_enabled.store(false, Ordering::Relaxed);
        assert!(transport.sent().is_empty());
        assert_eq!(group_events(&collector), 0);
        if gate_method == "delete_sender_key" {
            assert!(
                raw.get_sender_key(&own_key).await.unwrap().is_some(),
                "the gated key delete never executed"
            );
        } else {
            assert!(
                raw.get_sender_key(&own_key).await.unwrap().is_none(),
                "the key delete committed before the gated tracking reset"
            );
        }

        // A fresh compatible roster lands before the redelivery. The owed
        // retirement must survive it.
        let fresh = Arc::new(GroupRoutingInfo::new(
            vec![nonmatching_pn.clone()],
            AddressingMode::Pn,
        ));
        let guard = client.lock_group_metadata(&group).await;
        guard.publish(fresh).await;
        drop(guard);

        client
            .process_node(Arc::new(participant_action_notification(
                GROUP,
                "pn-remove-cancel-retry",
                "remove",
                &[PN_PARTICIPANT],
                None,
            )))
            .await;

        assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
        assert_sender_key_retired(&client).await;
        assert_events_and_acks(&collector, &transport, "pn-remove-cancel-retry", 1).await;
    }
}

#[tokio::test]
async fn forced_retirement_duty_survives_backend_reopen_without_refresh() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::AtomicBool;
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("delete_sender_key", failing.clone()));
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let _departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    let own_key = seed_local_sender_key(&client).await;
    client.persistence_manager.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while raw
            .load()
            .await
            .unwrap()
            .and_then(|device| device.lid)
            .is_none()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("device save must flush before the handle is dropped");
    let nonmatching_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
    seed_only_warm_sender_row(&client, &nonmatching_pn).await;

    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-reopen-first",
            "remove",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;

    drain_ack_witness(&client, &transport).await;
    assert_eq!(wire_ack_ids(&transport), ["witness-ack"]);
    assert!(raw.get_sender_key(&own_key).await.unwrap().is_some());
    assert!(
        raw.get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_some(),
        "the rejected blob remains as durable evidence"
    );
    drop(client);

    // A fresh handle over the same durable store: process-local duty and
    // marks are gone, the blob and warm row remain.
    let (mut probe, _) = ProbeBackend::new();
    probe.backend = raw.clone();
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();

    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-reopen-retry",
            "remove",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;

    assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
    assert_sender_key_retired(&client).await;
    assert_snapshot_absent(&client, &group).await;
    assert_events_and_acks(&collector, &transport, "pn-remove-reopen-retry", 1).await;
}

#[tokio::test]
async fn forced_retirement_duty_survives_reopen_after_refresh() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::AtomicBool;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    for (fail_reset, fail_intent, intent_fails_at_refresh) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, true, true),
    ] {
        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let failing = Arc::new(AtomicBool::new(!fail_reset));
        let intent_failing = Arc::new(AtomicBool::new(fail_intent));
        if fail_intent {
            // Both intent writes and the key deletion fail in the first
            // session, so no durable intent survives the reopen. The
            // refresh publish must re-record it from the rejected blob.
            probe.fail_before_method =
                Some(("put_group_retirement_intent", intent_failing.clone()));
            probe.fail_before_method_2 = Some(("delete_sender_key", failing.clone()));
        } else if !fail_reset {
            probe.fail_before_method = Some(("delete_sender_key", failing.clone()));
        }
        let (own_key, departed_lid) = {
            let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
            let collector = Arc::new(TestEventCollector::default());
            client.subscribe_handler(collector.clone()).detach();
            let group: Jid = GROUP.parse().unwrap();
            let departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
            let own_key = seed_local_sender_key(&client).await;
            let nonmatching_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
            seed_only_warm_sender_row(&client, &nonmatching_pn).await;
            if fail_reset {
                client
                    .persistence_manager
                    .fail_sender_key_device_clears_for_tests(true);
                client
                    .persistence_manager
                    .fail_sender_key_device_status_writes_for_tests(true);
            }
            client.persistence_manager.flush().await.unwrap();

            client
                .process_node(Arc::new(participant_action_notification(
                    GROUP,
                    "pn-remove-reopen-first",
                    "remove",
                    &[PN_PARTICIPANT],
                    None,
                )))
                .await;

            drain_ack_witness(&client, &transport).await;
            assert_eq!(wire_ack_ids(&transport), ["witness-ack"]);
            assert_eq!(group_events(&collector), 1);
            assert!(
                raw.get_group_metadata(&group.to_string())
                    .await
                    .unwrap()
                    .is_some(),
                "the rejected blob remains as durable evidence"
            );
            if fail_reset {
                assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
            } else {
                assert!(raw.get_sender_key(&own_key).await.unwrap().is_some());
            }
            (own_key, departed_lid)
            // client and its backend handle drop here.
        };

        let (mut probe, _) = ProbeBackend::new();
        probe.backend = raw.clone();
        if intent_fails_at_refresh {
            probe.fail_before_method =
                Some(("put_group_retirement_intent", intent_failing.clone()));
        }
        let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let group: Jid = GROUP.parse().unwrap();
        let nonmatching_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
        let fresh = Arc::new(GroupRoutingInfo::new(
            vec![nonmatching_pn.clone()],
            AddressingMode::Pn,
        ));
        let guard = client.lock_group_metadata(&group).await;
        if intent_fails_at_refresh {
            // Seed the old warm roster the fresh refresh would replace, so
            // the suppressed publish has a stale entry it must evict.
            let retained_lid: Jid = "987654321098760@lid".parse().unwrap();
            client
                .get_group_cache()
                .insert(
                    group.clone(),
                    Arc::new(GroupRoutingInfo::new(
                        vec![retained_lid, departed_lid.clone()],
                        AddressingMode::Lid,
                    )),
                )
                .await;
        }
        guard.publish(fresh.clone()).await;
        if intent_fails_at_refresh {
            assert!(
                persisted_participants(&client, &group)
                    .await
                    .contains(&departed_lid),
                "the rejected blob survives while intent writes keep failing"
            );
            assert!(
                client.get_group_cache().get(&group).await.is_none(),
                "the suppressed publish must evict the old warm roster \
                 while keeping the rejected blob as evidence"
            );
            intent_failing.store(false, std::sync::atomic::Ordering::Relaxed);
            guard.publish(fresh).await;
        }
        drop(guard);

        if fail_intent {
            assert!(
                raw.group_retirement_intent(&group.to_string())
                    .await
                    .unwrap()
                    .is_some(),
                "the refresh publish must record a durable retirement intent \
                 the reopened handle can find without any local flag"
            );
        }

        client
            .process_node(Arc::new(participant_action_notification(
                GROUP,
                "pn-remove-reopen-retry",
                "remove",
                &[PN_PARTICIPANT],
                None,
            )))
            .await;

        assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
        assert_sender_key_retired(&client).await;
        assert_eq!(
            persisted_participants(&client, &group).await,
            vec![nonmatching_pn]
        );
        assert_events_and_acks(&collector, &transport, "pn-remove-reopen-retry", 1).await;
    }
}

#[tokio::test]
async fn compatible_remove_retires_despite_intent_put_failure() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::AtomicBool;
    use wacore::libsignal::protocol::SenderKeyRecord;
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    use wacore::types::jid::JidExt;
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("put_group_retirement_intent", failing.clone()));
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    let own_lid_key = seed_local_sender_key(&client).await;
    let own_pn: Jid = "12025550101:3@s.whatsapp.net".parse().unwrap();
    client
        .persistence_manager
        .process_command(crate::store::commands::DeviceCommand::SetId(Some(
            own_pn.clone(),
        )))
        .await;
    let pn_name = SenderKeyName::from_parts(GROUP, own_pn.to_protocol_address().as_str());
    let pn_record = SenderKeyRecord::new_empty();
    raw.put_sender_key(pn_name.cache_key(), &pn_record.serialize().unwrap())
        .await
        .unwrap();
    client
        .signal_cache
        .put_sender_key(&pn_name, pn_record)
        .await;
    client
        .set_sender_key_status_for_devices(GROUP, &[departed_lid], true, false)
        .await
        .unwrap();

    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "lid-remove-put-fails",
            "remove",
            &[LID_PARTICIPANT],
            None,
        )))
        .await;

    let retained: Jid = "987654321098760@lid".parse().unwrap();
    assert_eq!(
        persisted_participants(&client, &group).await,
        vec![retained.clone()]
    );
    let cached = client.get_group_cache().get(&group).await.unwrap();
    assert_eq!(cached.participants, vec![retained]);
    assert!(
        raw.get_sender_key(&own_lid_key).await.unwrap().is_none(),
        "the LID own chain must be retired despite the intent put failure"
    );
    assert!(
        raw.get_sender_key(pn_name.cache_key())
            .await
            .unwrap()
            .is_none(),
        "the PN own chain must be retired despite the intent put failure"
    );
    assert_sender_key_retired(&client).await;
    // The intent write failed even though rotation landed, so the ACK
    // stays withheld until a redelivery records the intent durably.
    drain_ack_witness(&client, &transport).await;
    assert!(
        !wire_ack_ids(&transport)
            .iter()
            .any(|id| id == "lid-remove-put-fails"),
        "no ACK while the retirement intent is unrecorded"
    );
    failing.store(false, std::sync::atomic::Ordering::Relaxed);
    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "lid-remove-put-fails",
            "remove",
            &[LID_PARTICIPANT],
            None,
        )))
        .await;
    crate::test_utils::poll_until("redelivery ack written", || {
        wire_ack_ids(&transport)
            .iter()
            .any(|id| id == "lid-remove-put-fails")
    })
    .await;
    assert_eq!(
        wire_ack_ids(&transport)
            .iter()
            .filter(|id| **id == "lid-remove-put-fails")
            .count(),
        1,
        "redelivery ACKs once the intent records and rotation replays"
    );
}

#[tokio::test]
async fn recovery_remove_evicts_and_retires_despite_intent_put_failure() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::AtomicBool;
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("put_group_retirement_intent", failing.clone()));
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let _departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    let own_key = seed_local_sender_key(&client).await;
    let nonmatching_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
    seed_only_warm_sender_row(&client, &nonmatching_pn).await;

    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-put-fails",
            "remove",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;

    assert!(
        client.get_group_cache().get(&group).await.is_none(),
        "eviction must not be blocked by the intent put failure"
    );
    assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
    assert_sender_key_retired(&client).await;
    assert!(
        raw.get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_some(),
        "the rejected blob remains as evidence while the intent is unrecorded"
    );
    // The intent write failed even though eviction and rotation landed,
    // so the ACK stays withheld until redelivery records the intent.
    drain_ack_witness(&client, &transport).await;
    assert!(
        !wire_ack_ids(&transport)
            .iter()
            .any(|id| id == "pn-remove-put-fails"),
        "no ACK while the retirement intent is unrecorded"
    );
    failing.store(false, std::sync::atomic::Ordering::Relaxed);
    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-put-fails",
            "remove",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;
    crate::test_utils::poll_until("redelivery ack written", || {
        wire_ack_ids(&transport)
            .iter()
            .any(|id| id == "pn-remove-put-fails")
    })
    .await;
    assert_eq!(
        wire_ack_ids(&transport)
            .iter()
            .filter(|id| **id == "pn-remove-put-fails")
            .count(),
        1,
        "redelivery ACKs once the intent records and rotation replays"
    );
    assert_snapshot_absent(&client, &group).await;
}

#[tokio::test]
async fn cancellation_during_intent_put_keeps_duty_after_refresh() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let (release_tx, release_rx) = async_channel::bounded(1);
    let gate_enabled = Arc::new(AtomicBool::new(false));
    probe.gate_method = "put_group_retirement_intent";
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let _departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    let own_key = seed_local_sender_key(&client).await;
    let nonmatching_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
    seed_only_warm_sender_row(&client, &nonmatching_pn).await;

    gate_enabled.store(true, Ordering::Relaxed);
    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_node(Arc::new(participant_action_notification(
                    GROUP,
                    "pn-remove-cancelled-put",
                    "remove",
                    &[PN_PARTICIPANT],
                    None,
                )))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("intent put must park at the gate")
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    gate_enabled.store(false, Ordering::Relaxed);
    assert!(transport.sent().is_empty());
    assert_eq!(group_events(&collector), 0);
    drop(release_tx);

    let fresh = Arc::new(GroupRoutingInfo::new(
        vec![nonmatching_pn.clone()],
        AddressingMode::Pn,
    ));
    let guard = client.lock_group_metadata(&group).await;
    guard.publish(fresh).await;
    drop(guard);

    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "pn-remove-cancel-retry",
            "remove",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;

    assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
    assert_sender_key_retired(&client).await;
    assert_events_and_acks(&collector, &transport, "pn-remove-cancel-retry", 1).await;
}

#[tokio::test]
async fn recovery_evicts_before_intent_put_and_reuses_its_token() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let (release_tx, release_rx) = async_channel::bounded(1);
    let gate_enabled = Arc::new(AtomicBool::new(false));
    probe.gate_method = "put_group_retirement_intent";
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let _departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    let own_key = seed_local_sender_key(&client).await;
    let nonmatching_pn: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
    seed_only_warm_sender_row(&client, &nonmatching_pn).await;

    gate_enabled.store(true, Ordering::Relaxed);
    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_node(Arc::new(participant_action_notification(
                    GROUP,
                    "pn-remove-evict-first",
                    "remove",
                    &[PN_PARTICIPANT],
                    None,
                )))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("intent put must park at the gate")
        .unwrap();
    assert!(
        client.get_group_cache().get(&group).await.is_none(),
        "the rejected warm roster must be evicted before the intent write await"
    );
    assert!(
        raw.get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_some(),
        "the persisted blob remains as evidence while the put is pending"
    );
    release_tx.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    gate_enabled.store(false, Ordering::Relaxed);

    assert!(raw.get_sender_key(&own_key).await.unwrap().is_none());
    assert_sender_key_retired(&client).await;
    assert_snapshot_absent(&client, &group).await;
    assert_events_and_acks(&collector, &transport, "pn-remove-evict-first", 1).await;
}

#[tokio::test]
async fn add_recovery_suppresses_roster_before_preservation_read() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let (release_tx, release_rx) = async_channel::bounded(1);
    let gate_enabled = Arc::new(AtomicBool::new(false));
    probe.gate_method = "get_group_metadata";
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let _departed_lid = seed_two_member_snapshot(&client, &group, AddressingMode::Lid).await;
    let own_key = seed_local_sender_key(&client).await;

    gate_enabled.store(true, Ordering::Relaxed);
    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .process_node(Arc::new(participant_action_notification(
                    GROUP,
                    "pn-add-gated-read",
                    "add",
                    &[PN_PARTICIPANT],
                    None,
                )))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("the preservation read must park at the gate")
        .unwrap();
    assert!(
        client.get_group_cache().get(&group).await.is_some(),
        "the warm entry is still physically present while the read is parked"
    );
    assert!(
        raw.get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_some(),
        "the rejected blob remains intact while the read is parked"
    );
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    gate_enabled.store(false, Ordering::Relaxed);
    drop(release_tx);
    assert!(
        client
            .lock_group_metadata(&group)
            .await
            .current()
            .await
            .is_none(),
        "cancellation during the preservation read leaves the roster suppressed"
    );
    assert!(
        raw.get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .is_some(),
        "the rejected blob remains intact after the cancelled read"
    );

    client
        .process_node(Arc::new(participant_action_notification(
            GROUP,
            "pn-add-gated-read",
            "add",
            &[PN_PARTICIPANT],
            None,
        )))
        .await;

    assert_events_and_acks(&collector, &transport, "pn-add-gated-read", 1).await;
    assert_snapshot_absent(&client, &group).await;
    assert!(
        raw.group_retirement_intent(&group.to_string())
            .await
            .unwrap()
            .is_some(),
        "the intent is recorded before the rejected blob is discarded"
    );
    assert!(
        raw.get_sender_key(&own_key).await.unwrap().is_some(),
        "the Add recovery path does not itself rotate the own sender key"
    );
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

const MODIFY_OLD: &str = "12025550109@s.whatsapp.net";
const MODIFY_NEW: &str = "12025550110@s.whatsapp.net";
const MODIFY_OTHER: &str = "12025550101@s.whatsapp.net";

fn modify_notification(
    group: &str,
    id: &str,
    author: Option<&str>,
    author_pn: Option<&str>,
    lid_addressing: bool,
    newcomers: &[(&str, Option<&str>)],
    raw_extra: Option<&'static str>,
) -> wacore_binary::node::Node {
    let mut notification = NodeBuilder::new("notification")
        .attr("type", "w:gp2")
        .attr("from", group)
        .attr("id", id)
        .attr("t", "1773519041");
    if lid_addressing {
        notification = notification.attr("addressing_mode", "lid");
    }
    if let Some(author) = author {
        notification = notification.attr("participant", author);
    }
    if let Some(author_pn) = author_pn {
        notification = notification.attr("participant_pn", author_pn);
    }
    let mut participants: Vec<wacore_binary::node::Node> = newcomers
        .iter()
        .map(|(jid, phone_number)| {
            let mut participant = NodeBuilder::new("participant").attr("jid", *jid);
            if let Some(phone_number) = phone_number {
                participant = participant.attr("phone_number", *phone_number);
            }
            participant.build()
        })
        .collect();
    if raw_extra == Some("malformed") {
        participants.push(NodeBuilder::new("participant").build());
    }
    let mut children = vec![NodeBuilder::new("modify").children(participants).build()];
    if let Some(tag) = raw_extra.filter(|tag| *tag != "malformed") {
        children.push(NodeBuilder::new(tag).build());
    }
    notification.children(children).build()
}

fn jids(values: &[&str]) -> Vec<Jid> {
    values.iter().map(|v| v.parse().unwrap()).collect()
}

async fn seed_snapshot(
    client: &crate::Client,
    group: &Jid,
    info: Arc<wacore::client::context::GroupRoutingInfo>,
    warm: bool,
) {
    let blob = serde_json::to_vec(info.as_ref()).unwrap();
    client
        .persistence_manager
        .backend()
        .put_group_metadata(&group.to_string(), &blob)
        .await
        .unwrap();
    if warm {
        client.get_group_cache().insert(group.clone(), info).await;
    }
}

async fn persisted_routing(
    client: &crate::Client,
    group: &Jid,
) -> Option<wacore::client::context::GroupRoutingInfo> {
    let blob = client
        .persistence_manager
        .backend()
        .get_group_metadata(&group.to_string())
        .await
        .unwrap()?;
    Some(serde_json::from_slice(&blob).unwrap())
}

async fn assert_roster(client: &crate::Client, group: &Jid, expected: &[&str]) {
    let expected = jids(expected);
    assert_eq!(
        client
            .get_group_cache()
            .get(group)
            .await
            .expect("snapshot must be warm")
            .participants,
        expected
    );
    assert_eq!(
        persisted_routing(client, group)
            .await
            .expect("blob must exist")
            .participants,
        expected
    );
}

async fn assert_invalidated(client: &crate::Client, group: &Jid) {
    assert!(client.get_group_cache().get(group).await.is_none());
    assert!(persisted_routing(client, group).await.is_none());
}

async fn wait_wire_nodes(
    transport: &crate::transport::mock::CapturingMockTransport,
    at_least: usize,
) -> Vec<OwnedNodeRef> {
    tokio::time::timeout(Duration::from_secs(5), async {
        while transport.sent().len() < at_least {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("expected wire frames");
    let frames = transport.sent();
    crate::test_utils::decrypt_wire_frames(&frames, &[0; 32])
        .iter()
        .map(|plaintext| {
            let unpacked = wacore_binary::util::unpack(plaintext).unwrap();
            OwnedNodeRef::new(unpacked.into_owned()).unwrap()
        })
        .collect()
}

async fn assert_single_ack(transport: &crate::transport::mock::CapturingMockTransport, id: &str) {
    let frames = wait_wire_nodes(transport, 1).await;
    assert_eq!(frames.len(), 1, "expected exactly one wire frame");
    assert_eq!(frames[0].tag(), "ack");
    assert_eq!(
        frames[0].get().attrs().optional_string("id").as_deref(),
        Some(id)
    );
}

fn own_pn_jid() -> Jid {
    "12025550100@s.whatsapp.net".parse().unwrap()
}

async fn seed_own_sender_key(client: &crate::Client, group: &str, member: &Jid) {
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    use wacore::types::jid::JidExt;

    let own = own_pn_jid();
    client
        .persistence_manager
        .process_command(crate::store::commands::DeviceCommand::SetId(Some(
            own.clone(),
        )))
        .await;
    client
        .set_sender_key_status_for_devices(group, std::slice::from_ref(member), true, false)
        .await
        .unwrap();
    let sk_name = SenderKeyName::from_parts(group, own.to_protocol_address().as_str());
    client
        .signal_cache
        .put_sender_key(
            &sk_name,
            wacore::libsignal::protocol::SenderKeyRecord::new_empty(),
        )
        .await;
    assert!(
        !client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap()
            .is_empty()
    );
}

async fn assert_own_sender_key_rotated(client: &crate::Client, group: &str) {
    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    use wacore::types::jid::JidExt;

    let own = own_pn_jid();
    let sk_name = SenderKeyName::from_parts(group, own.to_protocol_address().as_str());
    assert!(
        client
            .signal_cache
            .get_sender_key(&sk_name, &*client.persistence_manager.backend())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn modify_warm_pn_patch_avoids_query() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let info = Arc::new(GroupRoutingInfo::new(
        jids(&[MODIFY_OLD, MODIFY_OTHER]),
        AddressingMode::Pn,
    ));
    seed_snapshot(&client, &group, info, true).await;
    seed_own_sender_key(&client, GROUP, &MODIFY_OLD.parse().unwrap()).await;

    let notif = modify_notification(
        GROUP,
        "modify-warm-1",
        Some(MODIFY_OLD),
        None,
        false,
        &[(MODIFY_NEW, None)],
        None,
    );
    client.process_node(node_to_owned_ref(&notif)).await;

    assert_eq!(group_events(&collector), 1);
    assert_roster(&client, &group, &[MODIFY_OTHER, MODIFY_NEW]).await;
    assert_single_ack(&transport, "modify-warm-1").await;
    assert_own_sender_key_rotated(&client, GROUP).await;
    let frames_before = transport.sent().len();
    let routing = client.groups().routing_info(&group).await.unwrap();
    assert_eq!(routing.participants, jids(&[MODIFY_OTHER, MODIFY_NEW]));
    assert_eq!(transport.sent().len(), frames_before);
}

#[tokio::test]
async fn failed_modify_read_blocks_peer_retries() {
    check_failed_peer_read(PeerReadFailure::Modify).await;
}

#[tokio::test]
async fn failed_remove_read_retires_before_redelivery() {
    check_failed_peer_read(PeerReadFailure::Remove).await;
}

#[tokio::test]
async fn stalled_peer_read_releases_the_lane_and_retires_on_remove() {
    check_failed_peer_read(PeerReadFailure::StalledRemove).await;
}

#[tokio::test]
async fn cold_remove_timeout_retires_and_keeps_the_peer_veto_after_an_add() {
    check_failed_peer_read(PeerReadFailure::ColdTimeout).await;
}

#[tokio::test]
async fn retiring_during_a_peer_read_leaves_the_sender_key_untouched() {
    check_failed_peer_read(PeerReadFailure::RetiredRemove).await;
}

#[tokio::test]
async fn cancelled_peer_read_keeps_removal_pending_across_an_add() {
    check_failed_peer_read(PeerReadFailure::CancelledRemove).await;
}

enum PeerReadFailure {
    Modify,
    Remove,
    StalledRemove,
    CancelledRemove,
    RetiredRemove,
    ColdTimeout,
}

async fn check_failed_peer_read(failure: PeerReadFailure) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(AtomicBool::new(false));
    let (release, gate) = async_channel::bounded(1);
    let (entered, seen) = async_channel::bounded(1);
    let stall = matches!(
        failure,
        PeerReadFailure::StalledRemove | PeerReadFailure::ColdTimeout
    );
    let retire = matches!(failure, PeerReadFailure::RetiredRemove);
    let cold = matches!(failure, PeerReadFailure::ColdTimeout);
    if stall || retire || matches!(failure, PeerReadFailure::CancelledRemove) {
        probe.gate_method = "get_group_metadata";
        probe.gate_enabled = Some(failing.clone());
        probe.gate_once = true;
        probe.gate = Some(gate);
        probe.entered = Some(entered);
    } else {
        probe.fail_before_method = Some(("get_group_metadata", failing.clone()));
    }
    let backend = Arc::new(probe);
    let (client, transport) = create_iq_test_client_with_backend(backend.clone()).await;
    let peer = crate::test_utils::create_test_client_with_backend(backend).await;
    let group: Jid = GROUP.parse().unwrap();
    let member: Jid = MODIFY_OLD.parse().unwrap();
    let other: Jid = MODIFY_OTHER.parse().unwrap();
    let old = Arc::new(GroupRoutingInfo::new(
        vec![member.clone(), other.clone()],
        AddressingMode::Pn,
    ));
    seed_snapshot(&client, &group, old.clone(), !cold).await;
    peer.get_group_cache()
        .insert(group.clone(), old.clone())
        .await;
    seed_own_sender_key(&client, GROUP, &member).await;
    let warm = if cold {
        old
    } else {
        let guard = peer.lock_group_membership_change(&group, None, true).await;
        let mut loaded = guard.current_or_persisted().await.unwrap().unwrap();
        loaded
            .info_mut()
            .remove_participants(&[other.user.as_str()]);
        guard.publish_patch_scoped(loaded, None).await.unwrap();
        guard.current().await.unwrap()
    };
    assert!(
        peer.groups()
            .retry_membership_agrees(&group, &warm, &member)
            .await
    );
    let notification = if matches!(failure, PeerReadFailure::Modify) {
        node_to_owned_ref(&modify_notification(
            GROUP,
            "migration",
            Some(MODIFY_OLD),
            None,
            false,
            &[(MODIFY_NEW, None)],
            None,
        ))
    } else {
        Arc::new(participant_action_notification(
            GROUP,
            "departure",
            "remove",
            &[(MODIFY_OLD, None, None)],
            None,
        ))
    };
    failing.store(true, Ordering::Release);
    if retire || matches!(failure, PeerReadFailure::CancelledRemove) {
        let task = tokio::spawn({
            let client = client.clone();
            async move { client.process_node(notification).await }
        });
        tokio::time::timeout(Duration::from_secs(5), seen.recv())
            .await
            .unwrap()
            .unwrap();
        if retire {
            client.advance_generation_for_test(1, Ordering::AcqRel);
            release.send(()).await.unwrap();
            task.await.unwrap();
            assert!(
                client
                    .persistence_manager
                    .get_sender_key_devices(GROUP)
                    .await
                    .unwrap()
                    .iter()
                    .any(|(_, warm)| *warm)
            );
            assert!(
                client
                    .persistence_manager
                    .backend()
                    .group_retirement_intent(GROUP)
                    .await
                    .unwrap()
                    .is_none()
            );
        } else {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        }
    } else {
        tokio::time::pause();
        tokio::time::timeout(
            crate::send::OWNED_MARKING_WAIT + Duration::from_secs(1),
            client.process_node(notification),
        )
        .await
        .expect("the patch read must release the group lock");
        if stall {
            seen.try_recv().expect("storage read reached the gate");
        }
        tokio::time::resume();
        assert_own_sender_key_rotated(&client, GROUP).await;
    }
    failing.store(false, Ordering::Release);
    assert!(transport.sent().is_empty());
    assert!(
        !peer
            .groups()
            .retry_membership_agrees(&group, &warm, &member)
            .await
    );
    let guard = client
        .lock_group_membership_change(&group, None, true)
        .await;
    assert!(guard.current().await.is_none());
    let mut base = guard.current_or_persisted().await.unwrap().unwrap();
    base.info_mut()
        .add_participants([(&Jid::pn("1555000601"), None)]);
    guard.publish_patch_scoped(base, None).await.unwrap();
    drop(guard);
    assert!(
        !peer
            .groups()
            .retry_membership_agrees(&group, &warm, &member)
            .await,
        "an unrelated addition cannot confirm the outstanding membership change"
    );
}

#[tokio::test]
async fn modify_preserves_a_removal_committed_by_another_client() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let backend = crate::test_utils::create_test_backend().await;
    let (client, transport) = create_iq_test_client_with_backend(backend.clone()).await;
    let peer = crate::test_utils::create_test_client_with_backend(backend).await;
    let group: Jid = GROUP.parse().unwrap();
    let old = Arc::new(GroupRoutingInfo::new(
        jids(&[MODIFY_OLD, MODIFY_OTHER]),
        AddressingMode::Pn,
    ));
    seed_snapshot(&client, &group, old, true).await;
    seed_own_sender_key(&client, GROUP, &MODIFY_OLD.parse().unwrap()).await;
    {
        let guard = peer.lock_group_membership_change(&group, None, true).await;
        let mut loaded = guard.current_or_persisted().await.unwrap().unwrap();
        let other: Jid = MODIFY_OTHER.parse().unwrap();
        loaded
            .info_mut()
            .remove_participants(&[other.user.as_str()]);
        guard.publish_patch_scoped(loaded, None).await.unwrap();
    }
    assert_eq!(
        persisted_routing(&client, &group)
            .await
            .unwrap()
            .participants,
        jids(&[MODIFY_OLD])
    );
    let notif = modify_notification(
        GROUP,
        "modify-peer",
        Some(MODIFY_OLD),
        None,
        false,
        &[(MODIFY_NEW, None)],
        None,
    );
    client.process_node(node_to_owned_ref(&notif)).await;
    assert_single_ack(&transport, "modify-peer").await;
    assert_roster(&client, &group, &[MODIFY_NEW]).await;
    assert_own_sender_key_rotated(&client, GROUP).await;
}

#[tokio::test]
async fn modify_cold_snapshot_is_invalidated_not_promoted() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let corrupt_group_str = "120363000000000099@g.us";
    let corrupt_group: Jid = corrupt_group_str.parse().unwrap();
    let info = Arc::new(GroupRoutingInfo::new(
        jids(&[MODIFY_OLD, MODIFY_OTHER]),
        AddressingMode::Pn,
    ));
    seed_snapshot(&client, &group, info, false).await;
    client
        .persistence_manager
        .backend()
        .put_group_metadata(&corrupt_group.to_string(), b"not-json")
        .await
        .unwrap();
    seed_own_sender_key(&client, GROUP, &MODIFY_OLD.parse().unwrap()).await;
    seed_own_sender_key(&client, corrupt_group_str, &MODIFY_OLD.parse().unwrap()).await;

    for (group_str, group_jid, id) in [
        (GROUP, &group, "modify-cold-1"),
        (corrupt_group_str, &corrupt_group, "modify-cold-2"),
    ] {
        let notif = modify_notification(
            group_str,
            id,
            Some(MODIFY_OLD),
            None,
            false,
            &[(MODIFY_NEW, None)],
            None,
        );
        client.process_node(node_to_owned_ref(&notif)).await;
        assert_invalidated(&client, group_jid).await;
        assert_own_sender_key_rotated(&client, group_str).await;
    }
    assert_eq!(group_events(&collector), 2);
    let frames = wait_wire_nodes(&transport, 2).await;
    assert_eq!(frames.len(), 2);
    assert!(frames.iter().all(|f| f.tag() == "ack"));
}

async fn check_modify_invalidates(
    name: &str,
    author: Option<&str>,
    newcomers: &[(&str, Option<&str>)],
    raw_extra: Option<&'static str>,
) {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group: Jid = GROUP.parse().unwrap();
    let info = Arc::new(GroupRoutingInfo::new(
        jids(&[MODIFY_OLD, MODIFY_OTHER]),
        AddressingMode::Pn,
    ));
    seed_snapshot(&client, &group, info, true).await;
    seed_own_sender_key(&client, GROUP, &MODIFY_OLD.parse().unwrap()).await;

    let notif = modify_notification(
        GROUP,
        "modify-fallback-1",
        author,
        None,
        false,
        newcomers,
        raw_extra,
    );
    client.process_node(node_to_owned_ref(&notif)).await;

    assert_eq!(group_events(&collector), 1, "{name} must emit its event");
    assert_invalidated(&client, &group).await;
    assert_single_ack(&transport, "modify-fallback-1").await;
    assert_own_sender_key_rotated(&client, GROUP).await;
}

#[tokio::test]
async fn modify_shape_fallbacks_invalidate() {
    let cases = [
        ("missing author", None, vec![(MODIFY_NEW, None)], None),
        (
            "multiple participants",
            Some(MODIFY_OLD),
            vec![(MODIFY_NEW, None), ("12025550102@s.whatsapp.net", None)],
            None,
        ),
        (
            "valid plus malformed child",
            Some(MODIFY_OLD),
            vec![(MODIFY_NEW, None)],
            Some("malformed"),
        ),
        (
            "incomplete marker",
            Some(MODIFY_OLD),
            vec![(MODIFY_NEW, None)],
            Some("missing_participant_identification"),
        ),
    ];
    for (name, author, newcomers, raw_extra) in cases {
        check_modify_invalidates(name, author, &newcomers, raw_extra).await;
    }
    check_modify_invalidates("no participants", Some(MODIFY_OLD), &[], None).await;
}

#[tokio::test]
async fn redelivered_lid_modify_never_regresses_to_an_older_phone() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, _) = create_iq_test_client().await;
    let group_str = "120363000000000003@g.us";
    let group: Jid = group_str.parse().unwrap();
    let (lid_a, lid_b, lid_o) = (
        "100000000000021@lid",
        "100000000000022@lid",
        "100000000000023@lid",
    );
    let (pn1, pn2, pn3) = (
        "12025550131@s.whatsapp.net",
        "12025550132@s.whatsapp.net",
        "12025550133@s.whatsapp.net",
    );
    let mappings = std::collections::HashMap::from([
        (
            lid_a.parse::<Jid>().unwrap().user,
            pn1.parse::<Jid>().unwrap(),
        ),
        (
            lid_o.parse::<Jid>().unwrap().user,
            MODIFY_OTHER.parse::<Jid>().unwrap(),
        ),
    ]);
    let info = Arc::new(GroupRoutingInfo::with_lid_to_pn_map(
        jids(&[lid_a, lid_o]),
        AddressingMode::Lid,
        mappings,
    ));
    seed_snapshot(&client, &group, info, true).await;

    for (author, author_pn, newcomer, phone) in [
        (lid_a, Some(pn1), lid_b, Some(pn2)),
        (lid_b, Some(pn2), lid_b, Some(pn3)),
        (lid_a, Some(pn1), lid_b, Some(pn2)),
    ] {
        let notif = modify_notification(
            group_str,
            "modify-lid-sequence",
            Some(author),
            author_pn,
            true,
            &[(newcomer, phone)],
            None,
        );
        client.process_node(node_to_owned_ref(&notif)).await;
    }

    let cached = client.get_group_cache().get(&group).await.unwrap();
    assert_eq!(cached.participants, jids(&[lid_o, lid_b]));
    let lid_b_jid: Jid = lid_b.parse().unwrap();
    assert_eq!(
        cached.phone_jid_for_lid_user(&lid_b_jid.user),
        Some(&pn3.parse::<Jid>().unwrap()),
        "redelivery of the older modify must not regress the phone mapping"
    );
    assert_eq!(
        persisted_routing(&client, &group)
            .await
            .unwrap()
            .phone_jid_for_lid_user(&lid_b_jid.user),
        Some(&pn3.parse::<Jid>().unwrap())
    );
}

#[tokio::test]
async fn modify_put_failure_rotates_withholds_ack_then_redelivery_persists() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("put_group_metadata", failing.clone()));
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let group: Jid = GROUP.parse().unwrap();
    let info = Arc::new(GroupRoutingInfo::new(
        jids(&[MODIFY_OLD, MODIFY_OTHER]),
        AddressingMode::Pn,
    ));
    raw.put_group_metadata(
        &group.to_string(),
        &serde_json::to_vec(info.as_ref()).unwrap(),
    )
    .await
    .unwrap();
    client.get_group_cache().insert(group.clone(), info).await;
    seed_own_sender_key(&client, GROUP, &MODIFY_OLD.parse().unwrap()).await;

    let notif = modify_notification(
        GROUP,
        "modify-put-fail-1",
        Some(MODIFY_OLD),
        None,
        false,
        &[(MODIFY_NEW, None)],
        None,
    );
    let mut cancelled = false;
    let handled = NotificationHandler
        .handle(client.clone(), node_to_owned_ref(&notif), &mut cancelled)
        .await;
    assert!(handled && cancelled, "put failure must withhold the ACK");
    assert_own_sender_key_rotated(&client, GROUP).await;
    assert_eq!(
        client
            .get_group_cache()
            .get(&group)
            .await
            .unwrap()
            .participants,
        jids(&[MODIFY_OTHER, MODIFY_NEW]),
        "publish caches the patch even when the put fails"
    );
    assert_eq!(
        persisted_routing(&client, &group)
            .await
            .unwrap()
            .participants,
        jids(&[MODIFY_OLD, MODIFY_OTHER]),
        "failed put must leave the old blob in place"
    );

    failing.store(false, Ordering::SeqCst);
    let redelivered = modify_notification(
        GROUP,
        "modify-put-fail-2",
        Some(MODIFY_OLD),
        None,
        false,
        &[(MODIFY_NEW, None)],
        None,
    );
    client.process_node(node_to_owned_ref(&redelivered)).await;
    assert_eq!(
        persisted_routing(&client, &group)
            .await
            .unwrap()
            .participants,
        jids(&[MODIFY_OTHER, MODIFY_NEW]),
        "redelivery must republish the already patched snapshot"
    );
    assert_single_ack(&transport, "modify-put-fail-2").await;
}

#[tokio::test]
async fn modify_replace_hides_stale_roster_during_parked_put() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let (release_tx, release_rx) = async_channel::bounded(1);
    probe.gate_method = "after:put_group_metadata";
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let group: Jid = GROUP.parse().unwrap();
    let info = Arc::new(GroupRoutingInfo::new(
        jids(&[MODIFY_OLD, MODIFY_OTHER]),
        AddressingMode::Pn,
    ));
    raw.put_group_metadata(
        &group.to_string(),
        &serde_json::to_vec(info.as_ref()).unwrap(),
    )
    .await
    .unwrap();
    client.get_group_cache().insert(group.clone(), info).await;
    seed_own_sender_key(&client, GROUP, &MODIFY_OLD.parse().unwrap()).await;

    let notif = modify_notification(
        GROUP,
        "modify-parked-1",
        Some(MODIFY_OLD),
        None,
        false,
        &[(MODIFY_NEW, None)],
        None,
    );
    let modify_task = tokio::spawn({
        let client = client.clone();
        async move { client.process_node(node_to_owned_ref(&notif)).await }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .unwrap()
        .unwrap();

    let lock = client.group_distribution_locks.get(&group).await.unwrap();
    let baseline = Arc::strong_count(&lock);
    let routing_task = tokio::spawn({
        let client = client.clone();
        let group = group.clone();
        async move { client.groups().routing_info(&group).await }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    assert!(
        !routing_task.is_finished(),
        "routing must not return the stale roster while the put is parked"
    );
    release_tx.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), modify_task)
        .await
        .unwrap()
        .unwrap();

    let iq_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frames = wait_wire_nodes(&transport, 2).await;
            if let Some(frame) = frames.iter().find(|frame| frame.tag() == "iq") {
                return frame
                    .get()
                    .attrs()
                    .optional_string("id")
                    .expect("an IQ carries an id")
                    .into_owned();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("routing should send its phash query after the lane frees");
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .attr("id", iq_id.as_str())
        .attr("from", GROUP)
        .build();
    crate::test_utils::answer_iq(&client, &iq_id, &response).await;
    let routing = tokio::time::timeout(Duration::from_secs(5), routing_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(routing.participants, jids(&[MODIFY_OTHER, MODIFY_NEW]));
    assert_own_sender_key_rotated(&client, GROUP).await;

    let frames_before = transport.sent().len();
    let next = client.groups().routing_info(&group).await.unwrap();
    assert_eq!(next.participants, jids(&[MODIFY_OTHER, MODIFY_NEW]));
    assert_eq!(
        transport.sent().len(),
        frames_before,
        "next lookup must send no IQ"
    );
    let frames = wait_wire_nodes(&transport, frames_before).await;
    assert_eq!(frames.len(), frames_before);
    assert!(frames.iter().filter(|f| f.tag() == "ack").count() == 1);
}

struct GatedGroupCacheStore {
    entries: Mutex<std::collections::HashMap<(String, String), Vec<u8>>>,
    gate: Mutex<Option<(async_channel::Sender<()>, async_channel::Receiver<()>)>>,
}

#[async_trait::async_trait]
impl crate::cache_store::CacheStore for GatedGroupCacheStore {
    async fn get(
        &self,
        namespace: &str,
        key: &str,
    ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .get(&(namespace.to_string(), key.to_string()))
            .cloned())
    }

    async fn set(
        &self,
        namespace: &str,
        key: &str,
        value: &[u8],
        _ttl: Option<Duration>,
    ) -> crate::cache_store::CacheResult<()> {
        self.entries
            .lock()
            .unwrap()
            .insert((namespace.to_string(), key.to_string()), value.to_vec());
        Ok(())
    }

    async fn delete(&self, namespace: &str, key: &str) -> crate::cache_store::CacheResult<()> {
        let gate = if namespace == "group" {
            self.gate.lock().unwrap().take()
        } else {
            None
        };
        if let Some((entered, release)) = gate {
            entered.send(()).await.expect("eviction gate entered");
            release.recv().await.expect("eviction gate release");
        }
        self.entries
            .lock()
            .unwrap()
            .remove(&(namespace.to_string(), key.to_string()));
        Ok(())
    }

    async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
        self.entries
            .lock()
            .unwrap()
            .retain(|(ns, _), _| ns != namespace);
        Ok(())
    }
}

async fn seed_warm_lid_phone_case(client: &crate::Client, group_str: &str) -> (Jid, Jid, Jid) {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let group: Jid = group_str.parse().unwrap();
    let lid_a: Jid = "100000000000031@lid".parse().unwrap();
    let lid_o: Jid = "100000000000032@lid".parse().unwrap();
    let mappings = std::collections::HashMap::from([
        (
            lid_a.user.clone(),
            "12025550141@s.whatsapp.net".parse::<Jid>().unwrap(),
        ),
        (lid_o.user.clone(), MODIFY_OTHER.parse::<Jid>().unwrap()),
    ]);
    let info = Arc::new(GroupRoutingInfo::with_lid_to_pn_map(
        vec![lid_a.clone(), lid_o.clone()],
        AddressingMode::Lid,
        mappings,
    ));
    seed_snapshot(client, &group, info, true).await;
    seed_own_sender_key(client, group_str, &lid_a).await;
    (group, lid_a, lid_o)
}

fn same_lid_phone_modify(group_str: &str, id: &str) -> wacore_binary::node::Node {
    modify_notification(
        group_str,
        id,
        Some("100000000000031@lid"),
        Some("12025550141@s.whatsapp.net"),
        true,
        &[("100000000000031@lid", Some("12025550142@s.whatsapp.net"))],
        None,
    )
}

#[tokio::test]
async fn modify_retirement_before_admission_has_no_effects() {
    use std::sync::atomic::Ordering;

    let (client, transport) = create_iq_test_client().await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group_str = "120363000000000004@g.us";
    let (group, lid_a, lid_o) = seed_warm_lid_phone_case(&client, group_str).await;

    let metadata = client.lock_group_metadata(&group).await;
    let lock = client.group_distribution_locks.get(&group).await.unwrap();
    let baseline = Arc::strong_count(&lock);
    let notif = same_lid_phone_modify(group_str, "modify-retire-before-1");
    let task = tokio::spawn({
        let client = client.clone();
        async move { client.process_node(node_to_owned_ref(&notif)).await }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client.advance_generation_for_test(1, Ordering::AcqRel);
    drop(metadata);
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();

    let cached = client
        .get_group_cache()
        .get(&group)
        .await
        .expect("retirement before admission must not evict");
    assert_eq!(cached.participants, vec![lid_a.clone(), lid_o]);
    let pn1: Jid = "12025550141@s.whatsapp.net".parse().unwrap();
    assert_eq!(cached.phone_jid_for_lid_user(&lid_a.user), Some(&pn1));
    let persisted = persisted_routing(&client, &group).await.unwrap();
    assert_eq!(persisted.phone_jid_for_lid_user(&lid_a.user), Some(&pn1));
    assert!(
        !client
            .persistence_manager
            .get_sender_key_devices(group_str)
            .await
            .unwrap()
            .is_empty(),
        "retirement before admission must not rotate"
    );
    assert_eq!(group_events(&collector), 0);
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn modify_mid_eviction_retirement_still_publishes_new_phone() {
    use std::sync::atomic::Ordering;

    let (entered_tx, entered_rx) = async_channel::bounded(1);
    let (release_tx, release_rx) = async_channel::bounded(1);
    let store = Arc::new(GatedGroupCacheStore {
        entries: Mutex::new(std::collections::HashMap::new()),
        gate: Mutex::new(Some((entered_tx, release_rx))),
    });
    let config = crate::cache_config::CacheConfig::default()
        .with_cache_stores(crate::cache_config::CacheStores::default().with_group_cache(store));
    let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        crate::test_utils::create_test_backend().await,
        Arc::new(crate::runtime_impl::TokioRuntime),
        config,
    )
    .await;
    let collector = Arc::new(TestEventCollector::default());
    client.subscribe_handler(collector.clone()).detach();
    let group_str = "120363000000000005@g.us";
    let (group, lid_a, _lid_o) = seed_warm_lid_phone_case(&client, group_str).await;

    let notif = same_lid_phone_modify(group_str, "modify-mid-evict-1");
    let task = tokio::spawn({
        let client = client.clone();
        async move { client.process_node(node_to_owned_ref(&notif)).await }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .unwrap()
        .unwrap();
    client.advance_generation_for_test(1, Ordering::AcqRel);
    release_tx.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();

    let pn2: Jid = "12025550142@s.whatsapp.net".parse().unwrap();
    let cached = client
        .get_group_cache()
        .get(&group)
        .await
        .expect("admitted publish must install the new snapshot");
    assert_eq!(cached.phone_jid_for_lid_user(&lid_a.user), Some(&pn2));
    let persisted = persisted_routing(&client, &group).await.unwrap();
    assert_eq!(
        persisted.phone_jid_for_lid_user(&lid_a.user),
        Some(&pn2),
        "mid-eviction retirement must not leave the old durable phone"
    );
    assert_own_sender_key_rotated(&client, group_str).await;
    assert_eq!(group_events(&collector), 0, "retired handler must not emit");
    assert!(transport.sent().is_empty(), "retired handler must not ACK");

    client.get_group_cache().invalidate(&group).await;
    let mut routing_task = tokio::spawn({
        let client = client.clone();
        let group = group.clone();
        async move { client.groups().routing_info(&group).await }
    });
    let iq_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frames = wait_wire_nodes(&transport, 1).await;
            if let Some(frame) = frames.iter().find(|frame| frame.tag() == "iq") {
                return frame
                    .get()
                    .attrs()
                    .optional_string("id")
                    .expect("an IQ carries an id")
                    .into_owned();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cold lookup should send its phash query");
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .attr("id", iq_id.as_str())
        .attr("from", group_str)
        .build();
    crate::test_utils::answer_iq(&client, &iq_id, &response).await;
    let cold = tokio::time::timeout(Duration::from_secs(5), &mut routing_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(cold.phone_jid_for_lid_user(&lid_a.user), Some(&pn2));
}
