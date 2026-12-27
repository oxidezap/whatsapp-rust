use super::*;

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
