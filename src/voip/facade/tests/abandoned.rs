use super::*;

fn relayless_group_offer() -> (IncomingCall, wacore::voip_control::CallSession) {
    let mut incoming = incoming_offer(false);
    incoming.group = Some(Box::new(
        GroupCallUpdate::builder()
            .call_id(incoming.action.call_id().to_string())
            .call_creator(caller())
            .transaction_id(1)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(Vec::new())
            .build(),
    ));
    let mut session = wacore::voip_control::CallSession::new_incoming(
        incoming.action.call_id(),
        incoming.from.clone(),
        incoming.action.call_creator().clone(),
    );
    session.group = incoming.group.as_deref().cloned();
    (incoming, session)
}

pub(super) fn register_relayless_group_offer(client: &Client) -> IncomingCall {
    let (mut incoming, session) = relayless_group_offer();
    let generation = client
        .call_registry()
        .insert_ringing_group_if_inactive(session)
        .unwrap()
        .unwrap();
    incoming.set_ringing_generation(generation);
    incoming
}

#[tokio::test]
async fn ending_an_unpresented_offer_wakes_the_waiting_leave() {
    use futures::FutureExt;
    use wacore::voip_control::registry::GroupLeaveAdmission;
    let client = make_client().await;
    let registry = client.call_registry();
    for reject in [true, false] {
        let (incoming, session) = relayless_group_offer();
        let id = incoming.action.call_id();
        let offer = registry
            .admit_ringing_group_offer(session)
            .unwrap()
            .unwrap();
        let GroupLeaveAdmission::Wait(changed) = registry.claim_group_leave(id, None) else {
            panic!("the delivery must settle first");
        };
        if reject {
            assert!(registry.reject_ringing_if_current(id, offer.generation));
        } else {
            assert!(
                registry
                    .remove_for_group_leave(id, offer.generation)
                    .is_some()
            );
        }
        assert!(changed.now_or_never().is_some());
        let leave = registry.reserve_group_leave(id).unwrap();
        assert!(registry.settle_terminal_ringing_offer(id, leave));
    }
}

#[tokio::test]
async fn committing_an_unpresented_offer_wakes_and_supersedes_the_leave() {
    use futures::FutureExt;
    use wacore::voip_control::registry::GroupLeaveAdmission;
    let client = make_client().await;
    let registry = client.call_registry();
    for accept in [true, false] {
        let (incoming, session) = relayless_group_offer();
        let id = incoming.action.call_id();
        let offer = registry
            .admit_ringing_group_offer(session.clone())
            .unwrap()
            .unwrap();
        let GroupLeaveAdmission::Wait(changed) = registry.claim_group_leave(id, None) else {
            panic!("the delivery must settle first");
        };
        if accept {
            assert!(registry.accept_ringing_if_current(id, offer.generation));
        } else {
            assert_eq!(
                registry.insert_ringing_group_if_inactive(session).unwrap(),
                Some(offer.generation)
            );
        }
        assert!(changed.now_or_never().is_some());
        assert!(matches!(
            registry.claim_group_leave(id, None),
            GroupLeaveAdmission::Superseded
        ));
        assert!(
            registry
                .remove_for_group_leave(id, offer.generation)
                .is_some()
        );
    }
}

#[tokio::test]
async fn local_group_cleanup_preserves_a_replacement_marker_and_remote_missed_calls() {
    let client = make_client().await;
    let registry = client.call_registry();
    let first = register_relayless_group_offer(&client);
    let id = first.action.call_id();
    let generation = first.ringing_generation().unwrap();
    let replacement = registry.admit_incoming_offer(id).unwrap();
    assert!(registry.remove_for_group_leave(id, generation).is_some());
    assert!(registry.is_current_ringing_offer(id, replacement));
    assert!(registry.take_current_ringing_offer(id, replacement));
    let second = register_relayless_group_offer(&client);
    assert!(registry.remove_if_current(id, second.ringing_generation().unwrap()));
    assert!(registry.take_ringing(id));
}

#[tokio::test]
async fn a_failed_ringing_rekey_leaves_once_and_releases_its_offer_token() {
    let (client, sends) = make_sending_client().await;
    let host = client.direct_host().unwrap();
    for cycle in 1..=2 {
        let incoming = register_relayless_group_offer(&client);
        let id = incoming.action.call_id();
        let registry = client.call_registry();
        let weak = Arc::downgrade(&registry);
        let observed = id.to_owned();
        let (ended, end_state) = futures::channel::oneshot::channel();
        registry.set_ended_notify(id, incoming.ringing_generation().unwrap(), move || {
            ended
                .send(weak.upgrade().unwrap().ringing_token(&observed))
                .unwrap();
        });
        drop(GroupRekeyTeardown::new(
            Arc::downgrade(&host),
            incoming.group.as_deref().unwrap(),
            incoming.ringing_generation(),
            true,
        ));
        assert_eq!(end_state.await.unwrap(), None);
        assert!(!client.call_registry().is_ringing(id));
        crate::test_utils::poll_until("ringing rekey leave", || {
            sends.load(Ordering::SeqCst) == cycle && !client.call_registry().group_leave_pending(id)
        })
        .await;
    }
}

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
    let mut leave = Box::pin(terminate_abandoned(
        client.as_ref(),
        id,
        &target,
        &creator,
        client.call_state().epoch(),
        Abandoned::LocalAnswer(generation),
    ));
    assert!(futures::poll!(leave.as_mut()).is_pending());
    let registry = client.call_registry();
    assert!(registry.group_leave_pending(id));
    drop(leave);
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
async fn queued_lobby_and_setup_error_leaves_survive_the_waiter_deadline() {
    for backlog in [0, 8] {
        check_queued_leave(backlog, false).await;
        check_queued_leave(backlog, true).await;
    }
}

async fn check_queued_leave(backlog: usize, setup_error: bool) {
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
    if setup_error {
        let session =
            wacore::voip_control::CallSession::new_incoming(id, target.clone(), creator.clone());
        let mut registration = RegisteredCall::new(&client, session).await;
        let mut teardown = AnswerTeardown::new(&client, &registration);
        registration.disarm();
        teardown.local_only_on_cancel = true;
        teardown.arm();
        tokio::time::timeout(Duration::from_secs(11), teardown.terminate(&*client))
            .await
            .unwrap();
    } else {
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
    }
    let registry = client.call_registry();
    assert!(registry.group_leave_pending(id));
    assert!(registry.admit_incoming_offer(id).is_none());
    let link =
        || wacore::voip_control::CallSession::new_incoming(id, target.clone(), creator.clone());
    assert!(registry.insert_call_link_checked(link()).is_err());
    assert!(registry.insert_group_checked(link()).is_err());
    let rejected = registry.insert_group(link());
    assert!(!registry.is_current(id, rejected));
    assert!(registry.group_leave_pending(id));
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
    assert!(registry.insert_call_link_checked(link()).is_ok());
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
            client.call_registry().active_count() == 0 && sends.load(Ordering::SeqCst) == 1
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
    assert!(lane.try_lock_arc().is_some());
    assert!(registry.is_current(&registration.call_id, registration.generation));
    assert!(registry.settle_terminal_ringing_offer("BUSY-0", tokens[0]));
    tokio::time::timeout(Duration::from_secs(2), cleanup)
        .await
        .unwrap();
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    assert_eq!(registry.active_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn removing_a_generation_wakes_its_capacity_blocked_answer() {
    let (client, sends) = make_sending_client().await;
    let registry = client.call_registry();
    for i in 0..256 {
        registry.reserve_group_leave(&format!("BUSY-{i}")).unwrap();
    }
    for local in [false, true] {
        let mut session = mk_session();
        let id = session.call_id.clone();
        let creator = session.call_creator.clone();
        let target = Jid::new(&id, Server::Call);
        session.peer_jid = target.clone();
        let generation = registry.insert(session);
        let owner = if local {
            Abandoned::LocalAnswer(generation)
        } else {
            Abandoned::Answer(generation)
        };
        let mut cleanup = std::pin::pin!(terminate_abandoned(
            &*client,
            &id,
            &target,
            &creator,
            client.call_state().epoch(),
            owner
        ));
        assert!(futures::poll!(cleanup.as_mut()).is_pending());
        assert!(registry.remove_if_current(&id, generation));
        tokio::time::timeout(Duration::from_secs(1), cleanup)
            .await
            .unwrap();
        assert!(client.answer_transition_lock(&id).try_lock_arc().is_some());
        assert_eq!(sends.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn new_invitation_supersedes_a_capacity_blocked_lobby_leave() {
    check_blocked_lobby(Replacement::Registered).await;
}

#[tokio::test(start_paused = true)]
async fn end_of_announcement_releases_a_capacity_blocked_leave() {
    check_blocked_lobby(Replacement::Ended).await;
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_delivery_cannot_supersede_a_lobby_leave() {
    check_blocked_lobby(Replacement::Cancelled).await;
}

#[tokio::test(start_paused = true)]
async fn a_presented_delivery_supersedes_a_lobby_leave() {
    check_blocked_lobby(Replacement::Presented).await;
}

enum Replacement {
    Registered,
    Ended,
    Cancelled,
    Presented,
}

async fn check_blocked_lobby(replacement: Replacement) {
    let (client, sends) = make_sending_client().await;
    let registry = client.call_registry();
    let slot = registry.reserve_group_leave("BUSY-0").unwrap();
    for i in 1..256 {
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
    assert!(client.answer_transition_lock(id).try_lock_arc().is_some());
    let expected = match replacement {
        Replacement::Registered => register_relayless_group_offer(&client).ringing_generation(),
        Replacement::Ended => {
            let mut terminate = offer.clone();
            terminate.action = CallAction::Terminate {
                call_id: id.to_owned(),
                call_creator: creator.clone(),
                reason: None,
                duration: None,
                audio_duration: None,
            };
            state.voice_chats.end(&terminate, epoch);
            assert!(state.voice_chats.get(id, creator, epoch).is_none());
            None
        }
        Replacement::Presented | Replacement::Cancelled => {
            let (_, session) = relayless_group_offer();
            let presented = matches!(replacement, Replacement::Presented);
            for _ in 0..2 {
                let attempt = registry
                    .admit_ringing_group_offer(session.clone())
                    .unwrap()
                    .unwrap();
                assert!(futures::poll!(leave.as_mut()).is_pending());
                assert!(registry.finish_ringing_group_offer(id, attempt.generation, false));
                assert!(futures::poll!(leave.as_mut()).is_pending());
            }
            let attempt = registry
                .admit_ringing_group_offer(session)
                .unwrap()
                .unwrap();
            assert!(futures::poll!(leave.as_mut()).is_pending());
            if !presented {
                assert!(registry.settle_terminal_ringing_offer("BUSY-0", slot));
                assert!(futures::poll!(leave.as_mut()).is_pending());
            }
            assert_eq!(
                registry.finish_ringing_group_offer(id, attempt.generation, presented),
                !presented
            );
            presented.then_some(attempt.generation)
        }
    };
    tokio::time::timeout(Duration::from_secs(1), leave)
        .await
        .unwrap();
    assert!(client.answer_transition_lock(id).try_lock_arc().is_some());
    assert_eq!(registry.generation_of(id), expected);
    assert_eq!(
        sends.load(Ordering::SeqCst),
        usize::from(matches!(replacement, Replacement::Cancelled))
    );
}
