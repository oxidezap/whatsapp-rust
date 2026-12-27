use super::tests::{
    create_test_client, custom_cache_client, dm_own_jid, parkable_store, setup_device_record,
};
use super::*;

#[tokio::test]
async fn paired_roster_discards_host_row_invalidated_while_read_is_parked() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let (store, entered, release) = parkable_store();
    let client = custom_cache_client(
        crate::test_utils::create_test_backend().await,
        store.clone(),
    )
    .await;
    let lid = Jid::lid("100000000000197");
    let phone = Jid::pn("15550103197");
    setup_device_record(&client, &lid.user, &[0, 7]).await;
    store.park_get.store(true, Ordering::Release);

    let reader = tokio::spawn({
        let (client, lid, phone) = (client.clone(), lid.clone(), phone.clone());
        async move { client.get_saved_paired_roster(&lid, &phone, None).await }
    });
    tokio::time::timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    let guard = client.device_topology.lock_registry().await;
    client
        .try_invalidate_device_cache_guarded(&lid.user, &guard)
        .await
        .unwrap();
    drop(guard);
    release.send(()).await.unwrap();

    let (devices, _) = tokio::time::timeout(Duration::from_secs(5), reader)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(devices.is_none());
}

#[tokio::test]
async fn scoped_batch_reconciles_host_cache_when_sender_retires_before_durable_write() {
    use crate::store::commands::DeviceCommand;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};

    let (store, entered, release) = parkable_store();
    let backend = crate::test_utils::create_test_backend().await;
    let client = custom_cache_client(backend.clone(), store.clone()).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103207");
    let lid = Jid::lid("100000000000207");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    let old = DeviceListRecord {
        user: phone.user.as_str().into(),
        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, None)].into(),
        timestamp: 100,
        phash: None,
        raw_id: None,
    };
    backend.update_device_list(old.clone()).await.unwrap();
    let mut next = old.clone();
    next.edit_devices(|devices| devices.retain(|device| device.device_id() != 7));
    let revision = client
        .persistence_manager
        .lock_published_snapshot()
        .account_revision();
    let scope = client
        .capture_paired_sender_scope(&lid, &phone, revision)
        .unwrap();
    store.armed.store(true, Ordering::Release);
    let publish = tokio::spawn({
        let client = client.clone();
        async move {
            let guard = client.device_topology.lock_registry().await;
            client
                .update_device_lists_guarded_scoped(vec![next], None, &guard, Some(&scope))
                .await
        }
    });

    tokio::time::timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000208"))))
        .await;
    release.send(()).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), publish)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );

    let saved = backend.get_devices(&phone.user).await.unwrap();
    assert!(same_optional_device_record(Some(&old), saved.as_ref()));
    assert!(backend.get_devices(&lid.user).await.unwrap().is_none());
    assert!(client.device_registry_cache.get(&lid.user).await.is_none());
}

#[tokio::test]
async fn pn_group_memo_rejects_a_retired_sender_at_resolution() {
    use crate::store::commands::DeviceCommand;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let client = create_test_client().await;
    let group = Jid::group("120363000000000181");
    let sender = Jid::pn("15550103194");
    let replacement = Jid::pn("15550103195");
    let info = Arc::new(GroupRoutingInfo::new(
        vec![sender.clone()],
        AddressingMode::Pn,
    ));
    setup_device_record(&client, &sender.user, &[0, 7]).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(replacement)))
        .await;

    let result = client
        .resolve_group_devices_memoized(&group, &info, &sender)
        .await;
    assert!(matches!(
        result.err().unwrap().kind(),
        crate::usync::DeviceSyncErrorKind::StaleDeviceResponse
    ));
}

#[tokio::test]
async fn dm_roster_projection_stops_when_its_pair_read_outlives_the_connection() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
    let enabled = Arc::new(AtomicBool::new(false));
    let (_release, gate) = async_channel::unbounded();
    let (entered, parked) = async_channel::unbounded();
    backend.gate_method = "get_pn_mapping";
    backend.gate_enabled = Some(enabled.clone());
    backend.gate = Some(gate);
    backend.entered = Some(entered);
    let (client, _) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let phone = Jid::pn("15550103198");
    let lid = Jid::lid("100000000000198");
    setup_device_record(&client, &phone.user, &[0, 7]).await;
    assert!(client.get_devices_from_registry(&lid).await.is_none());

    enabled.store(true, Ordering::Release);
    let lookup = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .resolve_dm_devices_memoized(
                    &phone,
                    &lid,
                    &dm_own_jid(),
                    None,
                    crate::cache::Freshness::CachePreferred,
                )
                .await
                .map(|_| ())
        }
    });
    tokio::time::timeout(Duration::from_secs(5), parked.recv())
        .await
        .expect("projection reads the durable pair")
        .unwrap();
    client.notify_connection_shutdown();
    let error = tokio::time::timeout(Duration::from_secs(5), lookup)
        .await
        .expect("projection stops before the backend resumes")
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("not connected"));
}
