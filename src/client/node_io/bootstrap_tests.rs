use super::*;
use crate::test_utils::{
    asked_collections, authenticate_iq_test_client, create_iq_test_client_with_backend,
};

fn start(client: &Arc<Client>) -> tokio::task::JoinHandle<()> {
    let generation = client.connection_generation.load(Ordering::SeqCst);
    tokio::spawn({
        let client = client.clone();
        async move {
            #[cfg(feature = "bench-harness")]
            let startup = client.bench_startup.begin();
            client
                .run_initial_app_state_sync(
                    generation,
                    client.needs_initial_full_sync.is_armed(),
                    client
                        .persistence_manager
                        .get_device_snapshot()
                        .push_name
                        .is_empty(),
                    #[cfg(feature = "bench-harness")]
                    &startup,
                )
                .await;
        }
    })
}

#[tokio::test]
async fn reconnect_still_owes_regular_collections_after_the_push_name_lands() {
    use crate::test_utils::{poll_until, spawn_scripted_iq_server, wait_for_notifier_listeners};
    let (client, transport) =
        create_iq_test_client_with_backend(Arc::new(wacore::store::InMemoryBackend::new())).await;
    authenticate_iq_test_client(&client);
    assert!(!client.needs_initial_full_sync.is_armed());
    assert!(
        client
            .persistence_manager
            .get_device_snapshot()
            .push_name
            .is_empty()
    );
    let answers = Arc::new(tokio::sync::Semaphore::new(0));
    let server = spawn_scripted_iq_server(&client, &transport, vec![], 0, answers.clone());
    let first = start(&client);
    assert_eq!(
        asked_collections(&transport, 0).await,
        ["critical_block", "critical_unblock_low"]
    );
    // A stored key lets setting_pushName publish this command before a new share.
    client
        .persistence_manager
        .process_command(DeviceCommand::SetPushName("Test profile".into()))
        .await;
    answers.add_permits(1);
    wait_for_notifier_listeners(&client.initial_keys_synced_notifier, 1).await;
    client.notify_connection_shutdown();
    first.await.unwrap();
    assert!(!client.is_session_ready());
    assert!(
        !client
            .persistence_manager
            .get_device_snapshot()
            .push_name
            .is_empty()
    );
    assert!(client.needs_initial_full_sync.is_armed());

    let generation = client.connection_generation.load(Ordering::SeqCst);
    client.set_generation_for_test(generation + 1, Ordering::SeqCst);
    client.reset_connection_shutdown();
    authenticate_iq_test_client(&client);
    client
        .initial_app_state_keys_received
        .store(true, Ordering::Release);
    answers.add_permits(1);
    start(&client).await.unwrap();
    let mut asked = asked_collections(&transport, 2).await;
    asked.sort_unstable();
    assert_eq!(asked, ["regular", "regular_high", "regular_low"]);
    assert!(client.needs_initial_full_sync.is_armed());
    answers.add_permits(1);
    poll_until("the replacement bootstrap to settle", || {
        !client.needs_initial_full_sync.is_armed()
    })
    .await;
    server.abort();
}

#[tokio::test]
async fn fetching_does_not_restart_the_auto_share_grace() {
    let (client, _) =
        create_iq_test_client_with_backend(Arc::new(wacore::store::InMemoryBackend::new())).await;
    authenticate_iq_test_client(&client);
    let deadline = client.runtime.monotonic_time() + Client::CRITICAL_SYNC_TIMEOUT;
    for (elapsed, expected_ready) in [(0, false), (9, false), (10, true), (11, true)] {
        let scope = client.sync_scope(Some(deadline - Duration::from_secs(elapsed)));
        let wait = client.wait_for_initial_share(scope);
        futures::pin_mut!(wait);
        assert_eq!(futures::poll!(wait).is_ready(), expected_ready);
    }
}

#[tokio::test]
async fn shutdown_during_device_discovery_stops_the_critical_fetch() {
    use crate::test_utils::{ScriptStep, decode_sent_iq, spawn_scripted_iq_server};
    let (client, transport) =
        create_iq_test_client_with_backend(Arc::new(wacore::store::InMemoryBackend::new())).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn_device("15550001001", 1))))
        .await;
    authenticate_iq_test_client(&client);
    let task = start(&client);
    let devices = decode_sent_iq(&transport, 0).await;
    assert!(devices.get().get_optional_child("usync").is_some());
    client.notify_connection_shutdown();
    let server = spawn_scripted_iq_server(
        &client,
        &transport,
        vec![ScriptStep::Error("503", None)],
        1,
        Arc::new(tokio::sync::Semaphore::new(0)),
    );
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transport.sent().len(), 1);
    assert!(!client.is_session_ready());
    server.abort();
}

#[tokio::test]
async fn a_refusal_keeps_one_deadline_across_the_key_share_wait() {
    use crate::test_utils::{ScriptStep, spawn_scripted_iq_server, wait_for_notifier_listeners};
    let (client, transport) =
        create_iq_test_client_with_backend(Arc::new(wacore::store::InMemoryBackend::new())).await;
    authenticate_iq_test_client(&client);
    tokio::time::pause();
    let task = start(&client);
    let name = WAPatchName::CriticalBlock;
    assert_eq!(
        asked_collections(&transport, 0).await,
        ["critical_block", "critical_unblock_low"]
    );
    client.schedule_app_state_retry(
        vec![name],
        client.sync_scope(None),
        SyncSettles::JustTheCollections,
        false,
    );
    let server = spawn_scripted_iq_server(
        &client,
        &transport,
        vec![ScriptStep::Error("503", Some("30"))],
        1,
        Arc::new(tokio::sync::Semaphore::new(0)),
    );
    wait_for_notifier_listeners(&client.initial_keys_synced_notifier, 1).await;
    let deadline = client.collection_retry_floor_deadline(name).unwrap();
    assert!(deadline > client.runtime.monotonic_time());
    assert!(!client.is_session_ready());
    client
        .initial_app_state_keys_received
        .store(true, Ordering::Release);
    client.initial_keys_synced_notifier.notify(usize::MAX);
    task.await.unwrap();
    for collection in [name, WAPatchName::CriticalUnblockLow] {
        assert_eq!(
            client.collection_retry_floor_deadline(collection),
            Some(deadline)
        );
    }
    client.notify_connection_shutdown();
    server.abort();
}

#[tokio::test]
async fn expired_refusal_still_retries_and_joins_background_settlement() {
    use crate::test_utils::{poll_until, spawn_scripted_iq_server};
    let (client, transport) =
        create_iq_test_client_with_backend(Arc::new(wacore::store::InMemoryBackend::new())).await;
    authenticate_iq_test_client(&client);
    let scope = client.sync_scope(None);
    client.settle_bootstrap(scope, true);
    let obligation = client
        .schedule_refused_critical_floor(
            vec![WAPatchName::CriticalBlock],
            scope,
            wacore::time::Instant::ZERO,
            false,
        )
        .expect("the retry and the background sync share settlement");
    assert_eq!(obligation.report(false, scope.generation()), None);
    assert!(client.needs_initial_full_sync.is_armed());
    let server = spawn_scripted_iq_server(
        &client,
        &transport,
        vec![],
        1,
        Arc::new(tokio::sync::Semaphore::new(0)),
    );
    assert_eq!(asked_collections(&transport, 0).await, ["critical_block"]);
    poll_until("the retry to settle after the background sync", || {
        !client.needs_initial_full_sync.is_armed()
    })
    .await;
    server.abort();
}

#[tokio::test]
async fn initial_snapshot_request_can_precede_the_key_share() {
    let (client, transport) =
        create_iq_test_client_with_backend(Arc::new(wacore::store::InMemoryBackend::new())).await;
    authenticate_iq_test_client(&client);
    tokio::time::pause();
    let task = start(&client);
    crate::test_utils::poll_until("critical IQ before key grace expires", || {
        !transport.sent().is_empty()
    })
    .await;
    let names = asked_collections(&transport, 0).await;
    assert_eq!(names, ["critical_block", "critical_unblock_low"]);
    assert!(!client.is_session_ready());
    task.abort();
}

#[tokio::test]
async fn initial_fetch_follows_device_discovery_and_an_empty_reply_cannot_bypass_the_share() {
    use crate::test_utils::{
        ScriptStep, decode_sent_iq, spawn_scripted_iq_server, wait_for_notifier_listeners,
    };
    let (client, transport) =
        create_iq_test_client_with_backend(Arc::new(wacore::store::InMemoryBackend::new())).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn_device("15550001001", 1))))
        .await;
    authenticate_iq_test_client(&client);
    let task = start(&client);
    let devices = decode_sent_iq(&transport, 0).await;
    assert!(devices.get().get_optional_child("usync").is_some());
    assert_eq!(transport.sent().len(), 1);
    let server = spawn_scripted_iq_server(
        &client,
        &transport,
        vec![ScriptStep::Error("503", None), ScriptStep::Clean],
        2,
        Arc::new(tokio::sync::Semaphore::new(0)),
    );
    assert_eq!(
        asked_collections(&transport, 1).await,
        ["critical_block", "critical_unblock_low"]
    );
    wait_for_notifier_listeners(&client.initial_keys_synced_notifier, 1).await;
    assert!(!client.is_session_ready());
    assert_eq!(transport.sent().len(), 2);
    client.notify_connection_shutdown();
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert!(!client.is_session_ready());
    assert_eq!(transport.sent().len(), 2);
    server.abort();
}
