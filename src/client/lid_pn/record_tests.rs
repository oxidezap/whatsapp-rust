use super::*;
use crate::test_utils::{create_test_client_with_backend, wait_for_lid_pn_startup};
use wacore::store::InMemoryBackend;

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
