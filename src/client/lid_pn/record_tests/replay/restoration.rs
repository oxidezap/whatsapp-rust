use super::*;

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
