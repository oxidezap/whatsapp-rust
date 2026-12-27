use super::*;

async fn restrict(fixture: &GroupSendFixture) {
    let node = NodeBuilder::new("notification")
        .attr("type", "mex")
        .attr("from", &fixture.group)
        .children([NodeBuilder::new("update")
            .attr("op_name", "NotificationGroupLimitSharingPropertyUpdate")
            .string_content(r#"{"data":{"xwa2_notify_group_on_prop_change":{"properties":{"limit_sharing":{"limit_companion_sharing_enabled":true}}}}}"#)
            .build()])
        .build();
    let client = &fixture.client;
    assert!(
        crate::handlers::notification::NotificationHandler::handle_scoped(
            client,
            crate::test_utils::node_to_owned_ref(&node),
            &client.connection_shutdown_signal(),
            client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire),
        )
        .await
    );
}

#[tokio::test]
async fn restricted_chat_update_discards_a_queued_warm_frame() {
    let fixture = GroupSendFixture::new().await;
    let client = &fixture.client;
    fixture.send_text("warm up").await;
    let gate = fixture.transport.hold_sends().await;
    let previous = tokio::spawn({
        let client = client.clone();
        let group = fixture.group.clone();
        async move { client.send_text(group, "already writing").await }
    });
    crate::test_utils::poll_until("previous write", || fixture.transport.sends_started() == 2)
        .await;
    let mut capture = client.wait_for_sent_node(crate::client::NodeFilter::tag("message"));
    let mut send = Box::pin(client.send_text(fixture.group.clone(), "queued"));
    tokio::select! {
        biased;
        done = &mut send => panic!("send completed before gate release: {done:?}"),
        _ = crate::test_utils::poll_until("queued frame", || matches!(capture.try_recv(), Ok(Some(_)))) => {}
    }
    restrict(&fixture).await;
    drop(gate);
    previous.await.unwrap().unwrap();
    assert!(send.await.is_err());
    assert_eq!(fixture.transport.sent_count(), 2);
}

#[tokio::test]
async fn restricted_chat_update_during_cold_query_rejects_the_old_reply() {
    use crate::test_utils::{answer_iq, pending_group_query, routing_full_result};
    let fixture = GroupSendFixture::new().await;
    let client = &fixture.client;
    let group = &fixture.group;
    client.get_group_cache().invalidate(group).await;
    let send = client.send_text(group.clone(), "racing the query");
    let (result, ()) = tokio::join!(send, async {
        let id = pending_group_query(&fixture.transport, 0).await;
        restrict(&fixture).await;
        let reply = routing_full_result(&id, group, std::slice::from_ref(&fixture.member));
        answer_iq(client, &id, &reply).await;
    });
    assert!(matches!(result, Err(SendError::Preparation(_))));
    assert_eq!(fixture.transport.sent_count(), 1);
    assert_eq!(fixture.member_has_sender_key().await, None);
}

#[tokio::test]
async fn restricted_chat_update_during_warm_send_stops_publication() {
    warm_send_during_update(true).await;
}

#[tokio::test]
async fn restricted_chat_unchanged_refresh_keeps_warm_send() {
    warm_send_during_update(false).await;
}

async fn warm_send_during_update(restrict_chat: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
    let (release, gate) = async_channel::bounded(1);
    let (entered, seen) = async_channel::bounded(1);
    let enabled = Arc::new(AtomicBool::new(false));
    probe.gate_method = "get_sender_key_devices";
    probe.gate_once = true;
    probe.gate_enabled = Some(enabled.clone());
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
    let client = &fixture.client;
    fixture.send_text("warm up").await;
    client
        .sender_key_device_cache
        .invalidate(&fixture.group.to_string())
        .await;
    enabled.store(true, Ordering::Release);
    let send = client.send_text(fixture.group.clone(), "already distributed");
    let (result, ()) = tokio::join!(send, async {
        tokio::time::timeout(std::time::Duration::from_secs(5), seen.recv())
            .await
            .unwrap()
            .unwrap();
        if restrict_chat {
            restrict(&fixture).await;
            wait_for_group_cache_invalidation(&fixture).await;
        } else {
            let guard = client.lock_group_metadata(&fixture.group).await;
            let mut same = (*guard.current().await.unwrap()).clone();
            same.refresh_publication_token();
            assert!(guard.publish(Arc::new(same)).await);
        }
        release.send(()).await.unwrap();
    });
    if restrict_chat {
        assert!(matches!(result, Err(SendError::Preparation(_))));
        assert_eq!(fixture.transport.sent_count(), 1);
    } else {
        result.unwrap();
        assert_eq!(fixture.transport.sent_count(), 2);
    }
}

#[test]
fn restricted_chat_only_recognizes_a_validated_primary() {
    use wacore::send::SenderIdentityRole;
    assert!(restricted_for_role(SenderIdentityRole::Companion));
    assert!(restricted_for_role(SenderIdentityRole::Unknown));
    assert!(!restricted_for_role(SenderIdentityRole::MobilePrimary(
        Default::default()
    )));
}

#[tokio::test]
async fn restricted_chat_blocks_group_send_before_distribution() {
    use crate::test_utils::{answer_iq, pending_group_query};
    use wacore::libsignal::store::sender_key_name::SenderKeyName;

    let fixture = GroupSendFixture::new().await;
    let client = &fixture.client;
    let group = &fixture.group;
    let answer = async |index, setting: &'static str| {
        let id = pending_group_query(&fixture.transport, index).await;
        let reply = NodeBuilder::new("iq")
            .attr("id", id.as_str())
            .attr("type", "result")
            .attr("from", group)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .children([
                    NodeBuilder::new("participant")
                        .attr("jid", &fixture.member)
                        .build(),
                    NodeBuilder::new(setting).build(),
                ])
                .build()])
            .build();
        answer_iq(client, &id, &reply).await;
    };
    client.get_group_cache().invalidate(group).await;
    let send = client.send_message(group.clone(), wa::Message::text("blocked"));
    let (result, ()) = tokio::join!(send, answer(0, "limit_companion_sharing_enabled"));
    let cached = client
        .send_message(group.clone(), wa::Message::text("still blocked"))
        .await;
    for outcome in [result, cached] {
        assert!(
            matches!(outcome, Err(SendError::Preparation(source)) if matches!(source.as_ref(), SendInternalError::RestrictedChat))
        );
    }
    assert_eq!(fixture.transport.sent_count(), 1, "only the metadata IQ");
    assert_eq!(fixture.member_has_sender_key().await, None);
    let key = SenderKeyName::from_parts(
        &group.to_string(),
        fixture.own_sending.to_protocol_address().as_str(),
    );
    let backend = client.persistence_manager.backend();
    assert!(
        client
            .signal_cache
            .get_sender_key(&key, backend.as_ref())
            .await
            .unwrap()
            .is_none()
    );

    let (notice, pending) = client.begin_restriction_update(group);
    tokio::join!(
        fixture.send_text("allowed"),
        answer(1, "limit_sharing_enabled")
    );
    client
        .lock_group_metadata(group)
        .await
        .invalidate_for_groups_dirty(notice)
        .await;
    drop(pending);
    client.group_metadata_inflight.finish_groups_dirty(notice);
    assert!(client.groups().routing_snapshot(group).await.is_some());
    assert_eq!(fixture.stanza(2).await.get().tag, "message");
    assert_eq!(fixture.member_has_sender_key().await, Some(true));
}
