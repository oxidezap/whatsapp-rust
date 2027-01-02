use super::*;
use crate::client::lid_pn::GuardedBatch;
use crate::lid_pn_cache::LearningSource;
use crate::test_utils::{
    TestEventCollector, create_test_client, create_test_client_with_backend,
    wait_for_lid_pn_startup,
};
use std::sync::atomic::Ordering;
use wacore::types::events::Event;

fn collect(collector: &TestEventCollector) -> Vec<Vec<LidPnMappingChange>> {
    collector
        .events()
        .into_iter()
        .filter_map(|event| match &*event {
            Event::LidPnMappingsChanged(changed) => Some(changed.changes.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn mapping_change_events_are_opt_in_batched_and_skip_unchanged_pairs() {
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
    let pairs: Vec<_> = events[0]
        .iter()
        .map(|m| (m.lid.to_string(), m.phone.to_string(), m.learning_source()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            (
                "100000000000302@lid".to_owned(),
                "12025550302@s.whatsapp.net".to_owned(),
                Some(LearningSource::MigrationSyncLatest)
            ),
            (
                "100000000000303@lid".to_owned(),
                "12025550303@s.whatsapp.net".to_owned(),
                Some(LearningSource::MigrationSyncLatest)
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
    assert_eq!(events[1][0].learning_source(), Some(LearningSource::Other));

    drop(second);
    client
        .add_lid_pn_mapping("100000000000305", "12025550305", LearningSource::Usync)
        .await
        .unwrap();
    assert_eq!(collect(&collector).len(), 2);
}

#[tokio::test]
async fn mapping_change_events_report_replacements_and_large_batches() {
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
    assert_eq!(changed.previous_lid(), Some(&Jid::lid("100000000000400")));
    assert_eq!(
        changed.learning_source(),
        Some(LearningSource::RecipientLatestLid)
    );
}

#[tokio::test]
async fn mapping_change_events_are_not_sent_when_the_write_fails() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.fail_before_method = Some(("put_lid_mappings_reporting", fail.clone()));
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

#[tokio::test]
async fn mapping_change_events_report_previous_phone_and_fallback_owner() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let collector = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(collector.clone());
    let _lease = client.acquire_lid_pn_mapping_events();

    // One LID moves to a new phone: previous_phone names the old number.
    client
        .add_lid_pn_mapping("100000000000601", "12025550601", LearningSource::Usync)
        .await
        .unwrap();
    client
        .add_lid_pn_mapping("100000000000601", "12025550602", LearningSource::Usync)
        .await
        .unwrap();
    let events = collect(&collector);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].len(), 1);
    assert_eq!(events[1][0].phone, Jid::pn("12025550602"));
    assert_eq!(events[1][0].previous_phone(), Some(&Jid::pn("12025550601")));

    // A newer LID takes the phone, then moves away: the surviving pair
    // regains the phone and is reported with the departed owner.
    client
        .add_lid_pn_mapping("100000000000602", "12025550603", LearningSource::Usync)
        .await
        .unwrap();
    client
        .add_lid_pn_mapping(
            "100000000000603",
            "12025550603",
            LearningSource::RecipientLatestLid,
        )
        .await
        .unwrap();
    client
        .add_lid_pn_mapping("100000000000603", "12025550604", LearningSource::Usync)
        .await
        .unwrap();
    let events = collect(&collector);
    let last = events.last().unwrap();
    let pairs: Vec<_> = last
        .iter()
        .map(|m| (m.lid.clone(), m.phone.clone(), m.previous_lid().cloned()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            (Jid::lid("100000000000603"), Jid::pn("12025550604"), None),
            (
                Jid::lid("100000000000602"),
                Jid::pn("12025550603"),
                Some(Jid::lid("100000000000603")),
            ),
        ]
    );
}

#[tokio::test]
async fn mapping_change_events_report_historical_lid_without_phone_ownership() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let collector = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(collector.clone());
    let _lease = client.acquire_lid_pn_mapping_events();

    client
        .add_lid_pn_mapping("100000000000311", "12025550311", LearningSource::Usync)
        .await
        .unwrap();
    client
        .add_lid_pn_mapping(
            "100000000000312",
            "12025550311",
            LearningSource::MigrationSyncOld,
        )
        .await
        .unwrap();

    let stored = collect(&collector);
    assert_eq!(stored.len(), 2, "{stored:?}");
    let historical = &stored[1];
    assert_eq!(historical.len(), 1, "{historical:?}");
    assert_eq!(&*historical[0].lid.user, "100000000000312");
    assert!(!historical[0].is_phone_owner());
    assert!(matches!(
        &historical[0].kind,
        LidPnMappingChangeKind::Learned {
            ownership: LidPnPhoneOwnership::Historical { current_owner_lid },
            ..
        } if current_owner_lid == &Jid::lid("100000000000311")
    ));
}
