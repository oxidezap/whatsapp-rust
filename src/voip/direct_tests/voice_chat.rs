use super::*;
use crate::voip::direct::announcements::Publication;

fn voice_offer(joinable: bool, silent: bool) -> Node {
    voice_offer_for("GROUP-CALL", Some(joinable), silent)
}

pub(super) fn voice_offer_for(call_id: &str, joinable: Option<bool>, silent: bool) -> Node {
    let group = group_offer_node();
    let mut children = group
        .get_optional_child("offer")
        .unwrap()
        .children()
        .unwrap()
        .to_vec();
    if silent {
        children.push(
            NodeBuilder::new("silence")
                .attr("reason", "vc_wave")
                .build(),
        );
    }
    let mut offer = NodeBuilder::new("offer")
        .attr("call-id", call_id)
        .attr("call-creator", peer())
        .attr("group-jid", Jid::new("123", Server::Group))
        .attr("lightweight", "1");
    if let Some(joinable) = joinable {
        offer = offer.attr("joinable", if joinable { "1" } else { "0" });
    }
    NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", "STANZA")
        .attr("t", "1766847151")
        .children([offer.children(children).build()])
        .build()
}

#[tokio::test]
async fn voice_chat_announcements_do_not_claim_or_replace_a_ringing_invite() {
    let host = Host::new();
    for (joinable, silent) in [(false, false), (true, true)] {
        let result =
            direct::ingest_call(host.clone(), &voice_offer(joinable, silent).as_node_ref())
                .await
                .unwrap();
        assert!(result.call.unwrap().is_voice_chat_announcement());
        assert!(result.notices.is_empty());
        assert!(!host.call_registry().is_ringing("GROUP-CALL"));
    }
    assert_eq!(
        host.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|n| n.tag == "receipt")
            .count(),
        2
    );
    let invite = direct::ingest_call(
        host.clone(),
        &voice_offer_for("GROUP-CALL", None, false).as_node_ref(),
    )
    .await
    .unwrap()
    .call
    .unwrap();
    assert!(!invite.is_voice_chat_announcement());
    let generation = invite.ringing_generation().unwrap();
    let result = direct::ingest_call(host.clone(), &voice_offer(false, true).as_node_ref())
        .await
        .unwrap();
    assert!(matches!(result.ack, direct::AckOwnership::Host));
    let wave = result.call.unwrap();
    let event = serde_json::to_value(&wave).unwrap();
    assert_eq!(event["silence_reason"], "vc_wave");
    assert_eq!(event["is_lightweight"], true);
    assert!(direct::reject(&*host, &wave).await.is_err());
    assert_eq!(
        host.call_registry()
            .ringing_group_generation("GROUP-CALL", &peer()),
        Some(generation)
    );
    direct::reject(&*host, &invite).await.unwrap();
    assert!(!host.call_registry().is_ringing("GROUP-CALL"));
}

pub(super) fn lobby_reply(id: &str, call_id: &str, media: &str) -> Node {
    let update = pid_gap_update("S", 7, Some("3"), true, false);
    let update = update.get_optional_child("group_update").unwrap();
    let mut info = update.get_optional_child("group_info").unwrap().clone();
    info.attrs.insert("call-id", call_id.to_owned());
    info.attrs.insert("call-creator", peer());
    info.attrs
        .insert("group-jid", Jid::new("123", Server::Group));
    info.attrs.insert("media", media.to_owned());
    NodeBuilder::new("ack")
        .attr("id", id)
        .attr("class", "call")
        .attr("type", "lobby")
        .children([info, update.get_optional_child("relay").unwrap().clone()])
        .build()
}

#[tokio::test]
async fn voice_chat_lobby_rejects_unrelated_or_video_rosters_before_answering() {
    for (call_id, media, group) in [
        ("OTHER", "audio", "123"),
        ("GROUP-CALL", "video", "123"),
        ("GROUP-CALL", "audio", "456"),
    ] {
        let host = Host::new();
        ingest(&host, voice_offer(false, true)).await;
        let join = {
            let host = host.clone();
            tokio::spawn(async move {
                direct::join_voice_chat(
                    host,
                    "GROUP-CALL",
                    &peer(),
                    Some(&Jid::new(group, Server::Group)),
                    pcm(),
                )
                .await
            })
        };
        if group == "123" {
            answer_next_call_request(&host, "lobby", |id| lobby_reply(id, call_id, media)).await;
        }
        assert!(join.await.unwrap().is_err());
        assert!(!sent_actions(&host).contains(&"accept".to_owned()));
        host.assert_empty();
    }
}

#[tokio::test]
async fn lobby_retry_waits_for_the_previous_terminate() {
    let host = Host::new();
    ingest(&host, voice_offer(false, true)).await;
    let lane = host.lock_answer_transition("GROUP-CALL").await;
    let creator = peer();
    let mut retry = std::pin::pin!(direct::join_voice_chat(
        host.clone(),
        "GROUP-CALL",
        &creator,
        None,
        pcm(),
    ));
    assert!(futures::poll!(retry.as_mut()).is_pending());
    assert!(sent_actions(&host).is_empty());
    drop(lane);
    assert!(futures::poll!(retry.as_mut()).is_pending());
    assert_eq!(sent_actions(&host), ["lobby"]);
}

#[tokio::test]
async fn invitation_blocked_by_lobby_replay_needs_redelivery() {
    let host = Host::new();
    let node = voice_offer(true, false);
    let call = parse_call_stanza(&node.as_node_ref()).unwrap().unwrap();
    let mut session =
        wacore::voip_control::CallSession::new_incoming("GROUP-CALL", call.from, peer());
    session.group = call.group.map(|group| *group);
    let reg = host.call_registry();
    let gen_id = reg.admit_lobby_join(session).unwrap().unwrap().generation;
    assert!(reg.begin_ringing_group_offer_replay("GROUP-CALL", gen_id));
    let result = direct::ingest_call(host.clone(), &node.as_node_ref())
        .await
        .unwrap();
    assert!(result.call.is_none());
    assert!(matches!(result.ack, direct::AckOwnership::Engine));
    reg.end_ringing_group_offer_replay("GROUP-CALL", gen_id);
    assert!(reg.finish_ringing_group_offer("GROUP-CALL", gen_id, false));
    let result = direct::ingest_call(host.clone(), &node.as_node_ref())
        .await
        .unwrap();
    assert!(result.call.is_some());
    assert!(matches!(result.ack, direct::AckOwnership::Host));
}

#[tokio::test]
async fn voice_chat_lobby_can_join_without_an_invite_and_releases_failed_setup() {
    for fail in [false, true] {
        let host = Host::new();
        ingest(&host, voice_offer(false, true)).await;
        host.backend.fail_open.store(fail, Ordering::Relaxed);
        let join = {
            let host = host.clone();
            tokio::spawn(async move {
                direct::join_voice_chat(host, "GROUP-CALL", &peer(), None, pcm()).await
            })
        };
        answer_next_call_request(&host, "lobby", |id| lobby_reply(id, "GROUP-CALL", "audio")).await;
        let result = join.await.unwrap();
        if fail {
            assert!(result.is_err());
        } else {
            let handle = result.expect("voice chat join");
            assert!(sent_actions(&host).contains(&"accept".to_owned()));
            host.unresolved_member.store(true, Ordering::Relaxed);
            handle
                .wave_participant(&Jid::new("999999", Server::Lid))
                .await
                .expect("wave");
            assert!(handle.wave_participant(&Jid::lid("888888")).await.is_err());
            assert!(handle.wave_all().await.is_err());
            host.unresolved_member.store(false, Ordering::Relaxed);
            handle.wave_all().await.expect("wave all");
            let reasons = host
                .sent
                .lock()
                .unwrap()
                .iter()
                .filter_map(|node| {
                    let offer = node.get_optional_child("offer")?;
                    assert_eq!(offer.attrs.get("lightweight")?.as_str(), "1");
                    assert!(offer.get_optional_child("video").is_none());
                    Some(
                        offer
                            .get_optional_child("silence")?
                            .attrs
                            .get("reason")?
                            .as_str()
                            .into_owned(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(reasons, ["vc_wave", "vc_wave_all"]);
            handle.hangup_local().await;
        }
        assert!(!host.call_registry().is_ringing("GROUP-CALL"));
        host.assert_empty();
    }
}

#[tokio::test]
async fn voice_chat_lobby_does_not_displace_an_invite_that_arrived_during_the_query() {
    let host = Host::new();
    ingest(&host, voice_offer(false, true)).await;
    let join = {
        let host = host.clone();
        tokio::spawn(async move {
            direct::join_voice_chat(host, "GROUP-CALL", &peer(), None, pcm()).await
        })
    };
    wait_for("lobby", || {
        sent_actions(&host)
            .contains(&"lobby".to_owned())
            .then_some(())
    })
    .await;
    let invite = direct::ingest_call(host.clone(), &voice_offer(true, false).as_node_ref())
        .await
        .unwrap()
        .call
        .unwrap();
    answer_next_call_request(&host, "lobby", |id| lobby_reply(id, "GROUP-CALL", "audio")).await;
    assert!(join.await.unwrap().is_err());
    assert_eq!(
        host.call_registry()
            .ringing_group_generation("GROUP-CALL", &peer()),
        invite.ringing_generation()
    );
    direct::reject(&*host, &invite).await.unwrap();
    host.assert_empty();
}

#[tokio::test]
async fn voice_chat_join_needs_an_announcement_that_survives_the_lobby_request() {
    let host = Host::new();
    assert!(
        direct::join_voice_chat(host.clone(), "GROUP-CALL", &peer(), None, pcm())
            .await
            .is_err()
    );
    assert!(sent_actions(&host).is_empty());
    ingest(&host, voice_offer(false, true)).await;
    let join = {
        let host = host.clone();
        tokio::spawn(async move {
            direct::join_voice_chat(host, "GROUP-CALL", &peer(), None, pcm()).await
        })
    };
    wait_for("lobby", || {
        sent_actions(&host)
            .contains(&"lobby".to_owned())
            .then_some(())
    })
    .await;
    ingest(&host, end_voice_chat(peer())).await;
    assert!(
        host.state
            .voice_chats
            .get("GROUP-CALL", &peer(), host.state.epoch())
            .is_none()
    );
    answer_next_call_request(&host, "lobby", |id| lobby_reply(id, "GROUP-CALL", "audio")).await;
    assert!(join.await.unwrap().is_err());
    assert!(!sent_actions(&host).contains(&"accept".to_owned()));
    host.assert_empty();
}

#[tokio::test]
async fn cancelled_delivery_answers_rekeys_only_on_the_original_connection() {
    for (disconnect, expired, during_cleanup) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, true, false),
        (false, false, true),
    ] {
        let host = Host::new();
        let registry = host.call_registry();
        let rekey = NodeBuilder::new("call")
            .attr("from", peer().with_device(1))
            .attr("id", "CANCELLED-REKEY")
            .children([NodeBuilder::new("enc_rekey")
                .attr("call-id", "GROUP-CALL")
                .attr("call-creator", peer())
                .attr("transaction-id", "2")
                .children([
                    NodeBuilder::new("encopt").attr("keygen", "2").build(),
                    NodeBuilder::new("enc")
                        .attr("type", "msg")
                        .attr("v", "2")
                        .bytes(vec![0x33; 48])
                        .build(),
                ])
                .build()])
            .build();
        let rekey = parse_call_stanza(&rekey.as_node_ref()).unwrap().unwrap();
        if expired {
            registry.restore_initial_group_controls(vec![(rekey, wacore::time::Instant::ZERO)]);
        } else {
            assert!(registry.buffer_initial_group_control(rekey));
        }
        let (release, gate) = oneshot::channel();
        *host.next_write.lock().unwrap() = Some(gate);
        let offer = voice_offer(true, false);
        let node = offer.as_node_ref();
        let mut invite = Box::pin(direct::ingest_call(host.clone(), &node));
        assert!(futures::poll!(invite.as_mut()).is_pending());
        let generation = registry.generation_of("GROUP-CALL").unwrap();
        assert!(!registry.has_pending_initial_rekeys());
        assert!(registry.remove_if_current("GROUP-CALL", generation));
        if disconnect {
            direct::disconnect(&*host);
        }
        let (started, observed) = oneshot::channel();
        if during_cleanup {
            let owner = host.clone();
            *host.during_connection_check.lock().unwrap() = Some(Box::new(move || {
                direct::disconnect(&*owner);
                started.send(()).unwrap();
            }));
        }
        drop(invite);
        let _ = release.send(());
        if during_cleanup {
            tokio::time::timeout(std::time::Duration::from_secs(2), observed)
                .await
                .unwrap()
                .unwrap();
        } else {
            tokio::task::yield_now().await;
        }
        let answers = host
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|node| node.tag == "receipt" && node.get_optional_child("enc_rekey").is_some())
            .count();
        assert_eq!(answers, usize::from(!disconnect && !during_cleanup));
    }
}

#[tokio::test]
async fn an_unrelated_transition_cannot_suppress_a_new_invitation() {
    let host = Host::new();
    let stripe = |id: &str| {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut hash);
        hash.finish() % 16
    };
    let other = (0..1024)
        .map(|n| format!("OTHER-{n}"))
        .find(|id| stripe("GROUP-CALL") == stripe(id))
        .expect("a second call on the old lane");
    let _guard = host.lock_answer_transition(&other).await;
    ingest(&host, voice_offer(false, true)).await;
    let creator = peer();
    let mut joining = std::pin::pin!(direct::join_voice_chat(
        host.clone(),
        "GROUP-CALL",
        &creator,
        None,
        pcm()
    ));
    assert!(futures::poll!(joining.as_mut()).is_pending());
    assert_eq!(sent_actions(&host), ["lobby"]);
    let result = direct::ingest_call(host.clone(), &voice_offer(true, false).as_node_ref())
        .await
        .unwrap();
    assert!(result.call.is_some());
}

#[tokio::test]
async fn invitation_during_lobby_leave_retries_after_the_write() {
    tokio::time::pause();
    let host = Host::new();
    ingest(&host, voice_offer(false, true)).await;
    let creator = peer();
    let mut join = Box::pin(direct::join_voice_chat(
        host.clone(),
        "GROUP-CALL",
        &creator,
        None,
        pcm(),
    ));
    assert!(futures::poll!(join.as_mut()).is_pending());
    assert_eq!(sent_actions(&host), ["lobby"]);
    let (release, gate) = oneshot::channel();
    *host.next_write.lock().unwrap() = Some(gate);
    drop(join);
    wait_for("leave", || {
        host.next_write.lock().unwrap().is_none().then_some(())
    })
    .await;
    let offer = voice_offer(true, false);
    let result = direct::ingest_call(host.clone(), &offer.as_node_ref())
        .await
        .unwrap();
    assert!(result.call.is_none());
    assert!(matches!(result.ack, direct::AckOwnership::Engine));
    tokio::time::advance(std::time::Duration::from_secs(9)).await;
    tokio::task::yield_now().await;
    let blocked = direct::ingest_call(host.clone(), &offer.as_node_ref())
        .await
        .unwrap();
    assert!(blocked.call.is_none());
    assert!(matches!(blocked.ack, direct::AckOwnership::Engine));
    release.send(()).unwrap();
    wait_for("terminate written", || {
        sent_actions(&host)
            .contains(&"terminate".to_owned())
            .then_some(())
    })
    .await;
    let result = direct::ingest_call(host.clone(), &offer.as_node_ref())
        .await
        .unwrap();
    assert!(result.call.is_some());
    assert!(matches!(result.ack, direct::AckOwnership::Host));
}

#[tokio::test(start_paused = true)]
async fn stalled_leave_without_a_queued_frame_releases_the_lobby() {
    let host = Host::new();
    ingest(&host, voice_offer(false, true)).await;
    let creator = peer();
    let join = || direct::join_voice_chat(host.clone(), "GROUP-CALL", &creator, None, pcm());
    let mut first = Box::pin(join());
    assert!(futures::poll!(first.as_mut()).is_pending());
    let (release, gate) = oneshot::channel();
    *host.next_write.lock().unwrap() = Some(gate);
    drop(first);
    wait_for("leave", || {
        host.next_write.lock().unwrap().is_none().then_some(())
    })
    .await;
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    tokio::task::yield_now().await;
    let mut retry = std::pin::pin!(join());
    assert!(futures::poll!(retry.as_mut()).is_pending());
    assert_eq!(sent_actions(&host), ["lobby", "lobby"]);
    assert!(release.send(()).is_err());
}

#[tokio::test]
async fn cancelling_a_pending_voice_chat_join_leaves_once() {
    let host = Host::new();
    ingest(&host, voice_offer(false, true)).await;
    let join = {
        let host = host.clone();
        tokio::spawn(async move {
            direct::join_voice_chat(host, "GROUP-CALL", &peer(), None, pcm()).await
        })
    };
    wait_for("lobby", || {
        sent_actions(&host)
            .contains(&"lobby".to_owned())
            .then_some(())
    })
    .await;
    join.abort();
    assert!(join.await.is_err());
    wait_for("leave", || {
        sent_actions(&host)
            .contains(&"terminate".to_owned())
            .then_some(())
    })
    .await;
    assert_eq!(sent_actions(&host), ["lobby", "terminate"]);
    host.assert_empty();
}

pub(super) fn test_members(host: &Host, group: &Jid) -> Vec<Jid> {
    let mut members = vec![own().to_non_ad(), peer(), group_peer()];
    if group.user.as_str() == "123" {
        members.push(Jid::new("999999", Server::Lid));
    }
    if host.unresolved_member.load(Ordering::Relaxed) {
        members.insert(0, Jid::pn("15550009999"));
    }
    members
}

fn end_voice_chat(from: Jid) -> Node {
    NodeBuilder::new("call")
        .attr("from", from)
        .attr("id", "END")
        .attr("t", "1766847152")
        .children([NodeBuilder::new("terminate")
            .attr("call-id", "GROUP-CALL")
            .attr("call-creator", peer())
            .build()])
        .build()
}

#[tokio::test]
async fn lobby_setup_does_not_ring_and_cancellation_before_promotion_leaves_once() {
    for sender in [
        None,
        Some(peer()),
        Some(Jid::new("GROUP-CALL", Server::Call)),
    ] {
        let host = Host::new();
        ingest(&host, voice_offer(false, true)).await;
        let join = {
            let host = host.clone();
            tokio::spawn(async move {
                direct::join_voice_chat(host, "GROUP-CALL", &peer(), None, pcm()).await
            })
        };
        wait_for("lobby", || {
            sent_actions(&host)
                .contains(&"lobby".to_owned())
                .then_some(())
        })
        .await;
        let lane = host.lock_answer_transition("GROUP-CALL").await;
        answer_next_call_request(&host, "lobby", |id| lobby_reply(id, "GROUP-CALL", "audio")).await;
        wait_for("lobby admission", || {
            host.call_registry().generation_of("GROUP-CALL")
        })
        .await;
        assert!(!host.call_registry().is_ringing("GROUP-CALL"));
        if let Some(sender) = sender {
            let ended = direct::ingest_call(host.clone(), &end_voice_chat(sender).as_node_ref())
                .await
                .unwrap();
            assert!(ended.notices.is_empty());
            assert!(host.call_registry().generation_of("GROUP-CALL").is_none());
            let registry = host.call_registry();
            let retry = registry
                .admit_incoming_offer_if_inactive("GROUP-CALL")
                .expect("termination must free the lobby slot while setup is stalled");
            drop(lane);
            assert!(join.await.unwrap().is_err());
            assert!(registry.take_current_ringing_offer("GROUP-CALL", retry));
            assert_eq!(sent_actions(&host), ["lobby"]);
        } else {
            join.abort();
            assert!(join.await.is_err());
            drop(lane);
            wait_for("leave", || {
                sent_actions(&host)
                    .contains(&"terminate".to_owned())
                    .then_some(())
            })
            .await;
            assert_eq!(sent_actions(&host), ["lobby", "terminate"]);
        }
        host.assert_empty();
    }
}

#[tokio::test]
async fn overlapping_announcements_publish_once_and_reject_excess_work() {
    let host = Host::new();
    let announcements = &host.state.voice_chats;
    let call = parse_call_stanza(&voice_offer(false, true).as_node_ref())
        .unwrap()
        .unwrap();
    let first = announcements.begin(&call, host.state.epoch()).unwrap();
    let second = announcements.begin(&call, host.state.epoch()).unwrap();
    assert_eq!(first.publish(&call), Publication::Accepted);
    assert_eq!(second.publish(&call), Publication::Retry);
}

#[tokio::test]
async fn saturated_announcement_admission_withholds_ack() {
    let host = Host::new();
    let announcements = &host.state.voice_chats;
    let _pending: Vec<_> = (0..256)
        .map(|n| {
            let node = voice_offer_for(&format!("CALL-{n}"), Some(false), true);
            let call = parse_call_stanza(&node.as_node_ref()).unwrap().unwrap();
            announcements.begin(&call, host.state.epoch()).unwrap()
        })
        .collect();
    let outcome = direct::ingest_call(host.clone(), &voice_offer(false, true).as_node_ref())
        .await
        .unwrap();
    assert!(outcome.call.is_none());
    assert!(matches!(
        outcome.ack,
        crate::voip::direct_ingress::AckOwnership::Engine
    ));
}

#[tokio::test]
async fn pending_lobby_survives_announcement_eviction() {
    let host = Host::new();
    ingest(&host, voice_offer(false, true)).await;
    let join = {
        let host = host.clone();
        tokio::spawn(async move {
            direct::join_voice_chat(host, "GROUP-CALL", &peer(), None, pcm()).await
        })
    };
    wait_for("lobby", || {
        sent_actions(&host)
            .contains(&"lobby".to_owned())
            .then_some(())
    })
    .await;
    for n in 0..256 {
        let node = voice_offer_for(&format!("CALL-{n}"), Some(false), true);
        let call = parse_call_stanza(&node.as_node_ref()).unwrap().unwrap();
        assert_eq!(
            host.state
                .voice_chats
                .begin(&call, host.state.epoch())
                .unwrap()
                .publish(&call),
            Publication::Accepted
        );
    }
    join.abort();
    assert!(join.await.is_err());
    wait_for("leave", || {
        sent_actions(&host)
            .contains(&"terminate".to_owned())
            .then_some(())
    })
    .await;
    assert_eq!(sent_actions(&host), ["lobby", "terminate"]);
}

#[tokio::test]
async fn final_unpresented_delivery_releases_the_shared_lobby() {
    for lobby_first in [true, false] {
        let host = Host::new();
        ingest(&host, voice_offer(false, true)).await;
        let join = {
            let host = host.clone();
            tokio::spawn(async move {
                direct::join_voice_chat(host, "GROUP-CALL", &peer(), None, pcm()).await
            })
        };
        wait_for("lobby", || {
            sent_actions(&host)
                .contains(&"lobby".to_owned())
                .then_some(())
        })
        .await;
        let lane = host.lock_answer_transition("GROUP-CALL").await;
        answer_next_call_request(&host, "lobby", |id| lobby_reply(id, "GROUP-CALL", "audio")).await;
        let generation = wait_for("lobby admission", || {
            host.call_registry().generation_of("GROUP-CALL")
        })
        .await;
        host.gate_sends.store(true, Ordering::Relaxed);
        let invite = {
            let host = host.clone();
            tokio::spawn(async move {
                direct::ingest_call(host, &voice_offer(true, false).as_node_ref()).await
            })
        };
        wait_for("shared invite", || {
            host.call_registry().is_ringing("GROUP-CALL").then_some(())
        })
        .await;
        assert_eq!(
            host.call_registry().generation_of("GROUP-CALL"),
            Some(generation)
        );
        if lobby_first {
            join.abort();
            assert!(join.await.is_err());
            invite.abort();
            assert!(invite.await.is_err());
        } else {
            invite.abort();
            assert!(invite.await.is_err());
            join.abort();
            assert!(join.await.is_err());
        }
        host.gate_sends.store(false, Ordering::Relaxed);
        drop(lane);
        wait_for("leave", || {
            sent_actions(&host)
                .contains(&"terminate".to_owned())
                .then_some(())
        })
        .await;
        assert_eq!(sent_actions(&host), ["lobby", "terminate"]);
        host.assert_empty();
    }
}
