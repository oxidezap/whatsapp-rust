use super::*;

#[tokio::test]
async fn restricted_chat_veto_precedes_registration_and_survives_identical_publication() {
    let client = crate::test_utils::create_test_client().await;
    let group: Jid = "120363000000000010@g.us".parse().unwrap();
    let info = Arc::new(GroupRoutingInfo::new(
        vec![Jid::pn("12025550101")],
        AddressingMode::Pn,
    ));
    let guard = client.lock_group_metadata(&group).await;
    assert!(guard.publish(info.clone()).await);
    let routing = SendRouting::new(info.clone(), guard._guard.checkpoint());
    let mut copy = (*info).clone();
    copy.refresh_publication_token();
    assert!(guard.publish(Arc::new(copy)).await);
    drop(guard);
    assert!(routing.roster_is_current());
    let (seq, pending) = publication::RestrictionUpdate::begin(&client, &group, || {
        assert!(
            !routing.roster_is_current(),
            "registration may block on the registry"
        );
        client.note_groups_dirty()
    });
    assert!(!routing.roster_is_current());
    drop(pending);
    client.group_metadata_inflight.finish_groups_dirty(seq);
}

#[tokio::test]
async fn restricted_chat_rechecks_notice_and_revision_after_comparison() {
    let client = crate::test_utils::create_test_client().await;
    let group: Jid = "120363000000000011@g.us".parse().unwrap();
    let guard = client.lock_group_metadata(&group).await;
    let checkpoint = guard._guard.checkpoint();
    let mut update = None;
    assert!(!checkpoint.stable_during(|| {
        update = Some(client.begin_restriction_update(&group));
        true
    }));
    let (seq, pending) = update.unwrap();
    drop(pending);
    client.group_metadata_inflight.finish_groups_dirty(seq);
    assert!(checkpoint.stable_during(|| true));
    assert!(!checkpoint.stable_during(|| guard.note_membership_mutation(None)));
    assert!(!checkpoint.stable_during(|| true));
}

#[test]
fn restricted_chat_metadata_is_independent_of_limit_sharing() {
    use wacore::protocol::ProtocolNode;
    use wacore_binary::builder::NodeBuilder;

    let legacy = GroupRoutingInfo::new(Vec::new(), AddressingMode::Pn);
    let bytes = serde_json::to_vec(&legacy).unwrap();
    let cached: GroupRoutingInfo = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(cached.is_limit_companion_sharing_enabled, None);
    assert!(!cached.is_restricted_chat());

    for generic in [false, true] {
        for companion in [false, true] {
            let node = NodeBuilder::new("group")
                .attr("id", "120363000000000010@g.us")
                .children(
                    [
                        generic.then(|| NodeBuilder::new("limit_sharing_enabled").build()),
                        companion
                            .then(|| NodeBuilder::new("limit_companion_sharing_enabled").build()),
                    ]
                    .into_iter()
                    .flatten(),
                )
                .build();
            let response = GroupMetadataResponse::try_from_node(&node).unwrap();
            let metadata = GroupMetadata::from(response.clone());
            assert_eq!(metadata.is_limit_sharing_enabled, generic);
            assert_eq!(metadata.is_limit_companion_sharing_enabled, companion);
            let (routing, _) = Groups::build_routing_info(response);
            let bytes = serde_json::to_vec(&routing).unwrap();
            let cached: GroupRoutingInfo = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(cached.is_limit_companion_sharing_enabled, Some(companion));
        }
    }
}
