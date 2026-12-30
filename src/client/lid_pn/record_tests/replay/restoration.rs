use super::*;

async fn reopened_historical_contact() -> (Arc<HostMappings>, Arc<Client>) {
    reopen_with_policy(CacheEntryConfig::new(None, 16)).await
}

async fn reopen_with_policy(policy: CacheEntryConfig) -> (Arc<HostMappings>, Arc<Client>) {
    let host = Arc::new(HostMappings::default());
    let previous = host.open().await;
    previous
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            3,
            LearningSource::Usync,
        ))
        .await;
    previous.lid_pn_cache.evict_forward_for_tests(PHONE).await;
    drop(previous);
    let client = configured(
        CacheConfig::default()
            .with_lid_pn_cache(policy)
            .with_cache_stores(CacheStores::default().with_lid_pn_cache(host.clone())),
    )
    .await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, -1))
        .await
        .unwrap();
    (host, client)
}

async fn assert_device_routes(client: &Client) {
    let cache = &client.lid_pn_cache;
    for id in [PHONE, FIRST] {
        assert_eq!(
            cache
                .lid_for_contact_hash(contact_notification_hash(id))
                .await
                .as_deref(),
            Some(FIRST)
        );
    }
    assert_eq!(
        cache.recovered_device_phone(FIRST).await.as_deref(),
        Some(PHONE)
    );
    assert!(
        cache
            .unresolved_phone_for_hash(contact_notification_hash(PHONE))
            .await
            .is_none()
    );
    assert_eq!(cache.get_entry_by_lid(FIRST).await.unwrap().created_at, 3);
    assert!(cache.get_entry_by_phone(PHONE).await.is_none());
    assert!(!cache.has_pending_discovery_migration(PHONE, FIRST).await);
}

#[tokio::test]
async fn permanent_device_routes_release_their_phone_hints() {
    for live in [false, true] {
        let client = if live {
            reopen_with_policy(CacheConfig::default().lid_pn_cache)
                .await
                .1
        } else {
            let client = configured(CacheConfig::default()).await;
            client
                .persistence_manager
                .backend()
                .put_lid_mapping(&row(FIRST, PHONE, 1))
                .await
                .unwrap();
            client
        };
        let cache = &client.lid_pn_cache;
        {
            let guard = cache.lock_mutation().await;
            cache.remember_unresolved_phone(PHONE.into(), &guard).await;
        }
        assert_eq!(cache.memory_stats().await.contact_hash.entries, 1);
        for _ in 0..2 {
            assert_eq!(
                client
                    .resolve_device_contact_hash(contact_notification_hash(PHONE))
                    .await
                    .as_deref(),
                Some(FIRST)
            );
            assert_eq!(cache.memory_stats().await.contact_hash.entries, 2);
        }
    }
}

#[tokio::test]
async fn shared_device_recovery_accepts_an_unchanged_forward_confirmation() {
    for reverse in [true, false] {
        let host = Arc::new(HostMappings::default());
        let client = host.open().await;
        let cache = &client.lid_pn_cache;
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&row(FIRST, PHONE, -1))
            .await
            .unwrap();
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                PHONE,
                3,
                LearningSource::Usync,
            ))
            .await;
        if !reverse {
            cache.evict_reverse_for_tests(FIRST).await;
        }
        host.fail_marker_reads.store(reverse, Ordering::Release);
        cache.evict_contact_hash_for_tests(PHONE).await;
        {
            let guard = cache.lock_mutation().await;
            cache.remember_unresolved_phone(PHONE.into(), &guard).await;
        }
        let hash = contact_notification_hash(PHONE);
        assert_eq!(
            client.resolve_device_contact_hash(hash).await.as_deref(),
            Some(FIRST)
        );
        assert_eq!(
            cache.recovered_device_phone(FIRST).await.as_deref(),
            Some(PHONE)
        );
        assert_eq!(cache.memory_stats().await.contact_hash.entries, 2);
    }
}

#[tokio::test]
async fn reciprocal_live_phone_ignores_unavailable_retirement_history() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, 1))
        .await
        .unwrap();
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_marker_reads.store(true, Ordering::Release);
    for _ in 0..2 {
        assert!(
            matches!(client.read_durable_phone_hash_owner(PHONE).await.unwrap(), DurablePhoneMatch::Stored(row) if row.lid == FIRST)
        );
        assert_eq!(
            client
                .confirmed_phone_entry(FIRST, PHONE)
                .await
                .unwrap()
                .unwrap()
                .created_at,
            1
        );
        assert!(
            client
                .confirmed_phone_entry(NEXT, PHONE)
                .await
                .unwrap()
                .is_none()
        );
    }
    client.lid_pn_cache.evict_reverse_for_tests(FIRST).await;
    assert!(client.confirmed_phone_entry(FIRST, PHONE).await.is_err());
}

#[tokio::test]
async fn historical_startup_indexes_the_surviving_confirmation() {
    let (_host, client) = reopened_historical_contact().await;
    for _ in 0..2 {
        client.warm_up_lid_pn_cache().await.unwrap();
        assert_device_routes(&client).await;
    }
}

#[tokio::test]
async fn recovered_device_hash_hits_need_no_allocations_or_host_reads() {
    use futures::FutureExt;
    let (host, client) = reopened_historical_contact().await;
    let cache = &client.lid_pn_cache;
    let hashes = [
        contact_notification_hash(PHONE),
        contact_notification_hash(FIRST),
    ];
    {
        let guard = cache.lock_mutation().await;
        cache.remember_unresolved_phone(PHONE.into(), &guard).await;
    }
    let mut baseline = None;
    for _ in 0..3 {
        assert_eq!(
            client
                .resolve_device_contact_hash(hashes[0])
                .await
                .as_deref(),
            Some(FIRST)
        );
        let stats = cache.memory_stats().await.contact_hash;
        assert_eq!(stats.entries, 3);
        assert_eq!(*baseline.get_or_insert(stats.bytes), stats.bytes);
        let reads = host.reads.load(Ordering::Relaxed);
        let (sample, hits) = crate::test_alloc::heap_sample(|| {
            let mut hits = 0;
            for hash in hashes.into_iter().cycle().take(1024) {
                if client
                    .resolve_device_contact_hash(hash)
                    .now_or_never()
                    .flatten()
                    .as_deref()
                    == Some(FIRST)
                {
                    hits += 1;
                }
            }
            hits
        });
        assert_eq!(hits, 1024);
        assert_eq!(sample.allocations, 0);
        assert_eq!(host.reads.load(Ordering::Relaxed), reads);
        cache.evict_contact_hash_for_tests(PHONE).await;
        cache.evict_contact_hash_for_tests(FIRST).await;
    }
    cache.clear().await;
    assert_eq!(cache.memory_stats().await.contact_hash.entries, 0);
}

#[tokio::test]
async fn historical_device_recovery_survives_route_eviction() {
    let (_host, client) = reopened_historical_contact().await;
    let cache = &client.lid_pn_cache;
    {
        let guard = cache.lock_mutation().await;
        cache.remember_unresolved_phone(PHONE.into(), &guard).await;
    }
    for _ in 0..2 {
        assert_eq!(
            client
                .resolve_device_contact_hash(contact_notification_hash(PHONE))
                .await
                .as_deref(),
            Some(FIRST)
        );
        assert_device_routes(&client).await;
        cache.evict_contact_hash_for_tests(PHONE).await;
        cache.evict_contact_hash_for_tests(FIRST).await;
    }
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(NEXT, PHONE, 5))
        .await
        .unwrap();
    assert_eq!(
        client
            .resolve_device_contact_hash(contact_notification_hash(PHONE))
            .await
            .as_deref(),
        Some(NEXT)
    );
    cache.clear().await;
    assert!(
        client
            .resolve_device_contact_hash(contact_notification_hash(PHONE))
            .await
            .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn historical_startup_error_preserves_recovered_phone_metadata() {
    let (host, client) = reopened_historical_contact().await;
    client.warm_up_lid_pn_cache().await.unwrap();
    assert_device_routes(&client).await;
    host.fail_marker_reads.store(true, Ordering::Release);
    for _ in 0..2 {
        client.warm_up_lid_pn_cache().await.unwrap();
        assert_device_routes(&client).await;
    }
}

#[tokio::test]
async fn marker_read_cannot_authorize_an_obsolete_contact_candidate() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let writer = host.open().await;
    let candidate = client
        .lid_pn_cache
        .contact_candidate(FIRST, PHONE)
        .await
        .unwrap()
        .unwrap();
    host.slow_retirements.store(true, Ordering::Release);
    let mut decision = std::pin::pin!(candidate.resolve(-1));
    assert!(futures::poll!(decision.as_mut()).is_pending());
    writer
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    assert!(matches!(
        decision.await.unwrap(),
        crate::lid_pn_cache::ContactMapping::Conflict
    ));
}

#[tokio::test]
async fn retained_live_witness_cannot_publish_a_retired_phone_hash() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let writer = host.open().await;
    let cache = &client.lid_pn_cache;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, -1))
        .await
        .unwrap();
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_contact_hash_for_tests(PHONE).await;
    {
        let guard = cache.lock_mutation().await;
        cache.remember_unresolved_phone(PHONE.into(), &guard).await;
    }
    host.fail_read(Some(PHONE));
    writer
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(None);
    cache.evict_reverse_for_tests(FIRST).await;
    let hash = contact_notification_hash(PHONE);
    for _ in 0..2 {
        assert!(client.resolve_device_contact_hash(hash).await.is_none());
        assert!(cache.lid_for_contact_hash(hash).await.is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn historical_startup_retries_marker_failures_after_recovery() {
    for timeout in [false, true] {
        retry_startup_after_marker_failure(timeout).await;
    }
}

async fn retry_startup_after_marker_failure(timeout: bool) {
    let (host, client) = reopened_historical_contact().await;
    let cache = &client.lid_pn_cache;
    let fault = if timeout {
        &host.stall_marker_reads
    } else {
        &host.fail_marker_reads
    };
    fault.store(true, Ordering::Release);
    client.warm_up_lid_pn_cache().await.unwrap();
    let hash = contact_notification_hash(PHONE);
    assert_eq!(
        cache.unresolved_phone_for_hash(hash).await.as_deref(),
        Some(PHONE)
    );
    assert!(client.resolve_device_contact_hash(hash).await.is_none());
    fault.store(false, Ordering::Release);
    assert_eq!(
        client.resolve_device_contact_hash(hash).await.as_deref(),
        Some(FIRST)
    );
    assert_device_routes(&client).await;
}

#[tokio::test]
async fn historical_lookup_and_resume_keep_the_surviving_confirmation() {
    for (forward, reverse) in [(false, true), (true, false), (true, true)] {
        let client = Arc::new(HostMappings::default()).open().await;
        let backend = client.persistence_manager.backend();
        backend
            .put_lid_mapping(&row(FIRST, PHONE, -1))
            .await
            .unwrap();
        let cache = &client.lid_pn_cache;
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                PHONE,
                3,
                LearningSource::Usync,
            ))
            .await;
        cache.set_migration_pending(PHONE, FIRST, true).await;
        for _ in 0..2 {
            if !forward {
                cache.evict_forward_for_tests(PHONE).await;
            }
            if !reverse {
                cache.evict_reverse_for_tests(FIRST).await;
            }
            let found = client
                .get_lid_pn_entry_by_user(PHONE, false)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (found.created_at, found.learning_source),
                (3, LearningSource::Usync)
            );
            let guard = cache.lock_mutation().await;
            let retry = client
                .record_lid_pn_in_memory_guarded(
                    FIRST,
                    PHONE,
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
                panic!("the live confirmation still needs migration");
            };
            assert_eq!(
                (entry.created_at, entry.learning_source),
                (3, LearningSource::Usync)
            );
        }
        if !forward {
            cache.evict_forward_for_tests(PHONE).await;
        }
        if !reverse {
            cache.evict_reverse_for_tests(FIRST).await;
        }
        client
            .learn_lid_pn_mappings_owned_inner(
                vec![(FIRST.into(), PHONE.into())],
                LearningSource::Usync,
                MappingLearningMode::resume_only(),
                None,
                None,
            )
            .await
            .unwrap();
        let saved = backend.get_lid_mapping(FIRST).await.unwrap().unwrap();
        assert_eq!(saved.created_at, 3);
        assert_eq!(saved.learning_source, LearningSource::Usync.as_str());
        assert!(!cache.has_pending_discovery_migration(PHONE, FIRST).await);
    }
}

#[tokio::test]
async fn evicted_retry_only_requires_reverse_storage_for_a_competitor() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    probe.fail_before_method = Some((
        "get_lid_mapping",
        Arc::new(std::sync::atomic::AtomicBool::new(true)),
    ));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let backend = client.persistence_manager.backend();
    let guard = client.lid_pn_cache.lock_mutation().await;
    for owner in [None, Some(FIRST), Some(NEXT)] {
        if let Some(lid) = owner {
            backend
                .put_lid_mapping(&row(lid, PHONE, if lid == NEXT { 2 } else { 1 }))
                .await
                .unwrap();
        }
        let retry = client
            .record_evicted_forward_retry(FIRST, PHONE, LearningSource::Other, &guard)
            .await;
        if owner == Some(NEXT) {
            assert!(matches!(retry, Err(MappingLearningError::StoreRead(_))));
        } else {
            assert!(matches!(retry, Ok(None)));
        }
    }
}
