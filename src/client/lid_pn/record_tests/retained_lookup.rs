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
