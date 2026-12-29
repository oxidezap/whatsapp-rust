use super::*;

#[tokio::test]
async fn lookup_cannot_replace_a_retained_newer_phone_owner_after_eviction() {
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
            learning_source: "usync".into(),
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
    let entry = client.get_lid_pn_entry_by_user(phone, false).await.unwrap();
    assert_eq!(entry.unwrap().lid.as_ref(), current);
    assert_eq!(
        cache
            .lid_for_contact_hash(wacore::crypto::contact_notification_hash(phone))
            .await
            .as_deref(),
        Some(current)
    );
}

#[tokio::test]
async fn retained_lookup_uses_the_same_durable_winner_as_notifications() {
    for (stored_rank, reverse_phone, reverse_rank) in [(2, "12025550111", 2), (1, "12025550112", 3)]
    {
        let client = create_test_client_with_backend(Arc::new(InMemoryBackend::new())).await;
        wait_for_lid_pn_startup(&client).await;
        let phone = "12025550111";
        let first = "111111111111111";
        let second = "111111111111112";
        let backend = client.persistence_manager.backend();
        for (lid, number, at) in [
            (second, reverse_phone, reverse_rank),
            (first, phone, stored_rank),
        ] {
            backend
                .put_lid_mapping(&LidPnMappingEntry {
                    lid: lid.into(),
                    phone_number: number.into(),
                    created_at: at,
                    updated_at: at,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
        }
        let winner = backend.get_pn_mapping(phone).await.unwrap().unwrap();
        let other = if winner.lid == first { second } else { first };
        let cache = &client.lid_pn_cache;
        cache
            .add(&LidPnEntry::with_timestamp(
                other,
                phone,
                2,
                LearningSource::Usync,
            ))
            .await;
        cache.evict_forward_for_tests(phone).await;
        let found = client
            .get_lid_pn_entry_by_user(phone, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.lid.as_ref(), winner.lid);
        assert_eq!(
            cache
                .lid_for_contact_hash(wacore::crypto::contact_notification_hash(phone))
                .await
                .as_deref(),
            Some(winner.lid.as_str())
        );
    }
}
