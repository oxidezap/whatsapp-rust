//! Alias-roster precedence: relabeling requires a current pair.

use super::tests::{
    DM_OWN_PN, create_test_client, device_ids_of, dm_own_jid, dm_own_lid_jid, setup_device_record,
};
use super::*;
use crate::lid_pn_cache::LearningSource;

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
async fn alias_roster_requires_current_pair_across_supersession_cycle() {
    use wacore::store::traits::LidPnMappingEntry;
    let client = create_test_client().await;
    let backend = client.persistence_manager.backend();
    let pn = "15550103178";
    let old_lid = "100000000000178";
    let new_lid = "100000000000179";
    let next_lid = "100000000000180";
    let durable = |lid: &str, updated_at: i64| LidPnMappingEntry {
        lid: lid.into(),
        phone_number: pn.into(),
        created_at: updated_at,
        updated_at,
        learning_source: "usync".into(),
    };
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            old_lid,
            pn,
            100,
            LearningSource::Usync,
        ))
        .await;
    setup_device_record(&client, pn, &[0, 7]).await;
    assert_eq!(
        client.get_devices_from_registry(&Jid::lid(old_lid)).await,
        Some(vec![
            Jid::lid_device(old_lid, 0),
            Jid::lid_device(old_lid, 7)
        ]),
        "current pair: PN roster relabels to the LID"
    );

    backend
        .put_lid_mapping(&durable(new_lid, 200))
        .await
        .unwrap();
    assert_eq!(
        client.get_devices_from_registry(&Jid::lid(old_lid)).await,
        None,
        "superseded pair: PN roster must not relabel to the old LID"
    );
    let (devices, missing) = client
        .get_devices_from_registry_batch(vec![Jid::lid(old_lid)])
        .await;
    assert!(
        devices.is_empty(),
        "batch must not relabel either: {devices:?}"
    );
    assert_eq!(missing, vec![Jid::lid(old_lid)]);

    setup_device_record(&client, old_lid, &[0, 3]).await;
    assert_eq!(
        client.get_devices_from_registry(&Jid::lid(old_lid)).await,
        Some(vec![
            Jid::lid_device(old_lid, 0),
            Jid::lid_device(old_lid, 3)
        ]),
        "native LID roster needs no mapping proof"
    );
    assert_eq!(
        client.get_devices_from_registry(&Jid::pn(pn)).await,
        Some(vec![Jid::pn_device(pn, 0), Jid::pn_device(pn, 7)]),
        "rejected alias roster falls back to the native PN roster"
    );

    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            new_lid,
            pn,
            300,
            LearningSource::Usync,
        ))
        .await;
    assert_eq!(
        client.get_devices_from_registry(&Jid::lid(new_lid)).await,
        Some(vec![
            Jid::lid_device(new_lid, 0),
            Jid::lid_device(new_lid, 7)
        ]),
        "adopted pair: PN roster relabels to the new LID"
    );

    backend
        .put_lid_mapping(&durable(next_lid, 400))
        .await
        .unwrap();
    assert_eq!(
        client.get_devices_from_registry(&Jid::lid(new_lid)).await,
        None,
        "second supersession rejects the alias roster again"
    );
    let (devices, missing) = client
        .get_devices_from_registry_batch(vec![Jid::lid(new_lid)])
        .await;
    assert!(devices.is_empty());
    assert_eq!(missing, vec![Jid::lid(new_lid)]);
}

/// DM fan-out for a PN recipient resolved to a superseded LID:
/// the PN-keyed roster must not be relabeled under that LID by
/// the first registry lookup, bypassing the fallback's mapping
/// check. The bare LID is the degraded-but-honest fan-out; after
/// adopting the durable pair the companions return under it.
#[tokio::test]
async fn dm_roster_relabel_requires_current_pair() {
    use wacore::store::traits::LidPnMappingEntry;
    let client = create_test_client().await;
    let pn = "15550103181";
    let old_lid = "100000000000181";
    let new_lid = "100000000000182";
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            old_lid,
            pn,
            100,
            LearningSource::Usync,
        ))
        .await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: new_lid.into(),
            phone_number: pn.into(),
            created_at: 200,
            updated_at: 200,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    setup_device_record(&client, pn, &[0, 7]).await;
    setup_device_record(&client, DM_OWN_PN, &[0, 1, 2]).await;

    let resolved = client
        .resolve_dm_devices_memoized(
            &Jid::pn(pn),
            &Jid::lid(old_lid),
            &dm_own_jid(),
            Some(&dm_own_lid_jid()),
            crate::cache::Freshness::CachePreferred,
        )
        .await
        .expect("DM resolve");
    assert_eq!(
        device_ids_of(resolved.devices(), old_lid),
        vec![0],
        "superseded LID gets the bare fan-out, not the PN companions"
    );

    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            new_lid,
            pn,
            300,
            LearningSource::Usync,
        ))
        .await;
    let resolved = client
        .resolve_dm_devices_memoized(
            &Jid::pn(pn),
            &Jid::lid(new_lid),
            &dm_own_jid(),
            Some(&dm_own_lid_jid()),
            crate::cache::Freshness::CachePreferred,
        )
        .await
        .expect("DM resolve after adoption");
    assert_eq!(
        device_ids_of(resolved.devices(), new_lid),
        vec![0, 7],
        "adopted pair relabels the PN companions under the new LID"
    );
}

/// Group fan-out for a LID participant the snapshot maps to a PN:
/// the native PN roster relabels under the snapshot LID only while
/// that pair is current. A durable row superseding it must not let
/// either the group-map conversion or addressing normalization put
/// the roster back under the old LID; once the new pair is adopted,
/// normalization converts the PN roster under the new LID instead.
#[tokio::test]
async fn group_roster_relabel_requires_current_pair() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::store::traits::LidPnMappingEntry;
    use wacore::types::message::AddressingMode;

    let client = create_test_client().await;
    let pn = "15550103183";
    let old_lid = "100000000000183";
    let new_lid = "100000000000184";
    let own_lid = Jid::lid("100000000000185");
    setup_device_record(&client, pn, &[0, 7]).await;
    setup_device_record(&client, &own_lid.user, &[0, 2]).await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: old_lid.into(),
            phone_number: pn.into(),
            created_at: 100,
            updated_at: 100,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    assert!(
        client
            .lid_pn_cache
            .get_phone_number(old_lid)
            .await
            .is_none()
    );
    let info = GroupRoutingInfo::with_lid_to_pn_map(
        vec![Jid::pn(pn), Jid::lid(old_lid)],
        AddressingMode::Lid,
        HashMap::from([(old_lid.into(), Jid::pn(pn))]),
    );
    let resolve = || async {
        client
            .resolve_group_devices_uncached(
                &info,
                &own_lid,
                crate::cache::Freshness::CachePreferred,
            )
            .await
            .expect("group resolve")
            .devices()
            .to_vec()
    };

    assert_eq!(
        device_ids_of(&resolve().await, old_lid),
        vec![0, 7],
        "current pair: PN roster relabels to the snapshot LID"
    );

    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: new_lid.into(),
            phone_number: pn.into(),
            created_at: 200,
            updated_at: 200,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    setup_device_record(&client, old_lid, &[0, 8]).await;
    let devices = resolve().await;
    assert_eq!(
        device_ids_of(&devices, old_lid),
        vec![0, 8],
        "the listed LID keeps its native roster after the phone alias moves"
    );
    assert!(device_ids_of(&devices, pn).is_empty());
    assert_eq!(device_ids_of(&devices, &own_lid.user), vec![0, 2]);

    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            new_lid,
            pn,
            300,
            LearningSource::Usync,
        ))
        .await;
    assert!(
        device_ids_of(&resolve().await, new_lid).is_empty(),
        "adopting an alias cannot add a LID to the group's membership"
    );
}

#[tokio::test]
async fn lid_group_normalization_rejects_a_missing_named_member() {
    let client = create_test_client().await;
    let own_lid = Jid::lid("100000000000186");
    let member = Jid::lid("100000000000187");
    let mut audience = LidGroupAudience {
        lids: HashMap::from([(own_lid.user.as_str(), true), (member.user.as_str(), false)]),
        ..Default::default()
    };
    let error = client
        .normalize_group_devices_for_addressing_mode(
            vec![own_lid.clone()],
            true,
            Some(&mut audience),
        )
        .await
        .expect_err("the named member needs a resolved device");
    assert!(matches!(
        error.kind(),
        crate::usync::DeviceSyncErrorKind::UnresolvedGroupAudience
    ));
}

#[tokio::test]
async fn alias_cache_hit_stops_while_the_durable_verdict_is_parked() {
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
    let phone = Jid::pn("15555550163");
    let lid = Jid::lid("100000000000163");
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            lid.user.as_str(),
            phone.user.as_str(),
            100,
            LearningSource::Usync,
        ))
        .await;
    setup_device_record(&client, &lid.user, &[0, 7]).await;
    assert!(client.device_memos_enabled);

    enabled.store(true, Ordering::Release);
    let lookup = tokio::spawn({
        let client = client.clone();
        async move { client.get_user_devices_owned(vec![phone]).await }
    });
    tokio::time::timeout(Duration::from_secs(5), parked.recv())
        .await
        .unwrap()
        .unwrap();
    client.notify_connection_shutdown();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), lookup)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn native_fallback_stops_while_the_registry_read_is_parked() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use wacore::store::traits::LidPnMappingEntry;

    let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
    let enabled = Arc::new(AtomicBool::new(false));
    let (_release, gate) = async_channel::unbounded();
    let (entered, parked) = async_channel::unbounded();
    backend.gate_method = "get_devices";
    backend.gate_enabled = Some(enabled.clone());
    backend.gate = Some(gate);
    backend.entered = Some(entered);
    let (client, _) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
    let phone = "15555550164";
    let lid = "100000000000164";
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            lid,
            phone,
            100,
            LearningSource::Usync,
        ))
        .await;
    setup_device_record(&client, lid, &[0, 7]).await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: "100000000000165".into(),
            phone_number: phone.into(),
            created_at: 200,
            updated_at: 200,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();

    enabled.store(true, Ordering::Release);
    let lookup = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .get_devices_from_registry_checked(&Jid::pn(phone))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), parked.recv())
        .await
        .expect("the superseded roster reaches the native read")
        .unwrap();
    client.notify_connection_shutdown();
    let error = tokio::time::timeout(Duration::from_secs(5), lookup)
        .await
        .expect("the native read stops before the backend resumes")
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("not connected"));
    drop(
        tokio::time::timeout(
            Duration::from_secs(5),
            client.device_topology.lock_registry(),
        )
        .await
        .expect("the cancelled native read releases the registry guard"),
    );
}

#[tokio::test]
async fn paired_registry_reads_release_the_guard_on_disconnect() {
    use crate::store::commands::DeviceCommand;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    for batch in [false, true] {
        let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
        let enabled = Arc::new(AtomicBool::new(false));
        let (_release, gate) = async_channel::unbounded();
        let (entered, parked) = async_channel::unbounded();
        backend.gate_method = "get_devices_batch";
        backend.gate_enabled = Some(enabled.clone());
        backend.gate = Some(gate);
        backend.entered = Some(entered);
        let (client, _) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        let phone = Jid::pn("15550103194");
        let lid = Jid::lid("100000000000194");
        for command in [
            DeviceCommand::SetId(Some(phone.clone())),
            DeviceCommand::SetLid(Some(lid.clone())),
        ] {
            client.persistence_manager.process_command(command).await;
        }
        setup_device_record(&client, &lid.user, &[0, 7]).await;
        assert!(client.device_memos_enabled);

        enabled.store(true, Ordering::Release);
        let lookup = tokio::spawn({
            let client = client.clone();
            async move {
                if batch {
                    client.get_user_devices_owned(vec![lid]).await.map(|_| ())
                } else {
                    client
                        .get_devices_from_registry_checked(&lid)
                        .await
                        .map(|_| ())
                }
            }
        });
        tokio::time::timeout(Duration::from_secs(5), parked.recv())
            .await
            .expect("paired roster read reaches the backend")
            .unwrap();
        client.notify_connection_shutdown();
        let error = tokio::time::timeout(Duration::from_secs(5), lookup)
            .await
            .expect("disconnect stops the paired read")
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("not connected"));
        drop(
            tokio::time::timeout(
                Duration::from_secs(5),
                client.device_topology.lock_registry(),
            )
            .await
            .expect("the cancelled read releases the registry guard"),
        );
    }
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

#[tokio::test]
async fn group_device_memos_invalidate_when_the_sender_alias_changes() {
    use crate::store::commands::DeviceCommand;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    for mode in [AddressingMode::Lid, AddressingMode::Pn] {
        let (client, _) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let phone = Jid::pn("15550103201");
        let lid = Jid::lid("100000000000201");
        let (sender, alias, replacement, change) = match mode {
            AddressingMode::Lid => {
                let replacement = Jid::pn("15550103202");
                (
                    &lid,
                    &phone,
                    replacement.clone(),
                    DeviceCommand::SetId(Some(replacement)),
                )
            }
            AddressingMode::Pn => {
                let replacement = Jid::lid("100000000000202");
                (
                    &phone,
                    &lid,
                    replacement.clone(),
                    DeviceCommand::SetLid(Some(replacement)),
                )
            }
        };
        for command in [
            DeviceCommand::SetId(Some(phone.clone())),
            DeviceCommand::SetLid(Some(lid.clone())),
        ] {
            client.persistence_manager.process_command(command).await;
        }
        setup_device_record(&client, &alias.user, &[0, 4]).await;
        setup_device_record(&client, &replacement.user, &[0, 6]).await;
        let info = Arc::new(GroupRoutingInfo::new(vec![sender.clone()], mode));
        let group: Jid = "120363000000000098@g.us".parse().unwrap();
        let before = client
            .resolve_group_devices_memoized(&group, &info, sender)
            .await
            .unwrap();
        assert_eq!(device_ids_of(before.devices(), &sender.user), [0, 4]);
        let warm = client
            .resolve_group_devices_memoized(&group, &info, sender)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&before, &warm));

        let topology = client.device_topology.current();
        client.persistence_manager.process_command(change).await;
        assert_eq!(client.device_topology.current(), topology);
        let after = client
            .resolve_group_devices_memoized(&group, &info, sender)
            .await
            .unwrap();
        assert_eq!(device_ids_of(after.devices(), &sender.user), [0, 6]);
    }
}

#[tokio::test]
async fn lid_group_memo_projects_the_published_sender_phone() {
    use crate::store::commands::DeviceCommand;
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, _) = crate::test_utils::create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103197");
    let lid = Jid::lid("100000000000198");
    let replacement = Jid::lid("100000000000199");
    let peer = Jid::lid("100000000000200");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    setup_device_record(&client, &phone.user, &[0, 4]).await;
    setup_device_record(&client, &peer.user, &[0]).await;
    let info = Arc::new(GroupRoutingInfo::new(
        vec![peer, phone.clone()],
        AddressingMode::Lid,
    ));
    let group: Jid = "120363000000000097@g.us".parse().unwrap();

    let first = client
        .resolve_group_devices_memoized(&group, &info, &phone)
        .await
        .unwrap();
    assert_eq!(device_ids_of(first.devices(), &lid.user), [0, 4]);
    let warm = client
        .resolve_group_devices_memoized(&group, &info, &phone)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &warm));

    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(replacement.clone())))
        .await;
    let updated = client
        .resolve_group_devices_memoized(&group, &info, &phone)
        .await
        .unwrap();
    assert_eq!(device_ids_of(updated.devices(), &replacement.user), [0, 4]);
    assert!(device_ids_of(updated.devices(), &lid.user).is_empty());
}

#[tokio::test]
async fn paired_roster_preserves_a_cache_first_removal_after_a_failed_write() {
    use crate::store::commands::DeviceCommand;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};

    let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
    let storage = Arc::clone(&backend.backend);
    let failing = Arc::new(AtomicBool::new(false));
    let failing_basis = Arc::new(AtomicBool::new(false));
    backend.fail_before_method = Some(("update_device_list", failing.clone()));
    backend.fail_before_method_2 = Some(("get_devices_batch", failing_basis.clone()));
    let (client, _) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let phone = Jid::pn("15550103196");
    let lid = Jid::lid("100000000000196");
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    let idle_bytes = client.device_topology.pending_topology_bytes();
    client
        .update_device_list(DeviceListRecord {
            user: lid.user.as_str().into(),
            devices: [
                DeviceInfo::new(0, None),
                DeviceInfo::new(7, Some(7)),
                DeviceInfo::new(8, Some(8)),
            ]
            .into(),
            timestamp: 100,
            phash: Some(crate::usync::mark_signed_phash(None)),
            raw_id: Some(1),
        })
        .await
        .unwrap();

    failing.store(true, Ordering::Release);
    assert!(!client.patch_device_remove(&lid.user, 8).await);
    assert!(client.device_topology.pending_topology_bytes() > idle_bytes);
    let stored = client
        .persistence_manager
        .backend()
        .get_devices(&lid.user)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.devices.iter().any(|device| device.device_id() == 8));
    let (visible, certain) = client
        .get_devices_from_registry_checked(&phone)
        .await
        .unwrap();
    assert_eq!(device_ids_of(&visible.unwrap(), &phone.user), [0, 7]);
    assert!(!certain);
    let (visible, missing, certain) = client
        .get_devices_from_registry_batch_with_certainty(std::slice::from_ref(&phone), None)
        .await;
    assert_eq!(device_ids_of(&visible, &phone.user), [0, 7]);
    assert!(missing.is_empty());
    assert!(!certain);

    let mut proposal = stored.clone();
    proposal.edit_devices(|devices| devices.retain(|device| device.device_id() != 8));
    let lookup = client
        .paired_device_registry_keys(&lid.user, Some(lid.server))
        .unwrap();
    let mapping = client.lid_pn_cache.lock_mutation().await;
    let guard = client.device_topology.lock_registry().await;
    failing.store(false, Ordering::Release);
    failing_basis.store(true, Ordering::Release);
    let saved = client
        .publish_record_phased(
            proposal,
            wacore::store::traits::DeviceAccountTypeUpdate::Preserve,
            None,
            &lid.user,
            &lookup,
            Some(stored.clone()),
            mapping,
            guard,
            Some(&lookup),
            NotificationSignal::Unchanged,
        )
        .await;
    failing_basis.store(false, Ordering::Release);
    assert!(!saved);
    assert!(same_optional_device_record(
        Some(&stored),
        storage.get_devices(&lid.user).await.unwrap().as_ref(),
    ));
    let (visible, certain) = client
        .get_devices_from_registry_checked(&phone)
        .await
        .unwrap();
    assert_eq!(device_ids_of(&visible.unwrap(), &phone.user), [0, 7]);
    assert!(!certain);

    let mut replacement = stored.clone();
    replacement.edit_devices(|devices| devices.retain(|device| device.device_id() == 0));
    storage.update_device_list(replacement).await.unwrap();
    let visible = client.get_devices_from_registry(&phone).await.unwrap();
    assert_eq!(device_ids_of(&visible, &phone.user), [0]);

    let mut stale_proposal = stored.clone();
    stale_proposal.edit_devices(|devices| devices.retain(|device| device.device_id() != 8));
    let mapping = client.lid_pn_cache.lock_mutation().await;
    let guard = client.device_topology.lock_registry().await;
    let saved = client
        .publish_record_phased(
            stale_proposal,
            wacore::store::traits::DeviceAccountTypeUpdate::Preserve,
            None,
            &lid.user,
            &lookup,
            Some(stored),
            mapping,
            guard,
            Some(&lookup),
            NotificationSignal::Unchanged,
        )
        .await;
    assert!(!saved);
    let visible = client.get_devices_from_registry(&phone).await.unwrap();
    assert_eq!(device_ids_of(&visible, &phone.user), [0]);

    let guard = client.device_topology.lock_registry().await;
    client
        .device_registry_cache
        .invalidate(&guard, &lid.user)
        .await;
    client
        .device_registry_cache
        .invalidate(&guard, &phone.user)
        .await;
    drop(guard);
    client.device_registry_cache.run_pending_tasks().await;
    assert_eq!(client.device_topology.pending_topology_bytes(), idle_bytes);
}
