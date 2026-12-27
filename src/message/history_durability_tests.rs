use super::*;
use crate::store::traits::Backend;
use crate::types::message::{MessageInfo, MessageSource};
use crate::{HistorySyncDurabilityHook, HistorySyncKey, HistorySyncMetadata};
use bytes::Bytes;
use flate2::{Compression, write::ZlibEncoder};
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use waproto::whatsapp as wa;

#[derive(Default)]
struct RecordingHistory {
    records: Mutex<Vec<(HistorySyncKey, Vec<u8>)>>,
    notifications: AtomicUsize,
    chunks: AtomicUsize,
    fail: AtomicU8,
    parked: AtomicBool,
    entered: tokio::sync::Notify,
    gate: tokio::sync::Notify,
    chunk_parked: AtomicBool,
    chunk_entered: tokio::sync::Notify,
    chunk_gate: tokio::sync::Notify,
    backend: Option<Arc<dyn Backend>>,
    require_journal: AtomicBool,
}

#[async_trait::async_trait]
impl HistorySyncDurabilityHook for RecordingHistory {
    async fn on_notification(
        &self,
        key: &HistorySyncKey,
        metadata: &HistorySyncMetadata<'_>,
        notification: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.notifications.fetch_add(1, Ordering::SeqCst);
        if self.require_journal.load(Ordering::SeqCst) {
            assert!(
                self.backend
                    .as_ref()
                    .unwrap()
                    .get_pending_inbound(&key.chat, &key.sender, &key.id)
                    .await?
                    .is_some(),
                "the full carrier must be durable before the host callback"
            );
        }
        let decoded = waproto::codec::history_sync_notification_decode(notification)?;
        assert_eq!(
            metadata.sync_type,
            decoded.sync_type.map(|kind| kind as i32)
        );
        assert_eq!(metadata.chunk_order, decoded.chunk_order);
        assert_eq!(metadata.progress, decoded.progress);
        assert_eq!(metadata.file_length, decoded.file_length);
        assert_eq!(
            metadata.peer_data_request_session_id,
            decoded.peer_data_request_session_id.as_deref()
        );
        assert_eq!(
            metadata.inline_payload_len,
            decoded
                .initial_hist_bootstrap_inline_payload
                .as_ref()
                .map(Vec::len)
        );
        if self.fail.load(Ordering::SeqCst) == 1 {
            return Err("notification failure".into());
        }
        {
            let mut records = self.records.lock().unwrap();
            if let Some((_, previous)) = records.iter().find(|(previous, _)| previous == key) {
                if previous != notification {
                    return Err("conflicting notification".into());
                }
            } else {
                records.push((key.clone(), notification.to_vec()));
            }
        }
        if self.parked.load(Ordering::SeqCst) {
            self.entered.notify_one();
            self.gate.notified().await;
        }
        Ok(())
    }

    async fn on_compressed_chunk(
        &self,
        key: &HistorySyncKey,
        metadata: &HistorySyncMetadata<'_>,
        compressed: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.chunks.fetch_add(1, Ordering::SeqCst);
        {
            let records = self.records.lock().unwrap();
            let (_, notification) = records
                .iter()
                .find(|(previous, _)| previous == key)
                .unwrap();
            let decoded = waproto::codec::history_sync_notification_decode(notification)?;
            assert_eq!(metadata.chunk_order, decoded.chunk_order);
            if let Some(inline) = decoded.initial_hist_bootstrap_inline_payload {
                assert_eq!(compressed, inline);
            }
        }
        if self.chunk_parked.load(Ordering::SeqCst) {
            self.chunk_entered.notify_one();
            self.chunk_gate.notified().await;
        }
        if self.fail.load(Ordering::SeqCst) == 2 {
            return Err("chunk failure".into());
        }
        Ok(())
    }
}

fn notification() -> wa::message::HistorySyncNotification {
    let mut history = wa::HistorySync::default();
    history.sync_type = wa::history_sync::HistorySyncType::RECENT;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&waproto::codec::history_sync_to_vec(&history))
        .unwrap();
    let compressed = encoder.finish().unwrap();
    let mut notification = wa::message::HistorySyncNotification::default();
    notification.sync_type = Some(wa::message::HistorySyncType::RECENT);
    notification.file_length = Some(compressed.len() as u64);
    notification.chunk_order = Some(7);
    notification.progress = Some(55);
    notification.peer_data_request_session_id = Some("synthetic-recovery-session".into());
    notification.initial_hist_bootstrap_inline_payload = Some(compressed);
    notification
}

fn on_demand_notification_for_session(session_id: &str) -> wa::message::HistorySyncNotification {
    let mut notification = notification();
    notification.sync_type = Some(wa::message::HistorySyncType::ON_DEMAND);
    notification.peer_data_request_session_id = Some(session_id.to_string());
    notification
}

fn info(id: &str) -> Arc<MessageInfo> {
    Arc::new(MessageInfo {
        id: id.into(),
        source: MessageSource {
            chat: "15550000001@s.whatsapp.net".parse().unwrap(),
            sender: "15550000001@s.whatsapp.net".parse().unwrap(),
            is_from_me: true,
            ..Default::default()
        },
        ..Default::default()
    })
}

fn key(info: &MessageInfo) -> HistorySyncKey {
    HistorySyncKey {
        chat: info.source.chat.to_string(),
        sender: info.source.sender.to_string(),
        id: info.id.to_string(),
    }
}

async fn client(
    backend: Arc<dyn Backend>,
) -> (
    Arc<Client>,
    Arc<RecordingHistory>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    let (client, hook, transport, receiver) = client_with_receiver(backend).await;
    client.start_sync_task_worker(receiver);
    (client, hook, transport)
}

async fn client_with_receiver(
    backend: Arc<dyn Backend>,
) -> (
    Arc<Client>,
    Arc<RecordingHistory>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    async_channel::Receiver<crate::sync_task::MajorSyncTask>,
) {
    client_with_runtime(backend, Arc::new(crate::runtime_impl::TokioRuntime)).await
}

async fn client_with_runtime(
    backend: Arc<dyn Backend>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
) -> (
    Arc<Client>,
    Arc<RecordingHistory>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    async_channel::Receiver<crate::sync_task::MajorSyncTask>,
) {
    client_with_http_and_runtime(
        backend,
        runtime,
        Arc::new(crate::test_utils::MockHttpClient),
    )
    .await
}

async fn client_with_http_and_runtime(
    backend: Arc<dyn Backend>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
    http: Arc<dyn crate::http::HttpClient>,
) -> (
    Arc<Client>,
    Arc<RecordingHistory>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    async_channel::Receiver<crate::sync_task::MajorSyncTask>,
) {
    let persistence = Arc::new(
        crate::store::persistence_manager::PersistenceManager::new(backend.clone())
            .await
            .unwrap(),
    );
    let (client, receiver) = Client::builder()
        .with_runtime_arc(runtime)
        .with_persistence_manager(persistence)
        .with_transport_factory(crate::transport::mock::MockTransportFactory::new())
        .with_http_client_arc(http)
        .build()
        .await
        .unwrap()
        .into_parts();
    let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
    *client.noise_socket.lock().unwrap() = Some(Arc::new(crate::socket::NoiseSocket::new(
        client.runtime.clone(),
        transport.clone(),
        wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
        wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
    )));
    client.set_connected_for_test(true);
    client.set_driver_running_for_test(true, Ordering::Release);
    client.enter_live_mode_for_tests();
    client
        .persistence_manager
        .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
            "15550000001:1@s.whatsapp.net".parse().unwrap(),
        )))
        .await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let hook = Arc::new(RecordingHistory {
        backend: Some(backend),
        require_journal: AtomicBool::new(true),
        ..Default::default()
    });
    client
        .history_sync_durability_registration
        .set(Box::new(
            crate::types::history_sync_durability::HistoryDurabilityRegistration::new(hook.clone()),
        ))
        .ok()
        .unwrap();
    (client, hook, transport, receiver)
}

async fn memory_client() -> (
    Arc<Client>,
    Arc<RecordingHistory>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    client(Arc::new(wacore::store::in_memory::InMemoryBackend::new())).await
}

async fn receive(
    client: &Arc<Client>,
    info: &Arc<MessageInfo>,
    notification: wa::message::HistorySyncNotification,
) -> bool {
    let mut protocol = wa::message::ProtocolMessage::default();
    protocol.r#type = Some(wa::message::protocol_message::Type::HistorySyncNotification);
    protocol.history_sync_notification = waproto::protobuf::MessageField::some(notification);
    let mut message = wa::Message::default();
    message.protocol_message = waproto::protobuf::MessageField::some(protocol);
    client
        .handle_decrypted_plaintext(
            "msg",
            wacore::messages::MessageUtils::encode_and_pad(&message),
            2,
            0,
            Default::default(),
            info,
        )
        .await
        .unwrap()
        .delivered
}

async fn pending(client: &Client, info: &MessageInfo) -> Option<Vec<u8>> {
    let key = key(info);
    client
        .persistence_manager
        .backend()
        .get_pending_inbound(&key.chat, &key.sender, &key.id)
        .await
        .unwrap()
}

async fn settle_history(client: &Arc<Client>) {
    history_idle(client).await;
    crate::test_utils::wait_for_outbound_tasks(client).await;
}

async fn history_idle(client: &Client) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let idle = client.history_sync_activity.listen();
            if client.history_sync_activity.tasks() == 0 {
                return;
            }
            idle.await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn companion_history_cannot_reach_durability_hook() {
    let (client, hook, _) = memory_client().await;
    let mut source = (*info("COMPANION_HISTORY")).clone();
    source.source.sender.device = 7;
    let mut protocol = wa::message::ProtocolMessage::default();
    protocol.r#type = Some(wa::message::protocol_message::Type::HistorySyncNotification);
    protocol.history_sync_notification = waproto::protobuf::MessageField::some(notification());
    let mut message = wa::Message::default();
    message.protocol_message = waproto::protobuf::MessageField::some(protocol);
    client
        .commit_history_sync_carrier(
            &source,
            Bytes::from(waproto::codec::message_to_vec(&message)),
        )
        .await
        .unwrap();
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 0);
    assert_eq!(client.history_sync_activity.tasks(), 0);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn durable_history_notification_gates_ack_and_chunk_gates_history_receipt() {
    let (client, hook, transport) = memory_client().await;
    let info = info("DURABLE_ORDER");
    hook.parked.store(true, Ordering::SeqCst);
    hook.chunk_parked.store(true, Ordering::SeqCst);
    let mut history_receipt = client
        .wait_for_sent_node(crate::client::NodeFilter::tag("receipt").attr("type", "hist_sync"));
    let operation = tokio::spawn({
        let client = client.clone();
        let info = info.clone();
        async move { receive(&client, &info, notification()).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), hook.entered.notified())
        .await
        .unwrap();
    assert!(pending(&client, &info).await.is_some());
    assert_eq!(client.history_sync_activity.tasks(), 1);
    assert_eq!(
        client.history_sync_activity.snapshot().payload_bytes,
        notification()
            .initial_hist_bootstrap_inline_payload
            .unwrap()
            .len()
    );
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 0);
    assert!(transport.sent().is_empty());
    hook.gate.notify_one();
    assert!(operation.await.unwrap());
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        hook.chunk_entered.notified(),
    )
    .await
    .unwrap();
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(hook.records.lock().unwrap()[0].0, key(&info));
    assert!(pending(&client, &info).await.is_none());
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert!(!transport.sent().is_empty());
    assert!(history_receipt.try_recv().unwrap().is_none());
    hook.chunk_gate.notify_one();
    history_idle(&client).await;
    assert!(history_receipt.try_recv().unwrap().is_some());
}

#[tokio::test]
async fn durable_history_failures_keep_the_carrier_and_retry_on_redelivery() {
    let (client, hook, transport) = memory_client().await;
    let info = info("DURABLE_REDELIVERY");
    hook.fail.store(1, Ordering::SeqCst);
    assert!(!receive(&client, &info, notification()).await);
    assert!(pending(&client, &info).await.is_some());
    assert!(transport.sent().is_empty());
    hook.fail.store(0, Ordering::SeqCst);
    assert!(client.ack_or_replay_to_hook(&info).await);
    history_idle(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert!(pending(&client, &info).await.is_none());
}

#[tokio::test]
async fn durable_history_cancellation_keeps_journal_for_a_new_client() {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "wa_history_recovery_{}_{}.db",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst),
    ));
    let path = path.to_str().unwrap();
    let backend = Arc::new(crate::store::SqliteStore::open(path).await.unwrap());
    let (first, hook, transport) = client(backend).await;
    let info = info("DURABLE_CANCEL");
    hook.parked.store(true, Ordering::SeqCst);
    let operation = tokio::spawn({
        let client = first.clone();
        let info = info.clone();
        async move { receive(&client, &info, notification()).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), hook.entered.notified())
        .await
        .unwrap();
    operation.abort();
    assert!(operation.await.unwrap_err().is_cancelled());
    assert!(pending(&first, &info).await.is_some());
    assert!(transport.sent().is_empty());
    first.signal_shutdown_sync();
    drop(first);
    drop(hook);
    let backend = Arc::new(crate::store::SqliteStore::open(path).await.unwrap());
    let (second, hook, _) = client(backend).await;
    assert!(second.ack_or_replay_to_hook(&info).await);
    history_idle(&second).await;
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert!(pending(&second, &info).await.is_none());
    second.signal_shutdown_sync();
    drop(second);
    drop(hook);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn durable_history_host_replay_checks_identity_and_retains_metadata() {
    let (first, hook, _) = memory_client().await;
    let info = info("DURABLE_HOST");
    hook.fail.store(2, Ordering::SeqCst);
    assert!(receive(&first, &info, notification()).await);
    history_idle(&first).await;
    let (key, bytes) = hook.records.lock().unwrap()[0].clone();
    let (second, recovered, _) = memory_client().await;
    recovered.require_journal.store(false, Ordering::SeqCst);
    second
        .replay_history_sync_notification(&key, &bytes)
        .await
        .unwrap();
    assert_eq!(recovered.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(
        recovered.records.lock().unwrap()[0],
        (key.clone(), bytes.clone())
    );
    for foreign in [
        HistorySyncKey {
            sender: "15550000002:7@s.whatsapp.net".into(),
            ..key.clone()
        },
        HistorySyncKey {
            chat: "15550000002@s.whatsapp.net".into(),
            ..key.clone()
        },
        HistorySyncKey {
            id: String::new(),
            ..key.clone()
        },
    ] {
        assert!(
            second
                .replay_history_sync_notification(&foreign, &bytes)
                .await
                .is_err()
        );
    }
    assert_eq!(recovered.notifications.load(Ordering::SeqCst), 1);
    assert!(
        second
            .replay_history_sync_notification(&key, &[255])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn durable_history_nonself_never_reaches_hooks() {
    let (client, hook, _) = memory_client().await;
    let mut info = (*info("FOREIGN_HISTORY")).clone();
    info.source.is_from_me = false;
    info.source.sender = "15550000002@s.whatsapp.net".parse().unwrap();
    let info = Arc::new(info);
    assert!(receive(&client, &info, notification()).await);
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 0);
    assert!(pending(&client, &info).await.is_none());
}

#[tokio::test]
async fn durable_history_malformed_chunk_and_download_failure_keep_host_copy_without_history_receipt()
 {
    for inline in [Some(vec![1, 2, 3]), None] {
        let (client, hook, transport) = memory_client().await;
        let info = info("INVALID_HISTORY");
        let mut notification = notification();
        notification.initial_hist_bootstrap_inline_payload = inline;
        let mut receipt = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("receipt").attr("type", "hist_sync"),
        );
        assert!(receive(&client, &info, notification).await);
        history_idle(&client).await;
        assert_eq!(hook.notifications.load(Ordering::SeqCst), 1);
        assert!(pending(&client, &info).await.is_none());
        assert_eq!(hook.records.lock().unwrap().len(), 1);
        assert!(receipt.try_recv().unwrap().is_none());
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert!(!transport.sent().is_empty());
    }
}

#[tokio::test]
async fn durable_history_same_id_different_sender_has_distinct_identity() {
    let (client, hook, _) = memory_client().await;
    for sender in ["15550000001@s.whatsapp.net", "15550000001@lid"] {
        let mut info = (*info("SAME_ID")).clone();
        info.source.sender = sender.parse().unwrap();
        assert!(receive(&client, &Arc::new(info), notification()).await);
    }
    history_idle(&client).await;
    let records = hook.records.lock().unwrap();
    assert_eq!(records.len(), 2);
    assert_ne!(records[0].0.sender, records[1].0.sender);
}

#[tokio::test]
async fn durable_history_rejects_conflicting_notification_even_when_projection_is_duplicate() {
    let (client, hook, transport) = memory_client().await;
    let info = info("DIVERGENT_HISTORY");
    assert!(receive(&client, &info, notification()).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    let before = transport.sent().len();
    let mut changed = notification();
    changed.progress = Some(56);
    assert!(!receive(&client, &info, changed).await);
    assert!(pending(&client, &info).await.is_some());
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(transport.sent().len(), before);
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(hook.records.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn durable_history_skip_acknowledges_without_capture() {
    let (client, hook, transport) = memory_client().await;
    client.set_skip_history_sync(true);
    assert!(receive(&client, &info("SKIP_HISTORY"), notification()).await);
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
    assert!(!transport.sent().is_empty());
}

#[tokio::test]
async fn durable_history_journal_failure_retains_retry_without_calling_host() {
    let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(AtomicBool::new(false));
    backend.fail_before_method = Some(("replace_pending_inbound_if", failing.clone()));
    let (client, hook, transport) = client(Arc::new(backend)).await;
    let info = info("JOURNAL_FAILURE");
    failing.store(true, Ordering::SeqCst);
    assert!(!receive(&client, &info, notification()).await);
    assert!(pending(&client, &info).await.is_none());
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
    assert!(transport.sent().is_empty());
    assert!(
        !client
            .inbound_commit_batch
            .live_retention
            .for_message(&info)
            .unwrap()
            .is_empty()
    );
    failing.store(false, Ordering::SeqCst);
    assert!(client.ack_or_replay_to_hook(&info).await);
    history_idle(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 1);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert!(pending(&client, &info).await.is_none());
}

#[tokio::test]
async fn durable_history_ambiguous_journal_write_replays_the_committed_carrier() {
    let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
    let (client, hook, transport) = client(backend.clone()).await;
    let info = info("AMBIGUOUS_HISTORY");
    backend.fail_next_pending_replace_after_commit();
    assert!(!receive(&client, &info, notification()).await);
    assert!(pending(&client, &info).await.is_some());
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
    assert!(transport.sent().is_empty());
    assert!(client.ack_or_replay_to_hook(&info).await);
    history_idle(&client).await;
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert!(pending(&client, &info).await.is_none());
}

async fn assert_journal_failure_frees_slot_at_intake(
    client: &Arc<Client>,
    hook: &Arc<RecordingHistory>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    arm_failure: &dyn Fn(),
    disarm_failure: &dyn Fn(),
    pending_after_failure: bool,
) {
    crate::test_utils::seed_peer_session(client, &"15550000001@s.whatsapp.net".parse().unwrap())
        .await;
    client
        .persistence_manager
        .process_command(wacore::store::commands::DeviceCommand::SetAccount(Some(
            wa::ADVSignedDeviceIdentity::default(),
        )))
        .await;
    let session = crate::MessageId::new("JOURNAL_SLOT_X").unwrap();
    let first_info = info("JOURNAL_SLOT_LIVE");
    let chat = first_info.source.chat.clone();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();

    arm_failure();
    assert!(
        !receive(
            client,
            &first_info,
            on_demand_notification_for_session(session.as_str())
        )
        .await,
        "the failed journal write withholds delivery"
    );
    assert_eq!(
        pending(client, &first_info).await.is_some(),
        pending_after_failure
    );
    assert_eq!(
        hook.notifications.load(Ordering::SeqCst),
        0,
        "the host hook is not called before the journal write lands"
    );

    // The valid live answer completed the slot at intake, before the
    // journal write, so asking again sends immediately, before replay.
    let before = transport.sent().len();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before + 1,
        "a fresh ask sends even though the journal write failed"
    );

    disarm_failure();
    assert!(client.ack_or_replay_to_hook(&first_info).await);
    settle_history(client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 1);
    let before = transport.sent().len();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before,
        "replay must not clear the newer slot"
    );

    let second_info = info("JOURNAL_SLOT_LIVE_2");
    assert!(
        receive(
            client,
            &second_info,
            on_demand_notification_for_session(session.as_str())
        )
        .await
    );
    settle_history(client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    let before = transport.sent().len();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before + 1,
        "the later live answer completes the fresh ask"
    );
}

#[tokio::test]
async fn journal_write_failure_still_completes_on_demand_slot_at_intake() {
    let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(AtomicBool::new(false));
    backend.fail_before_method = Some(("replace_pending_inbound_if", failing.clone()));
    let (client, hook, transport) = client(Arc::new(backend)).await;
    assert_journal_failure_frees_slot_at_intake(
        &client,
        &hook,
        &transport,
        &|| failing.store(true, Ordering::SeqCst),
        &|| failing.store(false, Ordering::SeqCst),
        false,
    )
    .await;
}

#[tokio::test]
async fn ambiguous_journal_write_still_completes_on_demand_slot_at_intake() {
    let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
    let (client, hook, transport) = client(backend.clone()).await;
    assert_journal_failure_frees_slot_at_intake(
        &client,
        &hook,
        &transport,
        &|| backend.fail_next_pending_replace_after_commit(),
        &|| {},
        true,
    )
    .await;
}

#[tokio::test]
async fn retained_raw_replay_slot_does_not_complete_a_fresh_on_demand_slot() {
    let (client, _hook, transport) = memory_client().await;
    crate::test_utils::seed_peer_session(&client, &"15550000001@s.whatsapp.net".parse().unwrap())
        .await;
    client
        .persistence_manager
        .process_command(wacore::store::commands::DeviceCommand::SetAccount(Some(
            wa::ADVSignedDeviceIdentity::default(),
        )))
        .await;
    let session = crate::MessageId::new("REPLAY_RAW_X").unwrap();
    let first_info = info("REPLAY_RAW_LIVE");
    let chat = first_info.source.chat.clone();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();

    let answer = |info: &Arc<MessageInfo>, history_replay: bool| {
        let client = client.clone();
        let info = info.clone();
        let session = session.as_str().to_string();
        async move {
            let mut protocol = wa::message::ProtocolMessage::default();
            protocol.r#type = Some(wa::message::protocol_message::Type::HistorySyncNotification);
            protocol.history_sync_notification =
                waproto::protobuf::MessageField::some(on_demand_notification_for_session(&session));
            let mut message = wa::Message::default();
            message.protocol_message = waproto::protobuf::MessageField::some(protocol);
            client
                .handle_decrypted_plaintext_in_scope(
                    "msg",
                    wacore::messages::MessageUtils::encode_and_pad(&message).into(),
                    2,
                    receive::PlaintextSlot {
                        index: 0,
                        annotations: Default::default(),
                        producer: raw_pending::StanzaOrigin::new(),
                        receipt: None,
                        history_replay,
                    },
                    &info,
                )
                .await
                .unwrap();
        }
    };

    answer(&first_info, true).await;
    settle_history(&client).await;
    let before = transport.sent().len();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before,
        "a retained raw replay must not complete the fresh ask"
    );

    let second_info = info("REPLAY_RAW_LIVE_2");
    answer(&second_info, false).await;
    settle_history(&client).await;
    let before = transport.sent().len();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before + 1,
        "a genuine live answer completes the ask"
    );
}

#[tokio::test]
async fn two_answers_complete_at_intake_when_first_hook_fails_in_one_drain() {
    let (client, hook, transport) = memory_client().await;
    crate::test_utils::seed_peer_session(&client, &"15550000001@s.whatsapp.net".parse().unwrap())
        .await;
    client
        .persistence_manager
        .process_command(wacore::store::commands::DeviceCommand::SetAccount(Some(
            wa::ADVSignedDeviceIdentity::default(),
        )))
        .await;
    let chat: Jid = "15550000001@s.whatsapp.net".parse().unwrap();
    let session_x = crate::MessageId::new("DRAIN_SLOT_X").unwrap();
    let session_y = crate::MessageId::new("DRAIN_SLOT_Y").unwrap();
    for session in [&session_x, &session_y] {
        client
            .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, session)
            .await
            .unwrap();
    }

    // Both answers are decoded at intake before any commit runs. The host
    // hook then fails the first carrier in the commit pass, which exits
    // that pass before the second carrier is processed.
    hook.fail.store(1, Ordering::SeqCst);
    let info_x = info("DRAIN_LIVE_X");
    let info_y = info("DRAIN_LIVE_Y");
    assert!(
        !receive(
            &client,
            &info_x,
            on_demand_notification_for_session(session_x.as_str())
        )
        .await
    );
    assert!(
        !receive(
            &client,
            &info_y,
            on_demand_notification_for_session(session_y.as_str())
        )
        .await
    );
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    hook.fail.store(0, Ordering::SeqCst);

    // Both slots completed at intake, before recovery runs.
    for session in [&session_x, &session_y] {
        settle_history(&client).await;
        let before = transport.sent().len();
        client
            .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, session)
            .await
            .unwrap();
        assert_eq!(
            transport.sent().len(),
            before + 1,
            "both answers freed their slots before recovery"
        );
    }

    // Replay of either retained carrier must not free either fresh ask.
    assert!(client.ack_or_replay_to_hook(&info_x).await);
    assert!(client.ack_or_replay_to_hook(&info_y).await);
    settle_history(&client).await;
    for session in [&session_x, &session_y] {
        let before = transport.sent().len();
        client
            .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, session)
            .await
            .unwrap();
        assert_eq!(
            transport.sent().len(),
            before,
            "replay freed neither fresh slot"
        );
    }
}

#[tokio::test]
async fn auxiliary_skdm_failure_does_not_strand_a_completed_on_demand_slot() {
    let (client, hook, transport) = memory_client().await;
    crate::test_utils::seed_peer_session(&client, &"15550000001@s.whatsapp.net".parse().unwrap())
        .await;
    client
        .persistence_manager
        .process_command(wacore::store::commands::DeviceCommand::SetAccount(Some(
            wa::ADVSignedDeviceIdentity::default(),
        )))
        .await;
    let session = crate::MessageId::new("AUX_SKDM_X").unwrap();
    let first_info = info("AUX_SKDM_LIVE");
    let chat = first_info.source.chat.clone();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();

    // A valid own-primary history answer that also carries a malformed
    // auxiliary sender-key distribution. The auxiliary failure is
    // warned past, and the slot completed at decode either way.
    let mut protocol = wa::message::ProtocolMessage::default();
    protocol.r#type = Some(wa::message::protocol_message::Type::HistorySyncNotification);
    protocol.history_sync_notification =
        waproto::protobuf::MessageField::some(on_demand_notification_for_session(session.as_str()));
    let mut message = wa::Message::default();
    message.protocol_message = waproto::protobuf::MessageField::some(protocol);
    message.sender_key_distribution_message = waproto::protobuf::MessageField::some({
        let mut skdm = wa::message::SenderKeyDistributionMessage::default();
        skdm.axolotl_sender_key_distribution_message = Some(vec![0xFF, 0xFF, 0xFF]);
        skdm
    });
    let delivered = client
        .handle_decrypted_plaintext(
            "msg",
            wacore::messages::MessageUtils::encode_and_pad(&message),
            2,
            0,
            Default::default(),
            &first_info,
        )
        .await
        .unwrap()
        .delivered;
    assert!(delivered);
    settle_history(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 1);

    let before = transport.sent().len();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before + 1,
        "the answered ask freed its slot despite the auxiliary failure"
    );
}

#[tokio::test]
async fn journal_replay_does_not_complete_a_fresh_on_demand_slot() {
    let (client, hook, transport) = memory_client().await;
    crate::test_utils::seed_peer_session(&client, &"15550000001@s.whatsapp.net".parse().unwrap())
        .await;
    client
        .persistence_manager
        .process_command(wacore::store::commands::DeviceCommand::SetAccount(Some(
            wa::ADVSignedDeviceIdentity::default(),
        )))
        .await;
    let session = crate::MessageId::new("REPLAY_SLOT_X").unwrap();
    let first_info = info("REPLAY_LIVE_1");
    let chat = first_info.source.chat.clone();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();

    // The first live answer frees the slot at intake, then the hook fails
    // and the carrier stays journaled for redelivery.
    hook.fail.store(1, Ordering::SeqCst);
    assert!(
        !receive(
            &client,
            &first_info,
            on_demand_notification_for_session(session.as_str())
        )
        .await
    );
    hook.fail.store(0, Ordering::SeqCst);
    let before = transport.sent().len();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before + 1,
        "the live answer freed X"
    );

    // Journal redelivery replays the same carrier. It must not free the
    // fresh X ask made after the first answer.
    assert!(client.ack_or_replay_to_hook(&first_info).await);
    settle_history(&client).await;
    let before = transport.sent().len();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before,
        "replay must not free the fresh slot"
    );

    // A later live answer still completes the fresh ask.
    let second_info = info("REPLAY_LIVE_2");
    assert!(
        receive(
            &client,
            &second_info,
            on_demand_notification_for_session(session.as_str())
        )
        .await
    );
    settle_history(&client).await;
    let before = transport.sent().len();
    client
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before + 1,
        "the live answer freed X again"
    );
}

#[tokio::test]
async fn journal_replay_after_restart_does_not_complete_a_fresh_on_demand_slot() {
    let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
    let (client1, hook, _) = client(backend.clone()).await;
    crate::test_utils::seed_peer_session(&client1, &"15550000001@s.whatsapp.net".parse().unwrap())
        .await;
    client1
        .persistence_manager
        .process_command(wacore::store::commands::DeviceCommand::SetAccount(Some(
            wa::ADVSignedDeviceIdentity::default(),
        )))
        .await;
    let session = crate::MessageId::new("REPLAY_RESTART_X").unwrap();
    let first_info = info("REPLAY_RESTART_LIVE");
    let chat = first_info.source.chat.clone();
    client1
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    hook.fail.store(1, Ordering::SeqCst);
    assert!(
        !receive(
            &client1,
            &first_info,
            on_demand_notification_for_session(session.as_str())
        )
        .await
    );
    client1.signal_shutdown_sync();
    drop(client1);

    let (client2, _hook2, transport) = client(backend.clone()).await;
    crate::test_utils::seed_peer_session(&client2, &"15550000001@s.whatsapp.net".parse().unwrap())
        .await;
    client2
        .persistence_manager
        .process_command(wacore::store::commands::DeviceCommand::SetAccount(Some(
            wa::ADVSignedDeviceIdentity::default(),
        )))
        .await;
    client2
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();

    assert!(client2.ack_or_replay_to_hook(&first_info).await);
    settle_history(&client2).await;
    let before = transport.sent().len();
    client2
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before,
        "restart replay must not free the fresh slot"
    );

    let second_info = info("REPLAY_RESTART_LIVE_2");
    assert!(
        receive(
            &client2,
            &second_info,
            on_demand_notification_for_session(session.as_str())
        )
        .await
    );
    settle_history(&client2).await;
    let before = transport.sent().len();
    client2
        .fetch_message_history_with_id(&chat, "OLDEST", false, 1_700_000_123, 50, &session)
        .await
        .unwrap();
    assert_eq!(
        transport.sent().len(),
        before + 1,
        "the live answer freed X again"
    );
}

#[tokio::test]
async fn durable_history_full_or_closed_queue_preserves_journal_without_waiting_for_downloads() {
    for closed in [false, true] {
        let (client, hook, transport, receiver) =
            client_with_receiver(Arc::new(wacore::store::in_memory::InMemoryBackend::new())).await;
        if closed {
            receiver.close();
        } else {
            for index in 0..8 {
                assert!(receive(&client, &info(&format!("QUEUED_{index}")), notification()).await);
            }
        }
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        let before = transport.sent().len();
        let info = info("QUEUE_REFUSED");
        let delivered = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            receive(&client, &info, notification()),
        )
        .await
        .expect("receive must not wait for a history worker slot");
        assert!(!delivered);
        assert!(pending(&client, &info).await.is_some());
        assert_eq!(hook.chunks.load(Ordering::SeqCst), 0);
        assert!(
            hook.records
                .lock()
                .unwrap()
                .iter()
                .any(|(key, _)| key.id == "QUEUE_REFUSED")
        );
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert_eq!(transport.sent().len(), before);
        if !closed {
            drop(receiver.recv().await.unwrap());
            assert!(client.ack_or_replay_to_hook(&info).await);
            assert!(pending(&client, &info).await.is_none());
        }
    }
}

#[tokio::test]
async fn durable_history_inline_replay_before_run_succeeds_but_terminal_replay_is_rejected() {
    let (client, hook, _) = memory_client().await;
    client.set_driver_running_for_test(false, Ordering::Release);
    client.set_connected_for_test(false);
    *client.noise_socket.lock().unwrap() = None;
    client.set_auto_reconnect(false);
    assert!(
        client.is_terminal(),
        "the connection policy has no future socket"
    );
    hook.require_journal.store(false, Ordering::SeqCst);
    let key = key(&info("BEFORE_RUN"));
    let bytes = waproto::codec::history_sync_notification_to_vec(&notification());
    client
        .replay_history_sync_notification(&key, &bytes)
        .await
        .unwrap();
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert!(!client.driver_running(Ordering::Acquire));
    client.signal_shutdown_sync();
    assert!(
        client
            .replay_history_sync_notification(&key, &bytes)
            .await
            .is_err()
    );
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn durable_history_worker_and_replay_share_two_permits_and_cancellation_releases_one() {
    let (client, hook, _) = memory_client().await;
    hook.chunk_parked.store(true, Ordering::SeqCst);
    assert!(receive(&client, &info("WORKER_SLOT"), notification()).await);
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        hook.chunk_entered.notified(),
    )
    .await
    .unwrap();
    hook.require_journal.store(false, Ordering::SeqCst);
    let replay = |id: &'static str| {
        let client = client.clone();
        tokio::spawn(async move {
            let bytes = waproto::codec::history_sync_notification_to_vec(&notification());
            client
                .replay_history_sync_notification(&key(&info(id)), &bytes)
                .await
        })
    };
    let second = replay("REPLAY_SLOT");
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        hook.chunk_entered.notified(),
    )
    .await
    .unwrap();
    let third = replay("WAITING_REPLAY");
    crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    second.abort();
    assert!(second.await.unwrap_err().is_cancelled());
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        hook.chunk_entered.notified(),
    )
    .await
    .unwrap();
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 3);
    third.abort();
    assert!(third.await.unwrap_err().is_cancelled());
    hook.chunk_gate.notify_one();
    history_idle(&client).await;
    let first_permit = client.acquire_history_sync_permit().await.unwrap();
    let second_permit = client.acquire_history_sync_permit().await.unwrap();
    drop((first_permit, second_permit));
}

#[tokio::test]
async fn durable_history_session_wake_preserves_semaphore_waiter_registration() {
    use std::future::Future as _;
    use std::task::{Context, Wake, Waker};

    struct CountWake(AtomicUsize);
    impl Wake for CountWake {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let (client, _, _) = memory_client().await;
    let held = client.acquire_history_sync_permit().await.unwrap();
    let other = client.acquire_history_sync_permit().await.unwrap();
    let first_wakes = Arc::new(CountWake(AtomicUsize::new(0)));
    let second_wakes = Arc::new(CountWake(AtomicUsize::new(0)));
    let first_waker = Waker::from(first_wakes.clone());
    let second_waker = Waker::from(second_wakes.clone());
    let mut first_cx = Context::from_waker(&first_waker);
    let mut second_cx = Context::from_waker(&second_waker);
    let mut first = Box::pin(client.acquire_history_sync_permit());
    let mut second = Box::pin(client.acquire_history_sync_permit());
    assert!(first.as_mut().poll(&mut first_cx).is_pending());
    assert!(second.as_mut().poll(&mut second_cx).is_pending());

    client.session_state_notifier.notify(usize::MAX);
    // A later waiter can be scheduled first after the shared session wake.
    assert!(second.as_mut().poll(&mut second_cx).is_pending());
    assert!(first.as_mut().poll(&mut first_cx).is_pending());
    first_wakes.0.store(0, Ordering::SeqCst);
    second_wakes.0.store(0, Ordering::SeqCst);
    drop(held);
    let first_notified = first_wakes.0.load(Ordering::SeqCst);
    let second_notified = second_wakes.0.load(Ordering::SeqCst);
    drop((first, second, other));
    assert!(
        first_notified > 0,
        "older semaphore waiter lost its listener on session wake"
    );
    assert_eq!(second_notified, 0);
}

#[tokio::test]
async fn durable_history_two_replays_leave_capacity_for_normal_sync_intake() {
    let (client, hook, _) = memory_client().await;
    hook.require_journal.store(false, Ordering::SeqCst);
    hook.chunk_parked.store(true, Ordering::SeqCst);
    let first = tokio::spawn({
        let client = client.clone();
        async move {
            let bytes = waproto::codec::history_sync_notification_to_vec(&notification());
            client
                .replay_history_sync_notification(&key(&info("FIRST_REPLAY")), &bytes)
                .await
        }
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        hook.chunk_entered.notified(),
    )
    .await
    .unwrap();

    let bytes = waproto::codec::history_sync_notification_to_vec(&notification());
    let second_key = key(&info("SECOND_REPLAY"));
    let mut second = Box::pin(client.replay_history_sync_notification(&second_key, &bytes));
    assert!(futures::poll!(second.as_mut()).is_pending());
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 1);

    // The first replay remains blocked in its hook while normal intake drains.
    hook.chunk_parked.store(false, Ordering::SeqCst);
    let normal = info("NORMAL_WITH_REPLAY_BACKLOG");
    let receipt = client.wait_for_sent_node(
        crate::client::NodeFilter::tag("receipt")
            .attr("type", "hist_sync")
            .attr("id", normal.id.to_string()),
    );
    assert!(receive(&client, &normal, notification()).await);
    tokio::time::timeout(std::time::Duration::from_secs(5), receipt)
        .await
        .expect("normal history must finish while both replay futures remain pending")
        .unwrap();
    assert!(pending(&client, &normal).await.is_none());
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert!(!first.is_finished());
    assert!(futures::poll!(second.as_mut()).is_pending());

    hook.chunk_gate.notify_one();
    first.await.unwrap().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), second)
        .await
        .unwrap()
        .unwrap();
    history_idle(&client).await;
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn durable_history_terminal_transition_cancels_a_replay_waiting_for_a_permit() {
    let (client, hook, _) = memory_client().await;
    let first = client.acquire_history_sync_permit().await.unwrap();
    let second = client.acquire_history_sync_permit().await.unwrap();
    let replay = tokio::spawn({
        let client = client.clone();
        async move {
            let bytes = waproto::codec::history_sync_notification_to_vec(&notification());
            client
                .replay_history_sync_notification(&key(&info("TERMINAL_WAIT")), &bytes)
                .await
        }
    });
    crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
    client.signal_shutdown_sync();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), replay)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
    drop((first, second));
}

#[tokio::test]
async fn durable_history_terminal_transition_cancels_a_replay_waiting_for_replay_capacity() {
    let (client, hook, _) = memory_client().await;
    let permit = client
        .history_sync_activity
        .replay_permits
        .acquire_arc()
        .await;
    let bytes = waproto::codec::history_sync_notification_to_vec(&notification());
    let replay_key = key(&info("TERMINAL_REPLAY_CAPACITY"));
    let mut replay = Box::pin(client.replay_history_sync_notification(&replay_key, &bytes));
    assert!(futures::poll!(replay.as_mut()).is_pending());
    client.signal_shutdown_sync();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), replay)
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
    drop(permit);
}

struct ParkedEncodingRuntime {
    entered: Arc<tokio::sync::Notify>,
    release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    skip: AtomicUsize,
}

struct BufferedHistoryHttp(Vec<u8>);

#[async_trait::async_trait]
impl crate::http::HttpClient for BufferedHistoryHttp {
    async fn execute(
        &self,
        request: crate::http::HttpRequest,
    ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
        assert!(request.url.contains("cdn.example.invalid"));
        Ok(crate::http::HttpResponse::new(200, self.0.clone()))
    }
}

#[tokio::test(flavor = "current_thread")]
async fn durable_history_cancelled_download_keeps_cpu_and_replay_leases() {
    let (release, gate) = std::sync::mpsc::channel();
    let runtime = Arc::new(ParkedEncodingRuntime {
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Mutex::new(Some(gate)),
        skip: AtomicUsize::new(0),
    });
    let mut notification = notification();
    let compressed = notification
        .initial_hist_bootstrap_inline_payload
        .take()
        .unwrap();
    let encrypted =
        wacore::upload::encrypt_media(&compressed, wacore::download::MediaType::History).unwrap();
    notification.direct_path = Some("/synthetic-history".into());
    notification.media_key = Some(encrypted.media_key.as_bytes().to_vec());
    notification.file_sha256 = Some(encrypted.file_sha256.as_bytes().to_vec());
    notification.file_enc_sha256 = Some(encrypted.file_enc_sha256.as_bytes().to_vec());
    let (client, hook, transport, _) = client_with_http_and_runtime(
        Arc::new(wacore::store::in_memory::InMemoryBackend::new()),
        runtime.clone(),
        Arc::new(BufferedHistoryHttp(encrypted.data_to_upload)),
    )
    .await;
    *client.media_conn.write().await = Some(crate::mediaconn::MediaConn {
        auth: "synthetic-history-auth".into(),
        ttl: 300,
        auth_ttl: Some(300),
        hosts: vec![crate::mediaconn::MediaConnHost::new(
            "cdn.example.invalid".into(),
        )],
        fetched_at: wacore::time::Instant::now(),
    });
    hook.require_journal.store(false, Ordering::SeqCst);
    let replay = tokio::spawn({
        let client = client.clone();
        async move {
            let bytes = waproto::codec::history_sync_notification_to_vec(&notification);
            client
                .replay_history_sync_notification(&key(&info("DOWNLOAD_CPU_CANCEL")), &bytes)
                .await
        }
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        runtime.entered.notified(),
    )
    .await
    .unwrap();
    replay.abort();
    assert!(replay.await.unwrap_err().is_cancelled());
    let spare = client
        .history_sync_activity
        .processing_permits
        .try_acquire_arc()
        .unwrap();
    let cpu_retained = client
        .history_sync_activity
        .processing_permits
        .try_acquire_arc()
        .is_none();
    let replay_retained = client
        .history_sync_activity
        .replay_permits
        .try_acquire_arc()
        .is_none();
    release.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if client
                .history_sync_activity
                .processing_permits
                .try_acquire_arc()
                .is_some()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 1);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 0);
    assert!(transport.sent().is_empty());
    assert!(
        cpu_retained,
        "download CPU released its processing lease before blocking work finished"
    );
    assert!(
        replay_retained,
        "download CPU released its replay reservation before blocking work finished"
    );
    drop(spare);
}

#[async_trait::async_trait]
impl wacore::runtime::Runtime for ParkedEncodingRuntime {
    #[cfg(not(target_arch = "wasm32"))]
    fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
        self.spawn_detached(future);
        true
    }
    fn spawn(
        &self,
        future: wacore::runtime::BoxFuture<'static, ()>,
    ) -> wacore::runtime::AbortHandle {
        crate::runtime_impl::TokioRuntime.spawn(future)
    }

    fn sleep(&self, duration: std::time::Duration) -> wacore::runtime::BoxFuture<'static, ()> {
        crate::runtime_impl::TokioRuntime.sleep(duration)
    }

    fn yield_now(&self) -> Option<wacore::runtime::BoxFuture<'static, ()>> {
        None
    }

    fn spawn_blocking(
        &self,
        f: Box<dyn FnOnce() + Send + 'static>,
    ) -> wacore::runtime::BoxFuture<'static, ()> {
        if self
            .skip
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |skip| {
                skip.checked_sub(1)
            })
            .is_ok()
        {
            return crate::runtime_impl::TokioRuntime.spawn_blocking(f);
        }
        let release = self.release.lock().unwrap().take().unwrap();
        let entered = self.entered.clone();
        let executor_thread = std::thread::current().id();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                assert_ne!(std::thread::current().id(), executor_thread);
                entered.notify_one();
                release
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                f();
            })
            .await
            .unwrap();
        })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn durable_history_large_intake_does_not_encode_outside_processing_capacity() {
    let (client, hook, transport) = memory_client().await;
    let first = client.acquire_history_sync_permit().await.unwrap();
    let second = client.acquire_history_sync_permit().await.unwrap();
    let info = info("SATURATED_ENCODING");
    let mut notification = notification();
    notification.initial_hist_bootstrap_inline_payload = Some(vec![0xa5; 1024 * 1024]);

    assert!(!receive(&client, &info, notification).await);
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
    assert!(transport.sent().is_empty());
    assert!(pending(&client, &info).await.is_some());
    assert_eq!(client.history_sync_activity.tasks(), 0);
    drop((first, second));
}

#[tokio::test(flavor = "current_thread")]
async fn durable_history_large_inline_encoding_leaves_executor_and_stays_tracked_on_cancel() {
    for cancel in [false, true] {
        let (release, gate) = std::sync::mpsc::channel();
        let runtime = Arc::new(ParkedEncodingRuntime {
            entered: Arc::new(tokio::sync::Notify::new()),
            release: Mutex::new(Some(gate)),
            skip: AtomicUsize::new(0),
        });
        let (client, hook, transport, receiver) = client_with_runtime(
            Arc::new(wacore::store::in_memory::InMemoryBackend::new()),
            runtime.clone(),
        )
        .await;
        let info = info("LARGE_ENCODING");
        let mut notification = notification();
        let inline = vec![0xa5; 1024 * 1024];
        notification.initial_hist_bootstrap_inline_payload = Some(inline.clone());
        notification.file_length = Some(inline.len() as u64);
        let operation = tokio::spawn({
            let client = client.clone();
            let info = info.clone();
            async move { receive(&client, &info, notification).await }
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            runtime.entered.notified(),
        )
        .await
        .unwrap();
        assert!(pending(&client, &info).await.is_some());
        assert_eq!(client.history_sync_activity.tasks(), 1);
        assert_eq!(
            client.history_sync_activity.snapshot().payload_bytes,
            inline.len()
        );
        assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
        assert!(transport.sent().is_empty());
        let spare = client.acquire_history_sync_permit().await.unwrap();
        assert!(
            client
                .history_sync_activity
                .processing_permits
                .try_acquire_arc()
                .is_none()
        );
        if cancel {
            operation.abort();
            assert!(operation.await.unwrap_err().is_cancelled());
            assert_eq!(client.history_sync_activity.tasks(), 1);
            assert!(
                client
                    .history_sync_activity
                    .processing_permits
                    .try_acquire_arc()
                    .is_none()
            );
            release.send(()).unwrap();
            history_idle(&client).await;
            assert!(
                client
                    .history_sync_activity
                    .processing_permits
                    .try_acquire_arc()
                    .is_some()
            );
            assert!(pending(&client, &info).await.is_some());
            assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
        } else {
            release.send(()).unwrap();
            assert!(operation.await.unwrap());
            {
                let records = hook.records.lock().unwrap();
                let decoded =
                    waproto::codec::history_sync_notification_decode(&records[0].1).unwrap();
                assert_eq!(
                    decoded.initial_hist_bootstrap_inline_payload.as_deref(),
                    Some(inline.as_slice())
                );
            }
            assert!(pending(&client, &info).await.is_none());
            drop(receiver.recv().await.unwrap());
            history_idle(&client).await;
        }
        drop(spare);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn durable_history_cancelled_replay_keeps_permit_until_blocking_decode_or_encoding_finishes()
{
    for skipped in [0, 1] {
        let (release, gate) = std::sync::mpsc::channel();
        let runtime = Arc::new(ParkedEncodingRuntime {
            entered: Arc::new(tokio::sync::Notify::new()),
            release: Mutex::new(Some(gate)),
            skip: AtomicUsize::new(skipped),
        });
        let (client, hook, _, _) = client_with_runtime(
            Arc::new(wacore::store::in_memory::InMemoryBackend::new()),
            runtime.clone(),
        )
        .await;
        hook.require_journal.store(false, Ordering::SeqCst);
        let mut notification = notification();
        notification.initial_hist_bootstrap_inline_payload = Some(vec![0xa5; 1024 * 1024]);
        let replay = tokio::spawn({
            let client = client.clone();
            async move {
                let bytes = waproto::codec::history_sync_notification_to_vec(&notification);
                client
                    .replay_history_sync_notification(&key(&info("CANCEL_ENCODING")), &bytes)
                    .await
            }
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            runtime.entered.notified(),
        )
        .await
        .unwrap();
        assert_eq!(
            client.history_sync_activity.snapshot().payload_bytes,
            if skipped == 0 { 0 } else { 1024 * 1024 }
        );
        replay.abort();
        assert!(replay.await.unwrap_err().is_cancelled());
        let spare = client
            .history_sync_activity
            .processing_permits
            .try_acquire_arc()
            .unwrap();
        assert!(
            client
                .history_sync_activity
                .processing_permits
                .try_acquire_arc()
                .is_none()
        );
        assert_eq!(client.history_sync_activity.tasks(), 1);
        release.send(()).unwrap();
        history_idle(&client).await;
        assert!(
            client
                .history_sync_activity
                .processing_permits
                .try_acquire_arc()
                .is_some()
        );
        assert_eq!(hook.notifications.load(Ordering::SeqCst), 0);
        drop(spare);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn durable_history_cancelled_blocking_replay_reserves_normal_capacity_until_cpu_finishes() {
    for parsing in [false, true] {
        let (release, gate) = std::sync::mpsc::channel();
        let runtime = Arc::new(ParkedEncodingRuntime {
            entered: Arc::new(tokio::sync::Notify::new()),
            release: Mutex::new(Some(gate)),
            skip: AtomicUsize::new(1 + usize::from(parsing)),
        });
        let (client, hook, _, receiver) = client_with_runtime(
            Arc::new(wacore::store::in_memory::InMemoryBackend::new()),
            runtime.clone(),
        )
        .await;
        client.start_sync_task_worker(receiver);
        hook.require_journal.store(false, Ordering::SeqCst);
        let first = tokio::spawn({
            let client = client.clone();
            async move {
                let mut notification = notification();
                notification.initial_hist_bootstrap_inline_payload = Some(vec![0xa5; 1024 * 1024]);
                let bytes = waproto::codec::history_sync_notification_to_vec(&notification);
                client
                    .replay_history_sync_notification(&key(&info("CANCEL_CPU")), &bytes)
                    .await
            }
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            runtime.entered.notified(),
        )
        .await
        .unwrap();
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());

        assert_eq!(client.history_sync_activity.tasks(), 1);
        assert_eq!(
            client.history_sync_activity.snapshot().payload_bytes,
            1024 * 1024
        );
        client.offline_sync_completed.store(true, Ordering::Relaxed);
        let mut startup =
            std::pin::pin!(client.wait_for_startup_sync(std::time::Duration::from_secs(5)));
        assert!(futures::poll!(startup.as_mut()).is_pending());
        let before = hook.notifications.load(Ordering::SeqCst);
        assert_eq!(before, usize::from(parsing));
        let bytes = waproto::codec::history_sync_notification_to_vec(&notification());
        let second_key = key(&info("WAITING_FOR_CPU"));
        let mut second = Box::pin(client.replay_history_sync_notification(&second_key, &bytes));
        assert!(futures::poll!(second.as_mut()).is_pending());
        assert_eq!(hook.notifications.load(Ordering::SeqCst), before);

        let normal = info("NORMAL_WITH_CANCELLED_REPLAY");
        let receipt = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("receipt")
                .attr("type", "hist_sync")
                .attr("id", normal.id.to_string()),
        );
        assert!(receive(&client, &normal, notification()).await);
        tokio::time::timeout(std::time::Duration::from_secs(5), receipt)
            .await
            .expect("detached replay CPU must leave a slot for the normal worker")
            .unwrap();
        assert!(pending(&client, &normal).await.is_none());
        assert_eq!(hook.notifications.load(Ordering::SeqCst), before + 1);
        assert!(futures::poll!(second.as_mut()).is_pending());

        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), second)
            .await
            .unwrap()
            .unwrap();
        history_idle(&client).await;
        assert_eq!(hook.notifications.load(Ordering::SeqCst), before + 2);
        let first = client
            .history_sync_activity
            .processing_permits
            .try_acquire_arc()
            .unwrap();
        let second = client
            .history_sync_activity
            .processing_permits
            .try_acquire_arc()
            .unwrap();
        let replay = client
            .history_sync_activity
            .replay_permits
            .try_acquire_arc()
            .unwrap();
        drop((first, second, replay));
    }
}

#[tokio::test]
async fn durable_history_replay_retains_unknown_notification_fields() {
    let (client, hook, _) = memory_client().await;
    hook.require_journal.store(false, Ordering::SeqCst);
    let mut wire = waproto::codec::history_sync_notification_to_vec(&notification());
    // Synthetic future field 1000, varint 123. Generated owned models drop it.
    wire.extend_from_slice(&[0xc0, 0x3e, 0x7b]);
    let decoded = waproto::codec::history_sync_notification_decode(&wire).unwrap();
    assert_ne!(
        waproto::codec::history_sync_notification_to_vec(&decoded),
        wire
    );
    client
        .replay_history_sync_notification(&key(&info("UNKNOWN_WIRE")), &wire)
        .await
        .unwrap();
    assert_eq!(hook.records.lock().unwrap()[0].1, wire);
}

#[tokio::test]
async fn durable_history_reconnect_keeps_parked_replay_accounted() {
    let (client, hook, _) = memory_client().await;
    hook.require_journal.store(false, Ordering::SeqCst);
    hook.parked.store(true, Ordering::SeqCst);
    let replay = tokio::spawn({
        let client = client.clone();
        async move {
            let wire = waproto::codec::history_sync_notification_to_vec(&notification());
            client
                .replay_history_sync_notification(&key(&info("RECONNECT_ACCOUNTING")), &wire)
                .await
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), hook.entered.notified())
        .await
        .unwrap();
    let before = client.history_sync_activity.snapshot();
    assert_eq!(before.tasks, 1);
    assert!(before.payload_bytes > 0);
    client.cleanup_connection_state().await;
    let after = client.history_sync_activity.snapshot();
    assert_eq!(after.tasks, before.tasks);
    assert_eq!(after.payload_bytes, before.payload_bytes);
    replay.abort();
    assert!(replay.await.unwrap_err().is_cancelled());
    history_idle(&client).await;
    assert_eq!(client.history_sync_activity.snapshot().payload_bytes, 0);
}

#[tokio::test]
async fn durable_history_intake_retains_unknown_notification_fields() {
    fn nested(field: u32, body: &[u8]) -> Bytes {
        let mut wire = Vec::new();
        waproto::protobuf::encoding::encode_varint(u64::from(field) << 3 | 2, &mut wire);
        waproto::protobuf::encoding::encode_varint(body.len() as u64, &mut wire);
        wire.extend_from_slice(body);
        Bytes::from(wire)
    }
    let (client, hook, _, receiver) =
        client_with_receiver(Arc::new(wacore::store::in_memory::InMemoryBackend::new())).await;
    hook.require_journal.store(false, Ordering::SeqCst);
    let mut wire = waproto::codec::history_sync_notification_to_vec(&notification());
    wire.extend_from_slice(&[0xc0, 0x3e, 0x7b]);
    let protocol = nested(
        waproto::tags::message::protocol_message::HISTORY_SYNC_NOTIFICATION,
        &wire,
    );
    let carrier = nested(waproto::tags::message::PROTOCOL_MESSAGE, &protocol);
    client
        .commit_history_sync_carrier(&info("UNKNOWN_INTAKE"), carrier)
        .await
        .unwrap();
    assert_eq!(hook.records.lock().unwrap()[0].1, wire);
    drop(receiver.recv().await.unwrap());
    history_idle(&client).await;
}

fn on_demand_notification(
    chunk_order: u32,
    msg_id: &str,
    text: &str,
) -> wa::message::HistorySyncNotification {
    let chat = "15550000002@s.whatsapp.net";
    let mut history = wa::HistorySync::default();
    history.sync_type = wa::history_sync::HistorySyncType::ON_DEMAND;
    history.conversations = vec![{
        let mut proto_value = wa::Conversation::default();
        proto_value.id = chat.into();
        proto_value.messages = vec![{
            let mut proto_value = wa::HistorySyncMsg::default();
            proto_value.message = waproto::protobuf::MessageField::some({
                let mut proto_value = wa::WebMessageInfo::default();
                proto_value.key = waproto::protobuf::MessageField::some({
                    let mut proto_value = wa::MessageKey::default();
                    proto_value.remote_jid = Some(chat.to_string());
                    proto_value.from_me = Some(false);
                    proto_value.id = Some(msg_id.to_string());
                    proto_value
                });
                proto_value.message = waproto::protobuf::MessageField::some({
                    let mut proto_value = wa::Message::default();
                    proto_value.conversation = Some(text.to_string());
                    proto_value
                });
                proto_value
            });
            proto_value.msg_order_id = Some(1);
            proto_value
        }];
        proto_value
    }];
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&waproto::codec::history_sync_to_vec(&history))
        .unwrap();
    let compressed = encoder.finish().unwrap();
    let mut notification = wa::message::HistorySyncNotification::default();
    notification.sync_type = Some(wa::message::HistorySyncType::ON_DEMAND);
    notification.file_length = Some(compressed.len() as u64);
    notification.chunk_order = Some(chunk_order);
    notification.progress = Some(50);
    notification.peer_data_request_session_id = Some("synthetic-ondemand-session".into());
    notification.initial_hist_bootstrap_inline_payload = Some(compressed);
    notification
}

async fn hist_receipt_count(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    message_id: &str,
) -> usize {
    let mut receipts = 0;
    for index in 0..transport.sent().len() {
        let frame = crate::test_utils::decode_sent_iq(transport, index).await;
        let node = frame.get();
        let mut attrs = node.attrs();
        if node.tag.as_ref() == "receipt"
            && attrs.optional_string("type").as_deref() == Some("hist_sync")
            && attrs.optional_string("id").as_deref() == Some(message_id)
        {
            receipts += 1;
        }
    }
    receipts
}

#[tokio::test]
async fn on_demand_exact_duplicate_after_completion_is_coalesced_at_durable_intake() {
    let (client, hook, transport) = memory_client().await;
    let third_info = info("ONDEMAND_CHUNK2");
    let dup_info = info("ONDEMAND_DUP");
    let first = on_demand_notification(0, "HISTMSG1", "one");
    assert!(receive(&client, &dup_info, first.clone()).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 1);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_DUP").await, 1);

    // The exact copy still reaches admission and the durability hook, commits
    // and acks its carrier, and attempts its completion receipt. The worker
    // does not download, capture a chunk, or dispatch it again.
    assert!(receive(&client, &dup_info, first).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_DUP").await, 2);
    assert!(pending(&client, &dup_info).await.is_none());

    // A second distinct chunk under the same session still processes.
    let third = on_demand_notification(1, "HISTMSG2", "two");
    assert!(receive(&client, &third_info, third).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 3);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_CHUNK2").await, 1);
}

#[tokio::test]
async fn on_demand_same_stanza_from_different_sender_still_processes() {
    let (client, hook, transport) = memory_client().await;
    let pn_info = info("ONDEMAND_SENDER");
    assert!(
        receive(
            &client,
            &pn_info,
            on_demand_notification(0, "HISTMSG1", "one")
        )
        .await
    );
    history_idle(&client).await;
    let mut lid_source = (*pn_info).clone();
    lid_source.source.sender = "15550000001@lid".parse().unwrap();
    let lid_info = Arc::new(lid_source);
    assert!(
        receive(
            &client,
            &lid_info,
            on_demand_notification(0, "HISTMSG1", "one")
        )
        .await
    );
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    {
        let records = hook.records.lock().unwrap();
        assert_eq!(records.len(), 2);
        assert_ne!(records[0].0.sender, records[1].0.sender);
    }
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_SENDER").await, 2);
}

#[tokio::test]
async fn on_demand_conflicting_copy_still_reaches_the_durability_hook() {
    let (client, hook, transport) = memory_client().await;
    let dup_info = info("ONDEMAND_CONFLICT");
    assert!(
        receive(
            &client,
            &dup_info,
            on_demand_notification(0, "HISTMSG1", "one")
        )
        .await
    );
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);

    // Only encHandle differs. The hook contract rejects conflicting bytes
    // under one key, so this copy must reach the hook and stay unacked.
    let mut enc_changed = on_demand_notification(0, "HISTMSG1", "one");
    enc_changed.enc_handle = Some("synthetic-other-handle".to_string());
    assert!(!receive(&client, &dup_info, enc_changed).await);
    assert!(pending(&client, &dup_info).await.is_some());
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_CONFLICT").await, 1);

    // An unknown wire field differs. Same expectation through the raw carrier.
    fn nested(field: u32, body: &[u8]) -> Bytes {
        let mut wire = Vec::new();
        waproto::protobuf::encoding::encode_varint(u64::from(field) << 3 | 2, &mut wire);
        waproto::protobuf::encoding::encode_varint(body.len() as u64, &mut wire);
        wire.extend_from_slice(body);
        Bytes::from(wire)
    }
    let mut wire = waproto::codec::history_sync_notification_to_vec(&on_demand_notification(
        0, "HISTMSG1", "one",
    ));
    wire.extend_from_slice(&[0xc0, 0x3e, 0x7b]);
    let protocol = nested(
        waproto::tags::message::protocol_message::HISTORY_SYNC_NOTIFICATION,
        &wire,
    );
    let carrier = nested(waproto::tags::message::PROTOCOL_MESSAGE, &protocol);
    assert!(
        client
            .commit_history_sync_carrier(&dup_info, carrier)
            .await
            .is_err()
    );
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 3);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn on_demand_duplicate_repeats_receipt_attempt_after_first_receipt_fails() {
    let (client, hook, transport) = memory_client().await;
    let dup_info = info("ONDEMAND_RECEIPT_RETRY");
    // No socket: the completion receipt send fails, but inline processing
    // still completes. Account identity stays put, as it would for a
    // transport failure on a healthy client.
    let saved_socket = client.noise_socket.lock().unwrap().take();
    assert!(
        receive(
            &client,
            &dup_info,
            on_demand_notification(0, "HISTMSG1", "one")
        )
        .await
    );
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(
        hist_receipt_count(&transport, "ONDEMAND_RECEIPT_RETRY").await,
        0
    );

    *client.noise_socket.lock().unwrap() = saved_socket;
    assert!(
        receive(
            &client,
            &dup_info,
            on_demand_notification(0, "HISTMSG1", "one")
        )
        .await
    );
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(
        hook.chunks.load(Ordering::SeqCst),
        1,
        "the healthy redelivery repeats the receipt, not the processing"
    );
    assert_eq!(
        hist_receipt_count(&transport, "ONDEMAND_RECEIPT_RETRY").await,
        1
    );
    assert!(pending(&client, &dup_info).await.is_none());
}

struct CountingHistoryHttp {
    body: Vec<u8>,
    requests: AtomicUsize,
}

#[async_trait::async_trait]
impl crate::http::HttpClient for CountingHistoryHttp {
    async fn execute(
        &self,
        _request: crate::http::HttpRequest,
    ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        Ok(crate::http::HttpResponse::new(200, self.body.clone()))
    }
}

fn on_demand_external_notification() -> (wa::message::HistorySyncNotification, Vec<u8>) {
    let mut notification = on_demand_notification(0, "HISTMSG1", "one");
    let compressed = notification
        .initial_hist_bootstrap_inline_payload
        .take()
        .unwrap();
    let encrypted =
        wacore::upload::encrypt_media(&compressed, wacore::download::MediaType::History).unwrap();
    notification.direct_path = Some("/synthetic-history".to_string());
    notification.media_key = Some(encrypted.media_key.as_bytes().to_vec());
    notification.file_sha256 = Some(encrypted.file_sha256.as_bytes().to_vec());
    notification.file_enc_sha256 = Some(encrypted.file_enc_sha256.as_bytes().to_vec());
    (notification, encrypted.data_to_upload)
}

#[tokio::test]
async fn on_demand_external_duplicate_skips_second_download_but_repeats_receipt() {
    let (notification_proto, body) = on_demand_external_notification();
    let http = Arc::new(CountingHistoryHttp {
        body,
        requests: AtomicUsize::new(0),
    });
    let (client, hook, transport, receiver) = client_with_http_and_runtime(
        Arc::new(wacore::store::in_memory::InMemoryBackend::new()),
        Arc::new(crate::runtime_impl::TokioRuntime),
        http.clone(),
    )
    .await;
    client.start_sync_task_worker(receiver);
    *client.media_conn.write().await = Some(crate::mediaconn::MediaConn {
        auth: "synthetic-history-auth".to_string(),
        ttl: 300,
        auth_ttl: Some(300),
        hosts: vec![crate::mediaconn::MediaConnHost::new(
            "cdn.example.invalid".to_string(),
        )],
        fetched_at: wacore::time::Instant::now(),
    });
    let dup_info = info("ONDEMAND_EXTERNAL");
    assert!(receive(&client, &dup_info, notification_proto.clone()).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(http.requests.load(Ordering::SeqCst), 1);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_EXTERNAL").await, 1);

    // Exact live copy: the hook runs again per delivery, but the blob is not
    // downloaded or processed a second time. The receipt attempt repeats.
    assert!(receive(&client, &dup_info, notification_proto.clone()).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(http.requests.load(Ordering::SeqCst), 1);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_EXTERNAL").await, 2);

    // Explicit host replay bypasses coalescing and downloads again.
    hook.require_journal.store(false, Ordering::SeqCst);
    let wire = waproto::codec::history_sync_notification_to_vec(&notification_proto);
    client
        .replay_history_sync_notification(&key(&dup_info), &wire)
        .await
        .unwrap();
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(http.requests.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_EXTERNAL").await, 3);

    // Admission still runs per delivery and short-circuits before the hook.
    let notifications_before = hook.notifications.load(Ordering::SeqCst);
    client.set_skip_history_sync(true);
    assert!(receive(&client, &dup_info, notification_proto.clone()).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(
        hook.notifications.load(Ordering::SeqCst),
        notifications_before
    );
    assert_eq!(http.requests.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_EXTERNAL").await, 4);
}

async fn completed_match_receipt_count_after_permit(shutdown: bool) -> usize {
    let (client, hook, transport) = memory_client().await;
    let digest = wacore::types::byte_roles::OnDemandHistoryDigest::from_bytes([7u8; 32]);
    client.record_completed_on_demand(digest);
    let match_info = info("ONDEMAND_TERMINAL");
    let mut tracker = client.begin_history_sync_task(0);
    tracker.set_durable_context(key(&match_info), Some(digest));
    let permit = client.acquire_history_sync_permit().await.unwrap();
    if shutdown {
        client.signal_shutdown_sync();
    }
    client
        .process_history_sync_task_with_permit(
            "ONDEMAND_TERMINAL".to_string(),
            on_demand_notification(0, "HISTMSG1", "one").into(),
            &mut tracker,
            permit,
        )
        .await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(
        hook.chunks.load(Ordering::SeqCst),
        0,
        "the completed-match shortcut must not run the inner processor"
    );
    hist_receipt_count(&transport, "ONDEMAND_TERMINAL").await
}

#[tokio::test]
async fn on_demand_completed_match_attempts_receipt_when_running() {
    assert_eq!(completed_match_receipt_count_after_permit(false).await, 1);
}

#[tokio::test]
async fn on_demand_completed_match_skips_receipt_after_terminal_shutdown() {
    assert_eq!(completed_match_receipt_count_after_permit(true).await, 0);
}

#[tokio::test]
async fn on_demand_failed_chunk_still_processes_on_redelivery() {
    let (client, hook, transport) = memory_client().await;
    let dup_info = info("ONDEMAND_CHUNK_RETRY");
    hook.fail.store(2, Ordering::SeqCst);
    assert!(
        receive(
            &client,
            &dup_info,
            on_demand_notification(0, "HISTMSG1", "one")
        )
        .await
    );
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(
        hist_receipt_count(&transport, "ONDEMAND_CHUNK_RETRY").await,
        0
    );

    hook.fail.store(0, Ordering::SeqCst);
    assert!(
        receive(
            &client,
            &dup_info,
            on_demand_notification(0, "HISTMSG1", "one")
        )
        .await
    );
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert_eq!(
        hist_receipt_count(&transport, "ONDEMAND_CHUNK_RETRY").await,
        1
    );
}

struct ToggleCaptureHook {
    fail: AtomicBool,
    attempts: AtomicUsize,
    successes: AtomicUsize,
}

#[async_trait::async_trait]
impl crate::types::durability_hook::HistorySyncCaptureHook for ToggleCaptureHook {
    async fn on_history_sync(
        &self,
        _client: Arc<Client>,
        _message_id: &str,
        _sync_type: Option<wa::message::HistorySyncType>,
        _compressed: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err("capture store unavailable".into());
        }
        self.successes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn on_demand_failed_capture_with_durability_still_processes_on_redelivery() {
    let (client, hook, transport) = memory_client().await;
    let capture = Arc::new(ToggleCaptureHook {
        fail: AtomicBool::new(true),
        attempts: AtomicUsize::new(0),
        successes: AtomicUsize::new(0),
    });
    client
        .history_sync_capture_hook
        .set(capture.clone())
        .ok()
        .unwrap();
    let dup_info = info("ONDEMAND_CAPTURE_RETRY");
    assert!(
        receive(
            &client,
            &dup_info,
            on_demand_notification(0, "HISTMSG1", "one")
        )
        .await
    );
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(capture.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(capture.successes.load(Ordering::SeqCst), 0);
    assert_eq!(
        hist_receipt_count(&transport, "ONDEMAND_CAPTURE_RETRY").await,
        0
    );

    capture.fail.store(false, Ordering::SeqCst);
    assert!(
        receive(
            &client,
            &dup_info,
            on_demand_notification(0, "HISTMSG1", "one")
        )
        .await
    );
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert_eq!(capture.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(capture.successes.load(Ordering::SeqCst), 1);
    assert_eq!(
        hist_receipt_count(&transport, "ONDEMAND_CAPTURE_RETRY").await,
        1
    );
}

fn on_demand_payload_notification(
    conversations: Vec<wa::Conversation>,
) -> wa::message::HistorySyncNotification {
    let mut history = wa::HistorySync::default();
    history.sync_type = wa::history_sync::HistorySyncType::ON_DEMAND;
    history.conversations = conversations;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&waproto::codec::history_sync_to_vec(&history))
        .unwrap();
    let compressed = encoder.finish().unwrap();
    let mut notification = wa::message::HistorySyncNotification::default();
    notification.sync_type = Some(wa::message::HistorySyncType::ON_DEMAND);
    notification.file_length = Some(compressed.len() as u64);
    notification.chunk_order = Some(0);
    notification.progress = Some(50);
    notification.peer_data_request_session_id = Some("synthetic-ondemand-session".into());
    notification.initial_hist_bootstrap_inline_payload = Some(compressed);
    notification
}

fn secret_history_message(chat: &str, msg_id: &str, secret: &[u8; 32]) -> wa::HistorySyncMsg {
    let mut proto_value = wa::HistorySyncMsg::default();
    proto_value.message = waproto::protobuf::MessageField::some({
        let mut proto_value = wa::WebMessageInfo::default();
        proto_value.key = waproto::protobuf::MessageField::some({
            let mut proto_value = wa::MessageKey::default();
            proto_value.remote_jid = Some(chat.to_string());
            proto_value.from_me = Some(false);
            proto_value.id = Some(msg_id.to_string());
            proto_value
        });
        proto_value.message = waproto::protobuf::MessageField::some({
            let mut proto_value = wa::Message::default();
            proto_value.conversation = Some("historical".to_string());
            proto_value
        });
        proto_value.message_secret = Some(secret.to_vec());
        proto_value.message_timestamp = Some(wacore::time::now_secs() as u64 - 60);
        proto_value
    });
    proto_value.msg_order_id = Some(1);
    proto_value
}

fn secret_conversation(chat: &str, msg_id: &str, secret: &[u8; 32]) -> wa::Conversation {
    let mut conversation = wa::Conversation::default();
    conversation.id = chat.into();
    conversation.messages = vec![secret_history_message(chat, msg_id, secret)];
    conversation
}

#[tokio::test]
async fn on_demand_failed_secret_write_retries_on_redelivery_then_coalesces() {
    let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("put_msg_secrets", failing.clone()));
    let (client, hook, transport) = client(Arc::new(probe)).await;
    let backend = client.persistence_manager.backend();
    let chat = "15550000002@s.whatsapp.net";
    let secret = crate::MessageSecret::from_bytes([0x44u8; 32]);
    let notification = on_demand_payload_notification(vec![secret_conversation(
        chat,
        "SECRET_MSG",
        secret.as_bytes(),
    )]);
    let dup_info = info("ONDEMAND_SECRET_FAIL");

    assert!(receive(&client, &dup_info, notification.clone()).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(
        backend
            .get_msg_secret(chat, chat, "SECRET_MSG")
            .await
            .unwrap(),
        None,
        "the failed write must not persist"
    );
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 1);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(
        hist_receipt_count(&transport, "ONDEMAND_SECRET_FAIL").await,
        1
    );

    failing.store(false, Ordering::SeqCst);
    assert!(receive(&client, &dup_info, notification.clone()).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(
        backend
            .get_msg_secret(chat, chat, "SECRET_MSG")
            .await
            .unwrap(),
        Some(secret),
        "the identical redelivery must retry the failed write"
    );
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert_eq!(
        hist_receipt_count(&transport, "ONDEMAND_SECRET_FAIL").await,
        2
    );

    assert!(receive(&client, &dup_info, notification).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 3);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert_eq!(
        hist_receipt_count(&transport, "ONDEMAND_SECRET_FAIL").await,
        3
    );
}

#[tokio::test]
async fn on_demand_failed_tc_token_retries_and_later_work_continues() {
    let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("store_received_tc_token", failing.clone()));
    let (entered_tx, entered_rx) = async_channel::unbounded::<()>();
    let (gate_tx, gate_rx) = async_channel::unbounded::<()>();
    let gate_enabled = Arc::new(AtomicBool::new(true));
    probe.gate_method = "store_received_tc_token";
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(gate_rx);
    let (client, hook, transport) = client(Arc::new(probe)).await;
    let backend = client.persistence_manager.backend();
    let chat_a = "15550000011@s.whatsapp.net";
    let chat_b = "15550000012@s.whatsapp.net";
    let secret = crate::MessageSecret::from_bytes([0x55u8; 32]);
    let mut conversation_a = secret_conversation(chat_a, "SECRET_A", secret.as_bytes());
    conversation_a.tc_token = Some(vec![0xa1, 0xa2]);
    conversation_a.tc_token_timestamp = Some(1000);
    let mut conversation_b = secret_conversation(chat_b, "HIST_B", &[0x66u8; 32]);
    conversation_b.tc_token = Some(vec![0xb1, 0xb2]);
    conversation_b.tc_token_timestamp = Some(1001);
    // The second conversation carries no secret seeding expectation; its
    // message secret would seed under the same rules, so clear it to keep
    // this test about tc candidates plus the first conversation's secret.
    conversation_b.messages[0]
        .message
        .as_option_mut()
        .unwrap()
        .message_secret = None;
    let notification = on_demand_payload_notification(vec![conversation_a, conversation_b]);
    let dup_info = info("ONDEMAND_TC_FAIL");

    let operation = tokio::spawn({
        let client = client.clone();
        let dup_info = dup_info.clone();
        let notification = notification.clone();
        async move { receive(&client, &dup_info, notification).await }
    });
    // Both candidates are attempted even though the first write fails.
    for _ in 0..2 {
        tokio::time::timeout(std::time::Duration::from_secs(10), entered_rx.recv())
            .await
            .expect("tc token write should be attempted")
            .unwrap();
        gate_tx.send(()).await.unwrap();
    }
    assert!(operation.await.unwrap());
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert!(
        backend.get_tc_token("15550000011").await.unwrap().is_none(),
        "the first failed tc write must not persist"
    );
    assert!(backend.get_tc_token("15550000012").await.unwrap().is_none());
    assert_eq!(
        backend
            .get_msg_secret(chat_a, chat_a, "SECRET_A")
            .await
            .unwrap(),
        Some(secret),
        "secret seeding still runs after tc failures in the same delivery"
    );
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 1);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 1);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_TC_FAIL").await, 1);
    assert!(entered_rx.try_recv().is_err(), "no third tc write attempt");

    gate_enabled.store(false, Ordering::SeqCst);
    failing.store(false, Ordering::SeqCst);
    assert!(receive(&client, &dup_info, notification.clone()).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(
        backend
            .get_tc_token("15550000011")
            .await
            .unwrap()
            .unwrap()
            .token,
        wacore::types::byte_roles::TcToken::from_vec(vec![0xa1, 0xa2]),
        "the identical redelivery must retry the failed tc write"
    );
    assert_eq!(
        backend
            .get_tc_token("15550000012")
            .await
            .unwrap()
            .unwrap()
            .token,
        wacore::types::byte_roles::TcToken::from_vec(vec![0xb1, 0xb2])
    );
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 2);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_TC_FAIL").await, 2);

    assert!(receive(&client, &dup_info, notification).await);
    history_idle(&client).await;
    crate::test_utils::wait_for_outbound_tasks(&client).await;
    assert_eq!(hook.notifications.load(Ordering::SeqCst), 3);
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert_eq!(hist_receipt_count(&transport, "ONDEMAND_TC_FAIL").await, 3);
}

#[tokio::test]
async fn on_demand_replay_keeps_best_effort_secret_write_result() {
    let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("put_msg_secrets", failing.clone()));
    let (client, hook, _transport) = client(Arc::new(probe)).await;
    let backend = client.persistence_manager.backend();
    let chat = "15550000002@s.whatsapp.net";
    let secret = crate::MessageSecret::from_bytes([0x44u8; 32]);
    let notification = on_demand_payload_notification(vec![secret_conversation(
        chat,
        "SECRET_MSG",
        secret.as_bytes(),
    )]);
    let dup_info = info("ONDEMAND_REPLAY_BEST_EFFORT");
    assert!(receive(&client, &dup_info, notification.clone()).await);
    history_idle(&client).await;
    assert_eq!(
        backend
            .get_msg_secret(chat, chat, "SECRET_MSG")
            .await
            .unwrap(),
        None
    );

    hook.require_journal.store(false, Ordering::SeqCst);
    let wire = waproto::codec::history_sync_notification_to_vec(&notification);
    client
        .replay_history_sync_notification(&key(&dup_info), &wire)
        .await
        .unwrap();
    assert_eq!(hook.chunks.load(Ordering::SeqCst), 2);
    assert_eq!(
        backend
            .get_msg_secret(chat, chat, "SECRET_MSG")
            .await
            .unwrap(),
        None,
        "replay keeps its best-effort result for ancillary writes"
    );

    failing.store(false, Ordering::SeqCst);
    client
        .replay_history_sync_notification(&key(&dup_info), &wire)
        .await
        .unwrap();
    assert_eq!(
        backend
            .get_msg_secret(chat, chat, "SECRET_MSG")
            .await
            .unwrap(),
        Some(secret)
    );
}
