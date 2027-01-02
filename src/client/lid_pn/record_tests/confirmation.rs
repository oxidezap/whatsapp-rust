use super::*;

#[tokio::test]
async fn failed_offline_hash_recovery_queues_the_known_phone_for_retry() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    probe.fail_before_method = Some(("get_pn_mapping", failing));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let phone = "12025550111";
    let shutdown = client.connection_shutdown_signal();
    let scope = crate::client::NotificationScope::new(
        client.connection_generation.load(Ordering::Acquire),
        &shutdown,
    );
    let topology = client.device_topology.current();
    let registry = client.device_topology.lock_registry().await;
    client.schedule_device_phone_hash_recovery(
        scope,
        phone.into(),
        true,
        client.device_sync_account_and_revision(),
    );

    let queued = Jid::pn(phone);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !client.pending_device_sync.contains_for_test(&queued) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(client.device_topology.current() > topology);
    let members = crate::client::member_index::MemberIndex::from_users([phone]);
    assert!(!client.device_topology.unchanged_for(topology, &members));
    assert_eq!(
        client.device_topology.touched_since(topology, &[members]),
        Some(vec![true])
    );
    drop(registry);
}

#[tokio::test]
async fn historical_replay_retires_the_former_phone_after_confirming_a_durable_owner() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let former = "12025550111";
    let current = "12025550112";
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            former,
            1,
            LearningSource::Other,
        ))
        .await;
    cache.evict_reverse_for_tests(lid).await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.into(),
            phone_number: current.into(),
            created_at: 1,
            updated_at: 3,
            learning_source: "other".into(),
        })
        .await
        .unwrap();
    assert_eq!(cache.get_current_lid(former).await.as_deref(), Some(lid));
    assert!(
        matches!(client.record_lid_pn_in_memory(lid, current, LearningSource::MigrationSyncOld).await, RecordOutcome::Written { work: MigrationWork::MigrationOnly, entry } if entry.created_at == 3)
    );
    assert!(cache.get_current_lid(former).await.is_none());
    assert_eq!(
        cache.retired_phone_owner(former).await.as_deref(),
        Some(lid)
    );
    assert_eq!(cache.get_current_lid(current).await.as_deref(), Some(lid));
}

#[tokio::test]
async fn offline_hash_refresh_cannot_cross_an_account_change() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let shutdown = client.connection_shutdown_signal();
    let scope = crate::client::NotificationScope::new(
        client.connection_generation.load(Ordering::Acquire),
        &shutdown,
    );
    let binding = client.device_sync_account_and_revision();
    client
        .persistence_manager
        .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
            Jid::pn("12025550112"),
        )))
        .await;
    assert_ne!(client.device_sync_account_and_revision(), binding);
    let topology = client.device_topology.current();
    let contact = Jid::pn("12025550111");
    client
        .queue_hashed_device_update(contact.clone(), None, scope, binding, true)
        .await;
    assert!(!client.pending_device_sync.contains_for_test(&contact));
    assert_eq!(client.device_topology.current(), topology);
}

#[tokio::test]
async fn resume_does_not_revive_a_retired_forward_row_after_reverse_eviction() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let old_phone = "12025550111";
    let new_phone = "12025550112";
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.into(),
            phone_number: old_phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: LearningSource::PeerLidMessage.as_str().into(),
        })
        .await
        .unwrap();
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            old_phone,
            2,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_reverse_for_tests(lid).await;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            new_phone,
            3,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_reverse_for_tests(lid).await;
    assert!(cache.get_current_lid(old_phone).await.is_none());
    assert_eq!(
        cache.retired_phone_owner(old_phone).await.as_deref(),
        Some(lid)
    );
    assert!(
        client
            .confirmed_phone_entry(lid, old_phone)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        client
            .confirmed_phone_entry(lid, new_phone)
            .await
            .unwrap()
            .is_some()
    );

    let guard = cache.lock_mutation().await;
    assert!(matches!(
        client
            .record_lid_pn_in_memory_guarded(
                lid,
                old_phone,
                LearningSource::Usync,
                LearnKind::ResumeCurrent,
                &guard,
            )
            .await,
        RecordOutcome::Skipped
    ));
    assert!(cache.get_phone_number(lid).await.is_none());
    drop(guard);

    cache.evict_forward_for_tests(new_phone).await;
    cache.evict_contact_hash_for_tests(new_phone).await;
    cache.evict_contact_hash_for_tests(lid).await;
    let guard = cache.lock_mutation().await;
    let resume = client
        .record_lid_pn_in_memory_guarded(
            lid,
            old_phone,
            LearningSource::Usync,
            LearnKind::ResumeCurrent,
            &guard,
        )
        .await;
    assert!(matches!(resume, RecordOutcome::Skipped));
}

#[tokio::test]
async fn a_new_owner_does_not_discover_devices_from_a_retired_phone_pair() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    assert_retired_phone_does_not_migrate_devices(&client).await;
    assert_eq!(client.lid_pn_cache.memory_stats().await.pn.entries, 2);
}

#[tokio::test]
async fn a_new_owner_does_not_discover_devices_from_custom_cache_history() {
    use crate::cache_config::{CacheConfig, CacheStores};
    let config = CacheConfig::default().with_cache_stores(
        CacheStores::default()
            .with_lid_pn_cache(Arc::new(crate::test_utils::FailingCacheStore::default())),
    );
    let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        Arc::new(InMemoryBackend::new()),
        Arc::new(crate::TokioRuntime),
        config,
    )
    .await;
    assert_retired_phone_does_not_migrate_devices(&client).await;
}

async fn assert_retired_phone_does_not_migrate_devices(client: &Arc<Client>) {
    wait_for_lid_pn_startup(client).await;
    let prior = "111111111111111";
    let next = "111111111111112";
    let phone = "12025550111";
    let cache = &client.lid_pn_cache;
    for (number, at) in [(phone, 1), ("12025550112", 2)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                prior,
                number,
                at,
                LearningSource::Usync,
            ))
            .await;
    }
    assert!(
        client
            .confirmed_phone_entry(prior, phone)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        cache.retired_phone_owner(phone).await.as_deref(),
        Some(prior)
    );

    let guard = cache.lock_mutation().await;
    let recorded = client
        .record_lid_pn_in_memory_guarded(
            next,
            phone,
            LearningSource::Usync,
            LearnKind::Fresh,
            &guard,
        )
        .await;
    assert!(matches!(
        recorded,
        RecordOutcome::Written {
            work: MigrationWork::None,
            ..
        }
    ));
    assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(next));
}

#[tokio::test]
async fn resume_persists_a_newer_confirmation_of_the_durable_pair() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let phone = "12025550111";
    let lid = "111111111111111";
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: LearningSource::PeerLidMessage.as_str().into(),
        })
        .await
        .unwrap();
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            phone,
            2,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_reverse_for_tests(lid).await;
    cache.evict_contact_hash_for_tests(lid).await;
    cache.evict_contact_hash_for_tests(phone).await;
    let guard = cache.lock_mutation().await;
    let retry = client
        .record_lid_pn_in_memory_guarded(
            lid,
            phone,
            LearningSource::Usync,
            LearnKind::ResumeCurrent,
            &guard,
        )
        .await;
    let RecordOutcome::Written {
        entry,
        work: MigrationWork::Full,
    } = retry
    else {
        panic!("resume did not retry the live write");
    };
    let (rows, delta) = client
        .persist_lid_pn_batch_guarded(
            vec![entry],
            &[MigrationWork::Full],
            MappingCardinality::Single,
            &guard,
        )
        .await
        .unwrap();
    assert_eq!(rows[0].learning_source, LearningSource::Usync.as_str());
    assert!(delta.is_empty());
    assert_eq!(
        backend
            .get_lid_mapping(lid)
            .await
            .unwrap()
            .unwrap()
            .learning_source,
        LearningSource::Usync.as_str()
    );
}

#[tokio::test]
async fn fresh_learning_confirms_a_persisted_historical_phone_owner() {
    for offline in [false, true] {
        let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
        wait_for_lid_pn_startup(&client).await;
        let phone = "12025550111";
        let lid = "111111111111111";
        let backend = client.persistence_manager.backend();
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: -1,
                updated_at: -1,
                learning_source: LearningSource::MigrationSyncOld.as_str().into(),
            })
            .await
            .unwrap();
        client.warm_up_lid_pn_cache().await.unwrap();
        assert!(client.lid_pn_cache.can_skip_relearn(phone, lid).await);

        if offline {
            client
                .learn_lid_pn_mapping_fast(lid, phone, LearningSource::Usync, true)
                .await;
            assert!(
                client
                    .confirmed_phone_entry(lid, phone)
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        let row = backend.get_pn_mapping(phone).await.unwrap().unwrap();
        assert_eq!(row.learning_source, LearningSource::Usync.as_str());
        assert!(row.updated_at > -1);
    }
}

#[tokio::test]
async fn a_confirmation_cache_read_error_remains_a_retryable_error() {
    let store = Arc::new(crate::test_utils::FailingCacheStore::default());
    let config = crate::cache_config::CacheConfig::default().with_cache_stores(
        crate::cache_config::CacheStores::default().with_lid_pn_cache(store.clone()),
    );
    let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        Arc::new(InMemoryBackend::new()),
        Arc::new(crate::runtime_impl::TokioRuntime),
        config,
    )
    .await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let phone = "12025550111";
    store.fail_get.store(true, Ordering::Relaxed);
    assert!(client.confirmed_phone_entry(lid, phone).await.is_err());
    store.fail_get.store(false, Ordering::Relaxed);
    assert!(
        client
            .confirmed_phone_entry(lid, phone)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_ordinary_offline_notification_triggers_a_flush_after_the_drain() {
    let (client, socket) = crate::test_utils::create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let generation = client.connection_generation.load(Ordering::Acquire);
    client.flush_after_offline_delivery(generation).await;
    socket.fail_next_sends(1);
    client
        .schedule_unknown_device_sync(Jid::lid("111111111111111"), true)
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while socket.failed_sends() == 0 || client.pending_device_sync.queued_binding().is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    client.notify_connection_shutdown();
}

#[tokio::test]
async fn same_second_observations_agree_with_the_store_before_and_after_warm_up() {
    use crate::test_utils::{TestEventCollector, create_test_client, log_capture};
    use wacore::time::{TimeProvider, set_time_provider};
    use wacore::types::lid_pn::{LidPnMappingChangeKind, LidPnPhoneOwnership};

    if log_capture::delegated_to_child(
        "client::lid_pn::record_tests::confirmation::same_second_observations_agree_with_the_store_before_and_after_warm_up",
    ) {
        return;
    }
    struct FixedTime;
    impl TimeProvider for FixedTime {
        fn now_millis(&self) -> i64 {
            1_700_000_000_000
        }
    }
    set_time_provider(FixedTime).unwrap();
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let collector = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(collector.clone());
    let backend = client.persistence_manager.backend();
    let lower = "100000000001001";
    let higher = "100000000001002";
    for (phone, order) in [
        ("12025550101", [higher, lower]),
        ("12025550102", ["100000000001003", "100000000001004"]),
    ] {
        let winner = order[0].max(order[1]);
        for lid in order {
            client
                .add_lid_pn_mapping(lid, phone, LearningSource::Other)
                .await
                .unwrap();
        }
        let durable = backend.get_pn_mapping(phone).await.unwrap().unwrap();
        assert_eq!(durable.lid, winner);
        let cache = &client.lid_pn_cache;
        assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(winner));
        assert!(cache.is_persisted(phone, winner).await);
        cache.clear().await;
        client.warm_up_lid_pn_cache().await.unwrap();
        assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(winner));
    }
    assert!(collector.events().iter().any(|event| {
        let Event::LidPnMappingsChanged(delta) = event.as_ref() else {
            return false;
        };
        delta.changes.iter().any(|change| {
            change.lid.user.as_str() == lower
                && matches!(&change.kind,
                LidPnMappingChangeKind::Learned {
                    ownership: LidPnPhoneOwnership::Historical { current_owner_lid }, ..
                } if current_owner_lid.user.as_str() == higher)
        })
    }));
}
