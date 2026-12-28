use super::*;

use super::voice_chat::{lobby_reply, voice_offer_for};
#[tokio::test]
async fn the_answering_devices_mute_state_ahead_of_its_accept_is_applied() {
    let host = Host::new();
    let (source, sink) = ports();
    let handle = direct::call_pcm(host.clone(), &peer(), source, sink)
        .await
        .expect("call");
    let mut events = handle.take_events().expect("call events");
    let creator = {
        let sent = host.sent.lock().unwrap();
        let offer = sent[0].as_node_ref();
        let action = offer.get_optional_child("offer").expect("offer child");
        action
            .get_attr("call-creator")
            .unwrap()
            .as_str()
            .to_string()
    };
    // A callee device sends its `<mute_v2>` a couple of milliseconds before its `<accept>`,
    // while our call still rings.
    let mute = NodeBuilder::new("call")
        .attr("from", peer().with_device(2))
        .attr("id", "MUTE-BEFORE-ACCEPT")
        .attr("t", "1700000001")
        .children([NodeBuilder::new("mute_v2")
            .attr("call-id", handle.call_id())
            .attr("call-creator", creator.as_str())
            .attr("mute-state", "1")
            .build()])
        .build();
    let ingested = direct::ingest_call(host.clone(), &mute.as_node_ref())
        .await
        .expect("ingest");
    assert!(
        ingested.call.is_some(),
        "the mute state is applied, not rejected"
    );
    let muted = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let wacore::voip_control::CallEvent::PeerMuteChanged { muted, .. } =
                events.recv().await.expect("event")
            {
                break muted;
            }
        }
    })
    .await
    .expect("the mute state surfaces");
    assert!(muted);
    handle.terminate().await;
}

#[tokio::test]
async fn voice_chat_join_applies_a_relay_update_received_before_the_lobby_reply() {
    let host = Host::new();
    ingest(&host, voice_offer_for(PID_GAP_CALL, Some(false), true)).await;
    let join = {
        let host = host.clone();
        tokio::spawn(async move {
            direct::join_voice_chat(host, PID_GAP_CALL, &peer(), None, pcm()).await
        })
    };
    wait_for("lobby", || {
        sent_actions(&host)
            .contains(&"lobby".to_owned())
            .then_some(())
    })
    .await;
    ingest(&host, pid_gap_update("EARLY", 8, Some("3"), true, false)).await;
    answer_next_call_request(&host, "lobby", |id| {
        let reply = lobby_reply(id, PID_GAP_CALL, "audio");
        NodeBuilder::new("ack")
            .attr("id", id)
            .attr("class", "call")
            .attr("type", "lobby")
            .children([reply.get_optional_child("group_info").unwrap().clone()])
            .build()
    })
    .await;
    let handle = tokio::time::timeout(std::time::Duration::from_secs(2), join)
        .await
        .expect("the relay is already available")
        .unwrap()
        .expect("join");
    assert_eq!(
        handle
            .group_state()
            .unwrap()
            .snapshot()
            .unwrap()
            .transaction_id,
        8
    );
    handle.hangup_local().await;
    host.assert_empty();
}

#[tokio::test]
async fn replaying_a_video_roster_abandons_the_audio_lobby_once() {
    use wacore_binary::NodeContent;
    let host = Host::new();
    ingest(&host, voice_offer_for(PID_GAP_CALL, Some(false), true)).await;
    let join = {
        let host = host.clone();
        tokio::spawn(async move {
            direct::join_voice_chat(host, PID_GAP_CALL, &peer(), None, pcm()).await
        })
    };
    wait_for("lobby", || {
        sent_actions(&host)
            .contains(&"lobby".to_owned())
            .then_some(())
    })
    .await;
    let mut update = pid_gap_update("EARLY", 8, Some("3"), false, false);
    let Some(NodeContent::Nodes(actions)) = &mut update.content else {
        panic!("missing update")
    };
    let Some(NodeContent::Nodes(parts)) = &mut actions[0].content else {
        panic!("missing roster")
    };
    parts[0].attrs.insert("media", "video");
    ingest(&host, update).await;
    answer_next_call_request(&host, "lobby", |id| lobby_reply(id, PID_GAP_CALL, "audio")).await;
    assert!(
        matches!(join.await.unwrap(), Err(CallError::Response(message)) if message.contains("media modes differ"))
    );
    wait_for("leave", || {
        sent_actions(&host)
            .contains(&"terminate".to_owned())
            .then_some(())
    })
    .await;
    assert_eq!(sent_actions(&host), ["lobby", "terminate"]);
    host.assert_empty();
}
