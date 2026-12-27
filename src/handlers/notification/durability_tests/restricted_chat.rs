use super::*;

#[tokio::test]
async fn restricted_chat_updates_invalidate_only_explicit_companion_changes() {
    use wacore::client::context::GroupRoutingInfo;
    use wacore::types::message::AddressingMode;

    let (client, _, collector) = seeded_client().await;
    let group: Jid = GROUP.parse().unwrap();
    let notify = async |settings: serde_json::Value| {
        let body = serde_json::json!({"data": {"xwa2_notify_group_on_prop_change": {
            "properties": {"limit_sharing": settings}
        }}});
        let node = NodeBuilder::new("notification")
            .attr("type", "mex")
            .attr("from", GROUP)
            .children([NodeBuilder::new("update")
                .attr("op_name", "NotificationGroupLimitSharingPropertyUpdate")
                .string_content(body.to_string())
                .build()])
            .build();
        super::super::handle_notification_impl(&client, node_to_owned_ref(&node)).await;
    };
    for enabled in [true, false] {
        let mut info = GroupRoutingInfo::new(vec![Jid::pn("12025550101")], AddressingMode::Pn);
        info.is_limit_companion_sharing_enabled = Some(!enabled);
        let guard = client.lock_group_metadata(&group).await;
        assert!(guard.publish(Arc::new(info)).await);
        notify(serde_json::json!({"limit_sharing_enabled": true})).await;
        assert!(client.groups().routing_snapshot(&group).await.is_some());
        notify(serde_json::json!({"limit_companion_sharing_enabled": enabled})).await;
        assert!(client.groups().routing_snapshot(&group).await.is_none());
        drop(guard);
        crate::test_utils::poll_until("group invalidation", || {
            !client
                .group_metadata_inflight
                .has_outstanding_groups_dirty()
        })
        .await;
        assert_snapshot_absent(&client, &group).await;
    }
    let events = collector.events();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.as_ref(), Event::MexNotification(_)))
            .count(),
        4
    );
}
