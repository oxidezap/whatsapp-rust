use super::*;

#[tokio::test]
async fn a_device_provisioned_during_open_wins_over_a_fresh_identity() {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let backend = probe.backend.clone();
    let (resume, gate) = async_channel::bounded(1);
    let (entered, waiting) = async_channel::bounded(1);
    probe.gate_method = "exists";
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let opening = tokio::spawn(PersistenceManager::new(Arc::new(probe)));
    waiting.recv().await.unwrap();
    let winner = PersistenceManager::new(backend).await.unwrap();
    winner
        .process_command(DeviceCommand::SetPushName("paired".into()))
        .await;
    winner.flush().await.unwrap();
    resume.send(()).await.unwrap();
    let restored = opening.await.unwrap().unwrap().get_device_snapshot();
    assert_eq!(restored.push_name, "paired");
    assert_eq!(
        restored.identity_key.public_key,
        winner.get_device_snapshot().identity_key.public_key
    );
}

#[tokio::test]
async fn status_privacy_persistence_survives_manager_restart() {
    let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
    let pm = PersistenceManager::new(backend.clone()).await.unwrap();
    let action = {
        let mut proto_ = StatusPrivacyAction::default();
        proto_.mode = Some(waproto::protobuf::EnumValue::Unknown(99));
        proto_.user_jid = vec!["120363000000000042@lid".into()];
        proto_
    };
    pm.persist_status_privacy(&action, std::sync::Weak::new())
        .await
        .unwrap();
    pm.persist_status_privacy(&action, std::sync::Weak::new())
        .await
        .unwrap();

    let restarted = PersistenceManager::new(backend).await.unwrap();
    assert_eq!(
        restarted.get_device_snapshot().status_privacy.as_deref(),
        Some(&action)
    );
}

#[tokio::test]
async fn status_privacy_failure_preserves_previous_snapshot_and_unrelated_dirty_state() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use waproto::protobuf::EnumValue;

    let (mut probe, _) = ProbeBackend::new();
    let fails = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("put_status_privacy", Arc::clone(&fails)));
    let pm = PersistenceManager::new(Arc::new(probe)).await.unwrap();
    let mut action = StatusPrivacyAction::default();
    for mode in [91, 92] {
        let dirty = mode == 92;
        if dirty {
            pm.process_command(DeviceCommand::SetPushName("updated".into()))
                .await;
        }
        let previous = pm.get_device_snapshot();
        action.mode = Some(EnumValue::Unknown(mode));
        fails.store(true, Ordering::Release);
        assert!(
            pm.persist_status_privacy(&action, std::sync::Weak::new())
                .await
                .is_err()
        );
        assert_eq!(
            pm.get_device_snapshot().status_privacy,
            previous.status_privacy
        );
        assert_eq!(pm.is_dirty(), dirty);
        pm.flush().await.unwrap();
        let durable = pm.backend_ref().load().await.unwrap().unwrap();
        assert_eq!(durable.status_privacy, previous.status_privacy);
        assert_eq!(durable.push_name, previous.push_name);

        fails.store(false, Ordering::Release);
        pm.persist_status_privacy(&action, std::sync::Weak::new())
            .await
            .unwrap();
        assert_eq!(
            pm.get_device_snapshot().status_privacy.as_deref(),
            Some(&action)
        );
        assert!(!pm.is_dirty());
    }
}

#[tokio::test]
async fn status_privacy_retry_recovers_snapshot_after_lost_acknowledgement() {
    use crate::store::release::tests::ProbeBackend;
    use waproto::protobuf::EnumValue;

    let (mut probe, _) = ProbeBackend::new();
    let fails = Arc::new(AtomicBool::new(true));
    probe.fail_after_method = Some("put_status_privacy");
    probe.fail_after_enabled = Some(Arc::clone(&fails));
    let pm = PersistenceManager::new(Arc::new(probe)).await.unwrap();
    let mut action = StatusPrivacyAction::default();
    for mode in [91, 92] {
        let previous = pm.get_device_snapshot();
        action.mode = Some(EnumValue::Unknown(mode));
        fails.store(true, Ordering::Release);
        assert!(
            pm.persist_status_privacy(&action, std::sync::Weak::new())
                .await
                .is_err()
        );
        assert_eq!(
            pm.get_device_snapshot().status_privacy,
            previous.status_privacy
        );
        assert!(!pm.is_dirty());
        pm.flush().await.unwrap();
        let durable = pm.backend_ref().load().await.unwrap().unwrap();
        assert_eq!(durable.status_privacy.as_deref(), Some(&action));

        fails.store(false, Ordering::Release);
        pm.persist_status_privacy(&action, std::sync::Weak::new())
            .await
            .unwrap();
        assert_eq!(
            pm.get_device_snapshot().status_privacy.as_deref(),
            Some(&action)
        );
        assert!(!pm.is_dirty());
    }
}

#[tokio::test]
async fn status_privacy_cancellation_after_commit_resumes_before_publication() {
    use waproto::protobuf::EnumValue;

    let pm = PersistenceManager::new(Arc::new(wacore::store::InMemoryBackend::new()))
        .await
        .unwrap();
    let mut action = StatusPrivacyAction::default();
    for mode in [91, 92] {
        let previous = pm.get_device_snapshot();
        let device = pm.device.write().await;
        action.mode = Some(EnumValue::Unknown(mode));
        let mut write = Box::pin(pm.persist_status_privacy(&action, std::sync::Weak::new()));
        assert!(futures::poll!(write.as_mut()).is_pending());
        let durable = pm.backend_ref().load().await.unwrap().unwrap();
        assert_eq!(durable.status_privacy.as_deref(), Some(&action));
        assert_eq!(
            pm.get_device_snapshot().status_privacy,
            previous.status_privacy
        );
        drop(write);
        drop(device);

        pm.flush().await.unwrap();
        assert_eq!(
            pm.get_device_snapshot().status_privacy.as_deref(),
            Some(&action)
        );
    }
}
