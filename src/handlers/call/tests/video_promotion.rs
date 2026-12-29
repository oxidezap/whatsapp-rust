use super::*;

#[tokio::test]
async fn video_group_promotion_announces_and_enables_pending_direct_video() {
    check_video_group_promotion(false).await;
}

#[tokio::test]
async fn cancelled_video_announcement_preserves_the_committed_roster_event() {
    check_video_group_promotion(true).await;
}

async fn check_video_group_promotion(cancel: bool) {
    let client = make_sending_client().await;
    let registry = client.call_registry();
    let call_id = "PROMOTED-VIDEO";
    let creator = fake_caller_lid();
    let generation = registry.insert(wacore::voip_control::CallSession::new_outgoing(
        call_id,
        creator.clone(),
        creator.clone(),
    ));
    let (group_tx, _group_rx) = async_channel::bounded(1);
    assert!(registry.set_group_control_sender(call_id, generation, Some(4), group_tx));
    let (event_tx, event_rx) = async_channel::unbounded();
    let (video_tx, video_rx) = video_control_channel();
    registry.set_video_channels(call_id, generation, event_tx, video_tx, Box::new(|| {}));
    let epoch = registry
        .begin_local_video_request(call_id, generation)
        .unwrap();
    let update = GroupCallUpdate::builder()
        .call_id(call_id.to_string())
        .call_creator(creator.clone())
        .transaction_id(1)
        .media("video".to_string())
        .connected_limit(32)
        .joinable(true)
        .av_upgradable(true)
        .rekey_requested(false)
        .participants(Vec::new())
        .build();
    let call = IncomingCall::new_for_test(
        creator,
        "PROMOTED-VIDEO-STANZA".to_string(),
        wacore::time::from_secs(1).unwrap(),
        CallAction::GroupUpdate {
            update: Box::new(update),
        },
    );
    if cancel {
        {
            let mut applying = std::pin::pin!(apply_group_control(&client, &call, generation));
            assert!(futures::poll!(applying.as_mut()).is_pending());
        }
        assert!(
            matches!(event_rx.try_recv(), Ok(CallEvent::GroupUpdated(group)) if group.transaction_id == 1)
        );
        let _ = apply_group_control(&client, &call, generation).await;
        assert!(event_rx.is_empty());
        return;
    }
    let sent = client.wait_for_sent_node(crate::client::NodeFilter::tag("call"));
    assert!(apply_group_control(&client, &call, generation).await);
    let node = sent.await.expect("video announcement");
    let node = node.as_node_ref();
    assert_eq!(
        node.attrs().optional_string("to").as_deref(),
        Some("PROMOTED-VIDEO@call")
    );
    let video = node.children().unwrap().first().unwrap();
    assert_eq!(video.tag, "video");
    assert_eq!(video.attrs().optional_string("state").as_deref(), Some("1"));
    assert_eq!(
        video_rx.try_recv(),
        Ok(wacore::voip_control::control::VideoControl::Enable)
    );
    assert!(!registry.end_local_video_request(call_id, generation, epoch));
}
