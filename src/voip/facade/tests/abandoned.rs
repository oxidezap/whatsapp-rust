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
    let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
    install_noise_transport(&client, transport.clone()).await;
    let gate = transport.hold_sends().await;
    let barrier = || client.send_node(wacore_binary::builder::NodeBuilder::new("presence").build());
    let mut first = std::pin::pin!(barrier());
    assert!(futures::poll!(first.as_mut()).is_pending());
    crate::test_utils::poll_until("blocked presence", || transport.sends_started() == 1).await;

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
        Abandoned::LocalAnswer(generation)
    ));
    assert!(futures::poll!(leave.as_mut()).is_pending());
    let registry = client.call_registry();
    assert!(registry.group_leave_pending(id));
    tokio::time::advance(Duration::from_secs(11)).await;
    leave.await;
    assert!(!registry.group_leave_pending(id));
    let replacement = registry.admit_incoming_offer(id).unwrap();
    drop(gate);
    first.await.unwrap();
    barrier().await.unwrap();
    assert!(registry.is_current_ringing_offer(id, replacement));
    assert_eq!(wire_actions(&transport), ["presence", "presence"]);
}

fn wire_actions(transport: &crate::transport::mock::CapturingMockTransport) -> Vec<String> {
    crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32])
        .into_iter()
        .map(|frame| {
            let plain = wacore_binary::util::unpack(&frame).unwrap();
            let node = wacore_binary::OwnedNodeRef::new(plain.into_owned()).unwrap();
            let wire = node.get();
            if wire.tag == "call" {
                wire.children().unwrap()[0].tag.to_string()
            } else {
                wire.tag.to_string()
            }
        })
        .collect()
}

fn lobby_announcement() -> IncomingCall {
    let mut offer = incoming_offer(false);
    offer.is_lightweight = true;
    let CallAction::Offer { group_jid, .. } = &mut offer.action else {
        unreachable!()
    };
    *group_jid = Some(Jid::new("123", Server::Group));
    offer
}

#[tokio::test(start_paused = true)]
async fn a_queued_lobby_leave_survives_its_waiter_deadline() {
    for backlog in [0, 8] {
        check_lobby_leave(backlog).await;
    }
}

async fn check_lobby_leave(backlog: usize) {
    let client = make_client().await;
    let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
    install_noise_transport(&client, transport.clone()).await;
    let gate = transport.hold_sends().await;
    let barrier = || client.send_node(wacore_binary::builder::NodeBuilder::new("presence").build());
    let mut first = std::pin::pin!(barrier());
    assert!(futures::poll!(first.as_mut()).is_pending());
    crate::test_utils::poll_until("blocked presence", || transport.sends_started() == 1).await;

    // Eight queued frames fill the sender channel behind the first blocked write.
    let mut queued: Vec<_> = (0..backlog).map(|_| Box::pin(barrier())).collect();
    for frame in &mut queued {
        assert!(futures::poll!(frame.as_mut()).is_pending());
    }
    let offer = lobby_announcement();
    let id = offer.action.call_id();
    let creator = offer.action.call_creator();
    let state = client.call_state();
    let epoch = state.epoch();
    state
        .voice_chats
        .begin(&offer, epoch)
        .unwrap()
        .publish(&offer);
    let entry = state.voice_chats.get(id, creator, epoch).unwrap();
    let target = Jid::new(id, Server::Call);
    let mut leave = std::pin::pin!(terminate_abandoned(
        client.as_ref(),
        id,
        &target,
        creator,
        epoch,
        Abandoned::Lobby(&entry)
    ));
    assert!(futures::poll!(leave.as_mut()).is_pending());
    tokio::time::advance(Duration::from_secs(11)).await;
    leave.await;
    let registry = client.call_registry();
    assert!(registry.group_leave_pending(id));
    assert!(registry.admit_incoming_offer(id).is_none());
    drop(gate);
    first.await.unwrap();
    for frame in queued {
        frame.await.unwrap();
    }
    crate::test_utils::poll_until("leave committed", || !registry.group_leave_pending(id)).await;
    barrier().await.unwrap();
    let mut expected = vec!["presence"; backlog + 1];
    expected.extend(["terminate", "presence"]);
    assert_eq!(wire_actions(&transport), expected);
}

#[tokio::test(start_paused = true)]
async fn group_cleanup_deadline_includes_waiting_for_the_transition() {
    for local_only in [false, true] {
        let (client, sends) = make_sending_client().await;
        let mut session = mk_session();
        session.peer_jid = Jid::new(&session.call_id, Server::Call);
        let mut registration = RegisteredCall::new(&client, session).await;
        let lane = client.lock_answer_transition(&registration.call_id).await;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        registration.disarm();
        teardown.arm();
        teardown.local_only_on_cancel = local_only;
        tokio::time::timeout(Duration::from_secs(11), teardown.terminate(client.as_ref()))
            .await
            .expect("the cleanup wait must expire even before taking the lane");
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        drop(lane);
        drop(teardown);
        crate::test_utils::poll_until("cleanup complete", || {
            client.call_registry().active_count() == 0
                && sends.load(Ordering::SeqCst) == usize::from(!local_only)
        })
        .await;
    }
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

#[tokio::test(start_paused = true)]
async fn new_invitation_supersedes_a_capacity_blocked_lobby_leave() {
    let (client, sends) = make_sending_client().await;
    let registry = client.call_registry();
    for i in 0..256 {
        registry.reserve_group_leave(&format!("BUSY-{i}")).unwrap();
    }
    let offer = lobby_announcement();
    let id = offer.action.call_id();
    let creator = offer.action.call_creator();
    let state = client.call_state();
    let epoch = state.epoch();
    state
        .voice_chats
        .begin(&offer, epoch)
        .unwrap()
        .publish(&offer);
    let entry = state.voice_chats.get(id, creator, epoch).unwrap();
    let target = Jid::new(id, Server::Call);
    let mut leave = std::pin::pin!(terminate_abandoned(
        client.as_ref(),
        id,
        &target,
        creator,
        epoch,
        Abandoned::Lobby(&entry)
    ));
    assert!(futures::poll!(leave.as_mut()).is_pending());
    assert!(client.answer_transition_lock(id).try_lock_arc().is_none());
    let incoming = register_relayless_group_offer(&client);
    tokio::time::timeout(Duration::from_secs(1), leave)
        .await
        .unwrap();
    assert!(client.answer_transition_lock(id).try_lock_arc().is_some());
    assert_eq!(registry.generation_of(id), incoming.ringing_generation());
    assert_eq!(sends.load(Ordering::SeqCst), 0);
}
