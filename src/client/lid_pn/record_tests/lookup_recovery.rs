use super::*;

#[tokio::test]
async fn a_new_phone_for_the_same_lid_retires_a_higher_ranked_old_phone() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let fail_write = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.fail_before_method = Some(("put_lid_mappings_reporting", fail_write.clone()));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let old_phone = "12025550111";
    let new_phone = "12025550112";
    let rank = client.runtime.wall_time_secs() + 60;
    let stored = LidPnMappingEntry {
        lid: lid.into(),
        phone_number: old_phone.into(),
        created_at: rank,
        updated_at: rank,
        learning_source: LearningSource::Usync.as_str().into(),
    };
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&stored)
        .await
        .unwrap();
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            old_phone,
            rank,
            LearningSource::Usync,
        ))
        .await;
    fail_write.store(true, Ordering::Relaxed);
    assert!(matches!(
        client
            .add_lid_pn_mapping(lid, new_phone, LearningSource::Usync)
            .await,
        Err(MappingLearningError::StoreSingle(_))
    ));
    assert!(
        client
            .lid_pn_cache
            .phone_alias_retired(&stored)
            .await
            .unwrap()
    );
    assert!(
        client
            .lid_pn_cache
            .get_entry_by_lid(lid)
            .await
            .unwrap()
            .created_at
            > rank
    );
}

#[tokio::test]
async fn a_failed_durable_adoption_cannot_be_satisfied_by_a_later_verdict() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.fail_before_method = Some(("get_pn_mapping", failing.clone()));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let old = "111111111111111";
    let durable = "111111111111112";
    let phone = "12025550111";
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            old,
            phone,
            1,
            LearningSource::Other,
        ))
        .await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: durable.into(),
            phone_number: phone.into(),
            created_at: 2,
            updated_at: 2,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();

    failing.store(true, Ordering::Relaxed);
    {
        let guard = client.lid_pn_cache.lock_mutation().await;
        assert!(matches!(
            client.record_durable_adoption(durable, phone, &guard).await,
            RecordOutcome::Failed(MappingLearningError::StoreRead(_))
        ));
    }
    failing.store(false, Ordering::Relaxed);
    assert_eq!(
        client.pair_verdict(phone, durable).await,
        PairVerdict::Current
    );
    assert_eq!(
        client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
        Some(old)
    );
}

#[tokio::test]
async fn historical_retry_resumes_a_durable_registry_move_with_cache_disabled() {
    use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    probe.fail_before_method = Some(("delete_devices", failing.clone()));
    let config = crate::cache_config::CacheConfig::default()
        .with_lid_pn_cache(crate::cache_config::CacheEntryConfig::new(None, 0));
    let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        Arc::new(probe),
        Arc::new(crate::runtime_impl::TokioRuntime),
        config,
    )
    .await;
    wait_for_lid_pn_startup(&client).await;
    let phone = "12025550111";
    let lid = "111111111111111";
    let source = LearningSource::MigrationSyncOld;
    let backend = client.persistence_manager.backend();
    backend
        .update_device_list_with_account_type(
            DeviceListRecord {
                user: phone.into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: 10,
                phash: None,
                raw_id: Some(1),
            },
            DeviceAccountTypeUpdate::Store(waproto::whatsapp::ADVEncryptionType::HOSTED),
        )
        .await
        .unwrap();

    client.add_lid_pn_mapping(lid, phone, source).await.unwrap();
    assert!(backend.get_lid_mapping(lid).await.unwrap().is_some());
    assert!(backend.get_devices(phone).await.unwrap().is_some());
    failing.store(false, Ordering::Relaxed);
    client.add_lid_pn_mapping(lid, phone, source).await.unwrap();
    assert!(backend.get_devices(phone).await.unwrap().is_none());
    assert!(backend.get_devices(lid).await.unwrap().is_some());
}

#[tokio::test]
async fn tied_warm_up_recovers_the_device_hash_after_a_phone_read_failure() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.fail_before_method = Some(("get_pn_mapping", failing.clone()));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let phone = "12025550111";
    let owner = "111111111111112";
    for lid in ["111111111111111", owner] {
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
    }
    let hash = wacore::crypto::contact_notification_hash(phone);
    failing.store(true, Ordering::Relaxed);
    client.warm_up_lid_pn_cache().await.unwrap();
    assert!(client.resolve_device_contact_hash(hash).await.is_none());
    failing.store(false, Ordering::Relaxed);
    assert_eq!(
        client.resolve_device_contact_hash(hash).await.as_deref(),
        Some(owner)
    );
    assert_eq!(
        client
            .lid_pn_cache
            .lid_for_contact_hash(hash)
            .await
            .as_deref(),
        Some(owner)
    );
}

#[tokio::test]
async fn cold_lid_lookup_retries_phone_hydration_after_a_transient_error() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.fail_before_method = Some(("get_pn_mapping", failing.clone()));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let phone = "12025550111";
    let lid = "111111111111111";
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    failing.store(true, Ordering::Relaxed);
    assert!(
        client
            .get_lid_pn_entry_by_user(lid, true)
            .await
            .unwrap()
            .is_some()
    );
    assert!(client.lid_pn_cache.get_current_lid(phone).await.is_none());
    let lid_hash = wacore::crypto::contact_notification_hash(lid);
    assert_eq!(
        client
            .lid_pn_cache
            .lid_for_contact_hash(lid_hash)
            .await
            .as_deref(),
        Some(lid)
    );
    failing.store(false, Ordering::Relaxed);
    assert!(
        client
            .get_lid_pn_entry_by_user(lid, true)
            .await
            .unwrap()
            .is_some()
    );
    let hash = wacore::crypto::contact_notification_hash(phone);
    assert_eq!(
        client
            .lid_pn_cache
            .lid_for_contact_hash(hash)
            .await
            .as_deref(),
        Some(lid)
    );
}

#[tokio::test]
async fn retry_hint_does_not_replace_a_device_route_or_disappear_after_a_picture_lookup() {
    let config = crate::cache_config::CacheConfig::default()
        .with_lid_pn_cache(crate::cache_config::CacheEntryConfig::new(None, 1));
    let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        Arc::new(InMemoryBackend::new()),
        Arc::new(crate::runtime_impl::TokioRuntime),
        config,
    )
    .await;
    wait_for_lid_pn_startup(&client).await;
    let cache = &client.lid_pn_cache;
    let phone = "12025550111";
    let hash = wacore::crypto::contact_notification_hash(phone);
    let resolved_phone = "12025550112";
    let resolved_lid = "111111111111112";
    cache
        .add(&LidPnEntry::with_timestamp(
            resolved_lid,
            resolved_phone,
            1,
            LearningSource::Usync,
        ))
        .await;
    let resolved_hash = wacore::crypto::contact_notification_hash(resolved_phone);
    assert_eq!(
        cache.lid_for_contact_hash(resolved_hash).await.as_deref(),
        Some(resolved_lid)
    );
    {
        let guard = cache.lock_mutation().await;
        cache.remember_unresolved_phone(phone.into(), &guard).await;
    }
    assert_eq!(
        cache.lid_for_contact_hash(resolved_hash).await.as_deref(),
        Some(resolved_lid)
    );
    cache
        .mark_picture_hash_checked(
            hash,
            "111111111111111",
            cache.mutation_generation(),
            cache.durable_mapping_generation(),
        )
        .await;
    assert_eq!(
        cache.unresolved_phone_for_hash(hash).await.as_deref(),
        Some(phone)
    );
}

#[tokio::test]
async fn device_recovery_prefers_the_retained_live_owner_over_the_old_durable_row() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let phone = "12025550111";
    let current = "111111111111112";
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: "111111111111111".into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            current,
            phone,
            2,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_forward_for_tests(phone).await;
    let shutdown = client.connection_shutdown_signal();
    let scope = crate::client::NotificationScope::new(
        client.connection_generation.load(Ordering::Acquire),
        &shutdown,
    );
    let binding = client.device_sync_account_and_revision();
    assert_eq!(
        client
            .recover_device_phone_hash(phone, scope, &binding)
            .await
            .unwrap()
            .as_deref(),
        Some(current)
    );
    assert!(cache.get_current_lid(phone).await.is_none());
}

#[tokio::test]
async fn retired_connection_cancels_a_parked_device_owner_read() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let (entered, observed) = async_channel::bounded(1);
    let (_release, gate) = async_channel::bounded(1);
    probe.gate_method = "get_pn_mapping";
    probe.entered = Some(entered);
    probe.gate = Some(gate);
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let shutdown = client.connection_shutdown_signal();
    let generation = client.connection_generation.load(Ordering::Acquire);
    let worker = tokio::spawn({
        let client = client.clone();
        async move {
            let scope = crate::client::NotificationScope::new(generation, &shutdown);
            let binding = client.device_sync_account_and_revision();
            client
                .recover_device_phone_hash("12025550111", scope, &binding)
                .await
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), observed.recv())
        .await
        .unwrap()
        .unwrap();
    client.notify_connection_shutdown();
    let recovered = tokio::time::timeout(std::time::Duration::from_secs(2), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(recovered.is_err());
}

#[tokio::test]
async fn device_recovery_retries_when_another_mapping_changes_during_the_read() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let (entered, observed) = async_channel::bounded(1);
    let (release, gate) = async_channel::bounded(1);
    probe.gate_method = "get_pn_mapping";
    probe.entered = Some(entered);
    probe.gate = Some(gate);
    probe.gate_once = true;
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let phone = "12025550111";
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();
    let worker = {
        let client = client.clone();
        tokio::spawn(async move {
            let shutdown = client.connection_shutdown_signal();
            let scope = crate::client::NotificationScope::new(
                client.connection_generation.load(Ordering::Acquire),
                &shutdown,
            );
            client
                .recover_device_phone_hash(phone, scope, &client.device_sync_account_and_revision())
                .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), observed.recv())
        .await
        .unwrap()
        .unwrap();
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            "111111111111112",
            "12025550112",
            2,
            LearningSource::Usync,
        ))
        .await;
    release.send(()).await.unwrap();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(2), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .as_deref(),
        Some(lid)
    );
}

#[tokio::test]
async fn a_recovery_finishing_after_the_offline_drain_requeues_a_failed_flush() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let (entered, observed) = async_channel::bounded(1);
    let (release, gate) = async_channel::bounded(1);
    probe.gate_method = "get_pn_mapping";
    probe.entered = Some(entered);
    probe.gate = Some(gate);
    probe.gate_once = true;
    let (client, socket) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    wait_for_lid_pn_startup(&client).await;
    let phone = "12025550111";
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: "111111111111111".into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();
    client
        .offline_sync_metrics
        .active
        .store(true, Ordering::Release);
    client
        .offline_sync_finish_started
        .store(0, Ordering::Release);
    client
        .offline_sync_completed
        .store(false, Ordering::Release);
    let shutdown = client.connection_shutdown_signal();
    let generation = client.connection_generation.load(Ordering::Acquire);
    let scope = crate::client::NotificationScope::new(generation, &shutdown);
    let binding = client.device_sync_account_and_revision();
    client.schedule_device_phone_hash_recovery(scope, phone.into(), true, binding);
    tokio::time::timeout(std::time::Duration::from_secs(2), observed.recv())
        .await
        .unwrap()
        .unwrap();
    let terminal = client.offline_terminal_lock.lock().await;
    client
        .complete_offline_sync_for_generation(0, scope.generation())
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        while !client
            .pending_device_sync
            .offline_flush_started(scope.generation())
        {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert!(!client.offline_sync_completed.load(Ordering::Acquire));
    drop(terminal);
    socket.fail_next_sends(1);
    release.send(()).await.unwrap();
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
async fn recovered_contact_uses_the_replacement_connections_completed_drain() {
    let (client, _) = crate::test_utils::create_iq_test_client().await;
    let binding = client.device_sync_account_and_revision();
    let retired_generation = client.connection_generation.load(Ordering::Acquire);
    client.cleanup_connection_state().await;
    let socket = Arc::new(crate::transport::mock::CapturingMockTransport::new());
    crate::test_utils::install_iq_test_socket(&client, socket.clone());
    client.reset_connection_shutdown();
    crate::test_utils::authenticate_iq_test_client(&client);
    let current_generation = client.connection_generation.load(Ordering::Acquire);
    assert_ne!(current_generation, retired_generation);
    client
        .flush_after_offline_delivery(current_generation)
        .await;

    let user = Jid::lid("111111111111111");
    client
        .schedule_unknown_device_sync_bound(user.clone(), true, binding.0.clone(), binding.1)
        .await;
    socket.fail_next_sends(1);
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.flush_recovered_offline_contact(&user, &binding),
    )
    .await
    .unwrap();
    assert_eq!(socket.failed_sends(), 1);
    assert!(client.pending_device_sync.queued_binding().is_some());
    client.notify_connection_shutdown();
}

#[tokio::test]
async fn failed_device_owner_read_keeps_the_phone_hint_until_recovery() {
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
    let phone = "12025550111";
    let lid = "111111111111111";
    let hash = wacore::crypto::contact_notification_hash(phone);
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();
    let cache = &client.lid_pn_cache;
    {
        let guard = cache.lock_mutation().await;
        cache.remember_unresolved_phone(phone.into(), &guard).await;
    }
    store.fail_get.store(true, Ordering::Relaxed);
    assert!(client.resolve_device_contact_hash(hash).await.is_none());
    assert!(cache.lid_for_contact_hash(hash).await.is_none());
    assert_eq!(
        cache.unresolved_phone_for_hash(hash).await.as_deref(),
        Some(phone)
    );
    store.fail_get.store(false, Ordering::Relaxed);
    assert_eq!(
        client.resolve_device_contact_hash(hash).await.as_deref(),
        Some(lid)
    );
    assert_eq!(store.set_calls.load(Ordering::Relaxed), 0);
    assert!(cache.unresolved_phone_for_hash(hash).await.is_none());
    assert_eq!(cache.lid_for_contact_hash(hash).await.as_deref(), Some(lid));
}

#[tokio::test]
async fn best_effort_batch_keeps_other_pairs_when_a_replay_cannot_read_its_owner() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.fail_before_method = Some(("get_pn_mapping", failing.clone()));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111112";
    let phone = "12025550112";
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            phone,
            1,
            LearningSource::Other,
        ))
        .await;
    cache.evict_forward_for_tests(phone).await;
    failing.store(true, Ordering::Relaxed);
    let (recorded, _visible) = futures::channel::oneshot::channel();
    let batch = client
        .spawn_owned_lid_pn_learning(
            [
                ("111111111111111", "12025550111"),
                (lid, phone),
                ("111111111111113", "12025550113"),
            ]
            .into_iter()
            .map(|(lid, phone)| (lid.into(), phone.into()))
            .collect(),
            LearningSource::Other,
            MappingLearningMode::fast(MappingCardinality::Batch),
            Some(recorded),
            None,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batch.count, 2);
    assert!(cache.get_current_lid(phone).await.is_none());
    let backend = client.persistence_manager.backend();
    assert!(
        backend
            .get_lid_mapping("111111111111111")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        backend
            .get_lid_mapping("111111111111113")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn replay_retries_a_proven_correction_after_forward_eviction() {
    for source in [LearningSource::Other, LearningSource::MigrationSyncOld] {
        retry_correction_with_evicted_forward(source).await;
    }
}

async fn retry_correction_with_evicted_forward(source: LearningSource) {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let incumbent = "111111111111111";
    let lid = "111111111111112";
    let phone = "12025550111";
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mapping(&LidPnMappingEntry {
            lid: incumbent.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            phone,
            2,
            LearningSource::Usync,
        ))
        .await;
    client.lid_pn_cache.evict_forward_for_tests(phone).await;
    client.add_lid_pn_mapping(lid, phone, source).await.unwrap();
    let owner = backend.get_pn_mapping(phone).await.unwrap().unwrap();
    assert_eq!(owner.lid, lid);
    assert_eq!(owner.learning_source, LearningSource::Usync.as_str());
}

#[tokio::test]
async fn historical_retry_keeps_live_provenance_after_a_peer_rewarms_both_directions() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let incumbent = "111111111111111";
    let lid = "111111111111112";
    let phone = "12025550111";
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mapping(&LidPnMappingEntry {
            lid: incumbent.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            phone,
            2,
            LearningSource::RecipientLatestLid,
        ))
        .await;
    cache.evict_reverse_for_tests(lid).await;
    cache.evict_forward_for_tests(phone).await;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            phone,
            3,
            LearningSource::PeerLidMessage,
        ))
        .await;

    client
        .add_lid_pn_mapping(lid, phone, LearningSource::MigrationSyncOld)
        .await
        .unwrap();
    cache.clear().await;
    let owner = backend.get_pn_mapping(phone).await.unwrap().unwrap();
    assert_eq!(owner.lid, lid);
    assert_eq!(owner.created_at, 2);
    assert_eq!(
        owner.learning_source,
        LearningSource::RecipientLatestLid.as_str()
    );
}

#[tokio::test]
async fn historical_retry_only_overrides_an_older_durable_reverse_mapping() {
    for observed_at in [1, 2, 3] {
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
                created_at: 2,
                updated_at: 2,
                learning_source: LearningSource::Usync.as_str().into(),
            })
            .await
            .unwrap();
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                new_phone,
                observed_at,
                LearningSource::Usync,
            ))
            .await;

        client
            .add_lid_pn_mapping(lid, new_phone, LearningSource::MigrationSyncOld)
            .await
            .unwrap();
        client.lid_pn_cache.clear().await;
        let saved = backend.get_lid_mapping(lid).await.unwrap().unwrap();
        assert_eq!(
            saved.phone_number,
            if observed_at > 2 {
                new_phone
            } else {
                old_phone
            }
        );
        assert_eq!(saved.learning_source, LearningSource::Usync.as_str());
    }
}
