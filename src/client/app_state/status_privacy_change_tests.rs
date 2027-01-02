use super::*;

#[tokio::test]
async fn status_privacy_change_dispatches_once_after_the_store_acknowledges_it() {
    use crate::test_utils::{TestEventCollector, create_test_client};
    use wacore::types::events::Event;

    let client = create_test_client().await;
    let adapter = AppStateClientPersistence {
        client: Arc::downgrade(&client),
        persistence: Arc::clone(&client.persistence_manager),
    };
    let collector = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(collector.clone());
    let mut action = wa::sync_action_value::StatusPrivacyAction::default();
    for mode in [91, 92] {
        action.mode = Some(waproto::protobuf::EnumValue::Unknown(mode));
        adapter.persist_status_privacy(&action).await.unwrap();
        adapter.persist_status_privacy(&action).await.unwrap();
    }
    let changes: Vec<_> = collector
        .events()
        .into_iter()
        .filter_map(|event| match event.as_ref() {
            Event::StatusPrivacyChanged(change) => change.action.mode,
            _ => None,
        })
        .collect();
    assert_eq!(
        changes,
        [
            waproto::protobuf::EnumValue::Unknown(91),
            waproto::protobuf::EnumValue::Unknown(92)
        ]
    );
}
