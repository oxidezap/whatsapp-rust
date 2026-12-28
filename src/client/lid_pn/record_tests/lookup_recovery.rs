use super::*;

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
