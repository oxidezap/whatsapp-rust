use super::*;

#[tokio::test(start_paused = true)]
async fn a_colliding_phone_tracks_shared_moves_during_startup() {
    check_collision_replacement(true).await;
}

#[tokio::test(start_paused = true)]
async fn a_colliding_phone_can_be_reassigned_without_a_local_confirmation() {
    check_collision_replacement(false).await;
}

async fn check_collision_replacement(reconfirm: bool) {
    let host = Arc::new(HostMappings::default());
    let reader = host.open().await;
    let writer = host.open().await;
    let cache = &reader.lid_pn_cache;
    // Reuse the same digits in the PN and LID namespaces to force a shared key.
    let hash = contact_notification_hash(PHONE);
    let snapshot = LidPnEntry::with_timestamp(NEXT, OTHER, 1, LearningSource::Usync);
    writer
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            PHONE,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    writer.lid_pn_cache.evict_reverse_for_tests(PHONE).await;
    for rank in [3, 7] {
        confirm(&reader, PHONE, rank).await;
        *host.delayed_read.lock().unwrap() = Some((FIRST, ReadDelay::Stall));
        cache.warm_up([snapshot.clone()]).await;
        *host.delayed_read.lock().unwrap() = None;
        assert_eq!(
            reader.resolve_device_contact_hash(hash).await.as_deref(),
            Some(FIRST)
        );
        cache.warm_up([snapshot.clone()]).await;
        assert_eq!(
            reader.resolve_device_contact_hash(hash).await.as_deref(),
            Some(FIRST)
        );
        assert_eq!(
            cache.recovered_device_phone(FIRST).await.as_deref(),
            Some(PHONE)
        );
        confirm(&writer, "12025550103", rank + 1).await;
        cache.warm_up([snapshot.clone()]).await;
        assert_eq!(
            reader.resolve_device_contact_hash(hash).await.as_deref(),
            Some(PHONE)
        );
    }
    if reconfirm {
        confirm(&reader, PHONE, 10).await;
    }
    let replacement = "100000000000103";
    assign(&writer, replacement, 11).await;
    writer
        .lid_pn_cache
        .evict_reverse_for_tests(replacement)
        .await;
    cache.warm_up([snapshot]).await;
    assert_eq!(
        reader.resolve_device_contact_hash(hash).await.as_deref(),
        Some(replacement)
    );
    assert_eq!(
        cache.recovered_device_phone(replacement).await.as_deref(),
        Some(PHONE)
    );
}

#[tokio::test]
async fn a_selected_phone_survives_eviction_during_alias_resolution() {
    let host = Arc::new(HostMappings::default());
    let reader = host.open().await;
    let cache = &reader.lid_pn_cache;
    let hash = contact_notification_hash(PHONE);
    {
        let guard = cache.lock_mutation().await;
        cache.index_device_pair(&stale_pair(), &guard).await;
    }
    let before = reader.device_topology.current();
    let shutdown = reader.connection_shutdown_signal();
    let scope = crate::client::NotificationScope::new(
        reader.connection_generation.load(Ordering::Acquire),
        &shutdown,
    );
    *host.delayed_read.lock().unwrap() = Some((FIRST, ReadDelay::Yield));
    let Some(crate::lid_pn_cache::DeviceHashTarget::Lid(lid, phone)) =
        cache.device_hash_target(hash).await
    else {
        panic!("expected the recovered device")
    };
    let mut update = std::pin::pin!(reader.queue_hashed_device_update(
        Jid::lid(&*lid),
        phone,
        scope,
        reader.device_sync_account_and_revision(),
        true,
    ));
    assert!(futures::poll!(update.as_mut()).is_pending());
    cache.evict_contact_hash_for_tests(PHONE).await;
    *host.delayed_read.lock().unwrap() = None;
    update.await;
    let phones = crate::client::member_index::MemberIndex::from_users([PHONE]);
    assert!(!reader.device_topology.unchanged_for(before, &phones));
}

#[tokio::test]
async fn shared_fallback_rechecks_the_replacement_against_its_own_storage() {
    for moved_again in [false, true] {
        let host = Arc::new(HostMappings::default());
        let writer = host.open().await;
        confirm(&writer, PHONE, 3).await;
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let (entered, observed) = async_channel::bounded(1);
        let (release, gate) = async_channel::bounded(1);
        probe.gate_method = "get_lid_mapping";
        probe.gate_once = true;
        probe.entered = Some(entered);
        probe.gate = Some(gate);
        let config = CacheConfig::default()
            .with_cache_stores(CacheStores::default().with_lid_pn_cache(host.clone()));
        let (reader, _) = create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::TokioRuntime),
            config,
        )
        .await;
        wait_for_lid_pn_startup(&reader).await;
        if moved_again {
            reader
                .persistence_manager
                .backend()
                .put_lid_mapping(&row(NEXT, OTHER, 8))
                .await
                .unwrap();
        }
        let cache = &reader.lid_pn_cache;
        {
            let guard = cache.lock_mutation().await;
            cache.remember_unresolved_phone(PHONE.into(), &guard).await;
        }
        let hash = contact_notification_hash(PHONE);
        let recovery = tokio::spawn({
            let reader = reader.clone();
            async move { reader.resolve_device_contact_hash(hash).await }
        });
        tokio::time::timeout(Duration::from_secs(3), observed.recv())
            .await
            .unwrap()
            .unwrap();
        assign(&writer, NEXT, 6).await;
        release.send(()).await.unwrap();
        let expected = (!moved_again).then_some(NEXT);
        assert_eq!(recovery.await.unwrap().as_deref(), expected);
        assert_eq!(cache.lid_for_contact_hash(hash).await.as_deref(), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn a_second_move_replaces_the_warm_route_for_the_intermediate_phone() {
    for stall in [false, true] {
        check_intermediate_phone(stall).await;
    }
}

async fn check_intermediate_phone(stall: bool) {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    let reader = host.open().await;
    let cache = &reader.lid_pn_cache;
    let latest = "12025550103";
    confirm(&reader, OTHER, 5).await;
    let hash = contact_notification_hash(OTHER);
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(FIRST)
    );
    host.slow_retirements.store(true, Ordering::Release);
    let snapshot = LidPnEntry::with_timestamp(FIRST, PHONE, 10, LearningSource::Usync);
    let mut startup = std::pin::pin!(cache.warm_up([snapshot]));
    assert!(futures::poll!(startup.as_mut()).is_pending());
    host.slow_retirements.store(false, Ordering::Release);
    confirm(&writer, latest, 11).await;
    writer
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            NEXT,
            OTHER,
            12,
            LearningSource::Usync,
        ))
        .await;
    if stall {
        *host.delayed_read.lock().unwrap() = Some((OTHER, ReadDelay::Stall));
        assert!(futures::poll!(startup.as_mut()).is_pending());
        assert_eq!(
            cache
                .lid_for_contact_hash(contact_notification_hash(latest))
                .await
                .as_deref(),
            Some(FIRST)
        );
        assert_eq!(
            cache.unresolved_phone_for_hash(hash).await.as_deref(),
            Some(OTHER)
        );
    }
    startup.await;
    if stall {
        assert_eq!(
            cache.unresolved_phone_for_hash(hash).await.as_deref(),
            Some(OTHER)
        );
        // One LID and its current phone, plus two retry hints.
        assert_eq!(cache.memory_stats().await.contact_hash.entries, 4);
        *host.delayed_read.lock().unwrap() = None;
        assert_eq!(
            reader.resolve_device_contact_hash(hash).await.as_deref(),
            Some(NEXT)
        );
    }
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(NEXT)
    );
    assert_eq!(
        cache
            .lid_for_contact_hash(contact_notification_hash(latest))
            .await
            .as_deref(),
        Some(FIRST)
    );
}

#[tokio::test]
async fn a_new_warm_phone_replaces_recovered_invalidation_metadata() {
    let host = Arc::new(HostMappings::default());
    let reader = host.open().await;
    let cache = &reader.lid_pn_cache;
    for (old, new) in [(PHONE, OTHER), (OTHER, PHONE)] {
        {
            let guard = cache.lock_mutation().await;
            cache
                .index_device_pair(
                    &LidPnEntry::with_timestamp(FIRST, old, 3, LearningSource::Usync),
                    &guard,
                )
                .await;
        }
        assert_eq!(
            cache.recovered_device_phone(FIRST).await.as_deref(),
            Some(old)
        );
        cache
            .warm_up([LidPnEntry::with_timestamp(
                FIRST,
                new,
                5,
                LearningSource::Usync,
            )])
            .await;
        assert_eq!(cache.get_phone_number(FIRST).await.as_deref(), Some(new));
        assert_ne!(
            cache.recovered_device_phone(FIRST).await.as_deref(),
            Some(old)
        );
    }
}

#[tokio::test]
async fn an_old_forward_only_row_cannot_discard_the_recovered_number() {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    assign(&writer, NEXT, 6).await;
    host.fail_read(Some(PHONE));
    writer
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            NEXT,
            OTHER,
            7,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(None);
    let reader = host.open().await;
    let cache = &reader.lid_pn_cache;
    {
        let guard = cache.lock_mutation().await;
        cache
            .index_device_pair(
                &LidPnEntry::with_timestamp(NEXT, OTHER, 7, LearningSource::Usync),
                &guard,
            )
            .await;
    }
    cache.warm_up([stale_pair()]).await;
    cache.evict_reverse_for_tests(NEXT).await;
    assert_eq!(
        cache.recovered_device_phone(NEXT).await.as_deref(),
        Some(OTHER)
    );
}

#[tokio::test]
async fn startup_picture_binding_preserves_phone_invalidation_after_reverse_eviction() {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    confirm(&writer, OTHER, 5).await;
    assign(&writer, NEXT, 6).await;
    let reader = host.open().await;
    let cache = &reader.lid_pn_cache;
    {
        let guard = cache.lock_mutation().await;
        cache.remember_unresolved_phone(PHONE.into(), &guard).await;
    }
    assert_eq!(
        reader
            .resolve_device_contact_hash(contact_notification_hash(PHONE))
            .await
            .as_deref(),
        Some(NEXT)
    );
    assert_eq!(
        cache.recovered_device_phone(NEXT).await.as_deref(),
        Some(PHONE)
    );
    cache.warm_up([stale_pair()]).await;
    cache.evict_reverse_for_tests(NEXT).await;
    assert_eq!(
        cache.recovered_device_phone(NEXT).await.as_deref(),
        Some(PHONE)
    );
    cache.warm_up([stale_pair()]).await;
    assert_eq!(
        cache.recovered_device_phone(NEXT).await.as_deref(),
        Some(PHONE)
    );
    let before = reader.device_topology.current();
    let shutdown = reader.connection_shutdown_signal();
    let scope = crate::client::NotificationScope::new(
        reader.connection_generation.load(Ordering::Acquire),
        &shutdown,
    );
    reader
        .queue_hashed_device_update(
            Jid::lid(NEXT),
            cache.recovered_device_phone(NEXT).await,
            scope,
            reader.device_sync_account_and_revision(),
            true,
        )
        .await;
    let phones = crate::client::member_index::MemberIndex::from_users([PHONE]);
    assert!(!reader.device_topology.unchanged_for(before, &phones));
}
