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
        let mut proto_ = waproto::whatsapp::sync_action_value::StatusPrivacyAction::default();
        proto_.mode = Some(waproto::protobuf::EnumValue::Unknown(99));
        proto_.user_jid = vec!["120363000000000042@lid".into()];
        proto_
    };
    let changed = pm.persist_status_privacy(&action).await.unwrap().unwrap();
    assert_eq!(changed.action.as_ref(), &action);
    assert!(pm.persist_status_privacy(&action).await.unwrap().is_none());

    let restarted = PersistenceManager::new(backend).await.unwrap();
    assert_eq!(
        restarted.get_device_snapshot().status_privacy.as_deref(),
        Some(&action)
    );
}

#[tokio::test]
async fn status_privacy_delta_follows_acknowledged_writes_across_retries() {
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use waproto::{protobuf::EnumValue, whatsapp::sync_action_value::StatusPrivacyAction};

    let (mut probe, _) = ProbeBackend::new();
    let fails = Arc::new(AtomicBool::new(true));
    probe.fail_before_method = Some(("put_status_privacy", Arc::clone(&fails)));
    let pm = PersistenceManager::new(Arc::new(probe)).await.unwrap();
    let mut action = StatusPrivacyAction::default();
    for mode in [91, 92] {
        action.mode = Some(EnumValue::Unknown(mode));
        fails.store(true, Ordering::Release);
        assert!(pm.persist_status_privacy(&action).await.is_err());
        let durable = pm.backend_ref().load().await.unwrap().unwrap();
        assert_ne!(durable.status_privacy.as_deref(), Some(&action));

        fails.store(false, Ordering::Release);
        let change = pm.persist_status_privacy(&action).await.unwrap().unwrap();
        assert_eq!(change.action.as_ref(), &action);
        assert!(pm.persist_status_privacy(&action).await.unwrap().is_none());
    }
}
