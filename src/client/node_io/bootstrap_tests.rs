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
                    true,
                    false,
                    #[cfg(feature = "bench-harness")]
                    &startup,
                )
                .await;
        }
    })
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
async fn a_refusal_floors_existing_retries_before_waiting_for_the_share() {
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
    assert!(client.collection_retry_floor_pending(name));
    assert!(!client.is_session_ready());
    client.notify_connection_shutdown();
    task.await.unwrap();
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
