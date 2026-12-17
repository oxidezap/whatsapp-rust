//! Blocklist IQ types and specifications.
//!
//! This module provides type-safe structures for blocklist operations following
//! the `ProtocolNode` pattern defined in `wacore/src/protocol.rs`.

use crate::WireEnum;
use crate::iq::node::optional_child;
use crate::iq::spec::IqSpec;
use crate::protocol::ProtocolNode;
use crate::request::InfoQuery;
use log::warn;
use std::convert::Infallible;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{CompactString, Jid, Server};
use wacore_binary::{Node, NodeContent, NodeRef};
/// IQ namespace for blocklist operations.
pub const BLOCKLIST_IQ_NAMESPACE: &str = "blocklist";
/// Action to perform on a blocklist entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
pub enum BlocklistAction {
    #[wire = "block"]
    Block,
    #[wire = "unblock"]
    Unblock,
}
/// Wire requires `jid` in LID and an additional `pn_jid` (PN) when blocking;
/// servers reject PN-only blocks.
#[derive(Debug, Clone, crate::ProtocolNode)]
#[protocol(tag = "item")]
pub struct BlocklistItemRequest {
    #[attr(name = "jid", jid)]
    pub jid: Jid,
    #[attr(name = "action", string_enum)]
    pub action: BlocklistAction,
    #[attr(name = "pn_jid", jid, optional)]
    pub pn_jid: Option<Jid>,
}

impl BlocklistItemRequest {
    pub fn new(jid: &Jid, action: BlocklistAction) -> Self {
        Self {
            jid: jid.clone(),
            action,
            pn_jid: None,
        }
    }

    pub fn block(jid: &Jid) -> Self {
        Self::new(jid, BlocklistAction::Block)
    }

    pub fn unblock(jid: &Jid) -> Self {
        Self::new(jid, BlocklistAction::Unblock)
    }

    /// Construct a block request with the LID and PN required on the wire.
    pub fn block_with_pn(lid: &Jid, pn_jid: &Jid) -> Self {
        Self {
            pn_jid: Some(pn_jid.clone()),
            ..Self::new(lid, BlocklistAction::Block)
        }
    }
}
/// A single blocklist entry from the response.
///
/// Wire format: `<item jid="...@s.whatsapp.net" t="1234567890"/>`
#[derive(Debug, Clone, crate::ProtocolNode)]
#[protocol(tag = "item")]
pub struct BlocklistEntry {
    #[attr(name = "jid", jid)]
    pub jid: Jid,
    #[attr(name = "t", u64)]
    pub timestamp: Option<u64>,
    /// The blocked account's username, when the server names the entry by
    /// one (`WASmaxInBlocklistsUsernameMixin`). The bare handle, without the
    /// display-only `@`.
    #[attr(name = "username", optional)]
    pub username: Option<CompactString>,
}

/// Response containing the blocklist entries.
///
/// Wire format: `<list><item .../><item .../></list>` or `<item .../><item .../>`
#[derive(Debug, Clone, Default)]
pub struct BlocklistResponse {
    pub entries: Vec<BlocklistEntry>,
}

impl ProtocolNode for BlocklistResponse {
    type Error = Infallible;

    fn tag(&self) -> &'static str {
        "list"
    }

    fn into_node(self) -> Node {
        let children: Vec<Node> = self.entries.into_iter().map(|e| e.into_node()).collect();
        NodeBuilder::new("list").children(children).build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        // Response can be either:
        // 1. <list><item .../></list>
        // 2. Direct <item .../> children in the response node
        let entries = if let Some(list) = optional_child(node, "list") {
            list.get_children_by_tag("item")
        } else {
            node.get_children_by_tag("item")
        }
        .filter_map(|item| match BlocklistEntry::try_from_node_ref(item) {
            Ok(entry) => Some(entry),
            Err(e) => {
                warn!(target: "blocklist", "Failed to parse blocklist entry: {e}");
                None
            }
        })
        .collect();

        Ok(Self { entries })
    }
}
/// Fetches the blocklist.
#[derive(Debug, Default, Clone, Copy)]
pub struct GetBlocklistSpec;

impl IqSpec for GetBlocklistSpec {
    type Response = Vec<BlocklistEntry>;
    type Error = Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::get(BLOCKLIST_IQ_NAMESPACE, Jid::new("", Server::Pn), None)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        // BlocklistResponse checks for a <list> child or direct <item> children
        let entries = if let Some(list) = response.get_optional_child("list") {
            list.get_children_by_tag("item")
        } else {
            response.get_children_by_tag("item")
        }
        .filter_map(|item| match BlocklistEntry::try_from_node_ref(item) {
            Ok(entry) => Some(entry),
            Err(e) => {
                warn!(target: "blocklist", "Failed to parse blocklist entry: {e}");
                None
            }
        })
        .collect();
        Ok(entries)
    }
}

/// A conditional fetch answered with a full `<list>`.
///
/// `dhash` is the optional `dhash` attribute on that `<list>`. Every
/// `<item>` parsed, or the fetch failed with
/// [`BlocklistResponseError::IncompleteList`] instead of returning a
/// partial list.
#[derive(Debug, Clone)]
pub struct BlocklistMismatch {
    pub entries: Vec<BlocklistEntry>,
    pub dhash: Option<Box<str>>,
}

/// Outcome of a conditional blocklist fetch.
///
/// `Match` means the server answered a bare result with no `<list>` to a
/// request that carried a `dhash`, so the caller's list for that hash is
/// still current. A bare result to a request with no hash is not a match;
/// it is [`BlocklistResponseError::MissingList`], never an empty list.
#[derive(Debug, Clone)]
pub enum GetBlocklistOutcome {
    Match,
    Mismatch(BlocklistMismatch),
}

/// Parse failure for a conditional blocklist response that is neither a
/// genuinely bare result matched against a sent hash nor a complete list.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BlocklistResponseError {
    #[error("blocklist response has no <list> child and no dhash was sent")]
    MissingList,
    #[error("malformed blocklist response: {0}")]
    Malformed(&'static str),
    #[error("blocklist response has {parsed} parseable entries out of {items} items")]
    IncompleteList { items: usize, parsed: usize },
}

/// Fetches the blocklist conditionally on a previously seen `dhash`.
///
/// Sends `<item dhash="..."/>` under the get IQ only when a non-empty hash
/// is supplied, mirroring WA Web's `WAWebGetBlocklistJob`. Without a hash
/// the request is identical to [`GetBlocklistSpec`].
#[derive(Debug, Default, Clone)]
pub struct GetBlocklistConditionalSpec {
    dhash: Option<Box<str>>,
}

impl GetBlocklistConditionalSpec {
    pub fn new(dhash: Option<Box<str>>) -> Self {
        Self {
            dhash: dhash.filter(|hash| !hash.is_empty()),
        }
    }

    pub fn unconditional() -> Self {
        Self::default()
    }
}

impl IqSpec for GetBlocklistConditionalSpec {
    type Response = GetBlocklistOutcome;
    type Error = BlocklistResponseError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let content = self.dhash.as_deref().map(|dhash| {
            NodeContent::Nodes(vec![NodeBuilder::new("item").attr("dhash", dhash).build()])
        });
        InfoQuery::get(BLOCKLIST_IQ_NAMESPACE, Jid::new("", Server::Pn), content)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        // WA Web's parsers bound a list at 64,000 items; past that the shape
        // is not one of the response variants in the IR at all.
        const MAX_ITEMS: usize = 64_000;
        fn parse_items(
            parent: &NodeRef<'_>,
            max_items: usize,
        ) -> Result<Vec<BlocklistEntry>, BlocklistResponseError> {
            let mut entries = Vec::new();
            let mut items = 0usize;
            for item in parent.get_children_by_tag("item") {
                items += 1;
                if items > max_items {
                    return Err(BlocklistResponseError::Malformed(
                        "too many <item> children",
                    ));
                }
                // No per-entry log here. A malformed list used to emit one
                // warning per bad item and still return the rest as if it
                // were the whole list. The typed error below carries the
                // counts instead.
                if let Ok(entry) = BlocklistEntry::try_from_node_ref(item)
                    // A present but unparsable `t` parses to None like a
                    // missing one. Short-circuit on a parsed timestamp so
                    // valid items never pay a second conversion.
                    && (entry.timestamp.is_some() || item.get_attr("t").is_none())
                {
                    entries.push(entry);
                }
            }
            if entries.len() != items {
                return Err(BlocklistResponseError::IncompleteList {
                    items,
                    parsed: entries.len(),
                });
            }
            Ok(entries)
        }

        let mut lists = response.get_children_by_tag("list");
        let list = lists.next();
        if lists.next().is_some() {
            return Err(BlocklistResponseError::Malformed(
                "multiple <list> children",
            ));
        }
        match list {
            Some(list) => {
                // The pinned variants carry exactly one <list> and nothing
                // beside it, and only <item> children inside it. Anything
                // else is not a shape the server is documented to send, so
                // it must not read as an (empty) authoritative list. Unknown
                // attributes stay tolerated, as the variants carry several.
                let root_children = response.children().unwrap_or(&[]);
                if root_children.len() != 1 || root_children[0].tag() != "list" {
                    return Err(BlocklistResponseError::Malformed("children beside <list>"));
                }
                if list.content_bytes().is_some() || list.content_str().is_some() {
                    return Err(BlocklistResponseError::Malformed("<list> has text content"));
                }
                if !list
                    .children()
                    .unwrap_or(&[])
                    .iter()
                    .all(|child| child.tag() == "item")
                {
                    return Err(BlocklistResponseError::Malformed(
                        "non-<item> child in <list>",
                    ));
                }
                if let Some(mode) = list.attrs().optional_string("addressing_mode")
                    && !matches!(mode.as_ref(), "pn" | "lid")
                {
                    return Err(BlocklistResponseError::Malformed(
                        "unknown addressing_mode on <list>",
                    ));
                }
                let dhash = list
                    .attrs()
                    .optional_string("dhash")
                    .map(|value| value.into_owned())
                    .filter(|value| !value.is_empty())
                    .map(String::into_boxed_str);
                Ok(GetBlocklistOutcome::Mismatch(BlocklistMismatch {
                    entries: parse_items(list, MAX_ITEMS)?,
                    dhash,
                }))
            }
            None => {
                let children = response.children().unwrap_or(&[]);
                if children.is_empty() {
                    if response.content_bytes().is_some() || response.content_str().is_some() {
                        return Err(BlocklistResponseError::Malformed(
                            "text content instead of <list>",
                        ));
                    }
                    return if self.dhash.is_some() {
                        Ok(GetBlocklistOutcome::Match)
                    } else {
                        Err(BlocklistResponseError::MissingList)
                    };
                }
                if !children.iter().all(|child| child.tag() == "item") {
                    return Err(BlocklistResponseError::Malformed(
                        "unexpected children alongside direct <item> children",
                    ));
                }
                Ok(GetBlocklistOutcome::Mismatch(BlocklistMismatch {
                    entries: parse_items(response, MAX_ITEMS)?,
                    dhash: None,
                }))
            }
        }
    }
}

/// Updates the blocklist (block/unblock).
#[derive(Debug, Clone)]
pub struct UpdateBlocklistSpec {
    request: BlocklistItemRequest,
}

impl UpdateBlocklistSpec {
    pub fn new(jid: &Jid, action: BlocklistAction) -> Self {
        Self {
            request: BlocklistItemRequest::new(jid, action),
        }
    }

    pub fn block(jid: &Jid) -> Self {
        Self {
            request: BlocklistItemRequest::block(jid),
        }
    }

    pub fn unblock(jid: &Jid) -> Self {
        Self {
            request: BlocklistItemRequest::unblock(jid),
        }
    }

    /// Construct a block spec with the LID and PN required on the wire.
    pub fn block_with_pn(lid: &Jid, pn_jid: &Jid) -> Self {
        Self {
            request: BlocklistItemRequest::block_with_pn(lid, pn_jid),
        }
    }
}

impl IqSpec for UpdateBlocklistSpec {
    type Response = ();
    type Error = Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::set(
            BLOCKLIST_IQ_NAMESPACE,
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![self.request.clone().into_node()])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_blocklist_action_string_enum() {
        assert_eq!(BlocklistAction::Block.as_str(), "block");
        assert_eq!(BlocklistAction::Unblock.as_str(), "unblock");
        assert_eq!(
            BlocklistAction::try_from("block").unwrap(),
            BlocklistAction::Block
        );
        assert_eq!(
            BlocklistAction::try_from("unblock").unwrap(),
            BlocklistAction::Unblock
        );
    }

    #[test]
    fn test_blocklist_item_request_into_node() {
        let jid: Jid = "1234567890@s.whatsapp.net".parse().unwrap();
        let request = BlocklistItemRequest::block(&jid);
        let node = request.into_node();

        assert_eq!(node.tag, "item");
        assert!(node.attrs.get("action").is_some_and(|v| v == "block"));
        assert!(
            node.attrs
                .get("jid")
                .is_some_and(|v| v == "1234567890@s.whatsapp.net")
        );
    }

    #[test]
    fn test_blocklist_entry_into_node() {
        let jid: Jid = "1234567890@s.whatsapp.net".parse().unwrap();
        let entry = BlocklistEntry {
            jid: jid.clone(),
            timestamp: Some(1234567890),
            username: None,
        };
        let node = entry.into_node();

        assert_eq!(node.tag, "item");
        assert!(
            node.attrs
                .get("jid")
                .is_some_and(|v| v == "1234567890@s.whatsapp.net")
        );
        assert!(node.attrs.get("t").is_some_and(|v| v == "1234567890"));
    }

    #[test]
    fn test_blocklist_entry_try_from_node() {
        let node = NodeBuilder::new("item")
            .attr("jid", "1234567890@s.whatsapp.net")
            .attr("t", "1234567890")
            .build();

        let entry = BlocklistEntry::try_from_node(&node).unwrap();
        assert_eq!(entry.jid.user, "1234567890");
        assert_eq!(entry.timestamp, Some(1234567890));
    }

    #[test]
    fn blocklist_entry_reads_the_username() {
        let node = NodeBuilder::new("item")
            .attr("jid", "100000000000002@lid")
            .attr("username", "synthetic.user")
            .attr("t", "1234567890")
            .build();

        let entry = BlocklistEntry::try_from_node(&node).unwrap();
        assert_eq!(entry.username.as_deref(), Some("synthetic.user"));
        assert_eq!(
            BlocklistEntry::try_from_node(&entry.into_node())
                .unwrap()
                .username
                .as_deref(),
            Some("synthetic.user"),
            "the username survives a round trip through the node"
        );

        let node = NodeBuilder::new("item")
            .attr("jid", "100000000000002@lid")
            .build();
        assert_eq!(BlocklistEntry::try_from_node(&node).unwrap().username, None);
    }

    #[test]
    fn test_blocklist_response_with_list_wrapper() {
        let list_node = NodeBuilder::new("list")
            .children([
                NodeBuilder::new("item")
                    .attr("jid", "111@s.whatsapp.net")
                    .build(),
                NodeBuilder::new("item")
                    .attr("jid", "222@s.whatsapp.net")
                    .build(),
            ])
            .build();
        let response_node = NodeBuilder::new("response").children([list_node]).build();

        let response = BlocklistResponse::try_from_node(&response_node).unwrap();
        assert_eq!(response.entries.len(), 2);
        assert_eq!(response.entries[0].jid.user, "111");
        assert_eq!(response.entries[1].jid.user, "222");
    }

    #[test]
    fn test_blocklist_response_direct_items() {
        let response_node = NodeBuilder::new("response")
            .children([
                NodeBuilder::new("item")
                    .attr("jid", "111@s.whatsapp.net")
                    .build(),
                NodeBuilder::new("item")
                    .attr("jid", "222@s.whatsapp.net")
                    .build(),
            ])
            .build();

        let response = BlocklistResponse::try_from_node(&response_node).unwrap();
        assert_eq!(response.entries.len(), 2);
    }

    #[test]
    fn test_update_blocklist_spec_convenience_methods() {
        let jid: Jid = "1234567890@s.whatsapp.net".parse().unwrap();

        let block_spec = UpdateBlocklistSpec::block(&jid);
        assert_eq!(block_spec.request.action, BlocklistAction::Block);

        let unblock_spec = UpdateBlocklistSpec::unblock(&jid);
        assert_eq!(unblock_spec.request.action, BlocklistAction::Unblock);
    }

    #[test]
    fn test_block_with_pn_emits_pn_jid_attr() {
        let lid: Jid = "12345678901234@lid".parse().unwrap();
        let pn: Jid = "5511999999999@s.whatsapp.net".parse().unwrap();
        let request = BlocklistItemRequest::block_with_pn(&lid, &pn);
        let node = request.into_node();

        assert_eq!(node.tag, "item");
        assert!(node.attrs.get("action").is_some_and(|v| v == "block"));
        assert!(
            node.attrs
                .get("jid")
                .is_some_and(|v| v == "12345678901234@lid")
        );
        assert!(
            node.attrs
                .get("pn_jid")
                .is_some_and(|v| v == "5511999999999@s.whatsapp.net")
        );
    }

    fn conditional_item_dhash(spec: &GetBlocklistConditionalSpec) -> Option<String> {
        match spec.build_iq().content {
            Some(NodeContent::Nodes(nodes)) => nodes
                .first()
                .and_then(|item| item.attrs.get("dhash").map(|v| v.as_str().into_owned())),
            _ => None,
        }
    }

    #[test]
    fn test_conditional_request_without_hash_has_no_item_child() {
        // No hash means no content at all, not an empty <item/>. Reading
        // the dhash back out would accept either shape.
        assert!(
            GetBlocklistConditionalSpec::unconditional()
                .build_iq()
                .content
                .is_none()
        );
        assert!(
            GetBlocklistConditionalSpec::new(Some(Box::from("")))
                .build_iq()
                .content
                .is_none()
        );
    }

    #[test]
    fn test_conditional_request_with_hash_carries_item_dhash() {
        let spec = GetBlocklistConditionalSpec::new(Some(Box::from("2:hash1")));
        assert_eq!(conditional_item_dhash(&spec).as_deref(), Some("2:hash1"));
    }

    #[test]
    fn test_conditional_bare_result_is_match_only_when_hash_sent() {
        let response = NodeBuilder::new("iq").attr("type", "result").build();
        let with_hash = GetBlocklistConditionalSpec::new(Some(Box::from("2:hash1")));
        assert!(matches!(
            with_hash.parse_response(&response.as_node_ref()),
            Ok(GetBlocklistOutcome::Match)
        ));
        assert!(matches!(
            GetBlocklistConditionalSpec::unconditional().parse_response(&response.as_node_ref()),
            Err(BlocklistResponseError::MissingList)
        ));
    }

    #[test]
    fn test_conditional_mismatch_reads_list_dhash_and_entries() {
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list")
                .attr("dhash", "2:hash1")
                .children([NodeBuilder::new("item")
                    .attr("jid", "111@s.whatsapp.net")
                    .build()])
                .build()])
            .build();
        let outcome = GetBlocklistConditionalSpec::unconditional()
            .parse_response(&response.as_node_ref())
            .unwrap();
        let GetBlocklistOutcome::Mismatch(mismatch) = outcome else {
            panic!("expected mismatch, got {outcome:?}");
        };
        assert_eq!(mismatch.dhash.as_deref(), Some("2:hash1"));
        assert_eq!(mismatch.entries.len(), 1);
        assert_eq!(mismatch.entries[0].jid.user, "111");
    }

    #[test]
    fn test_conditional_empty_list_is_an_authoritative_mismatch() {
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list").attr("dhash", "2:empty").build()])
            .build();
        let outcome = GetBlocklistConditionalSpec::new(Some(Box::from("2:stale")))
            .parse_response(&response.as_node_ref())
            .unwrap();
        let GetBlocklistOutcome::Mismatch(mismatch) = outcome else {
            panic!("expected mismatch, got {outcome:?}");
        };
        assert_eq!(mismatch.dhash.as_deref(), Some("2:empty"));
        assert!(mismatch.entries.is_empty());
    }

    #[test]
    fn test_conditional_list_with_a_bad_item_is_rejected_incomplete() {
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list")
                .attr("dhash", "2:hash1")
                .children([
                    NodeBuilder::new("item")
                        .attr("jid", "111@s.whatsapp.net")
                        .build(),
                    NodeBuilder::new("item").build(),
                ])
                .build()])
            .build();
        assert!(matches!(
            GetBlocklistConditionalSpec::unconditional().parse_response(&response.as_node_ref()),
            Err(BlocklistResponseError::IncompleteList {
                items: 2,
                parsed: 1
            })
        ));
    }

    #[test]
    fn test_conditional_list_with_only_a_bad_item_is_not_an_empty_list() {
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list")
                .children([NodeBuilder::new("item").build()])
                .build()])
            .build();
        assert!(matches!(
            GetBlocklistConditionalSpec::new(Some(Box::from("2:hash1")))
                .parse_response(&response.as_node_ref()),
            Err(BlocklistResponseError::IncompleteList {
                items: 1,
                parsed: 0
            })
        ));
    }

    #[test]
    fn test_conditional_match_requires_a_genuinely_bare_result() {
        let spec = GetBlocklistConditionalSpec::new(Some(Box::from("2:hash1")));
        let with_child = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("foo").build()])
            .build();
        assert!(matches!(
            spec.parse_response(&with_child.as_node_ref()),
            Err(BlocklistResponseError::Malformed(_))
        ));
        let with_bytes = NodeBuilder::new("iq")
            .attr("type", "result")
            .bytes(vec![1, 2, 3])
            .build();
        assert!(matches!(
            spec.parse_response(&with_bytes.as_node_ref()),
            Err(BlocklistResponseError::Malformed(_))
        ));
    }

    #[test]
    fn test_conditional_ambiguous_list_shapes_are_rejected() {
        let spec = GetBlocklistConditionalSpec::new(Some(Box::from("2:hash1")));
        let two_lists = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([
                NodeBuilder::new("list").attr("dhash", "2:a").build(),
                NodeBuilder::new("list").attr("dhash", "2:b").build(),
            ])
            .build();
        assert!(matches!(
            spec.parse_response(&two_lists.as_node_ref()),
            Err(BlocklistResponseError::Malformed(_))
        ));

        let list_and_direct = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([
                NodeBuilder::new("list").attr("dhash", "2:a").build(),
                NodeBuilder::new("item")
                    .attr("jid", "111@s.whatsapp.net")
                    .build(),
            ])
            .build();
        assert!(matches!(
            spec.parse_response(&list_and_direct.as_node_ref()),
            Err(BlocklistResponseError::Malformed(_))
        ));

        let list_bytes = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list").bytes(vec![9]).build()])
            .build();
        assert!(matches!(
            spec.parse_response(&list_bytes.as_node_ref()),
            Err(BlocklistResponseError::Malformed(_))
        ));

        let bad_mode = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list")
                .attr("addressing_mode", "carrier-pigeon")
                .build()])
            .build();
        assert!(matches!(
            spec.parse_response(&bad_mode.as_node_ref()),
            Err(BlocklistResponseError::Malformed(_))
        ));
    }

    #[test]
    fn test_conditional_sibling_and_unknown_list_children_are_rejected() {
        let spec = GetBlocklistConditionalSpec::new(Some(Box::from("2:hash1")));
        let sibling = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([
                NodeBuilder::new("list").attr("dhash", "2:a").build(),
                NodeBuilder::new("foo").build(),
            ])
            .build();
        assert!(matches!(
            spec.parse_response(&sibling.as_node_ref()),
            Err(BlocklistResponseError::Malformed(_))
        ));

        let only_unknown = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list")
                .attr("dhash", "2:a")
                .children([NodeBuilder::new("foo").build()])
                .build()])
            .build();
        assert!(matches!(
            spec.parse_response(&only_unknown.as_node_ref()),
            Err(BlocklistResponseError::Malformed(_))
        ));

        let item_plus_unknown = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list")
                .children([
                    NodeBuilder::new("item")
                        .attr("jid", "111@s.whatsapp.net")
                        .build(),
                    NodeBuilder::new("foo").build(),
                ])
                .build()])
            .build();
        assert!(matches!(
            spec.parse_response(&item_plus_unknown.as_node_ref()),
            Err(BlocklistResponseError::Malformed(_))
        ));
    }

    #[test]
    fn test_conditional_documented_extensions_still_parse() {
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list")
                .attr("dhash", "2:hash1")
                .attr("addressing_mode", "lid")
                .children([NodeBuilder::new("item")
                    .attr("jid", "100000000000001@lid")
                    .attr("pn_jid", "15555550100@s.whatsapp.net")
                    .attr("active", "true")
                    .attr("display_name", "Ada")
                    .build()])
                .build()])
            .build();
        let outcome = GetBlocklistConditionalSpec::unconditional()
            .parse_response(&response.as_node_ref())
            .unwrap();
        let GetBlocklistOutcome::Mismatch(mismatch) = outcome else {
            panic!("expected mismatch, got {outcome:?}");
        };
        assert_eq!(mismatch.entries.len(), 1);
        assert_eq!(mismatch.entries[0].jid.user, "100000000000001");
    }

    #[test]
    fn test_conditional_present_but_unparsable_t_is_incomplete() {
        let spec = GetBlocklistConditionalSpec::unconditional();
        for raw_t in ["bogus", "", "99999999999999999999999"] {
            let response = NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("list")
                    .children([NodeBuilder::new("item")
                        .attr("jid", "111@s.whatsapp.net")
                        .attr("t", raw_t)
                        .build()])
                    .build()])
                .build();
            assert!(
                matches!(
                    spec.parse_response(&response.as_node_ref()),
                    Err(BlocklistResponseError::IncompleteList {
                        items: 1,
                        parsed: 0
                    })
                ),
                "t={raw_t:?} must not silently drop to a missing timestamp"
            );
        }

        // The direct legacy shape rejects the same way.
        let direct = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("item")
                .attr("jid", "111@s.whatsapp.net")
                .attr("t", "bogus")
                .build()])
            .build();
        assert!(matches!(
            spec.parse_response(&direct.as_node_ref()),
            Err(BlocklistResponseError::IncompleteList {
                items: 1,
                parsed: 0
            })
        ));
    }

    #[test]
    fn test_conditional_missing_zero_and_valid_t_still_parse() {
        let spec = GetBlocklistConditionalSpec::unconditional();
        for (raw_t, expected) in [(None, None), (Some("0"), Some(0)), (Some("123"), Some(123))] {
            let mut item = NodeBuilder::new("item").attr("jid", "111@s.whatsapp.net");
            if let Some(raw_t) = raw_t {
                item = item.attr("t", raw_t);
            }
            let response = NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("list").children([item.build()]).build()])
                .build();
            let outcome = spec.parse_response(&response.as_node_ref()).unwrap();
            let GetBlocklistOutcome::Mismatch(mismatch) = outcome else {
                panic!("expected mismatch, got {outcome:?}");
            };
            assert_eq!(mismatch.entries.len(), 1);
            assert_eq!(mismatch.entries[0].timestamp, expected, "t={raw_t:?}");
        }
    }

    #[test]
    fn test_conditional_direct_legacy_items_still_parse() {
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("item")
                .attr("jid", "111@s.whatsapp.net")
                .attr("t", "123")
                .build()])
            .build();
        let outcome = GetBlocklistConditionalSpec::unconditional()
            .parse_response(&response.as_node_ref())
            .unwrap();
        let GetBlocklistOutcome::Mismatch(mismatch) = outcome else {
            panic!("expected mismatch, got {outcome:?}");
        };
        assert_eq!(mismatch.dhash, None);
        assert_eq!(mismatch.entries.len(), 1);
        assert_eq!(mismatch.entries[0].jid.user, "111");
    }

    #[test]
    fn test_unblock_omits_pn_jid_attr() {
        let lid: Jid = "12345678901234@lid".parse().unwrap();
        let request = BlocklistItemRequest::unblock(&lid);
        let node = request.into_node();

        assert_eq!(node.tag, "item");
        assert!(node.attrs.get("action").is_some_and(|v| v == "unblock"));
        assert!(node.attrs.get("pn_jid").is_none());
    }
}
