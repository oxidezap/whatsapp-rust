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

#[tokio::test]
async fn status_privacy_change_survives_a_cancelled_write_caller() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::{TestEventCollector, create_test_client_with_backend};
    use wacore::types::events::Event;

    let (mut backend, _) = ProbeBackend::new();
    let (resume, gate) = async_channel::bounded(1);
    let (entered, waiting) = async_channel::bounded(1);
    backend.gate_method = "put_status_privacy";
    backend.gate = Some(gate);
    backend.entered = Some(entered);
    let client = create_test_client_with_backend(Arc::new(backend)).await;
    let adapter = AppStateClientPersistence {
        client: Arc::downgrade(&client),
        persistence: Arc::clone(&client.persistence_manager),
    };
    let collector = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(collector.clone());

    let mut action = wa::sync_action_value::StatusPrivacyAction::default();
    for mode in [91, 92] {
        let before = adapter.persistence.get_device_snapshot();
        action.mode = Some(waproto::protobuf::EnumValue::Unknown(mode));
        let mut write = Box::pin(adapter.persist_status_privacy(&action));
        assert!(futures::poll!(write.as_mut()).is_pending());
        waiting.recv().await.unwrap();
        drop(write);
        assert_eq!(
            adapter.persistence.get_device_snapshot().status_privacy,
            before.status_privacy
        );
        resume.send(()).await.unwrap();
        if mode == 91 {
            adapter.persistence.flush().await.unwrap();
        } else {
            let mut retry = Box::pin(adapter.persist_status_privacy(&action));
            assert!(futures::poll!(retry.as_mut()).is_pending());
            waiting.recv().await.unwrap();
            resume.send(()).await.unwrap();
            retry.await.unwrap();
        }
        assert_eq!(
            adapter
                .persistence
                .get_device_snapshot()
                .status_privacy
                .as_deref(),
            Some(&action)
        );
        adapter.persistence.flush().await.unwrap();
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
