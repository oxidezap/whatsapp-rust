use super::*;

#[tokio::test]
async fn malformed_jid_never_falls_through_to_a_known_hash() {
    let client = create_test_client().await;
    client
        .add_lid_pn_mapping("111111111111111", "100000000000001", LearningSource::Usync)
        .await
        .unwrap();
    let collector = Arc::new(TestEventCollector::default());
    let _sub = client.subscribe_handler(collector.clone());
    contacts_update(
        &client,
        NodeBuilder::new("update")
            .attr("jid", "not-a-jid")
            .attr("hash", "s7oK")
            .build(),
    )
    .await;
    assert!(contact_updates(&collector.events()).is_empty());
}

#[tokio::test]
async fn contacts_update_recovers_a_durable_mapping_after_eviction() {
    let client = create_test_client().await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let pn = "100000000000001";
    client
        .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
        .await
        .unwrap();
    let collector = Arc::new(TestEventCollector::default());
    let _sub = client.subscribe_handler(collector.clone());
    for _ in 0..2 {
        client.lid_pn_cache.evict_contact_hash_for_tests(lid).await;
        client.lid_pn_cache.evict_contact_hash_for_tests(pn).await;
        contacts_update(
            &client,
            NodeBuilder::new("update").attr("hash", "s7oK").build(),
        )
        .await;
    }
    let updates = contact_updates(&collector.events());
    assert_eq!(updates.len(), 2);
    assert!(updates.iter().all(|update| update.jid == Jid::lid(lid)));
}
