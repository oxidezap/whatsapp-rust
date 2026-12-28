mod sender_retirement;
mod status_coverage;

use super::tests::{
    RefusedIdentityAnswer, adv_wire_response, adv_wire_response_with_device,
    answer_refused_contact_iq, signed_key_index_bytes,
};
use super::*;
use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq, seed_adv_primary};
use std::sync::Arc;
use std::time::Duration;
use wacore::store::traits::{DeviceInfo, DeviceListRecord};
use wacore_binary::builder::NodeBuilder;

enum SenderRosterReply {
    Current,
    Older,
    Omitted,
    OmittedPhone,
    CachedOnlyNewer,
    EmptyCanonical,
    EqualBound,
    StorageFailure,
    ConflictingAlias,
    Retired,
    Refused,
}

#[tokio::test]
async fn omitted_sender_refresh_does_not_ack_retained_cleanup() {
    use crate::pending_device_sync::RetainedDeviceCleanup;
    use crate::store::commands::DeviceCommand;

    let (client, _) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103199");
    let lid = Jid::lid("100000000000199");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    let revision = client
        .persistence_manager
        .lock_published_snapshot()
        .account_revision();
    let scope = client
        .capture_paired_sender_scope(&lid, &phone, revision)
        .unwrap();
    assert!(client.pending_device_sync.retain_cleanup(
        vec![RetainedDeviceCleanup {
            user: phone.to_non_ad(),
            removals: vec![(7, Some(1))],
            reset: None,
            pending_registry_invalidation: None,
            sender_revision: Some(client.persistence_manager.cleanup_pair_revision()),
            in_flight: false,
        }],
        scope.account.as_ref(),
        scope.account_revision,
        || client.device_sync_account_and_revision(),
    ));
    let result = client
        .finish_device_list_commit(
            Vec::new(),
            Vec::new(),
            DeviceListIdentityContext {
                refresh_scope: Some(&scope),
                ..Default::default()
            },
            None,
            None,
        )
        .await;
    assert!(matches!(
        result.unwrap_err().kind(),
        DeviceSyncErrorKind::StaleDeviceResponse
    ));
}

#[tokio::test]
async fn paired_status_fetch_drains_omitted_sender_cleanup_before_query() {
    use crate::pending_device_sync::RetainedDeviceCleanup;
    use crate::store::commands::DeviceCommand;

    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103210");
    let lid = Jid::lid("100000000000210");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    client
        .update_device_list(DeviceListRecord {
            user: lid.user.as_str().into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(8, None)].into(),
            timestamp: 100,
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();
    let expected = [lid.clone(), lid.with_device(8)];
    let (account, revision) = client.device_sync_account_and_revision();
    let users = [phone.to_non_ad(), lid.to_non_ad()].into_iter().collect();
    assert!(client.pending_device_sync.retain_cleanup(
        vec![RetainedDeviceCleanup {
            user: lid.to_non_ad(),
            removals: vec![(7, None)],
            reset: None,
            pending_registry_invalidation: None,
            sender_revision: Some(client.persistence_manager.cleanup_pair_revision()),
            in_flight: false,
        }],
        account.as_ref(),
        revision,
        || client.device_sync_account_and_revision(),
    ));
    let query = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .fetch_status_devices_for_paired_sender(
                    &lid,
                    &phone,
                    revision,
                    vec![phone.to_non_ad()],
                    crate::cache::Freshness::CachePreferred,
                )
                .await
        }
    });
    let iq = decode_sent_iq(&transport, 0).await;
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    assert!(
        !client
            .pending_device_sync
            .has_cleanup(&users, account.as_ref(), None, revision)
    );
    let empty = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").build()])
            .build()])
        .build();
    answer_iq(&client, &id, &empty).await;
    let devices = tokio::time::timeout(Duration::from_secs(5), query)
        .await
        .unwrap()
        .unwrap()
        .expect("an omitted sender can use its saved roster after cleanup");
    assert_eq!(devices, expected);
}

#[tokio::test]
async fn paired_status_refresh_drains_requested_alias_cleanup_after_sender_replacement() {
    use crate::pending_device_sync::RetainedDeviceCleanup;
    use crate::store::commands::DeviceCommand;

    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let phone = Jid::pn("15550103213");
    let old_lid = Jid::lid("100000000000213");
    let new_lid = Jid::lid("100000000000214");
    let peer = Jid::pn("15550103215");
    let peer_lid = Jid::lid("100000000000215");
    let unrelated = Jid::pn("15550103216");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(old_lid)),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    client
        .add_lid_pn_mapping(
            &peer_lid.user,
            &peer.user,
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .unwrap();
    let (account, revision) = client.device_sync_account_and_revision();
    let cleanup = |user| RetainedDeviceCleanup {
        user,
        removals: vec![(7, None)],
        reset: None,
        pending_registry_invalidation: None,
        sender_revision: None,
        in_flight: false,
    };
    assert!(client.pending_device_sync.retain_cleanup(
        vec![cleanup(peer_lid.clone()), cleanup(unrelated.clone())],
        account.as_ref(),
        revision,
        || client.device_sync_account_and_revision(),
    ));
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(new_lid.clone())))
        .await;
    assert_eq!(
        client.device_sync_account_and_revision(),
        (account.clone(), revision)
    );

    let query = tokio::spawn({
        let client = client.clone();
        let peer = peer.clone();
        async move {
            client
                .fetch_status_devices_for_paired_sender(
                    &new_lid,
                    &phone,
                    revision,
                    vec![phone.to_non_ad(), peer],
                    crate::cache::Freshness::CachePreferred,
                )
                .await
        }
    });
    let iq = decode_sent_iq(&transport, 0).await;
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    let pending = |user| {
        client.pending_device_sync.has_cleanup(
            &[user].into_iter().collect(),
            account.as_ref(),
            None,
            revision,
        )
    };
    assert!(!pending(peer_lid));
    assert!(pending(unrelated));
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list")
                .children([NodeBuilder::new("user")
                    .attr("jid", &peer)
                    .children([NodeBuilder::new("devices")
                        .children([NodeBuilder::new("device-list")
                            .children([NodeBuilder::new("device").attr("id", "0").build()])
                            .build()])
                        .build()])
                    .build()])
                .build()])
            .build()])
        .build();
    answer_iq(&client, &id, &response).await;
    let devices = tokio::time::timeout(Duration::from_secs(5), query)
        .await
        .unwrap()
        .unwrap()
        .expect("the requested recipient no longer has cleanup debt");
    assert_eq!(devices, [peer]);
}

#[tokio::test]
async fn paired_status_refresh_ignores_cleanup_for_the_previous_sender_alias() {
    use crate::pending_device_sync::RetainedDeviceCleanup;
    use crate::store::commands::DeviceCommand;
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (mut probe, _) = ProbeBackend::new();
    let failing = Arc::new(AtomicBool::new(false));
    probe.fail_before_method = Some(("get_devices", failing.clone()));
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let phone = Jid::pn("15550103219");
    let old_lid = Jid::lid("100000000000219");
    let new_lid = Jid::lid("100000000000220");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(old_lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    client
        .add_lid_pn_mapping(
            &old_lid.user,
            &phone.user,
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .unwrap();
    let (account, revision) = client.device_sync_account_and_revision();
    assert!(client.pending_device_sync.retain_cleanup(
        vec![RetainedDeviceCleanup {
            user: old_lid.clone(),
            removals: vec![(7, None)],
            reset: None,
            pending_registry_invalidation: None,
            sender_revision: None,
            in_flight: false,
        }],
        account.as_ref(),
        revision,
        || client.device_sync_account_and_revision(),
    ));
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(new_lid.clone())))
        .await;
    assert_eq!(
        client.device_sync_account_and_revision(),
        (account.clone(), revision)
    );
    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(&phone.user)
            .await
            .as_deref(),
        Some(old_lid.user.as_str())
    );
    client
        .update_device_list(DeviceListRecord {
            user: new_lid.user.as_str().into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(8, None)].into(),
            timestamp: 100,
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();
    failing.store(true, Ordering::Release);

    let expected = [new_lid.clone(), new_lid.with_device(8)];
    let query = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .fetch_status_devices_for_paired_sender(
                    &new_lid,
                    &phone,
                    revision,
                    vec![phone.to_non_ad()],
                    crate::cache::Freshness::CachePreferred,
                )
                .await
        }
    });
    let iq = decode_sent_iq(&transport, 0).await;
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    answer_iq(
        &client,
        &id,
        &NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list").build()])
                .build()])
            .build(),
    )
    .await;
    let devices = tokio::time::timeout(Duration::from_secs(5), query)
        .await
        .unwrap()
        .unwrap()
        .expect("the refresh uses the current sender's saved roster");
    assert_eq!(devices, expected);
    assert!(client.pending_device_sync.has_cleanup(
        &[old_lid].into_iter().collect(),
        account.as_ref(),
        None,
        revision,
    ));
}

enum CleanupAdmissionWait {
    ReceivePermits,
    Registry,
}

#[tokio::test]
async fn paired_cleanup_releases_receive_permit_wait_after_sender_retires() {
    assert_paired_cleanup_admission_retires(CleanupAdmissionWait::ReceivePermits).await;
}

#[tokio::test]
async fn paired_cleanup_releases_registry_wait_after_sender_retires() {
    assert_paired_cleanup_admission_retires(CleanupAdmissionWait::Registry).await;
}

async fn assert_paired_cleanup_admission_retires(waiting: CleanupAdmissionWait) {
    use crate::pending_device_sync::RetainedDeviceCleanup;
    use crate::store::commands::DeviceCommand;

    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let phone = Jid::pn("15550103217");
    let lid = Jid::lid("100000000000217");
    let peer = Jid::pn("15550103218");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    let (account, revision) = client.device_sync_account_and_revision();
    assert!(client.pending_device_sync.retain_cleanup(
        vec![RetainedDeviceCleanup {
            user: peer.clone(),
            removals: vec![(7, None)],
            reset: None,
            pending_registry_invalidation: None,
            sender_revision: None,
            in_flight: false,
        }],
        account.as_ref(),
        revision,
        || client.device_sync_account_and_revision(),
    ));

    let (_, pool) = client.read_message_semaphore();
    let (registry_guard, permits) = match waiting {
        CleanupAdmissionWait::ReceivePermits => {
            // In live mode a maintenance admission needs only one permit.
            let held: Vec<_> = std::iter::from_fn(|| pool.try_acquire_arc()).collect();
            assert!(!held.is_empty());
            (None, held)
        }
        CleanupAdmissionWait::Registry => (
            Some(client.device_topology.lock_registry().await),
            Vec::new(),
        ),
    };
    let registry_refs = client.device_topology.registry_lock_refs_for_test();
    let query = tokio::spawn({
        let client = client.clone();
        let peer = peer.clone();
        async move {
            client
                .fetch_status_devices_for_paired_sender(
                    &lid,
                    &phone,
                    revision,
                    vec![peer],
                    crate::cache::Freshness::CachePreferred,
                )
                .await
        }
    });
    crate::test_utils::poll_until(
        "the retained cleanup queues behind admission",
        || match waiting {
            CleanupAdmissionWait::ReceivePermits => pool.quiesce_lock.try_lock().is_none(),
            CleanupAdmissionWait::Registry => {
                client.device_topology.registry_lock_refs_for_test() > registry_refs
            }
        },
    )
    .await;

    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000218"))))
        .await;
    let error = tokio::time::timeout(Duration::from_secs(5), query)
        .await
        .expect("the sender retires while the admission gate is still held")
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        DeviceSyncErrorKind::StaleDeviceResponse
    ));
    assert_eq!(transport.sent_count(), 0);
    assert!(client.pending_device_sync.has_cleanup(
        &[peer].into_iter().collect(),
        account.as_ref(),
        None,
        revision,
    ));
    crate::test_utils::poll_until("the retired admission releases the receive gate", || {
        pool.quiesce_lock.try_lock().is_some()
    })
    .await;
    drop(permits);
    drop(
        tokio::time::timeout(Duration::from_secs(5), client.acquire_message_quiescence())
            .await
            .expect("the cancelled refresh releases its permit collection"),
    );
    drop(registry_guard);
}

#[tokio::test]
async fn retired_group_refresh_settles_admitted_sender_key_cleanup() {
    use crate::pending_device_sync::RetainedDeviceCleanup;
    use crate::sender_key_device_cache::SenderKeyDeviceMap;
    use crate::store::commands::DeviceCommand;
    use crate::store::release::tests::ProbeBackend;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (mut probe, _) = ProbeBackend::new();
    let storage = Arc::clone(&probe.backend);
    let (release, gate) = async_channel::bounded(1);
    let (entered, parked) = async_channel::bounded(1);
    probe.gate_method = "after:delete_sender_key_device_rows";
    probe.gate_once = true;
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103251");
    let lid = Jid::lid("100000000000251");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    let group = "120363000000000251@g.us";
    let companion = lid.with_device(7).to_string();
    storage
        .set_sender_key_status(group, &[(&companion, true)])
        .await
        .unwrap();
    let map = Arc::new(SenderKeyDeviceMap::from_db_rows(&[(companion, true)]));
    client
        .sender_key_device_cache
        .get_or_init(group, async { map })
        .await;

    let (account, revision) = client.device_sync_account_and_revision();
    assert!(client.pending_device_sync.retain_cleanup(
        vec![RetainedDeviceCleanup {
            user: phone,
            removals: vec![(7, None)],
            reset: None,
            pending_registry_invalidation: None,
            sender_revision: Some(client.persistence_manager.cleanup_pair_revision()),
            in_flight: false,
        }],
        account.as_ref(),
        revision,
        || client.device_sync_account_and_revision(),
    ));
    let refresh = tokio::spawn({
        let client = client.clone();
        let lid = lid.clone();
        async move {
            let info = GroupRoutingInfo::new(vec![lid.clone()], AddressingMode::Lid);
            client
                .resolve_group_devices_uncached(&info, &lid, crate::cache::Freshness::Refresh)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), parked.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        storage
            .get_sender_key_devices(group)
            .await
            .unwrap()
            .is_empty()
    );

    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000252"))))
        .await;
    let error = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        DeviceSyncErrorKind::StaleDeviceResponse
    ));
    release.send(()).await.unwrap();
    let _registry = tokio::time::timeout(
        Duration::from_secs(5),
        client.device_topology.lock_registry(),
    )
    .await
    .expect("the owned cleanup settles after its ACK");
    let reloaded = client
        .sender_key_device_cache
        .get_or_init(group, async {
            Arc::new(SenderKeyDeviceMap::from_db_rows(
                &storage.get_sender_key_devices(group).await.unwrap(),
            ))
        })
        .await;
    assert_eq!(reloaded.device_has_key(&lid.user, 7), None);
    assert_eq!(transport.sent_count(), 0);
}

#[tokio::test]
async fn group_refresh_checks_cleanup_for_an_omitted_recipient() {
    use crate::pending_device_sync::RetainedDeviceCleanup;
    use crate::store::commands::DeviceCommand;

    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let own_pn = Jid::pn("15550103253");
    let own_lid = Jid::lid("100000000000253");
    let peer = Jid::lid("100000000000254");
    for command in [
        DeviceCommand::SetId(Some(own_pn)),
        DeviceCommand::SetLid(Some(own_lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    for user in [&own_lid, &peer] {
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: 100,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
    }
    let pending = tokio::spawn({
        let client = client.clone();
        let peer = peer.clone();
        async move {
            client
                .fetch_group_user_devices(
                    &[own_lid, peer],
                    crate::cache::Freshness::Refresh,
                    None,
                    None,
                )
                .await
        }
    });
    let iq = decode_sent_iq(&transport, 0).await;
    let id = iq.get().attrs().optional_string("id").unwrap();
    let (account, revision) = client.device_sync_account_and_revision();
    assert!(client.pending_device_sync.retain_cleanup(
        vec![RetainedDeviceCleanup {
            user: peer.clone(),
            removals: vec![(7, None)],
            reset: None,
            pending_registry_invalidation: None,
            sender_revision: None,
            in_flight: false,
        }],
        account.as_ref(),
        revision,
        || client.device_sync_account_and_revision(),
    ));
    let reply = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").build()])
            .build()])
        .build();
    answer_iq(&client, &id, &reply).await;
    let result = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(result, Err(error) if matches!(error.kind(), DeviceSyncErrorKind::StaleDeviceResponse))
    );
    assert!(client.pending_device_sync.has_cleanup(
        &[peer].into_iter().collect(),
        account.as_ref(),
        None,
        revision,
    ));
}

#[tokio::test]
async fn group_routing_read_cancels_when_the_paired_sender_changes() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    use crate::store::commands::DeviceCommand;
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (mut backend, _) = ProbeBackend::new();
    let enabled = Arc::new(AtomicBool::new(false));
    let (_release, gate) = async_channel::bounded(1);
    let (entered, parked) = async_channel::bounded(1);
    backend.gate_method = "get_pn_mapping";
    backend.gate_enabled = Some(enabled.clone());
    backend.gate_once = true;
    backend.gate = Some(gate);
    backend.entered = Some(entered);
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    crate::test_utils::authenticate_iq_test_client(&client);

    let own_pn = Jid::pn("15550103236");
    let own_lid = Jid::lid("100000000000236");
    let peer_pn = Jid::pn("15550103237");
    let peer_lid = Jid::lid("100000000000237");
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(own_pn)))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
        .await;
    client
        .lid_pn_cache
        .add(&LidPnEntry::new(
            peer_lid.user.as_str(),
            peer_pn.user.as_str(),
            LearningSource::Usync,
        ))
        .await;
    let info = GroupRoutingInfo::with_lid_to_pn_map(
        vec![peer_lid.clone()],
        AddressingMode::Lid,
        std::collections::HashMap::from([(peer_lid.user, peer_pn)]),
    );
    enabled.store(true, Ordering::Release);
    let refresh = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .resolve_group_devices_uncached(&info, &own_lid, crate::cache::Freshness::Refresh)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), parked.recv())
        .await
        .unwrap()
        .unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000238"))))
        .await;
    let error = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .expect("the sender change cancels the parked alias read")
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        DeviceSyncErrorKind::StaleDeviceResponse
    ));
    assert_eq!(transport.sent_count(), 0);
}

#[tokio::test]
async fn peer_lid_cleanup_keeps_sender_pn_with_matching_digits() {
    use crate::pending_device_sync::RetainedDeviceCleanup;
    use crate::store::commands::DeviceCommand;

    for server in [wacore_binary::Server::Lid, wacore_binary::Server::HostedLid] {
        let (client, _) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let own_pn = Jid::pn("15550103235");
        let own_lid = Jid::lid("100000000000235");
        let peer = Jid::new(own_pn.user.as_str(), server);
        for command in [
            DeviceCommand::SetId(Some(own_pn.clone())),
            DeviceCommand::SetLid(Some(own_lid.clone())),
        ] {
            client.persistence_manager.process_command(command).await;
        }
        let (account, revision) = client.device_sync_account_and_revision();
        let scope = client
            .capture_paired_sender_scope(&own_lid, &own_pn, revision)
            .unwrap();
        let group = "120363000000000235@g.us";
        let peer_mark = peer.with_device(7).to_string();
        let own_mark = own_pn.with_device(7).to_string();
        let backend = client.persistence_manager.backend();
        backend
            .set_sender_key_status(group, &[(&peer_mark, true), (&own_mark, true)])
            .await
            .unwrap();
        assert!(client.pending_device_sync.retain_cleanup(
            vec![RetainedDeviceCleanup {
                user: peer.clone(),
                removals: vec![(7, None)],
                reset: None,
                pending_registry_invalidation: None,
                sender_revision: None,
                in_flight: false,
            }],
            account.as_ref(),
            revision,
            || client.device_sync_account_and_revision(),
        ));

        let targets = client
            .cleanup_users_with_aliases(&[peer], scope.group_sender.as_deref())
            .await;
        assert!(matches!(
            client.drain_refresh_cleanup(targets, &scope).await.unwrap(),
            RefreshCleanup::Complete
        ));
        assert_eq!(
            backend.get_sender_key_devices(group).await.unwrap(),
            [(own_mark, true)]
        );
    }
}

#[tokio::test]
async fn backend_failure_reconciles_the_committed_lid_with_its_own_namespace() {
    use crate::store::commands::DeviceCommand;
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};
    use wacore_binary::Server;

    let (client, _) = create_iq_test_client().await;
    let own_phone = Jid::pn("15550103235");
    let own_lid = Jid::lid("100000000000235");
    for command in [
        DeviceCommand::SetId(Some(own_phone.clone())),
        DeviceCommand::SetLid(Some(own_lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }

    let peer_record = DeviceListRecord {
        user: own_phone.user.as_str().into(),
        devices: [DeviceInfo::new(0, None)].into(),
        timestamp: 100,
        phash: None,
        raw_id: Some(1),
    };
    let own_record = DeviceListRecord {
        user: own_lid.user.as_str().into(),
        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
        timestamp: 100,
        phash: None,
        raw_id: Some(2),
    };
    let planned = [(
        peer_record.user.to_string(),
        PlannedDeviceRecord::from_record(&peer_record),
    )];
    let backend = client.persistence_manager.backend();
    backend.update_device_list(own_record).await.unwrap();

    for server in [Server::Lid, Server::HostedLid] {
        let peer = Jid::new(own_phone.user.as_str(), server);
        let removals = [(Some(0), &peer, 7, Some(7))];
        assert!(
            client
                .committed_cleanup_users(&removals, &[], &planned)
                .await
                .is_empty()
        );
        backend
            .update_device_list(peer_record.clone())
            .await
            .unwrap();
        assert!(
            client
                .committed_cleanup_users(&removals, &[], &planned)
                .await
                .contains(&peer)
        );
        backend.delete_devices(&peer.user).await.unwrap();
    }
}

#[tokio::test]
async fn paired_sender_cleanup_debt_cannot_retire_the_replacement_companion() {
    use crate::store::commands::DeviceCommand;
    use wacore::types::jid::JidExt as _;

    for paired_drain in [false, true] {
        let (client, transport) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let phone = Jid::pn("15550103231");
        let old_lid = Jid::lid("100000000000231");
        let new_lid = Jid::lid("100000000000232");
        for command in [
            DeviceCommand::SetId(Some(phone.clone())),
            DeviceCommand::SetLid(Some(old_lid)),
        ] {
            client.persistence_manager.process_command(command).await;
        }
        let old_sender = CleanupSenderOrigin::capture(&client);
        let (debt, deferred) = Client::retained_cleanup(
            vec![(None, &phone, 7, Some(1)), (None, &new_lid, 7, Some(0))],
            Vec::new(),
            None,
            &old_sender,
        );
        assert!(deferred.is_empty());
        assert_eq!(debt[0].sender_revision, Some(old_sender.revision));
        assert_eq!(debt[1].sender_revision, None);
        let (account, revision) = client.device_sync_account_and_revision();
        assert!(client.pending_device_sync.retain_cleanup(
            debt,
            account.as_ref(),
            revision,
            || client.device_sync_account_and_revision(),
        ));

        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(new_lid.clone())))
            .await;
        assert_eq!(
            client.device_sync_account_and_revision(),
            (account.clone(), revision)
        );
        let current_sender = CleanupSenderOrigin::capture(&client);
        let (current_debt, _) = Client::retained_cleanup(
            vec![(None, &phone, 8, Some(3))],
            Vec::new(),
            None,
            &current_sender,
        );
        assert!(client.pending_device_sync.retain_cleanup(
            current_debt,
            account.as_ref(),
            revision,
            || client.device_sync_account_and_revision(),
        ));
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list(DeviceListRecord {
                user: new_lid.user.as_str().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(2))].into(),
                timestamp: 100,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
        let companion = new_lid.with_device(7);
        crate::test_utils::seed_peer_session(&client, &companion).await;
        let group = "120363000000000235@g.us";
        let marked = companion.to_string();
        let phone_mark = phone.with_device(7).to_string();
        let removed_mark = new_lid.with_device(8).to_string();
        backend
            .set_sender_key_status(
                group,
                &[(&marked, true), (&phone_mark, true), (&removed_mark, true)],
            )
            .await
            .unwrap();

        let new_lid = new_lid.with_device(3);
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(new_lid.clone())))
            .await;
        assert_eq!(
            client.persistence_manager.cleanup_pair_revision(),
            current_sender.revision
        );
        let epoch = client.pending_device_sync.bound_epoch(&phone, revision);
        let scope = if paired_drain {
            client
                .capture_paired_sender_scope(&new_lid, &phone, revision)
                .unwrap()
        } else {
            client
                .capture_device_refresh_scope(
                    &account,
                    epoch,
                    revision,
                    client
                        .connection_generation
                        .load(std::sync::atomic::Ordering::Acquire),
                )
                .unwrap()
        };
        let users = client
            .cleanup_users_with_aliases(&[phone, new_lid], scope.group_sender.as_deref())
            .await;
        assert!(matches!(
            client.drain_refresh_cleanup(users, &scope).await.unwrap(),
            RefreshCleanup::Complete
        ));
        assert!(!client.pending_device_sync.has_bound_cleanup(
            account.as_ref(),
            Some(epoch),
            revision
        ));
        let marks = backend.get_sender_key_devices(group).await.unwrap();
        assert_eq!(marks.len(), 2);
        assert!(marks.contains(&(marked, true)));
        assert!(marks.contains(&(phone_mark, true)));
        assert!(
            client
                .signal_cache
                .has_session(&companion.to_protocol_address(), backend.as_ref())
                .await
                .unwrap()
        );
        assert_eq!(transport.sent_count(), 0);
    }
}

#[tokio::test]
async fn paired_status_cleanup_cancels_a_retired_sender_roster_read() {
    assert_paired_cleanup_keeps_replacement_marks("get_devices_batch", false).await;
}

#[tokio::test]
async fn paired_status_cleanup_keeps_replacement_marks_after_a_parked_flush() {
    assert_paired_cleanup_keeps_replacement_marks("delete_sessions_batch", true).await;
}

async fn assert_paired_cleanup_keeps_replacement_marks(method: &'static str, release_flush: bool) {
    use crate::pending_device_sync::RetainedDeviceCleanup;
    use crate::store::commands::DeviceCommand;
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (mut probe, _) = ProbeBackend::new();
    let storage = probe.backend.clone();
    let enabled = Arc::new(AtomicBool::new(false));
    let (entered, parked) = async_channel::bounded(1);
    let (release, gate) = async_channel::bounded(1);
    probe.gate_method = method;
    probe.gate_enabled = Some(enabled.clone());
    probe.gate_once = true;
    probe.entered = Some(entered);
    probe.gate = Some(gate);
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    crate::test_utils::wait_for_lid_pn_startup(&client).await;

    let phone = Jid::pn("15550103211");
    let lid = Jid::lid("100000000000211");
    let replacement = Jid::lid("100000000000212");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    let group = "120363000000000212@g.us";
    let companion = replacement.with_device(7).to_string();
    storage
        .set_sender_key_status(group, &[(&companion, true)])
        .await
        .unwrap();
    storage
        .update_device_list(DeviceListRecord {
            user: replacement.user.as_str().into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, None)].into(),
            timestamp: 100,
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();
    let (account, revision) = client.device_sync_account_and_revision();
    let cleanup_users = [phone.to_non_ad()].into_iter().collect();
    assert!(client.pending_device_sync.retain_cleanup(
        vec![RetainedDeviceCleanup {
            user: phone.to_non_ad(),
            removals: vec![(7, None)],
            reset: None,
            pending_registry_invalidation: None,
            sender_revision: Some(client.persistence_manager.cleanup_pair_revision()),
            in_flight: false,
        }],
        account.as_ref(),
        revision,
        || client.device_sync_account_and_revision(),
    ));
    enabled.store(true, Ordering::Release);

    let query = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .fetch_status_devices_for_paired_sender(
                    &lid,
                    &phone,
                    revision,
                    vec![phone.to_non_ad()],
                    crate::cache::Freshness::CachePreferred,
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), parked.recv())
        .await
        .expect("the pending cleanup reaches its gated operation")
        .unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(replacement)))
        .await;
    if release_flush {
        release.send(()).await.unwrap();
    }

    let error = tokio::time::timeout(Duration::from_secs(5), query)
        .await
        .expect("cleanup releases the retired scope")
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        DeviceSyncErrorKind::StaleDeviceResponse
    ));
    assert_eq!(transport.sent_count(), 0);
    assert_eq!(
        storage.get_sender_key_devices(group).await.unwrap(),
        [(companion, true)]
    );
    assert!(client.pending_device_sync.has_cleanup(
        &cleanup_users,
        account.as_ref(),
        None,
        revision
    ));
    drop(
        tokio::time::timeout(
            Duration::from_secs(5),
            client.device_topology.lock_registry(),
        )
        .await
        .unwrap(),
    );
}

#[tokio::test]
async fn cold_lid_group_queries_the_sender_by_phone_and_keeps_its_companions() {
    for freshness in [
        crate::cache::Freshness::CachePreferred,
        crate::cache::Freshness::Refresh,
    ] {
        assert_group_sender_phone_query(freshness, SenderRosterReply::Current).await;
    }
}

#[tokio::test]
async fn omitted_sender_uses_its_saved_lid_roster() {
    assert_group_sender_phone_query(crate::cache::Freshness::Refresh, SenderRosterReply::Omitted)
        .await;
}

#[tokio::test]
async fn omitted_sender_keeps_companions_from_the_unmigrated_phone_roster() {
    assert_group_sender_phone_query(
        crate::cache::Freshness::Refresh,
        SenderRosterReply::OmittedPhone,
    )
    .await;
}

#[tokio::test]
async fn omitted_sender_keeps_a_visible_roster_that_is_newer_than_storage() {
    assert_group_sender_phone_query(
        crate::cache::Freshness::Refresh,
        SenderRosterReply::CachedOnlyNewer,
    )
    .await;
}

#[tokio::test]
async fn omitted_sender_ignores_an_empty_canonical_roster() {
    assert_group_sender_phone_query(
        crate::cache::Freshness::Refresh,
        SenderRosterReply::EmptyCanonical,
    )
    .await;
}

#[tokio::test]
async fn omitted_sender_prefers_the_durable_roster_when_the_bound_ties() {
    assert_group_sender_phone_query(
        crate::cache::Freshness::Refresh,
        SenderRosterReply::EqualBound,
    )
    .await;
}

#[tokio::test]
async fn omitted_sender_without_a_saved_roster_surfaces_storage_failure() {
    assert_group_sender_phone_query(
        crate::cache::Freshness::Refresh,
        SenderRosterReply::StorageFailure,
    )
    .await;
}

#[tokio::test]
async fn sender_directory_alias_does_not_block_the_group_batch() {
    assert_group_sender_phone_query(
        crate::cache::Freshness::Refresh,
        SenderRosterReply::ConflictingAlias,
    )
    .await;
}

#[tokio::test]
async fn refused_sender_phone_query_names_the_lid_flight_subject() {
    assert_group_sender_phone_query(
        crate::cache::Freshness::CachePreferred,
        SenderRosterReply::Refused,
    )
    .await;
}

#[tokio::test]
async fn older_sender_reply_keeps_the_newer_phone_roster() {
    assert_group_sender_phone_query(crate::cache::Freshness::Refresh, SenderRosterReply::Older)
        .await;
}

#[tokio::test]
async fn retired_sender_query_does_not_publish_a_roster() {
    assert_group_sender_phone_query(crate::cache::Freshness::Refresh, SenderRosterReply::Retired)
        .await;
}

async fn assert_group_sender_phone_query(
    freshness: crate::cache::Freshness,
    reply: SenderRosterReply,
) {
    use crate::store::commands::DeviceCommand;
    use std::collections::HashMap;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::store::traits::LidPnMappingEntry;
    use wacore::types::message::AddressingMode;

    let fail_read = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (client, transport) = if matches!(reply, SenderRosterReply::StorageFailure) {
        let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
        backend.fail_before_method = Some(("get_devices_batch", fail_read.clone()));
        let fixture =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
        crate::test_utils::wait_for_lid_pn_startup(&fixture.0).await;
        fixture
    } else {
        create_iq_test_client().await
    };
    let phone = Jid::pn("15550103188");
    let lid = Jid::lid("100000000000188");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    crate::test_utils::authenticate_iq_test_client(&client);
    seed_adv_primary(&client, &phone).await;
    let backend = client.persistence_manager.backend();
    if matches!(
        reply,
        SenderRosterReply::Older | SenderRosterReply::OmittedPhone
    ) {
        let mut prior = registry_record_with_device(&phone, 8);
        if matches!(reply, SenderRosterReply::Older) {
            prior.timestamp = 1_800_000_000;
            prior.phash = Some(mark_signed_phash(None));
        }
        let mut records = vec![prior];
        if matches!(reply, SenderRosterReply::Older) {
            let mut earlier = registry_record_with_device(&lid, 7);
            earlier.timestamp = 1_600_000_000;
            earlier.phash = Some(mark_signed_phash(None));
            records.push(earlier);
        }
        backend.update_device_lists(records).await.unwrap();
    }
    if matches!(
        reply,
        SenderRosterReply::Omitted | SenderRosterReply::ConflictingAlias
    ) || (matches!(reply, SenderRosterReply::Current)
        && freshness == crate::cache::Freshness::Refresh)
    {
        client
            .update_device_list(registry_record_with_device(&lid, 7))
            .await
            .unwrap();
    }
    if matches!(
        reply,
        SenderRosterReply::Omitted | SenderRosterReply::ConflictingAlias
    ) {
        let foreign_lid = Jid::lid("100000000000189");
        client
            .update_device_list(registry_record_with_device(&foreign_lid, 9))
            .await
            .unwrap();
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&LidPnMappingEntry {
                lid: foreign_lid.user.to_string(),
                phone_number: phone.user.to_string(),
                created_at: 100,
                updated_at: 100,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                foreign_lid.user.as_str(),
                phone.user.as_str(),
                100,
                crate::lid_pn_cache::LearningSource::Usync,
            ))
            .await;
    }
    if matches!(reply, SenderRosterReply::EmptyCanonical) {
        let mut empty = registry_record_with_device(&lid, 7);
        empty.devices = Box::default();
        empty.timestamp = 1_800_000_000;
        empty.phash = Some(mark_signed_phash(None));
        backend
            .update_device_lists(vec![empty, registry_record_with_device(&phone, 8)])
            .await
            .unwrap();
    }
    if matches!(
        reply,
        SenderRosterReply::CachedOnlyNewer | SenderRosterReply::EqualBound
    ) {
        let cache_ahead = matches!(reply, SenderRosterReply::CachedOnlyNewer);
        let mut durable = registry_record_with_device(&lid, if cache_ahead { 7 } else { 8 });
        durable.timestamp = if cache_ahead {
            1_600_000_000
        } else {
            1_800_000_000
        };
        durable.phash = Some(mark_signed_phash(None));
        backend.update_device_lists(vec![durable]).await.unwrap();
        let mut visible = registry_record_with_device(&lid, if cache_ahead { 8 } else { 7 });
        visible.timestamp = 1_800_000_000;
        visible.phash = Some(mark_signed_phash(None));
        let guard = client.device_topology.lock_registry().await;
        client
            .device_registry_cache
            .try_insert(
                &guard,
                Arc::clone(&visible.user),
                Arc::new(visible),
                [lid.user.as_str(), phone.user.as_str()],
            )
            .await
            .unwrap();
    }
    let foreign_phone = Jid::pn("15550103192");
    if matches!(reply, SenderRosterReply::ConflictingAlias) {
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.user.to_string(),
                phone_number: foreign_phone.user.to_string(),
                created_at: 101,
                updated_at: 101,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                lid.user.as_str(),
                foreign_phone.user.as_str(),
                101,
                crate::lid_pn_cache::LearningSource::Usync,
            ))
            .await;
    }
    let peer =
        matches!(reply, SenderRosterReply::ConflictingAlias).then(|| Jid::lid("100000000000191"));
    if let Some(peer) = &peer {
        seed_adv_primary(&client, peer).await;
    }
    let group = GroupRoutingInfo::with_lid_to_pn_map(
        std::iter::once(lid.clone())
            .chain(peer.iter().cloned())
            .collect(),
        AddressingMode::Lid,
        HashMap::new(),
    );
    let running = client.clone();
    let sender = lid.clone();
    let routing = group.clone();
    let operation = tokio::spawn(async move {
        running
            .resolve_group_devices_uncached(&routing, &sender, freshness)
            .await
    });

    let iq = decode_sent_iq(&transport, 0).await;
    let requested: Vec<_> = iq
        .get()
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()
        .iter()
        .map(|user| user.attrs().optional_jid("jid").unwrap())
        .collect();
    assert_eq!(requested.len(), 1 + usize::from(peer.is_some()));
    assert!(requested.contains(&phone));
    assert!(peer.as_ref().is_none_or(|peer| requested.contains(peer)));
    let request_id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    let response = match reply {
        SenderRosterReply::Current | SenderRosterReply::Older | SenderRosterReply::Retired => {
            adv_wire_response_with_device(&phone, signed_key_index_bytes(vec![1], 1), 2)
        }
        SenderRosterReply::ConflictingAlias => {
            let row = |user: &Jid, companion| {
                adv_wire_response_with_device(user, signed_key_index_bytes(vec![1], 1), companion)
                    .get_optional_child("usync")
                    .unwrap()
                    .get_optional_child("list")
                    .unwrap()
                    .children()
                    .unwrap()[0]
                    .clone()
            };
            NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("usync")
                    .children([NodeBuilder::new("list")
                        .children([row(&phone, 2), row(peer.as_ref().unwrap(), 3)])
                        .build()])
                    .build()])
                .build()
        }
        SenderRosterReply::Omitted
        | SenderRosterReply::OmittedPhone
        | SenderRosterReply::CachedOnlyNewer
        | SenderRosterReply::EmptyCanonical
        | SenderRosterReply::EqualBound
        | SenderRosterReply::StorageFailure => NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list").build()])
                .build()])
            .build(),
        SenderRosterReply::Refused => NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error").attr("code", "400").build()])
            .build(),
    };
    if matches!(reply, SenderRosterReply::Retired) {
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000190"))))
            .await;
    }
    if matches!(reply, SenderRosterReply::StorageFailure) {
        fail_read.store(true, std::sync::atomic::Ordering::Release);
    }
    answer_iq(&client, &request_id, &response).await;

    let result = tokio::time::timeout(Duration::from_secs(5), operation)
        .await
        .expect("the sender roster request completes")
        .unwrap();
    let expected = match reply {
        SenderRosterReply::Current | SenderRosterReply::ConflictingAlias => 2,
        SenderRosterReply::Older
        | SenderRosterReply::OmittedPhone
        | SenderRosterReply::CachedOnlyNewer
        | SenderRosterReply::EmptyCanonical
        | SenderRosterReply::EqualBound => 8,
        SenderRosterReply::StorageFailure => {
            let error = result.expect_err("missing sender roster cannot mask a storage failure");
            assert!(matches!(
                error.kind(),
                DeviceSyncErrorKind::Store(wacore::store::error::StoreError::Io(_))
            ));
            return;
        }
        SenderRosterReply::Omitted => 7,
        SenderRosterReply::Retired => {
            assert!(result.is_err());
            for address in [&phone, &lid] {
                assert!(
                    client
                        .get_native_devices_from_registry(address)
                        .await
                        .is_none()
                );
            }
            return;
        }
        SenderRosterReply::Refused => {
            let error = result.expect_err("the IQ was refused");
            let refusal = server_refusal(&error).expect("the group refusal has flight subjects");
            assert_eq!(refusal.users.as_slice(), std::slice::from_ref(&lid));
            return;
        }
    };
    let devices = result.unwrap();
    assert!(devices.devices().contains(&lid.with_device(expected)));
    assert!(devices.devices().iter().all(|device| device.is_lid()));
    assert!(!devices.devices().contains(&lid.with_device(9)));
    if let Some(peer) = &peer {
        assert!(devices.devices().contains(&peer.with_device(3)));
        assert_eq!(
            client.pair_verdict(&foreign_phone.user, &lid.user).await,
            crate::client::PairVerdict::Conflict
        );
        assert!(
            client
                .get_devices_from_registry(&foreign_phone)
                .await
                .is_none()
        );
    }
    if matches!(reply, SenderRosterReply::Older) {
        assert!(!devices.devices().contains(&lid.with_device(2)));
        let newer = backend.get_devices(&phone.user).await.unwrap().unwrap();
        assert_eq!(record_device_ids(&newer), [0, 8]);
    }
    if matches!(
        reply,
        SenderRosterReply::Current | SenderRosterReply::ConflictingAlias
    ) {
        let phone_devices = client.get_devices_from_registry(&phone).await.unwrap();
        assert!(phone_devices.contains(&phone.with_device(expected)));
    }
    if matches!(
        reply,
        SenderRosterReply::Current
            | SenderRosterReply::ConflictingAlias
            | SenderRosterReply::Older
            | SenderRosterReply::CachedOnlyNewer
    ) {
        let warm = tokio::time::timeout(
            Duration::from_secs(5),
            client.resolve_group_devices_uncached(
                &group,
                &lid,
                crate::cache::Freshness::CachePreferred,
            ),
        )
        .await
        .expect("the next group uses the saved sender roster")
        .unwrap();
        assert!(warm.devices().contains(&lid.with_device(expected)));
        assert!(!warm.devices().contains(&lid.with_device(7)));
    }
}

#[tokio::test]
async fn cold_group_registry_progress_preserves_current_devices_and_strict_refresh_fences() {
    for freshness in [
        crate::cache::Freshness::CachePreferred,
        crate::cache::Freshness::Refresh,
    ] {
        for complete_fill in [false, true] {
            let (client, transport) = create_iq_test_client().await;
            let first = Jid::pn("12025550131");
            let second = Jid::pn("12025550132");
            for user in [&first, &second] {
                seed_adv_primary(&client, user).await;
            }
            let running = client.clone();
            let users = vec![first.clone(), second.clone()];
            let mut operation = tokio::spawn(async move {
                match freshness {
                    crate::cache::Freshness::CachePreferred => {
                        running.get_group_user_devices_owned(users).await
                    }
                    crate::cache::Freshness::Refresh => running
                        .refresh_group_user_devices(users)
                        .await
                        .map(|devices| (devices, true)),
                }
            });
            let mut requests = 0;
            let result = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    tokio::select! {
                        result = &mut operation => break result.unwrap(),
                        iq = decode_sent_iq(&transport, requests) => {
                            assert!(requests < DEVICE_REFRESH_MAX_ATTEMPTS);
                            let requested: Vec<_> = iq.get().get_optional_child("usync").unwrap()
                                .get_optional_child("list").unwrap().children().unwrap().iter()
                                .map(|user| user.attrs().optional_jid("jid").unwrap()).collect();
                            assert!(requested.iter().all(|user| user == &first || user == &second));
                            if requested.contains(&first) {
                                // Discovery can publish current registry data while an IQ is in flight.
                                // A request that still includes this resolved contact races that publication again.
                                for user in std::iter::once(&first).chain(complete_fill.then_some(&second)) {
                                    client.update_device_list(DeviceListRecord {
                                        user: user.user.as_str().into(),
                                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                                        raw_id: Some(1), timestamp: 2, phash: None,
                                    }).await.unwrap();
                                }
                            } else {
                                assert_eq!(requested, vec![second.clone()]);
                            }
                            let rows: Vec<_> = requested.iter().map(|user| {
                                adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                                    .get_optional_child("usync").unwrap().get_optional_child("list").unwrap()
                                    .children().unwrap()[0].clone()
                            }).collect();
                            let response = NodeBuilder::new("iq").attr("type", "result")
                                .children([NodeBuilder::new("usync")
                                    .children([NodeBuilder::new("list").children(rows).build()]).build()]).build();
                            let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
                            requests += 1;
                            answer_iq(&client, &id, &response).await;
                        }
                    }
                }
            }).await.unwrap();
            client.signal_shutdown_sync();
            match freshness {
                crate::cache::Freshness::CachePreferred => {
                    let (devices, complete) = result.unwrap();
                    assert!(complete);
                    assert!(devices.contains(&first.with_device(7)));
                    assert!(
                        !devices.contains(&first.with_device(2)),
                        "the rejected reply must not replace the current registry"
                    );
                    assert!(devices.contains(&second.with_device(if complete_fill {
                        7
                    } else {
                        2
                    })));
                    assert_eq!(requests, 1, "untouched members publish in the first reply");
                }
                crate::cache::Freshness::Refresh => {
                    assert!(
                        result
                            .unwrap_err()
                            .to_string()
                            .contains("device registry kept changing")
                    );
                    assert_eq!(requests, DEVICE_REFRESH_MAX_ATTEMPTS);
                }
            }
        }
    }
}

fn signed_group_response(users: &[Jid]) -> DeviceListResponse {
    use wacore::usync::{UserDeviceList, UsyncDevice};
    DeviceListResponse {
        device_lists: users
            .iter()
            .map(|user| UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(0, None), UsyncDevice::new(2, Some(1))],
                phash: None,
                key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
            })
            .collect(),
        lid_mappings: vec![],
    }
}

pub(super) fn registry_record_with_device(user: &Jid, device: u16) -> DeviceListRecord {
    DeviceListRecord {
        user: user.user.as_str().into(),
        devices: [DeviceInfo::new(0, None), DeviceInfo::new(device, Some(1))].into(),
        raw_id: Some(1),
        timestamp: 2,
        phash: None,
    }
}

fn record_device_ids(record: &DeviceListRecord) -> Vec<u16> {
    record
        .devices
        .iter()
        .map(|device| device.device_id())
        .collect()
}

/// A concurrent publication for one member wins over the stale answer for
/// that member, while the untouched member still publishes from the answer.
#[tokio::test]
async fn group_refresh_keeps_concurrent_record_for_touched_member_only() {
    let (client, _) = create_iq_test_client().await;
    let first = Jid::pn("12025550151");
    let second = Jid::pn("12025550152");
    for user in [&first, &second] {
        seed_adv_primary(&client, user).await;
    }
    let generation = client.device_topology.current();
    client
        .update_device_list(registry_record_with_device(&first, 7))
        .await
        .unwrap();

    let response = signed_group_response(&[first.clone(), second.clone()]);
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[first.clone(), second.clone()],
            generation,
        )
        .await
        .unwrap()
        .expect("the untouched member keeps the batch publishable");

    assert!(devices.contains(&first.with_device(7)));
    assert!(
        !devices.contains(&first.with_device(2)),
        "the stale answer must not replace the concurrent record"
    );
    assert!(devices.contains(&second.with_device(2)));
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&first).await.unwrap()),
        [0, 7]
    );
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&second).await.unwrap()),
        [0, 2]
    );
    client.signal_shutdown_sync();
}

/// A concurrent invalidation stays invalidated: the stale answer must not
/// resurrect the member. The untouched member still publishes, but the
/// attempt reports no complete view, because a topology touch alone does
/// not prove the dropped member now has a record. The fetch loop retries
/// it against a fresh answer (covered at the Refresh entry point below).
#[tokio::test]
async fn group_refresh_does_not_resurrect_a_concurrently_invalidated_member() {
    let (client, _) = create_iq_test_client().await;
    let first = Jid::pn("12025550153");
    let second = Jid::pn("12025550154");
    for user in [&first, &second] {
        seed_adv_primary(&client, user).await;
        client
            .update_device_list(registry_record_with_device(user, 9))
            .await
            .unwrap();
    }
    let generation = client.device_topology.current();
    client.invalidate_device_cache(&first.user).await;

    let response = signed_group_response(&[first.clone(), second.clone()]);
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[first.clone(), second.clone()],
            generation,
        )
        .await
        .unwrap();

    assert!(
        devices.is_none(),
        "a dropped member with no record cannot be served as a complete refresh"
    );
    assert!(client.load_device_record_for_jid(&first).await.is_none());
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&second).await.unwrap()),
        [0, 2],
        "the untouched member's progress is kept for the retry"
    );
    client.signal_shutdown_sync();
}

/// A mapping binds both users into one unit: a touch on the phone namespace
/// drops the mapping and the LID list with it, while an unrelated member
/// still publishes.
#[tokio::test]
async fn group_refresh_drops_a_touched_mapping_and_both_its_lists() {
    use wacore::usync::UsyncLidMapping;

    let (client, _) = create_iq_test_client().await;
    let phone = Jid::pn("12025550155");
    let lid = Jid::lid("100000000000155");
    let other = Jid::pn("12025550156");
    for user in [&phone, &lid, &other] {
        seed_adv_primary(&client, user).await;
    }
    let generation = client.device_topology.current();
    client
        .update_device_list(registry_record_with_device(&phone, 7))
        .await
        .unwrap();

    let mut response = signed_group_response(&[phone.clone(), lid.clone(), other.clone()]);
    response.lid_mappings = vec![UsyncLidMapping {
        phone_number: phone.user.clone(),
        lid: lid.user.clone(),
    }];
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[phone.clone(), other.clone()],
            generation,
        )
        .await
        .unwrap()
        .expect("the untouched member keeps the batch publishable");

    assert!(devices.contains(&other.with_device(2)));
    assert!(devices.contains(&phone.with_device(7)));
    assert!(
        !devices.contains(&lid.with_device(2)),
        "the touched unit's LID list must not publish"
    );
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&phone).await.unwrap()),
        [0, 7]
    );
    assert!(client.load_device_record_for_jid(&lid).await.is_none());
    assert!(
        client
            .lid_pn_cache
            .get_current_lid(&phone.user)
            .await
            .is_none(),
        "the touched unit's mapping must not be learned"
    );
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn group_refresh_retries_an_invalidated_member_against_a_second_reply() {
    assert_group_refresh_retries_a_touched_member(true).await;
}

#[tokio::test]
async fn group_refresh_retries_when_a_touch_leaves_an_old_record_in_cache() {
    assert_group_refresh_retries_a_touched_member(false).await;
}

async fn assert_group_refresh_retries_a_touched_member(invalidate: bool) {
    let (client, transport) = create_iq_test_client().await;
    let first = Jid::pn("12025550157");
    let second = Jid::pn("12025550158");
    for user in [&first, &second] {
        seed_adv_primary(&client, user).await;
    }
    client
        .update_device_list(registry_record_with_device(&first, 9))
        .await
        .unwrap();

    let running = client.clone();
    let users = vec![first.clone(), second.clone()];
    let mut operation =
        tokio::spawn(async move { running.refresh_group_user_devices(users).await });
    let mut requests = 0;
    let devices = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap().unwrap(),
                iq = decode_sent_iq(&transport, requests) => {
                    let requested: Vec<_> = iq.get().get_optional_child("usync").unwrap()
                        .get_optional_child("list").unwrap().children().unwrap().iter()
                        .map(|user| user.attrs().optional_jid("jid").unwrap()).collect();
                    assert!(
                        requested.contains(&first) && requested.contains(&second),
                        "every refresh attempt re-queries every user: {requested:?}"
                    );
                    let (first_companion, second_companion) = if requests == 0 {
                        if invalidate {
                            client.invalidate_device_cache(&first.user).await;
                        } else {
                            let guard = client.device_topology.lock_registry().await;
                            client.device_topology.record_registry(&guard, [first.user.as_str()]);
                        }
                        (2u16, 2u16)
                    } else {
                        (3u16, 4u16)
                    };
                    let row = |user: &Jid, companion: u16| {
                        adv_wire_response_with_device(
                            user,
                            signed_key_index_bytes(vec![1], 1),
                            companion,
                        )
                        .get_optional_child("usync")
                        .unwrap()
                        .get_optional_child("list")
                        .unwrap()
                        .children()
                        .unwrap()[0]
                        .clone()
                    };
                    let rows = vec![
                        row(&first, first_companion),
                        row(&second, second_companion),
                    ];
                    let response = NodeBuilder::new("iq").attr("type", "result")
                        .children([NodeBuilder::new("usync")
                            .children([NodeBuilder::new("list").children(rows).build()]).build()]).build();
                    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
                    requests += 1;
                    answer_iq(&client, &id, &response).await;
                }
            }
        }
    })
    .await
    .expect("refresh must finish");
    client.signal_shutdown_sync();

    assert_eq!(requests, 2, "the touched member needs a second reply");
    assert!(
        devices.contains(&first.with_device(3)),
        "second reply wins: {devices:?}"
    );
    assert!(devices.contains(&second.with_device(4)));
    assert!(
        !devices.contains(&first.with_device(2)),
        "the stale first reply's companion never publishes"
    );
    assert!(
        !devices.contains(&first.with_device(9)),
        "the older cache entry must not substitute for the new reply"
    );
    assert!(!devices.contains(&second.with_device(2)));
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&first).await.unwrap()),
        [0, 3]
    );
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&second).await.unwrap()),
        [0, 4]
    );
}

/// A binding the cache already knows guards the account as one unit even
/// when the reply does not echo it. A single-key touch on the phone
/// namespace drops the LID list with it, so neither list publishes.
#[tokio::test]
async fn group_refresh_guards_a_known_mapping_the_reply_did_not_echo() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};

    let (client, _) = create_iq_test_client().await;
    let phone = Jid::pn("12025550159");
    let lid = Jid::lid("100000000000159");
    let other = Jid::pn("12025550160");
    for user in [&phone, &lid, &other] {
        seed_adv_primary(&client, user).await;
    }
    client
        .lid_pn_cache
        .add(&LidPnEntry::new(
            lid.user.as_str(),
            phone.user.as_str(),
            LearningSource::Usync,
        ))
        .await;

    let generation = client.device_topology.current();
    {
        // One writer shape that logs a single namespace key.
        let guard = client.device_topology.lock_registry().await;
        client
            .device_registry_cache
            .invalidate(&guard, &phone.user)
            .await;
    }

    let response = signed_group_response(&[phone.clone(), lid.clone(), other.clone()]);
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[phone.clone(), other.clone()],
            generation,
        )
        .await
        .unwrap();

    assert!(
        devices.is_none(),
        "the dropped known-alias unit has no record to prove it"
    );
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&other).await.unwrap()),
        [0, 2],
        "the unrelated member still publishes"
    );
    assert!(client.load_device_record_for_jid(&phone).await.is_none());
    assert!(
        client.load_device_record_for_jid(&lid).await.is_none(),
        "the LID list must not publish apart from its phone alias"
    );
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn group_refresh_recovers_snapshot_alias_roster_after_omission() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::store::traits::LidPnMappingEntry;
    use wacore::types::message::AddressingMode;

    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550164");
    let lid = Jid::lid("100000000000164");
    let own = Jid::lid("100000000000165");
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            phone_number: phone.user.to_string(),
            lid: lid.user.to_string(),
            created_at: 100,
            updated_at: 100,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    client
        .update_device_list(registry_record_with_device(&phone, 9))
        .await
        .unwrap();
    assert!(
        client
            .lid_pn_cache
            .get_phone_number(&lid.user)
            .await
            .is_none()
    );

    let subject = lid.clone();
    let refresh = tokio::spawn({
        let client = client.clone();
        async move {
            let routing = GroupRoutingInfo::with_lid_to_pn_map(
                vec![phone.clone(), subject.clone()],
                AddressingMode::Lid,
                std::collections::HashMap::from([(subject.user.clone(), phone)]),
            );
            client
                .resolve_group_devices_uncached(&routing, &own, crate::cache::Freshness::Refresh)
                .await
        }
    });
    let query = decode_sent_iq(&transport, 0).await;
    let id = query
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(
        &client,
        &id,
        &NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list").build()])
                .build()])
            .build(),
    )
    .await;

    let devices = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .expect("refresh must finish")
        .expect("refresh task")
        .expect("omission keeps a proven saved roster");
    assert!(devices.devices().contains(&lid.with_device(9)));
}

/// Server omissions and staging refusals are not dropped units: both keep
/// the member's previous record and never fail the refresh attempt.
#[tokio::test]
async fn group_refresh_omission_and_refusal_keep_previous_records() {
    let (client, _) = create_iq_test_client().await;
    let omitted = Jid::pn("12025550161");
    let refused = Jid::pn("12025550162");
    let second = Jid::pn("12025550163");
    let third = Jid::pn("12025550164");
    for user in [&omitted, &refused, &second, &third] {
        seed_adv_primary(&client, user).await;
        client
            .update_device_list(registry_record_with_device(user, 9))
            .await
            .unwrap();
    }

    // The reply omits `omitted` entirely.
    let generation = client.device_topology.current();
    let response = signed_group_response(std::slice::from_ref(&second));
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[omitted.clone(), second.clone()],
            generation,
        )
        .await
        .unwrap()
        .expect("an omission is not a dropped unit");
    assert!(devices.contains(&omitted.with_device(9)));
    assert!(devices.contains(&second.with_device(2)));

    // The reply carries `refused` with an unverifiable signature.
    let generation = client.device_topology.current();
    let mut response = signed_group_response(&[refused.clone(), third.clone()]);
    response.device_lists[0].key_index_bytes =
        Some(crate::SignedKeyIndexBytes::from_vec(vec![0xff; 16]));
    let devices = client
        .try_process_group_device_list_response(
            &response,
            &[refused.clone(), third.clone()],
            generation,
        )
        .await
        .unwrap()
        .expect("a refusal is not a dropped unit");
    assert!(devices.contains(&refused.with_device(9)));
    assert!(
        !devices.contains(&refused.with_device(2)),
        "the refused list must not publish"
    );
    assert!(devices.contains(&third.with_device(2)));
    assert_eq!(
        record_device_ids(&client.load_device_record_for_jid(&refused).await.unwrap()),
        [0, 9]
    );
    client.signal_shutdown_sync();
}

/// A cold participant whose identity bootstrap is refused on both the
/// bundle and identity queries contributes no devices to the registry, but
/// the group fanout still attempts its primary instead of dropping the
/// member until a retry receipt arrives.
#[tokio::test]
async fn group_resolution_falls_back_to_the_primary_of_a_refused_participant() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550143");
    let accepted = Jid::pn("12025550144");
    seed_adv_primary(&client, &accepted).await;
    let running = client.clone();
    let users = vec![refused.clone(), accepted.clone()];
    let mut operation =
        tokio::spawn(async move { running.get_group_user_devices_owned(users).await });
    let mut requests = 0;
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap(),
                iq = decode_sent_iq(&transport, requests) => {
                    let node = iq.get();
                    let id = node.attrs().optional_string("id").unwrap().into_owned();
                    let response = if let Some(usync) = node.get_optional_child("usync") {
                        let requested: Vec<_> = usync.get_optional_child("list").unwrap()
                            .children().unwrap().iter()
                            .map(|user| user.attrs().optional_jid("jid").unwrap()).collect();
                        let rows: Vec<_> = requested.iter().map(|user| {
                            adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                                .get_optional_child("usync").unwrap().get_optional_child("list").unwrap()
                                .children().unwrap()[0].clone()
                        }).collect();
                        NodeBuilder::new("iq").attr("type", "result")
                            .children([NodeBuilder::new("usync")
                                .children([NodeBuilder::new("list").children(rows).build()]).build()]).build()
                    } else if node.get_optional_child("key").is_some() {
                        NodeBuilder::new("iq").attr("id", id.as_str()).attr("type", "error")
                            .attr("from", "s.whatsapp.net")
                            .children([NodeBuilder::new("error").attr("code", "400")
                                .attr("text", "bad-request").build()]).build()
                    } else if let Some(identity) = node.get_optional_child("identity") {
                        let user = identity.get_optional_child("user").unwrap()
                            .attrs().optional_jid("jid").unwrap();
                        NodeBuilder::new("iq").attr("id", id.as_str()).attr("type", "result")
                            .children([NodeBuilder::new("list").children([
                                NodeBuilder::new("user").attr("jid", &user)
                                    .children([NodeBuilder::new("error").attr("code", "404")
                                        .attr("text", "item-not-found").build()]).build(),
                            ]).build()]).build()
                    } else {
                        panic!("unexpected IQ while resolving group devices");
                    };
                    requests += 1;
                    answer_iq(&client, &id, &response).await;
                }
            }
        }
    })
    .await
    .expect("group resolution must finish");
    let (devices, complete) = result.unwrap();
    assert!(!complete, "a primary fallback is still a partial view");
    assert!(
        devices.contains(&refused.to_non_ad()),
        "refused participant contributes its primary: {devices:?}"
    );
    assert!(!devices.contains(&refused.with_device(2)));
    assert!(devices.contains(&accepted.with_device(2)));
    client.signal_shutdown_sync();
}

pub(super) async fn drive_refused_group_resolve(
    client: &Arc<Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    users: Vec<Jid>,
    requests: &mut usize,
    identity_answer: RefusedIdentityAnswer,
) -> (Result<(Vec<Jid>, bool), DeviceSyncError>, Vec<&'static str>) {
    let running = client.clone();
    let mut operation =
        tokio::spawn(async move { running.get_group_user_devices_owned(users).await });
    let mut kinds = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap(),
                kind = answer_refused_contact_iq(client, transport, *requests, identity_answer) => {
                    kinds.push(kind);
                    *requests += 1;
                }
            }
        }
    })
    .await
    .expect("group resolution must finish");
    (result, kinds)
}

/// A completed device-list fetch whose identity query succeeded without
/// an entry for the refused member is reused by the next sequential
/// group resolve: no IQ, a partial view, the primary fallback, and no
/// manufactured registry record (the Web `deviceStale` clear). Forced
/// refresh, invalidation, a device notification, and a new connection
/// each end the reuse.
#[tokio::test]
async fn group_completed_absent_miss_skips_repeat_device_list() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550211");
    let accepted = Jid::pn("12025550212");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    let (devices, complete) = first.unwrap();
    assert!(!complete);
    assert!(devices.contains(&refused.to_non_ad()));
    assert!(devices.contains(&accepted.with_device(2)));
    assert!(client.load_device_record_for_jid(&refused).await.is_none());

    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert!(
        kinds.is_empty(),
        "the second resolve spends no IQ: {kinds:?}"
    );
    let (devices, complete) = second.unwrap();
    assert!(!complete, "the fallback view must not read as complete");
    assert!(devices.contains(&refused.to_non_ad()));
    assert!(client.load_device_record_for_jid(&refused).await.is_none());

    let running = client.clone();
    let refresh_users = users.clone();
    let mut operation =
        tokio::spawn(async move { running.refresh_group_user_devices(refresh_users).await });
    let mut kinds = Vec::new();
    let refreshed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap().unwrap(),
                kind = answer_refused_contact_iq(&client, &transport, requests, RefusedIdentityAnswer::Absent) => {
                    kinds.push(kind);
                    requests += 1;
                }
            }
        }
    })
    .await
    .expect("forced refresh must finish");
    assert_eq!(kinds, ["usync"], "forced refresh spends its device-list IQ");
    assert!(refreshed.contains(&refused.to_non_ad()));

    client.invalidate_device_cache(&refused.user).await;
    let (third, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    third.unwrap();

    let node = NodeBuilder::new("notification")
        .attr("type", "devices")
        .attr("from", &refused)
        .attr("id", "refused-device-add")
        .children([NodeBuilder::new("add")
            .children([
                NodeBuilder::new("device")
                    .attr("jid", refused.with_device(7))
                    .build(),
                NodeBuilder::new("key-index-list").attr("ts", "1").build(),
            ])
            .build()])
        .build();
    assert!(
        crate::handlers::notification::handle_devices_notification(&client, &node.as_node_ref())
            .await
    );
    let (fourth, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(
        kinds,
        ["usync", "bundle", "identity"],
        "a notification ends the reuse"
    );
    fourth.unwrap();

    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let (fifth, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(
        kinds,
        ["usync", "bundle", "identity"],
        "a new connection ends the reuse"
    );
    fifth.unwrap();
    client.signal_shutdown_sync();
}

/// An explicitly errored identity entry is not a completed fetch: Web
/// throws on it and keeps the group stale, so the next resolve still
/// spends its device-list IQ. Only the identity stage reuses the
/// verdict, as before.
#[tokio::test]
async fn group_errored_identity_does_not_skip_the_device_list() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550213");
    let accepted = Jid::pn("12025550214");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Errored,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Errored,
    )
    .await;
    assert_eq!(
        kinds,
        ["usync"],
        "an errored entry never skips the device list"
    );
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    assert!(devices.contains(&refused.to_non_ad()));
    client.signal_shutdown_sync();
}

/// A first identity install does not advance the retirement epoch, so
/// it must end the skip on its own: the next resolve fetches the
/// device list and publishes the member instead of dropping them.
#[tokio::test]
async fn group_absent_miss_yields_to_a_first_identity_install() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550217");
    let accepted = Jid::pn("12025550218");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    assert!(client.load_device_record_for_jid(&refused).await.is_none());

    seed_adv_primary(&client, &refused).await;
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync"], "a stored identity ends the skip");
    let (devices, complete) = second.unwrap();
    assert!(complete);
    assert!(
        devices.contains(&refused.with_device(2)),
        "the installed member resolves from the fresh list: {devices:?}"
    );
    assert!(devices.contains(&accepted.with_device(2)));
    client.signal_shutdown_sync();
}

/// An unreadable stored identity must surface as an error from a fresh
/// fetch, never as a silently dropped member.
#[tokio::test]
async fn group_absent_miss_with_unreadable_identity_fetches_and_fails() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550219");
    let accepted = Jid::pn("12025550220");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();

    use wacore::types::jid::JidExt as _;
    client
        .signal_cache
        .put_identity(&refused.to_protocol_address(), &[1, 2, 3])
        .await;
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync"]);
    assert!(
        second.is_err(),
        "the unreadable identity surfaces, not a drop"
    );
    client.signal_shutdown_sync();
}

async fn alias_pair_client(
    pn_user: &str,
    lid_user: &str,
    accepted_user: &str,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
    Jid,
    Vec<Jid>,
) {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn(pn_user);
    let refused_lid = Jid::lid(lid_user);
    let accepted = Jid::pn(accepted_user);
    seed_adv_primary(&client, &accepted).await;
    seed_reciprocal_alias(&client, &refused, &refused_lid).await;
    let users = vec![refused.clone(), accepted];
    (client, transport, refused, refused_lid, users)
}

async fn seed_reciprocal_alias(client: &Arc<Client>, pn: &Jid, lid: &Jid) {
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::new(
            lid.user.as_str(),
            pn.user.as_str(),
            crate::lid_pn_cache::LearningSource::Usync,
        ))
        .await;
}

#[tokio::test]
async fn retired_paired_sender_cannot_admit_a_device_query() {
    use crate::store::commands::DeviceCommand;

    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("12025550127");
    let lid = Jid::lid("100000000000127");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    let (_, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let scope = client
        .capture_paired_sender_scope(&lid, &phone, revision)
        .unwrap();
    assert!(scope.is_live(&client));
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000128"))))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(lid)))
        .await;
    let (_, current_revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    assert_eq!(current_revision, revision);
    let request = DeviceListSpec::new(vec![phone], client.generate_request_id());
    let outcome = tokio::time::timeout(
        Duration::from_secs(1),
        client.execute_device_list_query(request, false, Some(&scope)),
    )
    .await
    .expect("retirement stops the request without waiting for an IQ reply");
    assert!(matches!(
        outcome,
        Err(IqError::ClientState(source))
            if matches!(source.as_ref(), crate::client::ClientError::StaleConnectionGeneration)
    ));
    assert_eq!(transport.sent_count(), 0);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn supersession_matches_hosted_accounts_and_only_their_known_aliases() {
    let (client, _) = create_iq_test_client().await;
    let pn = Jid::pn("12025550127");
    let alias = Jid::lid("100000000000127");
    let unrelated = Jid::lid(pn.user.as_str());
    seed_reciprocal_alias(&client, &pn, &alias).await;

    let mapped = [pn.with_device(1), alias.with_device_hosting(2, true)];
    let independent = [
        unrelated.with_device(3),
        unrelated.with_device_hosting(4, true),
    ];
    for account in [&pn, &alias, &unrelated] {
        for hosted in [false, true] {
            let mut cached = [mapped.as_slice(), independent.as_slice()].concat();
            client
                .remove_superseded_cached_devices(
                    &mut cached,
                    &[account.with_device_hosting(5, hosted)],
                )
                .await;
            let expected = if account == &unrelated {
                &mapped
            } else {
                &independent
            };
            assert_eq!(cached.as_slice(), expected, "{account}, hosted={hosted}");
        }
    }
    client.signal_shutdown_sync();
}

/// A first identity installed only under the known LID alias ends the
/// skip: the fallback reads both namespaces, so skipping on the phone
/// namespace alone would silently drop the member.
#[tokio::test]
async fn group_absent_miss_yields_to_an_alias_only_first_install() {
    let (client, transport, refused, refused_lid, users) =
        alias_pair_client("12025550223", "100000000000223", "12025550224").await;
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity", "identity"]);
    first.unwrap();
    assert!(client.load_device_record_for_jid(&refused).await.is_none());

    seed_adv_primary(&client, &refused_lid).await;
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync"], "an alias identity ends the skip");
    let (devices, reusable_without_rechecking) = second.unwrap();
    assert!(
        !reusable_without_rechecking,
        "the projected roster depends on durable alias ownership"
    );
    assert!(
        devices.contains(&refused.with_device(2)),
        "the alias-installed member resolves from the fresh list: {devices:?}"
    );
    client.signal_shutdown_sync();
}

/// A refused LID-alias identity query followed by an absent phone
/// answer is ambiguous, not a completed empty answer: the next
/// resolve still spends its device-list IQ.
#[tokio::test]
async fn group_alias_refusal_then_absent_does_not_skip_the_device_list() {
    let (client, transport, refused, _refused_lid, users) =
        alias_pair_client("12025550225", "100000000000225", "12025550226").await;
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::LidErroredOthersAbsent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity", "identity"]);
    first.unwrap();
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::LidErroredOthersAbsent,
    )
    .await;
    assert_eq!(kinds, ["usync"], "an ambiguous absent never skips");
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    assert!(devices.contains(&refused.to_non_ad()));
    client.signal_shutdown_sync();
}

/// An identity answer whose only child the public parser cannot
/// attribute is not a completed empty answer either.
#[tokio::test]
async fn group_unattributed_identity_answer_does_not_skip_the_device_list() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550227");
    let accepted = Jid::pn("12025550228");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Unattributed,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Unattributed,
    )
    .await;
    assert_eq!(kinds, ["usync"], "an unattributed answer never skips");
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    assert!(devices.contains(&refused.to_non_ad()));
    client.signal_shutdown_sync();
}

/// A connection change while the skip decision waits on the primary
/// lock must not authorize the skip against the retired generation.
#[tokio::test]
async fn group_absent_skip_rechecks_the_live_connection_generation() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550229");
    let accepted = Jid::pn("12025550230");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();

    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let running = client.clone();
    let driving_transport = transport.clone();
    let drive_users = users.clone();
    let driving = tokio::spawn(async move {
        drive_refused_group_resolve(
            &running,
            &driving_transport,
            drive_users,
            &mut requests,
            RefusedIdentityAnswer::Absent,
        )
        .await
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    drop(guard);
    let (second, kinds) = driving.await.unwrap();
    assert_eq!(
        kinds,
        ["usync", "bundle", "identity"],
        "a stale generation sample never authorizes the skip"
    );
    second.unwrap();
    client.signal_shutdown_sync();
}

/// A mixed batch never skips: when cold B still needs its query, A
/// stays in the ordinary fetch, so an identity installed for A while
/// that query is outstanding cannot drop A from the fanout.
#[tokio::test]
async fn group_mixed_batch_fetches_all_unresolved_despite_absent_miss() {
    let (client, transport) = create_iq_test_client().await;
    let absent = Jid::pn("12025550231");
    let cold = Jid::pn("12025550232");
    let accepted = Jid::pn("12025550233");
    seed_adv_primary(&client, &accepted).await;
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![absent.clone(), accepted.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();

    let running = client.clone();
    let users = vec![absent.clone(), cold.clone(), accepted.clone()];
    let mut operation =
        tokio::spawn(async move { running.get_group_user_devices_owned(users).await });
    let first_iq = decode_sent_iq(&transport, requests).await;
    let requested: Vec<Jid> = first_iq
        .get()
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()
        .iter()
        .map(|user| user.attrs().optional_jid("jid").unwrap())
        .collect();
    assert!(
        requested.contains(&absent) && requested.contains(&cold),
        "the mixed batch fetches every unresolved user: {requested:?}"
    );
    seed_adv_primary(&client, &absent).await;

    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut operation => break result.unwrap(),
                _kind = answer_refused_contact_iq(
                    &client,
                    &transport,
                    requests,
                    RefusedIdentityAnswer::Absent,
                ) => {
                    requests += 1;
                }
            }
        }
    })
    .await
    .expect("mixed resolution must finish");
    let (devices, complete) = result.unwrap();
    assert!(!complete, "cold still only has its primary fallback");
    assert!(
        devices.contains(&absent.with_device(2)),
        "the member installed mid-flight keeps its resolved devices: {devices:?}"
    );
    assert!(devices.contains(&cold.to_non_ad()));
    assert!(devices.contains(&accepted.with_device(2)));
    client.signal_shutdown_sync();
}

/// A hosted unresolved user keeps the unmodified fetch and its hosted
/// primary fallback, never an ordinary-namespace stand-in.
#[tokio::test]
async fn group_absent_hosted_user_keeps_hosted_fallback_namespace() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::new("12025550234", wacore_binary::Server::Hosted).into_non_ad();
    let accepted = Jid::pn("12025550235");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;

    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    let (devices, complete) = first.unwrap();
    assert!(!complete);
    assert!(devices.contains(&refused));
    assert!(!devices.contains(&Jid::pn("12025550234")));

    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users,
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync"], "hosted users take the unmodified fetch");
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    assert!(
        devices.contains(&refused),
        "the fallback stays in the requested hosted namespace: {devices:?}"
    );
    assert!(!devices.contains(&Jid::pn("12025550234")));
    client.signal_shutdown_sync();
}

/// The confirmed-absent batch rides to the result on the guarded verdict
/// alone. The refused primary comes back directly, the cached sibling
/// keeps its probed devices, no IQ is spent, and the view stays partial.
#[tokio::test]
async fn group_confirmed_absent_batch_keeps_primaries_directly() {
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550441");
    let accepted = Jid::pn("12025550442");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert!(kinds.is_empty(), "confirmed batch spends no IQ: {kinds:?}");
    let (devices, complete) = second.unwrap();
    assert!(!complete, "the fallback view must not read as complete");
    assert!(
        devices.contains(&refused.to_non_ad()),
        "confirmed primary preserved directly: {devices:?}"
    );
    assert!(devices.contains(&accepted.with_device(2)));
    assert_eq!(
        devices
            .iter()
            .filter(|device| device.user == refused.user)
            .count(),
        1,
        "confirmed primary must not be duplicated: {devices:?}"
    );
    client.signal_shutdown_sync();
}

/// A generation move while the absent check waits must not combine warm
/// rows probed under the old generation with the replacement fetch. The
/// operation re-reads the full input under the live generation before
/// claiming, so the cached sibling serves its replacement row, not the
/// stale one from the first probe.
#[tokio::test]
async fn group_generation_change_rereads_cached_sibling_before_fetch() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550431");
    let accepted = Jid::pn("12025550432");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    let (first_devices, _) = first.unwrap();
    assert!(first_devices.contains(&accepted.with_device(2)));

    let hosted = Jid::pn("12025550143");
    let mut record = registry_record_with_device(&hosted, 7);
    record.devices[1] = record.devices[1].with_hosting(true);
    client.update_device_list(record).await.unwrap();
    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let running = client.clone();
    let driving_transport = transport.clone();
    let mut drive_users = users;
    drive_users.push(hosted.with_device_hosting(0, true));
    let driving = tokio::spawn(async move {
        let mut requests = 3usize;
        drive_refused_group_resolve(
            &running,
            &driving_transport,
            drive_users,
            &mut requests,
            RefusedIdentityAnswer::Absent,
        )
        .await
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client
        .update_device_list(registry_record_with_device(&accepted, 9))
        .await
        .unwrap();
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    drop(guard);
    let (second, kinds) = driving.await.unwrap();
    assert_eq!(
        kinds,
        ["usync", "bundle", "identity"],
        "the stale sample loses only the skip, on the live generation"
    );
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    let hosted_devices: Vec<_> = devices
        .iter()
        .filter(|d| d.user == hosted.user)
        .cloned()
        .collect();
    assert_eq!(
        hosted_devices,
        [hosted.clone(), hosted.with_device_hosting(7, true)]
    );
    assert!(
        devices.contains(&accepted.with_device(9)),
        "sibling serves its replacement row: {devices:?}"
    );
    assert!(
        !devices.contains(&accepted.with_device(2)),
        "stale sibling row leaked into the result: {devices:?}"
    );
    assert!(devices.contains(&refused.to_non_ad()));
    client.signal_shutdown_sync();
}

/// Production-caller twin of the direct `reread_cold_input` hosted
/// test below. A warm sibling whose record carries an ordinary primary
/// and a hosted companion is recaptured after a generation move: the
/// reread replaces the first probe wholesale, so the replacement
/// companion replaces the stale one and every device appears once.
#[tokio::test]
async fn group_generation_change_recaptures_warm_hosted_companion_once() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550581");
    let warm = Jid::pn("12025550582");
    let hosted_record = |companion: u16| DeviceListRecord {
        user: warm.user.as_str().into(),
        devices: [
            DeviceInfo::new(0, None),
            DeviceInfo::new(companion, Some(1)).with_hosting(true),
        ]
        .into(),
        raw_id: Some(1),
        timestamp: 2,
        phash: None,
    };
    let count = |devices: &[Jid], jid: &Jid| devices.iter().filter(|device| *device == jid).count();
    client.update_device_list(hosted_record(7)).await.unwrap();
    let users = vec![refused.clone(), warm.clone()];
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    let (first_devices, _) = first.unwrap();
    assert_eq!(count(&first_devices, &warm.with_device(0)), 1);
    assert_eq!(
        count(&first_devices, &warm.with_device_hosting(7, true)),
        1,
        "warm hosted companion served once before the move: {first_devices:?}"
    );

    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let running = client.clone();
    let driving_transport = transport.clone();
    let drive_users = users.clone();
    let driving = tokio::spawn(async move {
        let mut requests = 3usize;
        drive_refused_group_resolve(
            &running,
            &driving_transport,
            drive_users,
            &mut requests,
            RefusedIdentityAnswer::Absent,
        )
        .await
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client.update_device_list(hosted_record(9)).await.unwrap();
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    drop(guard);
    let (second, kinds) = driving.await.unwrap();
    assert_eq!(
        kinds,
        ["usync", "bundle", "identity"],
        "the stale sample loses only the skip, on the live generation"
    );
    let (devices, complete) = second.unwrap();
    assert!(!complete);
    let warm_devices: Vec<&Jid> = devices
        .iter()
        .filter(|device| device.user == warm.user)
        .collect();
    assert_eq!(
        warm_devices.len(),
        2,
        "warm sibling recaptured with each device exactly once: {devices:?}"
    );
    assert_eq!(count(&devices, &warm.with_device(0)), 1);
    assert_eq!(count(&devices, &warm.with_device_hosting(9, true)), 1);
    assert_eq!(count(&devices, &warm.with_device_hosting(7, true)), 0);
    assert!(devices.contains(&refused.to_non_ad()));
    client.signal_shutdown_sync();
}

/// The same barrier with the shutdown signal fired and no generation
/// move. The pre-claim restart must not claim a replacement fetch on the
/// fired signal. The operation stops with the connection error and
/// spends no IQ.
#[tokio::test]
async fn group_shutdown_during_absent_check_stops_without_a_fetch() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550451");
    let accepted = Jid::pn("12025550452");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();

    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let running = client.clone();
    let driving_transport = transport.clone();
    let drive_users = users.clone();
    let driving = tokio::spawn(async move {
        let mut requests = 3usize;
        drive_refused_group_resolve(
            &running,
            &driving_transport,
            drive_users,
            &mut requests,
            RefusedIdentityAnswer::Absent,
        )
        .await
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    let generation_before = client
        .connection_generation
        .load(std::sync::atomic::Ordering::Acquire);
    client.notify_connection_shutdown();
    assert_eq!(
        client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire),
        generation_before,
        "this shutdown path must not bump the generation"
    );
    drop(guard);
    let (second, kinds) = driving.await.unwrap();
    assert!(
        kinds.is_empty(),
        "no replacement fetch was claimed: {kinds:?}"
    );
    let error = second.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "operation stops with the connection error: {error}"
    );
    client.signal_shutdown_sync();
}

/// Real connection cleanup fires the old shutdown signal, moves the
/// generation, and installs a fresh unfired signal. A scope captured
/// before that cleanup must stop, not recapture into the fresh signal and
/// claim a replacement fetch. The joiner is parked before its first
/// claim, exactly like the generation-only sibling control.
#[tokio::test]
async fn group_fired_old_signal_with_generation_move_never_recaptures() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let refused = Jid::pn("12025550461");
    let accepted = Jid::pn("12025550462");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();

    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let running = client.clone();
    let driving_transport = transport.clone();
    let drive_users = users.clone();
    let driving = tokio::spawn(async move {
        let mut requests = 3usize;
        drive_refused_group_resolve(
            &running,
            &driving_transport,
            drive_users,
            &mut requests,
            RefusedIdentityAnswer::Absent,
        )
        .await
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    // Cleanup order: fire the old signal, move the generation, install a
    // fresh unfired signal. The parked operation captured the old signal.
    client.notify_connection_shutdown();
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    client.reset_connection_shutdown();
    drop(guard);
    let (second, kinds) = driving.await.unwrap();
    assert!(
        kinds.is_empty(),
        "no replacement fetch may be claimed: {kinds:?}"
    );
    let error = second.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "operation stops with the connection error: {error}"
    );
    client.signal_shutdown_sync();
}

/// Drive a parked identity bootstrap to completion: bundle replies
/// are refused, identity queries answer empty, and any device-list
/// query answers with signed rows.
async fn drive_parked_identity_task<T>(
    client: &Arc<Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    requests: &mut usize,
    parked: &mut tokio::task::JoinHandle<T>,
) -> T {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                done = &mut *parked => break done.unwrap(),
                iq = decode_sent_iq(transport, *requests) => {
                    let node = iq.get().clone();
                    let id = node.attrs().optional_string("id").unwrap().into_owned();
                    *requests += 1;
                    let response = if node.get_optional_child("usync").is_some() {
                        let requested: Vec<Jid> = node
                            .get_optional_child("usync")
                            .unwrap()
                            .get_optional_child("list")
                            .unwrap()
                            .children()
                            .unwrap()
                            .iter()
                            .map(|user| user.attrs().optional_jid("jid").unwrap())
                            .collect();
                        let rows: Vec<_> = requested
                            .iter()
                            .map(|user| {
                                adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                                    .get_optional_child("usync")
                                    .unwrap()
                                    .get_optional_child("list")
                                    .unwrap()
                                    .children()
                                    .unwrap()[0]
                                    .clone()
                            })
                            .collect();
                        NodeBuilder::new("iq")
                            .attr("type", "result")
                            .children([
                                NodeBuilder::new("usync")
                                    .children([NodeBuilder::new("list").children(rows).build()])
                                    .build(),
                            ])
                            .build()
                    } else if node.get_optional_child("identity").is_some() {
                        NodeBuilder::new("iq")
                            .attr("id", id.as_str())
                            .attr("type", "result")
                            .children([NodeBuilder::new("list").build()])
                            .build()
                    } else {
                        NodeBuilder::new("iq")
                            .attr("id", id.as_str())
                            .attr("type", "error")
                            .attr("from", "s.whatsapp.net")
                            .children([NodeBuilder::new("error")
                                .attr("code", "400")
                                .attr("text", "bad-request")
                                .build()])
                            .build()
                    };
                    answer_iq(client, &id, &response).await;
                }
            }
        }
    })
    .await
    .expect("parked identity bootstrap must finish")
}

/// A hash-only device update forgets only the resolved contact, before
/// enqueueing its refresh. An identity answer sampled before the update
/// must not record its absent verdict over the forget, even when the
/// contact has no registry row and no verdict was cached yet. An
/// unrelated contact's remembered verdict survives untouched. The same
/// empty identity answers without the update do record a reusable
/// verdict, proven on a control contact first.
#[tokio::test]
async fn hashed_update_retries_an_inflight_contact_refresh() {
    use crate::handlers::notification::handle_devices_notification;
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    let (client, transport) = create_iq_test_client().await;
    // The online refresh binds a device-refresh scope at schedule
    // time, which only captures on an authenticated connection.
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("12025550531");
    let lid = Jid::lid("100000000000001");
    client
        .lid_pn_cache
        .add(&LidPnEntry::new(
            lid.user.as_str(),
            phone.user.as_str(),
            LearningSource::DeviceNotification,
        ))
        .await;
    seed_adv_primary(&client, &lid).await;
    client
        .schedule_unknown_device_sync(lid.clone(), false)
        .await;
    let first = decode_sent_iq(&transport, 0).await;
    let notification = NodeBuilder::new("notification")
        .attr("type", "devices")
        .attr("from", "19990000046@s.whatsapp.net")
        .children([NodeBuilder::new("update").attr("hash", "s7oK").build()])
        .build();
    handle_devices_notification(&client, &notification.as_node_ref()).await;
    let first_id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(
        &client,
        &first_id,
        &adv_wire_response(&lid, signed_key_index_bytes(vec![1], 1)),
    )
    .await;
    let retry = decode_sent_iq(&transport, 1).await;
    let retry_id = retry
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(
        &client,
        &retry_id,
        &adv_wire_response(&lid, signed_key_index_bytes(vec![1], 1)),
    )
    .await;
    crate::test_utils::poll_until("refresh to release its claim", || {
        client.pending_device_sync.len() == 0
    })
    .await;
    assert!(client.get_devices_from_registry(&lid).await.is_some());
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn hashed_update_forgets_resolved_contact_and_blocks_stale_verdict() {
    use crate::handlers::notification::handle_devices_notification;
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    let (client, transport) = create_iq_test_client().await;
    let unrelated = Jid::pn("12025550532");
    let a_pn = Jid::pn("12025550531");
    let a_lid = Jid::lid("100000000000001");
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![unrelated.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    client
        .lid_pn_cache
        .add(&LidPnEntry::new(
            a_lid.user.as_str(),
            a_pn.user.as_str(),
            LearningSource::DeviceNotification,
        ))
        .await;
    // Control: the same empty identity answers through a group
    // identity bootstrap, with no device update in between, record a
    // reusable absent verdict.
    let control_pn = Jid::pn("12025550533");
    let control_lid = Jid::lid("100000000000003");
    client
        .lid_pn_cache
        .add(&LidPnEntry::new(
            control_lid.user.as_str(),
            control_pn.user.as_str(),
            LearningSource::DeviceNotification,
        ))
        .await;
    let mut control_parked = tokio::spawn({
        let running = client.clone();
        let control_pn = control_pn.clone();
        async move {
            running
                .ensure_adv_account_identity_for_refresh(&control_pn, true, None)
                .await
        }
    });
    let control_result =
        drive_parked_identity_task(&client, &transport, &mut requests, &mut control_parked).await;
    let control_error = control_result.unwrap_err();
    assert!(
        control_error.to_string().contains("identity"),
        "control bootstrap fails on the absent identity: {control_error}"
    );
    let (control_resolve, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![control_pn.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert!(
        kinds.is_empty(),
        "control verdict is reusable without the update: {kinds:?}"
    );
    control_resolve.unwrap();
    // Park A's bundle reply on a group identity bootstrap: the miss
    // snapshot is already taken, and no identity answer has landed
    // yet. The bootstrap records the verdict over the empty answers,
    // so a forget landing during the park must make that recorded
    // verdict stale through its topology touch alone.
    let mut parked = tokio::spawn({
        let running = client.clone();
        let a_pn = a_pn.clone();
        async move {
            running
                .ensure_adv_account_identity_for_refresh(&a_pn, true, None)
                .await
        }
    });
    let mut bundle_iq = None;
    for _ in 0..6 {
        let iq = decode_sent_iq(&transport, requests).await;
        let node = iq.get().clone();
        requests += 1;
        if node.get_optional_child("key").is_some() {
            bundle_iq = Some(iq);
            break;
        }
        assert!(
            node.get_optional_child("usync").is_some(),
            "unexpected IQ before bundle: {}",
            node.tag.as_ref()
        );
        let id = node.attrs().optional_string("id").unwrap().into_owned();
        let requested: Vec<Jid> = node
            .get_optional_child("usync")
            .unwrap()
            .get_optional_child("list")
            .unwrap()
            .children()
            .unwrap()
            .iter()
            .map(|user| user.attrs().optional_jid("jid").unwrap())
            .collect();
        let rows: Vec<_> = requested
            .iter()
            .map(|user| {
                adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                    .get_optional_child("usync")
                    .unwrap()
                    .get_optional_child("list")
                    .unwrap()
                    .children()
                    .unwrap()[0]
                    .clone()
            })
            .collect();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list").children(rows).build()])
                .build()])
            .build();
        answer_iq(&client, &id, &response).await;
    }
    let bundle_iq = bundle_iq.expect("bundle IQ must be parked");
    client
        .offline_sync_metrics
        .active
        .store(true, std::sync::atomic::Ordering::Release);
    let notification = NodeBuilder::new("notification")
        .attr("type", "devices")
        .attr("from", "19990000046@s.whatsapp.net")
        .children([NodeBuilder::new("update").attr("hash", "s7oK").build()])
        .build();
    handle_devices_notification(&client, &notification.as_node_ref()).await;
    assert!(
        client
            .pending_device_sync
            .contains_for_test(&a_lid.to_non_ad()),
        "hashed contact enqueued for refresh"
    );
    let bundle_id = bundle_iq
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let refused = NodeBuilder::new("iq")
        .attr("id", bundle_id.as_str())
        .attr("type", "error")
        .attr("from", "s.whatsapp.net")
        .children([NodeBuilder::new("error")
            .attr("code", "400")
            .attr("text", "bad-request")
            .build()])
        .build();
    answer_iq(&client, &bundle_id, &refused).await;
    // Remaining identity answers land after the forget touch.
    let parked_result =
        drive_parked_identity_task(&client, &transport, &mut requests, &mut parked).await;
    let parked_error = parked_result.unwrap_err();
    assert!(
        parked_error.to_string().contains("identity"),
        "group bootstrap fails on the absent identity: {parked_error}"
    );
    // The recorded verdict is stale over the forget touch: the next
    // resolve fetches again instead of skipping on it.
    let (second, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![a_pn.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    let mut sorted_kinds = kinds.clone();
    sorted_kinds.sort_unstable();
    assert_eq!(
        sorted_kinds,
        ["bundle", "identity", "identity", "usync"],
        "forgotten contact fetches again (alias and primary identity queries)"
    );
    second.unwrap();
    // The unrelated verdict was not flushed by the hashed forget.
    let (third, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![unrelated.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert!(kinds.is_empty(), "unrelated verdict retained: {kinds:?}");
    third.unwrap();
    client.signal_shutdown_sync();
}

/// Shutdown racing the absent check's guard acquisition. The check is
/// parked on the refused primary's session lock when the signal fires;
/// it must stop before the lock is released, with no wire query spent.
#[tokio::test]
async fn group_absent_check_stops_on_shutdown_before_lock_release() {
    use wacore::types::jid::JidExt as _;
    let (client, transport) = create_iq_test_client().await;
    let a = Jid::pn("12025550551");
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![a.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    let lock = client
        .session_lock_for(a.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let victim = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), victim)
        .await
        .expect("victim must stop before the session lock is released")
        .unwrap();
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "victim stops with the connection error: {error}"
    );
    assert_eq!(transport.sent_count(), 3, "no replacement fetch was sent");
    drop(guard);
    client.signal_shutdown_sync();
}

/// Shutdown racing the absent check's identity read, after its guards
/// are held. The backend read parks in the gate; firing shutdown must
/// stop the caller, releasing the guards, before the read is released.
#[tokio::test]
async fn group_absent_check_stops_on_shutdown_during_identity_read() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    let gate_enabled = Arc::new(AtomicBool::new(false));
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "load_identity";
    probe.gate_once = true;
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let a = Jid::pn("12025550551");
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        vec![a.clone()],
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    assert_eq!(kinds, ["usync", "bundle", "identity"]);
    first.unwrap();
    client.signal_cache.clear().await;
    gate_enabled.store(true, Ordering::Release);
    let victim = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("identity read must reach the gate after guard acquisition")
        .expect("gate channel open");
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), victim)
        .await
        .expect("victim must stop before the identity read is released")
        .unwrap();
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "victim stops with the connection error: {error}"
    );
    assert_eq!(transport.sent_count(), 3, "no replacement fetch was sent");
    release_tx.send(()).await.unwrap();
    client.signal_shutdown_sync();
}

/// Shutdown racing the group primary fallback read. B is omitted from
/// the leader reply, so the resolve ends unresolved for B and falls
/// back to B's primary after a stored-identity read. That read parks
/// in the gate; firing shutdown must stop the resolve with the
/// connection error before the read is released.
#[tokio::test]
async fn group_fallback_stops_on_shutdown_during_identity_read() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    let gate_enabled = Arc::new(AtomicBool::new(false));
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "load_identity";
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let a = Jid::pn("12025550751");
    let b = Jid::pn("12025550752");
    seed_adv_primary(&client, &a).await;
    gate_enabled.store(true, Ordering::Release);
    let leader = tokio::spawn({
        let running = client.clone();
        let users = vec![a.clone(), b.clone()];
        async move { running.get_group_user_devices_owned(users).await }
    });
    let first = decode_sent_iq(&transport, 0).await;
    let id = first
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let row_a = adv_wire_response(&a, signed_key_index_bytes(vec![1], 1))
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone();
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").children([row_a]).build()])
            .build()])
        .build();
    answer_iq(&client, &id, &response).await;
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("fallback identity read must reach the gate")
        .expect("gate channel open");
    assert!(
        !leader.is_finished(),
        "leader is parked in the fallback read"
    );
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), leader)
        .await
        .expect("leader must stop on shutdown before the read is released")
        .unwrap();
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "leader stops with the connection error: {error}"
    );
    release_tx.send(()).await.unwrap();
    client.signal_shutdown_sync();
}

/// Shutdown racing the pre-claim reread probe. The victim is parked in
/// the absent check, its generation moves, and the restart reread parks
/// in the backend gate. Firing shutdown must stop it with the connection
/// error before the gate is released, with no replacement fetch.
#[tokio::test]
async fn reread_stops_on_shutdown_before_probe_release() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::types::jid::JidExt as _;
    let gate_enabled = Arc::new(AtomicBool::new(false));
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "after:get_devices_batch";
    probe.gate_once = true;
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let refused = Jid::pn("12025550561");
    let accepted = Jid::pn("12025550562");
    seed_adv_primary(&client, &accepted).await;
    let users = vec![refused.clone(), accepted.clone()];
    let mut requests = 0usize;
    let (first, kinds) = drive_refused_group_resolve(
        &client,
        &transport,
        users.clone(),
        &mut requests,
        RefusedIdentityAnswer::Absent,
    )
    .await;
    let mut sorted_kinds = kinds.clone();
    sorted_kinds.sort_unstable();
    assert_eq!(sorted_kinds, ["bundle", "identity", "usync"]);
    first.unwrap();
    let lock = client
        .session_lock_for(refused.to_protocol_address().as_str())
        .await;
    let guard = lock.lock().await;
    let baseline = Arc::strong_count(&lock);
    let victim = tokio::spawn({
        let running = client.clone();
        let users = users.clone();
        async move { running.get_group_user_devices_owned(users).await }
    });
    crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
    client
        .update_device_list(registry_record_with_device(&accepted, 9))
        .await
        .unwrap();
    client.connection_generation.fetch_add(1, Ordering::AcqRel);
    gate_enabled.store(true, Ordering::Release);
    drop(guard);
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("reread probe must reach the gate")
        .expect("gate channel open");
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), victim)
        .await
        .expect("victim must stop before the probe gate is released")
        .unwrap();
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("not connected"),
        "victim stops with the connection error: {error}"
    );
    assert_eq!(transport.sent_count(), requests, "no replacement fetch");
    release_tx.send(()).await.unwrap();
    client.signal_shutdown_sync();
}

/// Reread subjects are the caller's preserved normalized inputs, never
/// forms inferred back from returned devices. A hosted sibling keeps its
/// hosted namespace, a warm primary keeps its rows, and the cold subject
/// comes back pending exactly once.
#[tokio::test]
async fn reread_preserves_input_subjects_including_hosted() {
    let (client, _transport) = create_iq_test_client().await;
    let warm = Jid::pn("12025550571");
    let hosted = Jid::new("100000000000777", wacore_binary::Server::Hosted);
    let cold = Jid::pn("12025550573");
    client
        .update_device_list(registry_record_with_device(&warm, 7))
        .await
        .unwrap();
    client
        .update_device_list(registry_record_with_device(&hosted, 9))
        .await
        .unwrap();
    let scope = ColdFetchScope::capture(&client);
    let mut all_devices = vec![hosted.with_device(9)];
    let mut pending = vec![cold.clone()];
    let mut unresolved = Vec::new();
    client
        .reread_cold_input(
            &scope,
            &[warm.clone(), hosted.clone(), cold.clone()],
            &mut all_devices,
            &mut pending,
            &mut unresolved,
        )
        .await
        .unwrap();
    assert_eq!(pending, vec![cold.clone()]);
    assert_eq!(all_devices.len(), 4, "no duplicates: {all_devices:?}");
    assert!(all_devices.contains(&warm.with_device(0)));
    assert!(all_devices.contains(&warm.with_device(7)));
    // The registry reconstructs hosted records in PN form, as the entry
    // probe does. Preserving the hosted subject keeps the sibling
    // resolved (not pending) with exactly its two record devices.
    let hosted_devices: Vec<&Jid> = all_devices
        .iter()
        .filter(|device| device.user == hosted.user)
        .collect();
    assert_eq!(
        hosted_devices.len(),
        2,
        "hosted sibling once: {all_devices:?}"
    );
    assert!(hosted_devices.iter().any(|device| device.device == 9));
    client.signal_shutdown_sync();
}
