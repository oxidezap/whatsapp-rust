mod confirmation;
mod lookup_recovery;
mod replay;
mod retained_lookup;

use super::*;
use crate::test_utils::{create_test_client_with_backend, wait_for_lid_pn_startup};
use wacore::store::InMemoryBackend;

#[tokio::test]
async fn historical_retry_persists_the_cached_pair_without_downgrading_a_live_observation() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let phone = "12025550111";
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            phone,
            10,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_reverse_for_tests(lid).await;
    client
        .add_lid_pn_mapping(lid, phone, LearningSource::MigrationSyncOld)
        .await
        .unwrap();
    let stored = client
        .persistence_manager
        .backend()
        .get_lid_mapping(lid)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.created_at, 10);
    assert_eq!(stored.learning_source, "usync");
    assert_eq!(cache.get_entry_by_lid(lid).await.unwrap().created_at, 10);
}

#[tokio::test]
async fn historical_save_reports_a_failed_durable_read() {
    use std::sync::atomic::AtomicBool;
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    probe.fail_before_method = Some(("get_lid_mapping", Arc::new(AtomicBool::new(true))));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    assert!(matches!(
        client
            .add_lid_pn_mapping(
                "111111111111111",
                "12025550111",
                LearningSource::BlocklistInactive
            )
            .await,
        Err(MappingLearningError::StoreRead(_))
    ));
}

#[tokio::test]
async fn a_historical_mapping_still_requests_discovery_with_cache_disabled() {
    use crate::cache_config::{CacheConfig, CacheEntryConfig};
    let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        Arc::new(InMemoryBackend::new()),
        Arc::new(crate::runtime_impl::TokioRuntime),
        CacheConfig::default().with_lid_pn_cache(CacheEntryConfig::new(None, 0)),
    )
    .await;
    wait_for_lid_pn_startup(&client).await;
    let result = client
        .record_lid_pn_in_memory(
            "111111111111111",
            "12025550111",
            LearningSource::MigrationSyncOld,
        )
        .await;
    assert!(matches!(
        result,
        RecordOutcome::Written {
            work: MigrationWork::Full,
            ..
        }
    ));
}

#[tokio::test]
async fn historical_replay_cannot_replace_a_durable_phone_owner_after_eviction() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let old_lid = "111111111111111";
    let owner = "111111111111112";
    let phone = "12025550111";
    let cache = &client.lid_pn_cache;
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mapping(&LidPnMappingEntry {
            lid: owner.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    let observed = LidPnEntry::with_timestamp(old_lid, phone, 2, LearningSource::Usync);
    {
        let guard = cache.lock_mutation().await;
        cache.restore_guarded(&observed, &guard).await;
    }
    cache.evict_forward_for_tests(phone).await;

    for _ in 0..2 {
        client
            .add_lid_pn_mapping(old_lid, phone, LearningSource::MigrationSyncOld)
            .await
            .unwrap();
        assert_eq!(
            backend.get_pn_mapping(phone).await.unwrap().unwrap().lid,
            owner
        );
        assert_eq!(cache.get_entry_by_lid(old_lid).await.unwrap().created_at, 2);
        assert!(!cache.is_persisted(phone, old_lid).await);
        assert_eq!(
            backend
                .get_lid_mapping(old_lid)
                .await
                .unwrap()
                .unwrap()
                .updated_at,
            -1
        );
    }
}

#[tokio::test]
async fn historical_alias_keeps_the_incumbent_phone_owner_after_restart() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let source = LearningSource::MigrationSyncOld;
    let first = "111111111111111";
    let second = "111111111111112";
    let phone = "12025550111";
    client
        .add_lid_pn_mapping(first, phone, source)
        .await
        .unwrap();

    client
        .add_lid_pn_mapping(second, phone, source)
        .await
        .unwrap();
    let backend = client.persistence_manager.backend();
    assert_eq!(
        backend
            .get_lid_mapping(second)
            .await
            .unwrap()
            .unwrap()
            .updated_at,
        -1
    );
    assert_eq!(
        backend.get_pn_mapping(phone).await.unwrap().unwrap().lid,
        first
    );

    let cache = &client.lid_pn_cache;
    cache.clear().await;
    let alias = client
        .get_lid_pn_entry_by_user(second, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(alias.phone_number.as_ref(), phone);
    assert!(cache.get_current_lid(phone).await.is_none());
    assert!(matches!(
        client
            .record_lid_pn_in_memory(second, phone, LearningSource::Other)
            .await,
        RecordOutcome::NeedsUsync
    ));
    assert!(cache.get_current_lid(phone).await.is_none());

    cache.clear().await;
    client.warm_up_lid_pn_cache().await.unwrap();
    assert!(!cache.is_persisted(phone, second).await);
    assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(first));
    assert_eq!(cache.get_phone_number(second).await.as_deref(), Some(phone));

    backend
        .put_lid_mapping(&LidPnMappingEntry {
            lid: first.into(),
            phone_number: "12025550112".into(),
            created_at: 3,
            updated_at: 3,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    cache.clear().await;
    client.warm_up_lid_pn_cache().await.unwrap();
    assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(second));
    let hash = wacore::crypto::contact_notification_hash(phone);
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(second)
    );
}

#[tokio::test]
async fn warm_up_uses_the_current_sqlite_owner_of_a_former_historical_alias() {
    let client = crate::test_utils::create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let backend = client.persistence_manager.backend();
    let phone = "12025550111";
    let first = "111111111111111";
    let current = "111111111111112";
    for (lid, rank) in [(first, 0), (current, -1)] {
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: rank,
                updated_at: rank,
                learning_source: LearningSource::MigrationSyncOld.as_str().into(),
            })
            .await
            .unwrap();
    }
    backend
        .put_lid_mapping(&LidPnMappingEntry {
            lid: current.into(),
            phone_number: phone.into(),
            created_at: 2,
            updated_at: 2,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();
    let owner = backend.get_pn_mapping(phone).await.unwrap().unwrap();
    assert_eq!(owner.lid, current);
    assert_eq!(owner.created_at, -1);

    client.lid_pn_cache.clear().await;
    client.warm_up_lid_pn_cache().await.unwrap();
    assert_eq!(
        client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
        Some(current)
    );
}

#[tokio::test]
async fn historical_replay_persists_new_same_pair_confirmation_before_migrating() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let phone = "12025550111";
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
    cache.set_migration_pending(phone, lid, true).await;

    client
        .add_lid_pn_mapping(lid, phone, LearningSource::MigrationSyncOld)
        .await
        .unwrap();
    let stored = backend.get_lid_mapping(lid).await.unwrap().unwrap();
    assert!(stored.updated_at >= 2);
    assert_eq!(stored.learning_source, LearningSource::Usync.as_str());
}

#[tokio::test]
async fn historical_retry_saves_the_confirmed_live_owner_after_reverse_eviction() {
    for observed_at in [1, 2] {
        retry_confirmed_live_owner_after_reverse_eviction(observed_at).await;
    }
}

async fn retry_confirmed_live_owner_after_reverse_eviction(observed_at: i64) {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let fail_write = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.fail_before_method = Some(("put_lid_mappings_reporting", fail_write.clone()));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let old_lid = "111111111111111";
    let live_lid = "111111111111112";
    let phone = "12025550111";
    let cache = &client.lid_pn_cache;
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mapping(&LidPnMappingEntry {
            lid: old_lid.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    cache
        .add(&LidPnEntry::with_timestamp(
            live_lid,
            phone,
            observed_at,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_reverse_for_tests(live_lid).await;

    fail_write.store(true, Ordering::Relaxed);
    for _ in 0..2 {
        assert!(matches!(
            client
                .add_lid_pn_mapping(live_lid, phone, LearningSource::MigrationSyncOld)
                .await,
            Err(MappingLearningError::StoreSingle(_))
        ));
        assert!(backend.get_lid_mapping(live_lid).await.unwrap().is_none());
        cache.evict_reverse_for_tests(live_lid).await;
    }
    fail_write.store(false, Ordering::Relaxed);
    client
        .add_lid_pn_mapping(live_lid, phone, LearningSource::MigrationSyncOld)
        .await
        .unwrap();
    cache.clear().await;
    let row = backend.get_pn_mapping(phone).await.unwrap().unwrap();
    assert_eq!(row.lid, live_lid);
    assert_eq!(row.created_at, 2);
    assert_eq!(row.learning_source, "usync");
    client.warm_up_lid_pn_cache().await.unwrap();
    assert_eq!(
        cache.get_current_lid(phone).await.as_deref(),
        Some(live_lid)
    );
}

#[tokio::test]
async fn active_blocklist_learning_can_replace_a_retained_phone_owner() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let old = "111111111111111";
    let current = "111111111111112";
    let phone = "12025550111";
    client
        .add_lid_pn_mapping(old, phone, LearningSource::Usync)
        .await
        .unwrap();
    assert!(
        client
            .lid_pn_cache
            .retained_phone_owner_conflicts(current, phone)
    );

    client
        .add_lid_pn_mapping(current, phone, LearningSource::BlocklistActive)
        .await
        .unwrap();
    assert_eq!(
        client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
        Some(current)
    );
    let owner = client
        .persistence_manager
        .backend()
        .get_pn_mapping(phone)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(owner.lid, current);
    assert_eq!(
        owner.learning_source,
        LearningSource::BlocklistActive.as_str()
    );
}

#[tokio::test]
async fn fresh_phone_corrections_advance_an_existing_effective_rank() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let phone = "12025550111";
    let old = "111111111111111";
    let rank = client.runtime.wall_time_secs() + 60;
    let cache = &client.lid_pn_cache;
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mapping(&LidPnMappingEntry {
            lid: old.into(),
            phone_number: phone.into(),
            created_at: rank,
            updated_at: rank,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();
    cache
        .add(&LidPnEntry::with_timestamp(
            old,
            phone,
            rank,
            LearningSource::Usync,
        ))
        .await;

    for (offset, (lid, source)) in [
        ("111111111111112", LearningSource::Usync),
        ("111111111111113", LearningSource::BlocklistActive),
    ]
    .into_iter()
    .enumerate()
    {
        client.add_lid_pn_mapping(lid, phone, source).await.unwrap();
        assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(lid));
        let owner = backend.get_pn_mapping(phone).await.unwrap().unwrap();
        assert_eq!(owner.lid, lid);
        assert_eq!(owner.updated_at, rank + offset as i64 + 1);
        cache.clear().await;
    }
}

#[tokio::test]
async fn historical_replay_does_not_break_a_tie_between_two_durable_claims() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let incumbent = "111111111111111";
    let other = "111111111111112";
    let phone = "12025550111";
    let backend = client.persistence_manager.backend();
    for lid in [other, incumbent] {
        backend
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
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            other,
            phone,
            1,
            LearningSource::Usync,
        ))
        .await;
    let replay = client
        .record_lid_pn_in_memory(other, phone, LearningSource::MigrationSyncOld)
        .await;
    assert!(matches!(replay, RecordOutcome::Skipped));
    assert_eq!(
        backend.get_pn_mapping(phone).await.unwrap().unwrap().lid,
        incumbent
    );
}

#[tokio::test]
async fn historical_replay_resumes_migration_for_a_durable_phone_owner() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let phone = "12025550111";
    let source = LearningSource::MigrationSyncOld;
    client.add_lid_pn_mapping(lid, phone, source).await.unwrap();
    let cache = &client.lid_pn_cache;
    for _ in 0..2 {
        cache.set_migration_pending(phone, lid, true).await;
        assert!(matches!(
            client.record_lid_pn_in_memory(lid, phone, source).await,
            RecordOutcome::Written {
                work: MigrationWork::MigrationOnly,
                ..
            }
        ));
    }
    cache.set_migration_pending(phone, lid, false).await;
    assert!(matches!(
        client.record_lid_pn_in_memory(lid, phone, source).await,
        RecordOutcome::Skipped
    ));
}

#[tokio::test]
async fn historical_replay_does_not_replace_a_live_witness_or_a_durable_reverse_row() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let historical = "111111111111111";
    let live = "111111111111112";
    let old_phone = "12025550111";
    let new_phone = "12025550112";
    let cache = &client.lid_pn_cache;
    for (lid, at) in [(historical, 1), (live, 2)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                old_phone,
                at,
                LearningSource::Usync,
            ))
            .await;
    }
    cache.evict_forward_for_tests(old_phone).await;
    let replay = client
        .record_lid_pn_in_memory(historical, old_phone, LearningSource::MigrationSyncOld)
        .await;
    assert!(matches!(replay, RecordOutcome::NeedsUsync));
    assert_eq!(
        cache.get_entry_by_lid(historical).await.unwrap().created_at,
        1
    );
    assert!(cache.retained_phone_owner_conflicts(historical, old_phone));
    assert!(
        client
            .persistence_manager
            .backend()
            .get_pn_mapping(old_phone)
            .await
            .unwrap()
            .is_none()
    );

    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: historical.into(),
            phone_number: new_phone.into(),
            created_at: 3,
            updated_at: 3,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    cache.clear().await;
    let replay = client
        .record_lid_pn_in_memory(historical, old_phone, LearningSource::BlocklistInactive)
        .await;
    assert!(matches!(replay, RecordOutcome::Skipped));
    assert_eq!(
        client
            .get_lid_pn_entry_by_user(historical, true)
            .await
            .unwrap()
            .unwrap()
            .phone_number
            .as_ref(),
        new_phone
    );
}

#[tokio::test]
async fn durable_adoption_overrides_an_older_retained_owner() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let previous = "111111111111111";
    let current = "111111111111112";
    let phone = "12025550111";
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            previous,
            phone,
            1,
            LearningSource::Usync,
        ))
        .await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: current.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 2,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    let guard = cache.lock_mutation().await;
    let recorded = client
        .record_lid_pn_in_memory_guarded(
            current,
            phone,
            LearningSource::Usync,
            LearnKind::AdoptDurable,
            &guard,
        )
        .await;
    assert!(
        matches!(recorded, RecordOutcome::Written { entry, .. } if entry.lid.as_ref() == current && entry.created_at == 2)
    );
    assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(current));
    assert!(cache.retained_phone_owner_conflicts(current, phone));
    cache
        .mark_persisted(&Arc::from(phone), &Arc::from(current))
        .await;
    let retry = client
        .record_lid_pn_in_memory_guarded(
            current,
            phone,
            LearningSource::Usync,
            LearnKind::ResumeCurrent,
            &guard,
        )
        .await;
    assert!(matches!(
        retry,
        RecordOutcome::Written {
            work: MigrationWork::MigrationOnly,
            ..
        }
    ));
    drop(guard);
    cache.evict_forward_for_tests(phone).await;
    cache.evict_reverse_for_tests(current).await;
    assert!(cache.retained_phone_owner_conflicts(current, phone));
    let guard = cache.lock_mutation().await;
    let retry = client
        .record_lid_pn_in_memory_guarded(
            current,
            phone,
            LearningSource::Usync,
            LearnKind::ResumeCurrent,
            &guard,
        )
        .await;
    assert!(
        matches!(retry, RecordOutcome::Written { entry, work: MigrationWork::MigrationOnly } if entry.created_at == 2)
    );
}

#[tokio::test]
async fn failed_live_confirmation_requires_persistence_again() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let phone = "12025550111";
    let cache = &client.lid_pn_cache;
    let observed = LidPnEntry::with_timestamp(lid, phone, 1, LearningSource::PeerLidMessage);
    cache.add(&observed).await;
    cache
        .mark_persisted(&observed.phone_number, &observed.lid)
        .await;
    cache.set_migration_pending(phone, lid, true).await;
    let guard = cache.lock_mutation().await;
    let confirmation = client
        .record_lid_pn_in_memory_guarded(
            lid,
            phone,
            LearningSource::Usync,
            LearnKind::Fresh,
            &guard,
        )
        .await;
    assert!(matches!(
        confirmation,
        RecordOutcome::Written {
            work: MigrationWork::Full,
            ..
        }
    ));
    assert_eq!(
        cache.persisted_pair_state(phone, lid).await,
        crate::lid_pn_cache::PersistedPairState::Unpersisted
    );
    let retry = client
        .record_lid_pn_in_memory_guarded(
            lid,
            phone,
            LearningSource::Usync,
            LearnKind::ResumeCurrent,
            &guard,
        )
        .await;
    assert!(matches!(
        retry,
        RecordOutcome::Written {
            work: MigrationWork::Full,
            ..
        }
    ));
}

#[tokio::test]
async fn migration_retry_preserves_the_observation_time_and_source() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let phone = "12025550111";
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            phone,
            1,
            LearningSource::PeerLidMessage,
        ))
        .await;
    let guard = cache.lock_mutation().await;
    let updated = client
        .record_lid_pn_in_memory_guarded(
            lid,
            phone,
            LearningSource::Usync,
            LearnKind::ResumeCurrent,
            &guard,
        )
        .await;
    assert!(
        matches!(updated, RecordOutcome::Written { entry, .. } if entry.created_at == 1 && entry.learning_source == LearningSource::PeerLidMessage)
    );
}

#[tokio::test]
async fn a_live_confirmation_persists_the_owner_while_migration_is_pending() {
    let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
    wait_for_lid_pn_startup(&client).await;
    let previous = "111111111111111";
    let replacement = "111111111111112";
    let phone = "12025550111";
    let backend = client.persistence_manager.backend();
    for lid in [replacement, previous] {
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "other".into(),
            })
            .await
            .unwrap();
    }
    assert_eq!(
        backend.get_pn_mapping(phone).await.unwrap().unwrap().lid,
        previous
    );
    let cache = &client.lid_pn_cache;
    let observed =
        LidPnEntry::with_timestamp(replacement, phone, 1, LearningSource::PeerLidMessage);
    cache.add(&observed).await;
    cache
        .mark_persisted(&observed.phone_number, &observed.lid)
        .await;
    cache.set_migration_pending(phone, replacement, true).await;
    client
        .add_lid_pn_mapping(replacement, phone, LearningSource::Usync)
        .await
        .unwrap();
    cache.clear().await;
    assert_eq!(
        backend.get_pn_mapping(phone).await.unwrap().unwrap().lid,
        replacement
    );
}
