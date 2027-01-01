use super::*;
use crate::test_utils::{
    TestEventCollector, create_test_client, create_test_client_with_backend,
    wait_for_lid_pn_startup,
};
use wacore::types::events::{Event, StoredLidPnMapping};

fn collect(collector: &TestEventCollector) -> Vec<Vec<StoredLidPnMapping>> {
    collector
        .events()
        .into_iter()
        .filter_map(|event| match &*event {
            Event::LidPnMappingsStored(stored) => Some(stored.mappings.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn stored_mapping_events_are_opt_in_batched_and_skip_unchanged_pairs() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let collector = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(collector.clone());

    client
        .add_lid_pn_mapping("100000000000301", "12025550301", LearningSource::Usync)
        .await
        .unwrap();
    assert!(collect(&collector).is_empty());

    let first = client.acquire_lid_pn_mapping_events();
    let second = client.acquire_lid_pn_mapping_events();
    client
        .add_lid_pn_mappings(
            vec![
                ("100000000000301".into(), "12025550301".into()),
                ("100000000000302".into(), "12025550302".into()),
                ("100000000000303".into(), "12025550303".into()),
            ],
            LearningSource::MigrationSyncLatest,
        )
        .await
        .unwrap();
    let events = collect(&collector);
    assert_eq!(events.len(), 1);
    let mut pairs: Vec<_> = events[0]
        .iter()
        .map(|m| {
            (
                m.lid.to_string(),
                m.phone.to_string(),
                m.learning_source.clone(),
            )
        })
        .collect();
    pairs.sort();
    assert_eq!(
        pairs,
        vec![
            (
                "100000000000302@lid".to_owned(),
                "12025550302@s.whatsapp.net".to_owned(),
                "migration_sync_latest".to_owned()
            ),
            (
                "100000000000303@lid".to_owned(),
                "12025550303@s.whatsapp.net".to_owned(),
                "migration_sync_latest".to_owned()
            ),
        ]
    );

    drop(first);
    let guard = client.lid_pn_cache.lock_mutation().await;
    client
        .learn_lid_pn_mappings_batch_guarded(
            vec![("100000000000304".into(), "12025550304".into())],
            GuardedBatch::Contacts {
                confirmations: Vec::new(),
            },
            &guard,
        )
        .await
        .unwrap();
    drop(guard);
    let events = collect(&collector);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1][0].lid, Jid::lid("100000000000304"));
    assert_eq!(events[1][0].learning_source, "other");

    drop(second);
    client
        .add_lid_pn_mapping("100000000000305", "12025550305", LearningSource::Usync)
        .await
        .unwrap();
    assert_eq!(collect(&collector).len(), 2);
}

#[tokio::test]
async fn stored_mapping_events_report_replacements_and_large_batches() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let collector = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(collector.clone());
    let _lease = client.acquire_lid_pn_mapping_events();

    let mappings: Vec<(String, String)> = (0..20)
        .map(|i| (format!("1000000000004{i:02}"), format!("120255504{i:02}")))
        .collect();
    client
        .add_lid_pn_mappings(mappings.clone(), LearningSource::MigrationSyncLatest)
        .await
        .unwrap();
    client
        .add_lid_pn_mappings(mappings, LearningSource::MigrationSyncLatest)
        .await
        .unwrap();
    let events = collect(&collector);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].len(), 20);

    client
        .add_lid_pn_mapping(
            "100000000000499",
            "12025550400",
            LearningSource::RecipientLatestLid,
        )
        .await
        .unwrap();
    let events = collect(&collector);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].len(), 1);
    let changed = &events[1][0];
    assert_eq!(changed.lid, Jid::lid("100000000000499"));
    assert_eq!(changed.phone, Jid::pn("12025550400"));
    assert_eq!(changed.previous_lid, Some(Jid::lid("100000000000400")));
    assert_eq!(changed.learning_source, "recipient_latest_lid");
}

#[tokio::test]
async fn stored_mapping_events_are_not_sent_when_the_write_fails() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.fail_before_method = Some(("put_lid_mappings", fail.clone()));
    let client = create_test_client_with_backend(Arc::new(probe)).await;
    wait_for_lid_pn_startup(&client).await;
    let collector = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(collector.clone());
    let _lease = client.acquire_lid_pn_mapping_events();

    fail.store(true, Ordering::Release);
    let result = client
        .add_lid_pn_mappings(
            vec![("100000000000501".into(), "12025550501".into())],
            LearningSource::Usync,
        )
        .await;
    assert!(result.is_err());
    assert!(collect(&collector).is_empty());
}
