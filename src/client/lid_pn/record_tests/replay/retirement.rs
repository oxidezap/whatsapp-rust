use super::*;

async fn unreadable_forward_history() -> (Arc<HostMappings>, Arc<Client>) {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.delete("lid_pn_by_lid", FIRST).await.unwrap();
    host.fail_read(Some("retired:12025550101:100000000000101"));
    let restarted = host.open().await;
    (host, restarted)
}

#[tokio::test]
async fn host_retirement_unreadable_forward_history_blocks_discovery() {
    let (host, client) = unreadable_forward_history().await;
    assert!(matches!(
        client
            .record_lid_pn_in_memory(NEXT, PHONE, LearningSource::Usync)
            .await,
        RecordOutcome::Failed(MappingLearningError::StoreRead(_))
    ));
    host.fail_read(None);
    assert!(matches!(
        client
            .record_lid_pn_in_memory(NEXT, PHONE, LearningSource::Usync)
            .await,
        RecordOutcome::Written {
            work: MigrationWork::None,
            ..
        }
    ));
}

#[tokio::test]
async fn host_retirement_unreadable_forward_history_blocks_stale_retry() {
    let (host, client) = unreadable_forward_history().await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(NEXT, PHONE, 1))
        .await
        .unwrap();
    let guard = client.lid_pn_cache.lock_mutation().await;
    assert!(
        client
            .mapping_pair_is_current_guarded(PHONE, NEXT, true, &guard)
            .await
            .is_err()
    );
    host.fail_read(None);
    assert!(
        !client
            .mapping_pair_is_current_guarded(PHONE, NEXT, true, &guard)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn host_retirement_local_exclusion_survives_a_failed_phone_marker() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    for (number, rank) in [(PHONE, 1), (OTHER, 2)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                number,
                rank,
                LearningSource::Usync,
            ))
            .await;
    }
    cache.evict_forward_for_tests(PHONE).await;
    host.fail_read(Some("retired:12025550101"));
    assert_eq!(
        cache.retired_phone_owner(PHONE).await.as_deref(),
        Some(FIRST)
    );
    cache.evict_contact_hash_for_tests(PHONE).await;
    assert!(cache.retired_phone_owner_checked(PHONE).await.is_err());
}

#[tokio::test]
async fn host_retirement_missing_phone_marker_cannot_hide_a_failed_pair_read() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    for (number, rank) in [(PHONE, 1), (OTHER, 2)] {
        host.fail_read((rank == 2).then_some(PHONE));
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                number,
                rank,
                LearningSource::Usync,
            ))
            .await;
    }
    host.delete("lid_pn_by_lid", FIRST).await.unwrap();
    host.delete("lid_pn_by_pn", &format!("retired:{PHONE}"))
        .await
        .unwrap();
    let restarted = host.open().await;
    for fault in [Some("retired:12025550101:100000000000101"), None] {
        host.fail_read(fault);
        assert!(
            restarted
                .lid_pn_cache
                .get_current_lid(PHONE)
                .await
                .is_none()
        );
        assert!(
            restarted
                .get_lid_pn_entry_by_user(PHONE, false)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn host_retirement_equal_ranks_select_the_same_owner_after_restart() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    for (lid, rank) in [(FIRST, 1), (NEXT, 2)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                PHONE,
                rank,
                LearningSource::Usync,
            ))
            .await;
    }
    host.fail_read(Some(PHONE));
    for (lid, number) in [(NEXT, OTHER), (FIRST, "12025550103")] {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                number,
                3,
                LearningSource::Usync,
            ))
            .await;
    }
    host.fail_read(None);
    host.delete("lid_pn_by_pn", PHONE).await.unwrap();
    let restarted = host.open().await;
    for owner in [cache, &restarted.lid_pn_cache] {
        assert_eq!(
            owner.retired_phone_owner(PHONE).await.as_deref(),
            Some(FIRST)
        );
    }
}

#[tokio::test]
async fn host_retirement_never_reuses_a_session_when_both_markers_are_unreadable() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(FIRST));
    let restarted = host.open().await;
    let old = Jid::pn(PHONE).with_device(2);
    for unavailable in [true, false] {
        host.fail_marker_reads.store(unavailable, Ordering::Release);
        assert_eq!(restarted.resolve_encryption_jid(&old).await, old);
    }
}

#[tokio::test]
async fn host_retirement_incomplete_history_cannot_restore_an_intermediate_rank() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    for rank in [1, 3] {
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                PHONE,
                rank,
                LearningSource::Usync,
            ))
            .await;
        if rank == 3 {
            host.store
                .fail_set_for_keys
                .lock()
                .unwrap()
                .push(format!("retired:{PHONE}"));
        }
        host.fail_read(Some(PHONE));
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                OTHER,
                rank + 1,
                LearningSource::Usync,
            ))
            .await;
        host.fail_read(None);
    }
    host.delete("lid_pn_by_pn", PHONE).await.unwrap();
    host.delete("lid_pn_by_lid", FIRST).await.unwrap();
    let restarted = host.open().await;
    let cache = &restarted.lid_pn_cache;
    host.fail_read(Some("retired:12025550101:100000000000101"));
    let stored = row(FIRST, PHONE, 3);
    assert!(cache.can_restore_phone_owner(&stored).await.is_err());
    host.fail_read(None);
    assert!(!cache.can_restore_phone_owner(&stored).await.unwrap());
    assert!(
        cache
            .can_restore_phone_owner(&row(FIRST, PHONE, 5))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn reconfirmation_outranks_the_requested_pair_after_reverse_eviction() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    let add = async |lid: &'static str, phone: &'static str, rank| {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                phone,
                rank,
                LearningSource::Usync,
            ))
            .await;
    };
    add(FIRST, PHONE, 1).await;
    add(NEXT, PHONE, 2).await;
    host.fail_read(Some(PHONE));
    add(FIRST, OTHER, 4).await;
    host.fail_read(None);
    cache.evict_reverse_for_tests(FIRST).await;
    let reopened = host.open().await;
    assert_eq!(
        reopened
            .lid_pn_cache
            .get_current_lid(PHONE)
            .await
            .as_deref(),
        Some(NEXT)
    );
    let rank = reopened
        .rank_fresh_phone_owner(FIRST, PHONE, 3)
        .await
        .unwrap();
    assert_eq!(rank, 5);
    let cache = &reopened.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            rank,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_reverse_for_tests(FIRST).await;
    assert_eq!(cache.get_current_lid(PHONE).await.as_deref(), Some(FIRST));
}

#[tokio::test]
async fn requested_retirement_survives_a_different_forward_owner() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(None);
    cache
        .add(&LidPnEntry::with_timestamp(
            NEXT,
            PHONE,
            3,
            LearningSource::Usync,
        ))
        .await;
    host.delete("lid_pn_by_lid", FIRST).await.unwrap();
    let restarted = host.open().await;
    restarted
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, 1))
        .await
        .unwrap();
    assert!(restarted.cold_dm_wire_lid(PHONE).await.is_none());
    let cache = &restarted.lid_pn_cache;
    assert_eq!(cache.get_current_lid(PHONE).await.as_deref(), Some(NEXT));
    assert!(
        cache
            .can_restore_phone_owner(&row(FIRST, PHONE, 4))
            .await
            .unwrap()
    );
}

#[tokio::test(start_paused = true)]
async fn standalone_runtime_cache_waits_for_async_retirement_reads() {
    let host = Arc::new(HostMappings::default());
    let options = CacheConfig::default();
    let cache =
        crate::lid_pn_cache::LidPnCache::with_config(&options.lid_pn_cache, Some(host.clone()));
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(FIRST));
    host.slow_retirements.store(true, Ordering::Release);
    let runtime: Arc<dyn wacore::runtime::Runtime> = Arc::new(crate::TokioRuntime);
    let reopened = crate::lid_pn_cache::LidPnCache::with_config_on(
        &options.lid_pn_cache,
        Some(host),
        &runtime,
    );
    assert!(reopened.get_current_lid(PHONE).await.is_none());
}

#[tokio::test(start_paused = true)]
async fn host_retirement_slow_write_survives_restart() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    host.slow_retirements.store(true, Ordering::Release);
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(FIRST));
    let restarted = host.open().await;
    assert!(
        restarted
            .lid_pn_cache
            .get_current_lid(PHONE)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn host_retirement_uses_the_latest_matching_rank_after_partial_writes() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    for rank in [1, 3] {
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                PHONE,
                rank,
                LearningSource::Usync,
            ))
            .await;
        if rank == 3 {
            host.store
                .fail_set_for_keys
                .lock()
                .unwrap()
                .push(format!("retired:{PHONE}:{FIRST}"));
        }
        host.fail_read(Some(PHONE));
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                OTHER,
                rank + 1,
                LearningSource::Usync,
            ))
            .await;
        host.fail_read(None);
    }
    host.delete("lid_pn_by_pn", PHONE).await.unwrap();
    host.delete("lid_pn_by_lid", FIRST).await.unwrap();
    let restarted = host.open().await;
    assert!(
        restarted
            .lid_pn_cache
            .phone_alias_retired(&row(FIRST, PHONE, 3))
            .await
            .unwrap()
    );
    assert!(
        !restarted
            .lid_pn_cache
            .phone_alias_retired(&row(FIRST, PHONE, 5))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn host_retirement_lookup_failure_preserves_readable_forward_session() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.delete("lid_pn_by_lid", FIRST).await.unwrap();
    host.fail_read(Some("retired:12025550101:100000000000101"));
    assert_eq!(
        client.resolve_encryption_jid(&Jid::pn(PHONE)).await,
        Jid::lid(FIRST)
    );
}

#[tokio::test]
async fn recovered_host_phone_invalidates_both_itself_and_a_conflicting_peer_hint() {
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
            OTHER,
            2,
            LearningSource::PeerLidMessage,
        ))
        .await;
    let shutdown = client.connection_shutdown_signal();
    let scope = crate::client::NotificationScope::new(
        client.connection_generation.load(Ordering::Acquire),
        &shutdown,
    );
    let before = client.device_topology.current();
    client.schedule_device_phone_hash_recovery(
        scope,
        PHONE.into(),
        true,
        client.device_sync_account_and_revision(),
    );
    crate::test_utils::poll_until("recovered host contact", || {
        client
            .pending_device_sync
            .contains_for_test(&Jid::lid(FIRST))
    })
    .await;
    for user in [PHONE, FIRST, OTHER] {
        let members = crate::client::member_index::MemberIndex::from_users([user]);
        assert!(
            !client.device_topology.unchanged_for(before, &members),
            "{user}"
        );
    }
}

#[tokio::test]
async fn host_retirement_preserves_each_former_owner_across_restart() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    for (lid, number, rank) in [(NEXT, PHONE, 1), (FIRST, PHONE, 2)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                number,
                rank,
                LearningSource::Usync,
            ))
            .await;
    }
    host.fail_read(Some(PHONE));
    for (lid, number, rank) in [(FIRST, OTHER, 3), (NEXT, "12025550103", 4)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                number,
                rank,
                LearningSource::Usync,
            ))
            .await;
    }
    host.fail_read(Some(FIRST));
    let restarted = host.open().await;
    let old = Jid::pn(PHONE).with_device(2);
    assert_eq!(restarted.resolve_encryption_jid(&old).await, old);
    assert_eq!(
        restarted
            .lid_pn_cache
            .retired_phone_owner(PHONE)
            .await
            .as_deref(),
        Some(FIRST)
    );
}

#[tokio::test]
async fn host_retirement_blocks_only_the_old_pair_after_both_directions_expire() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(None);
    host.delete("lid_pn_by_pn", PHONE).await.unwrap();
    host.delete("lid_pn_by_lid", FIRST).await.unwrap();
    host.delete("lid_pn_by_pn", &format!("retired:{PHONE}:{FIRST}"))
        .await
        .unwrap();
    let restarted = host.open().await;
    let cache = &restarted.lid_pn_cache;
    assert!(
        cache
            .lid_for_contact_hash(contact_notification_hash(PHONE))
            .await
            .is_none()
    );
    assert_eq!(
        cache.retired_phone_owner(PHONE).await.as_deref(),
        Some(FIRST)
    );
    restarted
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, 1))
        .await
        .unwrap();
    assert_eq!(
        restarted.pair_verdict(PHONE, FIRST).await,
        PairVerdict::Conflict
    );
    for (owner, rank, allowed) in [
        (FIRST, 1, false),
        (FIRST, 2, false),
        (NEXT, 1, true),
        (FIRST, 3, true),
    ] {
        let stored = row(owner, PHONE, rank);
        assert_eq!(cache.phone_alias_retired(&stored).await.unwrap(), !allowed);
        assert_eq!(
            cache.can_restore_phone_owner(&stored).await.unwrap(),
            allowed
        );
    }
}

#[tokio::test]
async fn host_retirement_prevents_discovery_after_the_forward_row_expires() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(None);
    host.delete("lid_pn_by_pn", PHONE).await.unwrap();
    let restarted = host.open().await;
    host.fail_read(Some("retired:12025550101"));
    assert!(matches!(
        restarted
            .record_lid_pn_in_memory(NEXT, PHONE, LearningSource::Usync)
            .await,
        RecordOutcome::Failed(MappingLearningError::StoreRead(_))
    ));
    assert!(
        restarted
            .lid_pn_cache
            .get_current_lid(PHONE)
            .await
            .is_none()
    );
    host.fail_read(None);
    assert!(matches!(
        restarted
            .record_lid_pn_in_memory(NEXT, PHONE, LearningSource::Usync)
            .await,
        RecordOutcome::Written {
            work: MigrationWork::None,
            ..
        }
    ));
    assert_eq!(
        restarted
            .lid_pn_cache
            .get_current_lid(PHONE)
            .await
            .as_deref(),
        Some(NEXT)
    );
    assert!(
        !restarted
            .lid_pn_cache
            .has_pending_discovery_migration(PHONE, NEXT)
            .await
    );
}

#[tokio::test(start_paused = true)]
async fn host_retirement_stall_releases_the_mapping_writer() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    host.stall_retirements.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(5), async {
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                OTHER,
                2,
                LearningSource::Usync,
            ))
            .await;
        cache
            .add(&LidPnEntry::with_timestamp(
                NEXT,
                "12025550103",
                3,
                LearningSource::Usync,
            ))
            .await;
    })
    .await
    .unwrap();
    host.fail_read(Some(FIRST));
    assert!(cache.get_current_lid(PHONE).await.is_none());
    assert_eq!(cache.get_current_lid(OTHER).await.as_deref(), Some(FIRST));
    assert_eq!(
        cache.get_current_lid("12025550103").await.as_deref(),
        Some(NEXT)
    );
    assert!(cache.try_lock_mutation().is_some());
}
