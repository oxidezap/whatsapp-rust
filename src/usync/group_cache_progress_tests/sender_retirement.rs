use super::*;
use crate::store::commands::DeviceCommand;
use crate::store::release::tests::ProbeBackend;
use std::sync::atomic::{AtomicBool, Ordering};

async fn publish_sender(client: &Client, phone: &Jid, lid: &Jid) {
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
}

async fn refresh_reply_id(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
) -> String {
    decode_sent_iq(transport, 0)
        .await
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned()
}

#[tokio::test]
async fn pn_group_refresh_cannot_publish_under_the_replacement_lid() {
    let (mut backend, _) = ProbeBackend::new();
    let storage = Arc::clone(&backend.backend);
    let enabled = Arc::new(AtomicBool::new(false));
    let (release, gate) = async_channel::bounded(1);
    let (entered, parked) = async_channel::bounded(1);
    backend.gate_method = "after:get_devices_batch";
    backend.gate_once = true;
    backend.gate_enabled = Some(Arc::clone(&enabled));
    backend.gate = Some(gate);
    backend.entered = Some(entered);
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103271");
    let lid = Jid::lid("100000000000271");
    let replacement = Jid::lid("100000000000272");
    publish_sender(&client, &phone, &lid).await;
    seed_adv_primary(&client, &phone).await;
    storage
        .update_device_list(registry_record_with_device(&lid, 7))
        .await
        .unwrap();
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let phone = phone.clone();
        async move {
            client
                .fetch_group_user_devices(&[phone], crate::cache::Freshness::Refresh, None, None)
                .await
        }
    });

    let id = refresh_reply_id(&transport).await;
    enabled.store(true, Ordering::Release);
    let reply = adv_wire_response_with_device(&phone, signed_key_index_bytes(vec![1], 1), 8);
    answer_iq(&client, &id, &reply).await;
    tokio::time::timeout(Duration::from_secs(5), parked.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(client.device_topology.try_lock_registry().is_none());
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(replacement.clone())))
        .await;
    release.send(()).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        result.err().unwrap().kind(),
        DeviceSyncErrorKind::StaleDeviceResponse
    ));
    assert!(
        storage
            .get_devices(&replacement.user)
            .await
            .unwrap()
            .is_none()
    );
    let original = storage.get_devices(&lid.user).await.unwrap().unwrap();
    assert_eq!(record_device_ids(&original), [0, 7]);
}

#[tokio::test]
async fn omitted_sender_keeps_its_roster_when_a_peer_shares_the_phone_digits() {
    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103273");
    let lid = Jid::lid("100000000000273");
    let peer = Jid::lid(phone.user.clone());
    publish_sender(&client, &phone, &lid).await;
    seed_adv_primary(&client, &peer).await;
    let storage = client.persistence_manager.backend();
    storage
        .update_device_list(registry_record_with_device(&lid, 7))
        .await
        .unwrap();
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let phone = phone.clone();
        let peer = peer.clone();
        async move {
            client
                .fetch_group_user_devices(
                    &[phone, peer],
                    crate::cache::Freshness::Refresh,
                    None,
                    None,
                )
                .await
        }
    });

    let id = refresh_reply_id(&transport).await;
    let reply = adv_wire_response_with_device(&peer, signed_key_index_bytes(vec![1], 1), 8);
    answer_iq(&client, &id, &reply).await;
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.devices, [phone.clone(), phone.with_device(7)]);
    assert!(storage.get_devices(&peer.user).await.unwrap().is_none());
    let saved = storage.get_devices(&lid.user).await.unwrap().unwrap();
    assert_eq!(record_device_ids(&saved), [0, 7]);
}

#[tokio::test]
async fn retired_group_refresh_releases_guards_during_the_post_commit_peer_read() {
    let (mut backend, _) = ProbeBackend::new();
    let storage = Arc::clone(&backend.backend);
    let enabled = Arc::new(AtomicBool::new(false));
    let (release_ack, ack_gate) = async_channel::bounded(1);
    let (ack_started, ack_parked) = async_channel::bounded(1);
    let (_release_read, read_gate) = async_channel::bounded(1);
    let (read_started, read_parked) = async_channel::bounded(1);
    backend.gate_method = "after:update_device_lists";
    backend.gate_once = true;
    backend.gate = Some(ack_gate);
    backend.entered = Some(ack_started);
    backend.second_gate_method = "get_devices_batch";
    backend.second_gate_enabled = Some(Arc::clone(&enabled));
    backend.second_gate = Some(read_gate);
    backend.second_entered = Some(read_started);
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103274");
    let lid = Jid::lid("100000000000274");
    let peer = Jid::pn("15550103275");
    let omitted = Jid::pn("15550103276");
    publish_sender(&client, &phone, &lid).await;
    seed_adv_primary(&client, &peer).await;
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let peer = peer.clone();
        async move {
            client
                .fetch_group_user_devices(
                    &[phone, peer, omitted],
                    crate::cache::Freshness::Refresh,
                    None,
                    None,
                )
                .await
        }
    });

    let id = refresh_reply_id(&transport).await;
    let reply = adv_wire_response_with_device(&peer, signed_key_index_bytes(vec![1], 1), 8);
    answer_iq(&client, &id, &reply).await;
    tokio::time::timeout(Duration::from_secs(5), ack_parked.recv())
        .await
        .unwrap()
        .unwrap();
    let saved = storage.get_devices(&peer.user).await.unwrap().unwrap();
    assert_eq!(record_device_ids(&saved), [0, 8]);
    enabled.store(true, Ordering::Release);
    release_ack.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), read_parked.recv())
        .await
        .unwrap()
        .unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000275"))))
        .await;

    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .expect("retirement cancels the post-commit peer read")
        .unwrap();
    assert!(matches!(
        result.err().unwrap().kind(),
        DeviceSyncErrorKind::StaleDeviceResponse
    ));
    assert!(client.device_topology.try_lock_registry().is_some());
    drop(
        tokio::time::timeout(Duration::from_secs(5), client.lid_pn_cache.lock_mutation())
            .await
            .unwrap(),
    );
}
