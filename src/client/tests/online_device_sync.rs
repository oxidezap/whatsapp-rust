//! Observe one fixture spawn without changing the production dedup guard.

use super::*;
use std::pin::Pin;
use std::task::{Context, Poll};

struct Completed(Option<oneshot::Sender<()>>);

impl Drop for Completed {
    fn drop(&mut self) {
        if let Some(completed) = self.0.take() {
            let _ = completed.send(());
        }
    }
}

struct ObservedRefresh {
    // Declaration order fences cancellation too: drop the real future (and
    // its dedup-release guard) BEFORE announcing terminal completion.
    future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
    _completed: Completed,
    gate: Option<oneshot::Receiver<()>>,
    // Fires once, on the first Pending returned by the inner future after
    // the gate opens. Lets a test retire the connection at the exact
    // await the inner future is parked on, instead of guessing with
    // yields.
    pending: Option<oneshot::Sender<()>>,
}

impl Future for ObservedRefresh {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        if let Some(gate) = &mut this.gate {
            match Pin::new(gate).poll(cx) {
                Poll::Pending => return Poll::Pending,
                // Cancelling the test's gate drops the unpolled refresh.
                Poll::Ready(Err(_)) => return Poll::Ready(()),
                Poll::Ready(Ok(())) => this.gate = None,
            }
        }
        let result = this.future.as_mut().poll(cx);
        if matches!(result, Poll::Pending)
            && let Some(pending) = this.pending.take()
        {
            let _ = pending.send(());
        }
        result
    }
}

struct NextRefresh {
    completed: oneshot::Sender<()>,
    gate: Option<oneshot::Receiver<()>>,
    pending: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
pub(super) struct RefreshRuntime {
    next: std::sync::Mutex<Option<NextRefresh>>,
}

impl RefreshRuntime {
    fn observe_inner(
        &self,
        gate: Option<oneshot::Receiver<()>>,
        pending: Option<oneshot::Sender<()>>,
    ) -> oneshot::Receiver<()> {
        let (completed, completion) = oneshot::channel();
        let mut next = self.next.lock().unwrap();
        assert!(next.is_none(), "only one refresh is observed");
        *next = Some(NextRefresh {
            completed,
            gate,
            pending,
        });
        completion
    }

    pub(super) fn observe_next(
        &self,
        gate: Option<oneshot::Receiver<()>>,
    ) -> oneshot::Receiver<()> {
        self.observe_inner(gate, None)
    }

    /// Observe the next spawn and also resolve once its inner future
    /// first returns Pending after the gate opens.
    #[allow(dead_code)]
    pub(super) fn observe_next_with_pending(
        &self,
        gate: Option<oneshot::Receiver<()>>,
    ) -> (oneshot::Receiver<()>, oneshot::Receiver<()>) {
        let (pending_tx, pending_rx) = oneshot::channel();
        let completion = self.observe_inner(gate, Some(pending_tx));
        (completion, pending_rx)
    }
}

#[async_trait::async_trait]
impl Runtime for RefreshRuntime {
    #[cfg(not(target_arch = "wasm32"))]
    fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
        self.spawn_detached(future);
        true
    }
    fn spawn(
        &self,
        future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
    ) -> wacore::runtime::AbortHandle {
        let future = match self.next.lock().unwrap().take() {
            Some(NextRefresh {
                completed,
                gate,
                pending,
            }) => Box::pin(ObservedRefresh {
                future,
                _completed: Completed(Some(completed)),
                gate,
                pending,
            }) as Pin<Box<dyn Future<Output = ()> + Send>>,
            None => future,
        };
        crate::runtime_impl::TokioRuntime.spawn(future)
    }

    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        crate::runtime_impl::TokioRuntime.sleep(duration)
    }

    fn spawn_blocking(
        &self,
        operation: Box<dyn FnOnce() + Send + 'static>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        crate::runtime_impl::TokioRuntime.spawn_blocking(operation)
    }

    fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
        crate::runtime_impl::TokioRuntime.yield_now()
    }
}

pub(super) async fn fixture(name: &str) -> (Arc<Client>, Arc<RefreshRuntime>) {
    let runtime = Arc::new(RefreshRuntime::default());
    let client = crate::test_utils::create_test_client_with_runtime(name, runtime.clone()).await;
    assert!(
        !client.is_socket_connected(),
        "this fixture must exercise refresh failure"
    );
    (client, runtime)
}

/// Authenticated IQ fixture for tests whose refresh must reach the
/// scoped query path. The plain fixture above stays socket-less for the
/// dedup-guard tests.
pub(super) async fn socket_fixture() -> (
    Arc<Client>,
    Arc<RefreshRuntime>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    let runtime = Arc::new(RefreshRuntime::default());
    let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        crate::test_utils::create_test_backend().await,
        runtime.clone(),
        CacheConfig::default(),
    )
    .await;
    crate::test_utils::authenticate_iq_test_client(&client);
    (client, runtime, transport)
}

pub(super) async fn wait(completion: oneshot::Receiver<()>) {
    // Same five-second real deadline as this SQLite fixture's poll_until;
    // completion is an event, not a yield count or a sleep-based assumption.
    tokio::time::timeout(Duration::from_secs(5), completion)
        .await
        .expect("refresh did not terminate within fixture deadline")
        .expect("refresh completion observer disappeared");
}

#[tokio::test]
async fn yield_limit_does_not_prove_release() {
    let (client, runtime) = fixture("online_device_sync_late").await;
    let jid: Jid = "15550000001@s.whatsapp.net".parse().unwrap();
    let (release, gate) = oneshot::channel();
    let mut completion = runtime.observe_next(Some(gate));
    client
        .schedule_unknown_device_sync(jid.clone(), false)
        .await;
    // Counterfactual: exactly the OLD oracle's yield count, not a larger wait.
    // The registered refresh is legitimately late, not a leaked reservation.
    for _ in 0..1_000 {
        tokio::task::yield_now().await;
    }
    assert!(futures::poll!(&mut completion).is_pending());
    assert_eq!(client.pending_device_sync.len(), 1);
    release.send(()).unwrap();
    wait(completion).await;
    // Disconfirmation: a leaked guard would still fail this exact assertion
    // after the REAL refresh future and its captured guard have been dropped.
    assert_eq!(client.pending_device_sync.len(), 0);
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

#[tokio::test]
async fn cancelled_unpolled_refresh_notifies_only_after_guard_release() {
    let (client, runtime) = fixture("online_device_sync_cancelled").await;
    let jid: Jid = "15550000002@s.whatsapp.net".parse().unwrap();
    let (cancel, gate) = oneshot::channel();
    let mut completion = runtime.observe_next(Some(gate));
    client.schedule_unknown_device_sync(jid, false).await;
    assert!(futures::poll!(&mut completion).is_pending());
    assert_eq!(client.pending_device_sync.len(), 1);
    drop(cancel);
    wait(completion).await;
    assert_eq!(client.pending_device_sync.len(), 0);
}

#[tokio::test]
async fn offline_reservation_does_not_fake_online_completion() {
    let (client, runtime) = fixture("offline_device_sync_negative").await;
    let jid: Jid = "15550000003@s.whatsapp.net".parse().unwrap();
    let mut completion = runtime.observe_next(None);
    client.schedule_unknown_device_sync(jid, true).await;
    assert!(futures::poll!(&mut completion).is_pending());
    assert_eq!(client.pending_device_sync.len(), 1);
    // No online task was spawned. Cancel only the unused observer, NEVER the
    // production reservation: it correctly stays queued for the offline drain.
    let unused = runtime.next.lock().unwrap().take();
    assert!(unused.is_some());
    drop(unused);
    assert!(
        completion.await.is_err(),
        "unused observer must not announce completion"
    );
    assert_eq!(client.pending_device_sync.len(), 1);
}

/// A refresh from a dead connection must release only its own claim. Cleanup
/// retires the old claim, the next connection takes a fresh one for the same
/// user, and the old task finishing afterwards must not delete the new claim.
#[tokio::test]
async fn stale_online_guard_does_not_release_next_connection_claim() {
    let (client, runtime) = fixture("online_device_sync_stale_guard").await;
    let jid: Jid = "15550000004@s.whatsapp.net".parse().unwrap();

    let (release_old, gate_old) = oneshot::channel();
    let completion_old = runtime.observe_next(Some(gate_old));
    client
        .schedule_unknown_device_sync(jid.clone(), false)
        .await;
    assert_eq!(client.pending_device_sync.len(), 1);

    client.cleanup_connection_state().await;
    assert_eq!(
        client.pending_device_sync.len(),
        0,
        "cleanup releases the dead connection's online claim"
    );

    let (release_new, gate_new) = oneshot::channel();
    let completion_new = runtime.observe_next(Some(gate_new));
    client
        .schedule_unknown_device_sync(jid.clone(), false)
        .await;
    assert_eq!(client.pending_device_sync.len(), 1);

    release_old.send(()).unwrap();
    wait(completion_old).await;
    assert_eq!(
        client.pending_device_sync.len(),
        1,
        "the stale guard must not release the new connection's claim"
    );

    release_new.send(()).unwrap();
    wait(completion_new).await;
    assert_eq!(client.pending_device_sync.len(), 0);
}

/// A refresh claimed under one account must not invalidate or query after
/// the account changed underneath it. The claim guard protects only the
/// removal, so the task itself rechecks the binding before acting.
#[tokio::test]
async fn online_refresh_skips_work_after_account_change() {
    use crate::store::commands::DeviceCommand;
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};

    let (client, runtime, _transport) = socket_fixture().await;
    let target: Jid = "15550000031@s.whatsapp.net".parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn("15550000032"))))
        .await;
    client
        .update_device_list(DeviceListRecord {
            user: target.user.as_str().into(),
            devices: [DeviceInfo::new(0, None)].into(),
            timestamp: 1,
            phash: None,
            raw_id: Some(1),
        })
        .await
        .unwrap();

    let (release, gate) = oneshot::channel();
    let completion = runtime.observe_next(Some(gate));
    client
        .schedule_unknown_device_sync(target.clone(), false)
        .await;

    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn("15550000033"))))
        .await;
    release.send(()).unwrap();
    wait(completion).await;

    let record = client.load_device_record_for_jid(&target).await;
    let devices: Vec<u16> = record
        .map(|r| r.devices.iter().map(|d| d.device_id()).collect())
        .unwrap_or_default();
    assert_eq!(
        devices,
        vec![0],
        "the stale refresh must not invalidate the cached record"
    );
    assert_eq!(client.pending_device_sync.len(), 0);
}

fn roster_result_node(user: &Jid) -> Node {
    let mut key_index = waproto::whatsapp::ADVKeyIndexList::default();
    key_index.raw_id = Some(1);
    key_index.timestamp = Some(1_700_000_000);
    key_index.current_index = Some(1);
    key_index.valid_indexes = vec![1];
    let signature = crate::test_utils::sign_adv_key_index(
        waproto::codec::adv_key_index_list_to_vec(&key_index),
    );
    NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list")
                .children([NodeBuilder::new("user")
                    .attr("jid", user.to_string())
                    .children([NodeBuilder::new("devices")
                        .children([
                            NodeBuilder::new("device-list")
                                .children([
                                    NodeBuilder::new("device").attr("id", "0").build(),
                                    NodeBuilder::new("device")
                                        .attr("id", "2")
                                        .attr("key-index", "1")
                                        .build(),
                                ])
                                .build(),
                            NodeBuilder::new("key-index-list")
                                .attr("ts", "1700000000")
                                .bytes(signature.into_vec())
                                .build(),
                        ])
                        .build()])
                    .build()])
                .build()])
            .build()])
        .build()
}

async fn seed_device_record(client: &Client, user: &Jid) {
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};
    client
        .update_device_list(DeviceListRecord {
            user: user.user.as_str().into(),
            devices: [DeviceInfo::new(0, None)].into(),
            timestamp: 1,
            phash: None,
            raw_id: Some(1),
        })
        .await
        .unwrap();
}

async fn record_devices(client: &Client, user: &Jid) -> Vec<u16> {
    client
        .load_device_record_for_jid(user)
        .await
        .map(|r| r.devices.iter().map(|d| d.device_id()).collect())
        .unwrap_or_default()
}

/// A refresh claimed on a connection that ends before the task runs must
/// not invalidate or query on the next connection, even for the same
/// account. Cleanup retires the claim and bumps the generation, the next
/// connection reseeds the record, and only then does the old task run.
#[tokio::test]
async fn delayed_online_refresh_on_dead_connection_skips_work() {
    use crate::store::commands::DeviceCommand;

    let (client, runtime, _transport) = socket_fixture().await;
    let target: Jid = "15550000041@s.whatsapp.net".parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn("15550000042"))))
        .await;
    seed_device_record(&client, &target).await;

    let (release, gate) = oneshot::channel();
    let completion = runtime.observe_next(Some(gate));
    client
        .schedule_unknown_device_sync(target.clone(), false)
        .await;
    assert_eq!(client.pending_device_sync.len(), 1);

    client.cleanup_connection_state().await;
    client.reset_connection_shutdown();
    let replacement = Arc::new(crate::transport::mock::CapturingMockTransport::new());
    crate::test_utils::install_iq_test_socket(&client, replacement.clone());
    crate::test_utils::authenticate_iq_test_client(&client);
    assert!(
        client.capture_connection_scope().is_ok(),
        "the replacement connection is fully usable"
    );
    seed_device_record(&client, &target).await;

    release.send(()).unwrap();
    wait(completion).await;
    assert_eq!(
        record_devices(&client, &target).await,
        vec![0],
        "the dead connection's refresh must not invalidate the fresh record"
    );
    assert_eq!(
        replacement.sent_count(),
        0,
        "the dead connection's refresh must not query on the replacement socket"
    );
    assert_eq!(client.pending_device_sync.len(), 0);
}

/// An account replacement on the same connection takes its own claim. The
/// online map holds one claim per user, so the replacement claim
/// replaces the stale account's claim in place; the stale guard's
/// removal then matches nothing and deletes nothing, and the second
/// account's refresh still runs.
#[tokio::test]
async fn account_replacement_claim_is_not_blocked_by_stale_guard() {
    use crate::store::commands::DeviceCommand;

    let (client, runtime, transport) = socket_fixture().await;
    let target: Jid = "15550000051@s.whatsapp.net".parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn("15550000052"))))
        .await;
    seed_device_record(&client, &target).await;

    let (release_old, gate_old) = oneshot::channel();
    let completion_old = runtime.observe_next(Some(gate_old));
    client
        .schedule_unknown_device_sync(target.clone(), false)
        .await;
    assert_eq!(client.pending_device_sync.len(), 1);

    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn("15550000053"))))
        .await;
    let (release_new, gate_new) = oneshot::channel();
    let completion_new = runtime.observe_next(Some(gate_new));
    client
        .schedule_unknown_device_sync(target.clone(), false)
        .await;
    assert_eq!(
        client.pending_device_sync.len(),
        1,
        "one claim per user: the replacement claim replaces the stale account's in place"
    );
    // Ownership probe: under the replacement account the same user
    // coalesces, so the stored claim belongs to the new binding.
    client
        .schedule_unknown_device_sync(target.clone(), false)
        .await;
    assert_eq!(
        client.pending_device_sync.len(),
        1,
        "a repeat schedule under the replacement account is coalesced"
    );

    release_old.send(()).unwrap();
    wait(completion_old).await;
    assert_eq!(
        record_devices(&client, &target).await,
        vec![0],
        "the replaced account's refresh must not invalidate"
    );
    assert_eq!(
        client.pending_device_sync.len(),
        1,
        "the stale guard releases only its own claim"
    );

    release_new.send(()).unwrap();
    // The current account's refresh queries on the live socket. Answer
    // its frame with an error so the task terminates.
    let frame_at = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if transport.sent_count() > 0 {
                break transport.sent_count() - 1;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "refresh query frame arrives"
            );
            tokio::task::yield_now().await;
        }
    };
    let frame = crate::test_utils::decode_sent_iq(&transport, frame_at).await;
    let id = frame
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let error = NodeBuilder::new("iq")
        .attr("type", "error")
        .children([NodeBuilder::new("error").attr("code", "500").build()])
        .build();
    crate::test_utils::answer_iq(&client, &id, &error).await;
    wait(completion_new).await;
    assert_eq!(
        record_devices(&client, &target).await,
        vec![0],
        "the current account's failed query keeps the previous record"
    );
    assert_eq!(client.pending_device_sync.len(), 0);
}

/// The await gap between the live check and the registry lock: the task
/// passes its checks, blocks acquiring the lock, and its connection
/// retires meanwhile. Releasing the lock must not let it invalidate the
/// replacement connection's fresh row. This scenario retires by shutdown
/// signal alone, with no generation bump. The generation-change control
/// is `delayed_online_refresh_on_dead_connection_skips_work`, which runs
/// a real cleanup.
#[tokio::test]
async fn delayed_online_refresh_blocked_on_registry_lock_skips_after_retire() {
    use crate::store::commands::DeviceCommand;

    let (client, runtime, transport) = socket_fixture().await;
    let target: Jid = "15550000061@s.whatsapp.net".parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn("15550000062"))))
        .await;
    seed_device_record(&client, &target).await;
    crate::test_utils::seed_adv_primary(&client, &target).await;

    let registry_guard = client.device_topology.lock_registry().await;
    let lock_refs = client.device_topology.registry_lock_refs_for_test();
    let completion = runtime.observe_next(None);
    client
        .schedule_unknown_device_sync(target.clone(), false)
        .await;
    // Deliver a valid differing roster on the old socket. The first
    // Pending in this path is the USync IQ wait, not the registry
    // lock, so the worker is witnessed on the registry lease itself.
    let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let id = frame
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    crate::test_utils::answer_iq(&client, &id, &roster_result_node(&target)).await;
    crate::test_utils::poll_until("refresh worker queued on the registry lock", || {
        client.device_topology.registry_lock_refs_for_test() > lock_refs
    })
    .await;

    client.notify_connection_shutdown();
    let replacement = Arc::new(crate::transport::mock::CapturingMockTransport::new());
    crate::test_utils::install_iq_test_socket(&client, replacement.clone());
    client.reset_connection_shutdown();
    crate::test_utils::authenticate_iq_test_client(&client);
    assert!(
        client.capture_connection_scope().is_ok(),
        "the replacement connection is fully usable"
    );
    drop(registry_guard);

    wait(completion).await;
    assert_eq!(
        record_devices(&client, &target).await,
        vec![0],
        "the retired refresh must not invalidate after acquiring the lock"
    );
    assert_eq!(
        replacement.sent_count(),
        0,
        "the retired refresh must not query on the replacement socket"
    );
    assert_eq!(client.pending_device_sync.len(), 0);
}

/// The same gap one step later: the direct refresh query is in flight
/// when its connection retires by signal alone and a replacement socket
/// is installed. The late error reply must not publish or send anything
/// on the replacement, and the previous record stays intact.
#[tokio::test]
async fn delayed_online_refresh_retired_before_reply_sends_nothing_on_replacement() {
    use crate::store::commands::DeviceCommand;

    let (client, runtime, transport) = socket_fixture().await;
    let target: Jid = "15550000071@s.whatsapp.net".parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn("15550000072"))))
        .await;
    seed_device_record(&client, &target).await;
    crate::test_utils::seed_adv_primary(&client, &target).await;

    let completion = runtime.observe_next(None);
    client
        .schedule_unknown_device_sync(target.clone(), false)
        .await;
    let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let id = frame
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();

    client.notify_connection_shutdown();
    let replacement = Arc::new(crate::transport::mock::CapturingMockTransport::new());
    crate::test_utils::install_iq_test_socket(&client, replacement.clone());
    client.reset_connection_shutdown();
    crate::test_utils::authenticate_iq_test_client(&client);
    assert!(
        client.capture_connection_scope().is_ok(),
        "the replacement connection is fully usable"
    );

    // The late reply arrives through the real incoming-node path, as
    // a network reply would, not the waiter-only test helper.
    let error = NodeBuilder::new("iq")
        .attr("type", "error")
        .attr("id", id.as_str())
        .children([NodeBuilder::new("error").attr("code", "500").build()])
        .build();
    client
        .process_node(crate::test_utils::node_to_owned_ref(&error))
        .await;

    wait(completion).await;
    assert_eq!(
        replacement.sent_count(),
        0,
        "retired refresh sends nothing on the replacement socket"
    );
    assert_eq!(
        record_devices(&client, &target).await,
        vec![0],
        "previous record survives the retired refresh"
    );
    assert_eq!(
        client.pending_device_sync.len(),
        0,
        "the online claim is released"
    );
}
