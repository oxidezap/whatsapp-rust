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
    let generation =
        client
            .call_registry()
            .insert(wacore::voip_control::CallSession::new_incoming(
                id,
                target.clone(),
                creator.clone(),
            ));
    let mut leave = std::pin::pin!(terminate_abandoned(
        client.as_ref(),
        id,
        &target,
        &creator,
        client.call_state().epoch(),
        Abandoned::Answer(generation)
    ));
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

#[tokio::test]
async fn full_leave_budget_retains_the_abandoned_generation_until_a_slot_is_free() {
    let (client, sends) = make_sending_client().await;
    let registry = client.call_registry();
    let mut session = mk_session();
    session.peer_jid = Jid::new(&session.call_id, Server::Call);
    let mut registration = RegisteredCall::new(&client, session).await;
    let mut teardown = AnswerTeardown::new(&client, &registration);
    registration.disarm();
    teardown.arm();
    let tokens: Vec<_> = (0..256)
        .map(|i| registry.reserve_group_leave(&format!("BUSY-{i}")).unwrap())
        .collect();
    let mut cleanup = std::pin::pin!(teardown.terminate(&*client));
    assert!(futures::poll!(cleanup.as_mut()).is_pending());
    let lane = client.answer_transition_lock(&registration.call_id);
    tokio::task::yield_now().await;
    assert!(lane.try_lock_arc().is_none());
    assert!(registry.is_current(&registration.call_id, registration.generation));
    assert!(registry.settle_terminal_ringing_offer("BUSY-0", tokens[0]));
    tokio::time::timeout(Duration::from_secs(2), cleanup)
        .await
        .unwrap();
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    assert_eq!(registry.active_count(), 0);
}
