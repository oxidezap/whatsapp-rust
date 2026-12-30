use super::*;

#[tokio::test]
async fn rejected_phone_cannot_veto_a_durable_lid_with_the_same_hash() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let historical = "12025550111";
    let alias = "100000000000102";
    let backend = client.persistence_manager.backend();
    for (lid, phone, rank, source) in [
        (historical, "12025550112", 2, LearningSource::Usync),
        (alias, historical, -1, LearningSource::MigrationSyncOld),
    ] {
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: rank,
                updated_at: rank,
                learning_source: source.as_str().into(),
            })
            .await
            .unwrap();
    }
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            alias,
            historical,
            1,
            LearningSource::PeerLidMessage,
        ))
        .await;
    let hash = contact_notification_hash(historical);
    for id in ["FIRST", "REPLAY"] {
        assert!(dispatch_picture(&client, hash, id).await);
    }
    assert_eq!(
        picture_targets(&events),
        [Jid::lid(historical), Jid::lid(historical)]
    );
}

#[tokio::test]
async fn rejecting_an_unrelated_historical_phone_preserves_a_reciprocal_phone_hint() {
    use wacore::store::traits::LidPnMappingEntry;
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let historical = "12025550111";
    let current: Arc<str> = "12025550112".into();
    let lid: Arc<str> = "111111111111112".into();
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: "111111111111111".into(),
            phone_number: historical.into(),
            created_at: -1,
            updated_at: -1,
            learning_source: LearningSource::MigrationSyncOld.as_str().into(),
        })
        .await
        .unwrap();
    client
        .learn_lid_pn_mapping_fast(&lid, &current, LearningSource::PeerLidMessage, true)
        .await;
    let hash = contact_notification_hash(historical);
    client
        .lid_pn_cache
        .remember_contact_hash(pack_contact_hash(hash), &lid, Some((&current, None)))
        .await;
    assert!(dispatch_picture(&client, hash, "PICTURE-HINT").await);
    assert_eq!(picture_targets(&events), [Jid::lid(lid.as_ref())]);
}
