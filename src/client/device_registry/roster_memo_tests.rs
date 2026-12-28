use super::tests::{create_test_client, device_ids_of, dm_own_jid, setup_device_record};
use super::*;
use crate::lid_pn_cache::LearningSource;

async fn save_memo_roster(client: &Client, user: &str) -> wacore::store::traits::DeviceListRecord {
    let record = client.device_registry_cache.get(user).await.unwrap();
    client
        .persistence_manager
        .backend()
        .update_device_list((*record).clone())
        .await
        .unwrap();
    (*record).clone()
}

#[tokio::test]
async fn dm_alias_memo_revalidates_a_durable_remap() {
    use wacore::store::traits::LidPnMappingEntry;

    let client = create_test_client().await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let phone = Jid::pn("15550103178");
    let old_lid = "100000000000178";
    let own = dm_own_jid();
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            old_lid,
            phone.user.as_str(),
            100,
            LearningSource::Usync,
        ))
        .await;
    setup_device_record(&client, old_lid, &[0, 7]).await;
    let mut durable_roster = save_memo_roster(&client, old_lid).await;
    setup_device_record(&client, &phone.user, &[0, 3]).await;
    setup_device_record(&client, &own.user, &[own.device]).await;

    let freshness = crate::cache::Freshness::CachePreferred;
    let first = client
        .resolve_dm_devices_memoized(&phone, &phone, &own, None, freshness)
        .await
        .unwrap();
    assert_eq!(device_ids_of(first.devices(), &phone.user), [0, 7]);
    let repeat = client
        .resolve_dm_devices_memoized(&phone, &phone, &own, None, freshness)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &repeat));

    for companion in [9, 11] {
        let previous_topology = client.device_topology.current();
        durable_roster.devices = [
            wacore::store::traits::DeviceInfo::new(0, None),
            wacore::store::traits::DeviceInfo::new(companion, None),
        ]
        .into();
        client
            .persistence_manager
            .backend()
            .update_device_list(durable_roster.clone())
            .await
            .unwrap();
        assert_eq!(client.device_topology.current(), previous_topology);
        let updated = client
            .resolve_dm_devices_memoized(&phone, &phone, &own, None, freshness)
            .await
            .unwrap();
        assert_eq!(
            device_ids_of(updated.devices(), &phone.user),
            [0, companion]
        );
    }

    let topology = client.device_topology.current();
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: "100000000000179".into(),
            phone_number: phone.user.to_string(),
            created_at: 200,
            updated_at: 200,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    assert_eq!(client.device_topology.current(), topology);

    let remapped = client
        .resolve_dm_devices_memoized(&phone, &phone, &own, None, freshness)
        .await
        .unwrap();
    assert_eq!(device_ids_of(remapped.devices(), &phone.user), [0, 3]);
    assert!(!Arc::ptr_eq(&first, &remapped));
}

#[tokio::test]
async fn group_alias_memo_revalidates_a_durable_remap() {
    use crate::store::commands::DeviceCommand;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::store::traits::LidPnMappingEntry;
    use wacore::types::message::AddressingMode;

    let (client, _) = crate::test_utils::create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let own = dm_own_jid();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(own.clone())))
        .await;
    let peer = Jid::pn("15550103205");
    let old_lid = "100000000000205";
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            old_lid,
            peer.user.as_str(),
            100,
            LearningSource::Usync,
        ))
        .await;
    setup_device_record(&client, old_lid, &[0, 7]).await;
    let mut durable_roster = save_memo_roster(&client, old_lid).await;
    setup_device_record(&client, &peer.user, &[0, 3]).await;
    setup_device_record(&client, &own.user, &[own.device]).await;
    let group: Jid = "120363000000000096@g.us".parse().unwrap();
    let info = Arc::new(GroupRoutingInfo::new(
        vec![peer.clone(), own.clone()],
        AddressingMode::Pn,
    ));

    let first = client
        .resolve_group_devices_memoized(&group, &info, &own)
        .await
        .unwrap();
    assert_eq!(device_ids_of(first.devices(), &peer.user), [0, 7]);
    let repeat = client
        .resolve_group_devices_memoized(&group, &info, &own)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &repeat));

    for companion in [9, 11] {
        let previous_topology = client.device_topology.current();
        durable_roster.devices = [
            wacore::store::traits::DeviceInfo::new(0, None),
            wacore::store::traits::DeviceInfo::new(companion, None),
        ]
        .into();
        client
            .persistence_manager
            .backend()
            .update_device_list(durable_roster.clone())
            .await
            .unwrap();
        assert_eq!(client.device_topology.current(), previous_topology);
        let updated = client
            .resolve_group_devices_memoized(&group, &info, &own)
            .await
            .unwrap();
        assert_eq!(device_ids_of(updated.devices(), &peer.user), [0, companion]);
    }

    let topology = client.device_topology.current();
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: "100000000000206".into(),
            phone_number: peer.user.to_string(),
            created_at: 200,
            updated_at: 200,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    assert_eq!(client.device_topology.current(), topology);
    let remapped = client
        .resolve_group_devices_memoized(&group, &info, &own)
        .await
        .unwrap();
    assert_eq!(device_ids_of(remapped.devices(), &peer.user), [0, 3]);
    assert!(!Arc::ptr_eq(&first, &remapped));
}

async fn warm_dm_alias(
    client: &Arc<Client>,
    phone: &Jid,
    lid: &str,
    own: &Jid,
) -> Arc<wacore::send::ResolvedDmDevices> {
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            lid,
            phone.user.as_str(),
            100,
            LearningSource::Usync,
        ))
        .await;
    setup_device_record(client, lid, &[0, 7]).await;
    save_memo_roster(client, lid).await;
    setup_device_record(client, &phone.user, &[0, 3]).await;
    setup_device_record(client, &own.user, &[own.device]).await;
    let freshness = crate::cache::Freshness::CachePreferred;
    let first = client
        .resolve_dm_devices_memoized(phone, phone, own, None, freshness)
        .await
        .unwrap();
    let warm = client
        .resolve_dm_devices_memoized(phone, phone, own, None, freshness)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &warm));
    assert_eq!(device_ids_of(warm.devices(), &phone.user), [0, 7]);
    warm
}

fn memo_roster(user: &str, companion: u16) -> wacore::store::traits::DeviceListRecord {
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};
    DeviceListRecord {
        user: user.into(),
        devices: [DeviceInfo::new(0, None), DeviceInfo::new(companion, None)].into(),
        timestamp: wacore::time::now_secs(),
        phash: None,
        raw_id: None,
    }
}

#[tokio::test]
async fn alias_memo_refreshes_an_already_cached_phone_fallback() {
    let client = create_test_client().await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let phone = Jid::pn("15550103221");
    let lid = "100000000000221";
    let own = dm_own_jid();
    let _warm = warm_dm_alias(&client, &phone, lid, &own).await;

    let topology = client.device_topology.current();
    let backend = client.persistence_manager.backend();
    backend.delete_devices(lid).await.unwrap();
    backend
        .update_device_list(memo_roster(&phone.user, 11))
        .await
        .unwrap();
    assert_eq!(client.device_topology.current(), topology);

    let updated = client
        .resolve_dm_devices_memoized(
            &phone,
            &phone,
            &own,
            None,
            crate::cache::Freshness::CachePreferred,
        )
        .await
        .unwrap();
    assert_eq!(device_ids_of(updated.devices(), &phone.user), [0, 11]);
}

#[tokio::test]
async fn alias_memo_rechecks_remaps_and_retries_local_writes_during_the_roster_read() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use wacore::store::traits::LidPnMappingEntry;

    for remap in [false, true] {
        let (mut probe, _) = ProbeBackend::new();
        let enabled = Arc::new(AtomicBool::new(false));
        let (release, gate) = async_channel::bounded(1);
        let (entered, parked) = async_channel::bounded(1);
        probe.gate_method = "after:get_devices_batch";
        probe.gate_enabled = Some(Arc::clone(&enabled));
        probe.gate_once = true;
        probe.gate = Some(gate);
        probe.entered = Some(entered);
        let (client, _) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        let phone = Jid::pn("15550103222");
        let lid = "100000000000222";
        let own = dm_own_jid();
        let _warm = warm_dm_alias(&client, &phone, lid, &own).await;
        let backend = client.persistence_manager.backend();
        if !remap {
            backend
                .update_device_list(memo_roster(lid, 9))
                .await
                .unwrap();
        }
        enabled.store(true, Ordering::Release);
        let resolving = tokio::spawn({
            let client = client.clone();
            let phone = phone.clone();
            async move {
                client
                    .resolve_dm_devices_memoized(
                        &phone,
                        &phone,
                        &own,
                        None,
                        crate::cache::Freshness::CachePreferred,
                    )
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), parked.recv())
            .await
            .unwrap()
            .unwrap();
        if remap {
            backend
                .put_lid_mapping(&LidPnMappingEntry {
                    lid: "100000000000223".into(),
                    phone_number: phone.user.to_string(),
                    created_at: 200,
                    updated_at: 200,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
        } else {
            client
                .update_device_list(memo_roster(lid, 11))
                .await
                .unwrap();
        }
        release.send(()).await.unwrap();
        let devices = tokio::time::timeout(Duration::from_secs(5), resolving)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let expected = if remap { 3 } else { 11 };
        assert_eq!(device_ids_of(devices.devices(), &phone.user), [0, expected]);
    }
}

#[tokio::test]
async fn alias_memos_keep_local_removal_when_the_durable_write_fails() {
    use crate::store::commands::DeviceCommand;
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    for group_send in [false, true] {
        let (mut backend, _) = ProbeBackend::new();
        let fail_write = Arc::new(AtomicBool::new(false));
        backend.fail_before_method = Some(("update_device_list", Arc::clone(&fail_write)));
        let (client, _) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let own = dm_own_jid();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own.clone())))
            .await;
        let phone = Jid::pn("15550103225");
        let lid = "100000000000225";
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                lid,
                phone.user.as_str(),
                100,
                LearningSource::Usync,
            ))
            .await;
        setup_device_record(&client, lid, &[0, 7]).await;
        save_memo_roster(&client, lid).await;
        setup_device_record(&client, &own.user, &[own.device]).await;
        let group: Jid = "120363000000000225@g.us".parse().unwrap();
        let info = Arc::new(GroupRoutingInfo::new(
            vec![phone.clone(), own.clone()],
            AddressingMode::Pn,
        ));
        let read_devices = async || {
            if group_send {
                let devices = client
                    .resolve_group_devices_memoized(&group, &info, &own)
                    .await
                    .unwrap();
                device_ids_of(devices.devices(), &phone.user)
            } else {
                let devices = client
                    .resolve_dm_devices_memoized(
                        &phone,
                        &phone,
                        &own,
                        None,
                        crate::cache::Freshness::CachePreferred,
                    )
                    .await
                    .unwrap();
                device_ids_of(devices.devices(), &phone.user)
            }
        };
        assert_eq!(read_devices().await, [0, 7]);
        assert_eq!(read_devices().await, [0, 7]);

        let storage = client.persistence_manager.backend();
        storage
            .update_device_list(memo_roster(lid, 8))
            .await
            .unwrap();
        fail_write.store(true, Ordering::Release);
        assert!(!client.patch_device_remove(lid, 8).await);
        let saved = storage.get_devices(lid).await.unwrap().unwrap();
        assert!(saved.devices.iter().any(|device| device.device_id() == 8));
        let cached = client.device_registry_cache.get(lid).await.unwrap();
        assert_eq!(cached.devices.len(), 1);
        assert_eq!(cached.devices[0].device_id(), 0);

        assert_eq!(read_devices().await, [0]);
        assert_eq!(read_devices().await, [0]);
    }
}

#[tokio::test]
async fn group_alias_memo_proof_stops_when_the_paired_sender_changes() {
    use crate::store::commands::DeviceCommand;
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    for warm in [false, true] {
        let (mut backend, _) = ProbeBackend::new();
        let enabled = Arc::new(AtomicBool::new(false));
        let (_release, gate) = async_channel::bounded(1);
        let (entered, parked) = async_channel::bounded(1);
        backend.gate_method = "get_devices_batch";
        backend.gate_once = true;
        // On a miss the paired sender's roster loads before the memo proof.
        backend.gate_skip = usize::from(!warm);
        backend.gate_enabled = Some(Arc::clone(&enabled));
        backend.gate = Some(gate);
        backend.entered = Some(entered);
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let own = dm_own_jid();
        for command in [
            DeviceCommand::SetId(Some(own.clone())),
            DeviceCommand::SetLid(Some(Jid::lid("100000000000226"))),
        ] {
            client.persistence_manager.process_command(command).await;
        }
        let peer = Jid::pn("15550103226");
        let lid = "100000000000227";
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                lid,
                peer.user.as_str(),
                100,
                LearningSource::Usync,
            ))
            .await;
        setup_device_record(&client, lid, &[0, 7]).await;
        save_memo_roster(&client, lid).await;
        setup_device_record(&client, &peer.user, &[0, 3]).await;
        setup_device_record(&client, &own.user, &[own.device]).await;
        let group = Jid::group("120363000000000226");
        let info = Arc::new(GroupRoutingInfo::new(
            vec![peer.clone(), own.clone()],
            AddressingMode::Pn,
        ));
        if warm {
            let roster = client
                .resolve_group_devices_memoized(&group, &info, &own)
                .await
                .unwrap();
            assert_eq!(device_ids_of(roster.devices(), &peer.user), [0, 7]);
        }

        enabled.store(true, Ordering::Release);
        let resolving = tokio::spawn({
            let client = client.clone();
            async move {
                client
                    .resolve_group_devices_memoized(&group, &info, &own)
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), parked.recv())
            .await
            .unwrap()
            .unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000228"))))
            .await;
        let result = tokio::time::timeout(Duration::from_secs(5), resolving)
            .await
            .expect("the sender change cancels the parked alias proof")
            .unwrap();
        assert!(matches!(
            result.err().unwrap().kind(),
            crate::usync::DeviceSyncErrorKind::StaleDeviceResponse
        ));
        assert_eq!(transport.sent_count(), 0);
    }
}
