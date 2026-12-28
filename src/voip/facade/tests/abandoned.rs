use super::*;

#[tokio::test]
async fn local_only_cancellation_while_waiting_for_the_lane_never_sends() {
    let (client, sends) = make_sending_client().await;
    let mut registration = RegisteredCall::new(&client, mk_session()).await;
    let lane = client.lock_answer_transition(&registration.call_id).await;
    {
        let mut teardown = AnswerTeardown::new(&client, &registration);
        registration.disarm();
        teardown.local_only_on_cancel = true;
        teardown.arm();
        let mut cleanup = std::pin::pin!(teardown.terminate(client.as_ref()));
        assert!(futures::poll!(cleanup.as_mut()).is_pending());
    }
    assert_eq!(client.call_registry().active_count(), 0);
    drop(lane);
    tokio::task::yield_now().await;
    assert_eq!(sends.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn leave_queued_behind_a_stalled_writer_can_be_revoked_before_sealing() {
    let client = make_client().await;
    let (transport, entered, release) = gated_send_transport(0, false);
    install_noise_transport(&client, transport).await;
    let barrier = || client.send_node(wacore_binary::builder::NodeBuilder::new("presence").build());
    let mut first = std::pin::pin!(barrier());
    assert!(futures::poll!(first.as_mut()).is_pending());
    entered.recv().await.unwrap();

    let id = "LOBBY";
    let target = Jid::new(id, Server::Call);
    let creator = caller();
    let mut leave = std::pin::pin!(terminate_abandoned(client.as_ref(), id, &target, &creator));
    assert!(futures::poll!(leave.as_mut()).is_pending());
    let registry = client.call_registry();
    assert!(registry.group_leave_pending(id));
    tokio::time::advance(Duration::from_secs(11)).await;
    leave.await;
    assert!(!registry.group_leave_pending(id));
    let replacement = registry.admit_incoming_offer(id).unwrap();
    release.send(()).await.unwrap();
    first.await.unwrap();
    barrier().await.unwrap();
    assert!(registry.is_current_ringing_offer(id, replacement));
}
