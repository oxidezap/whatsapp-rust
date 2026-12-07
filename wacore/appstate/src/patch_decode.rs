//! Patch list parsing (snapshot + patches) - partial port of Go appstate/decode.go

use std::str::FromStr;
use thiserror::Error;
use wacore_binary::node::{Node, NodeRef};
use waproto::whatsapp as wa;

pub use crate::schemas::WAPatchName;

/// Errors that can occur during patch list parsing.
#[derive(Debug, Error)]
pub enum PatchDecodeError {
    #[error("missing sync/collection")]
    MissingSyncCollection,
    #[error("missing sync node in response")]
    MissingSyncNode,
    #[error("collection missing 'name' attribute")]
    MissingCollectionName,
    #[error("attribute error: {0}")]
    Binary(#[from] wacore_binary::BinaryError),
    #[error("failed to unmarshal patch: {0}")]
    UnmarshalPatch(#[from] waproto::protobuf::DecodeError),
}

pub type Result<T> = std::result::Result<T, PatchDecodeError>;

#[derive(Debug, Clone)]
pub struct PatchList {
    pub name: WAPatchName,
    pub has_more_patches: bool,
    pub patches: Vec<wa::SyncdPatch>,
    pub snapshot: Option<PatchSnapshot>,
    pub snapshot_ref: Option<wa::ExternalBlobReference>, // external reference to fetch
    /// Per-collection error from server (None = success).
    pub error: Option<CollectionSyncError>,
}

impl PatchList {
    pub fn key_id_refs(&self) -> Vec<&[u8]> {
        crate::decode::collect_key_id_refs(self.snapshot.as_ref(), &self.patches)
    }
}

#[derive(Debug, Clone)]
pub enum PatchSnapshot {
    Owned(wa::SyncdSnapshot),
    Downloaded(wa::SyncdSnapshotOwnedView),
}

impl PatchSnapshot {
    pub fn version(&self) -> Option<u64> {
        match self {
            Self::Owned(snapshot) => snapshot.version.version,
            Self::Downloaded(snapshot) => snapshot.version().version,
        }
    }

    pub fn record_count(&self) -> usize {
        match self {
            Self::Owned(snapshot) => snapshot.records.len(),
            Self::Downloaded(snapshot) => snapshot.records().len(),
        }
    }
}

impl From<wa::SyncdSnapshot> for PatchSnapshot {
    fn from(snapshot: wa::SyncdSnapshot) -> Self {
        Self::Owned(snapshot)
    }
}

/// Per-collection error returned by the server inside a `<collection type="error">` node.
/// Matches WA Web's CollectionState enum (`GysEGRAXCvh.js:44755`).
#[derive(Debug, Clone)]
pub enum CollectionSyncError {
    /// 409: Version conflict — patches were applied concurrently.
    /// `has_more` indicates if there are more patches after resolving.
    Conflict { has_more: bool },
    /// 400 or 404: Unrecoverable server error.
    Fatal { code: u16, text: String },
    /// Any other error code: transient, can retry.
    Retry { code: u16, text: String },
}

impl std::fmt::Display for CollectionSyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict { has_more } => write!(f, "conflict (has_more={has_more})"),
            Self::Fatal { code, text } => write!(f, "fatal error {code}: {text}"),
            Self::Retry { code, text } => write!(f, "retryable error {code}: {text}"),
        }
    }
}

/// Parse an incoming app state collection node into a PatchList.
/// Node path: sync -> collection (attributes: name, has_more_patches)
pub fn parse_patch_list(node: &Node) -> Result<PatchList> {
    let collection = node
        .get_optional_child_by_tag(&["sync", "collection"]) // naive path descent
        .ok_or(PatchDecodeError::MissingSyncCollection)?;
    parse_single_collection(collection)
}

/// Zero-copy entry point for `parse_patch_list`.
///
/// The decoder hands the read loop a borrowed tree; deep-copying it here so the
/// owned parser could run cloned every patch blob in the response (megabytes on
/// a resume sync) only to decode each one and drop the copy. Everything this
/// path reads is either parsed out of a borrowed slice or copied into the
/// `PatchList` regardless, so it reads the borrowed tree directly.
pub fn parse_patch_list_ref(node: &NodeRef<'_>) -> Result<PatchList> {
    parse_sync_patch_list_ref(node).map(|(list, _)| list)
}

/// Parse a `<sync><collection ...>` response alongside the server's optional
/// `<collection version="...">` attribute so callers can detect non-empty
/// collections for which no snapshot was served.
pub fn parse_sync_patch_list_ref(node: &NodeRef<'_>) -> Result<(PatchList, Option<u64>)> {
    let collection = node
        .get_optional_child_by_tag(&["sync", "collection"]) // naive path descent
        .ok_or(PatchDecodeError::MissingSyncCollection)?;
    parse_single_collection_with_version_ref(collection)
}

/// Parse all `<collection>` children from a `<sync>` response into PatchLists.
/// Used for batched multi-collection IQ responses.
/// Tolerates both `<iq><sync>...</sync></iq>` and bare `<sync>...</sync>` roots.
///
/// Borrowed counterpart of [`parse_patch_lists`], for the same reason as
/// [`parse_patch_list_ref`].
pub fn parse_patch_lists_ref(node: &NodeRef<'_>) -> Result<Vec<PatchList>> {
    iter_sync_patch_lists_ref(node)?
        .map(|entry| entry.map(|(list, _)| list))
        .collect()
}

/// Borrowed counterpart of multi-collection sync parsing that preserves each
/// collection node's optional `version` attribute alongside its decoded [`PatchList`].
pub fn parse_sync_patch_lists_ref(node: &NodeRef<'_>) -> Result<Vec<(PatchList, Option<u64>)>> {
    iter_sync_patch_lists_ref(node)?.collect()
}

/// Decode collections in response order without an intermediate list.
pub fn iter_sync_patch_lists_ref(
    node: &NodeRef<'_>,
) -> Result<impl Iterator<Item = Result<(PatchList, Option<u64>)>>> {
    let sync_node = if node.tag == "sync" {
        node
    } else {
        node.get_optional_child("sync")
            .ok_or(PatchDecodeError::MissingSyncNode)?
    };

    Ok(sync_node
        .children()
        .unwrap_or_default()
        .iter()
        .filter(|c| c.tag == "collection")
        .map(parse_single_collection_with_version_ref))
}

pub fn parse_patch_lists(node: &Node) -> Result<Vec<PatchList>> {
    let sync_node = if node.tag == "sync" {
        node
    } else {
        node.get_optional_child("sync")
            .ok_or(PatchDecodeError::MissingSyncNode)?
    };

    let Some(children) = sync_node.children() else {
        return Ok(Vec::new());
    };

    children
        .iter()
        .filter(|c| c.tag == "collection")
        .map(parse_single_collection)
        .collect()
}

/// Parse a single `<collection>` node into a PatchList.
fn parse_single_collection(collection: &Node) -> Result<PatchList> {
    let mut ag = collection.attrs();
    let name_str = ag
        .optional_string("name")
        .ok_or(PatchDecodeError::MissingCollectionName)?
        .to_string();
    let has_more = ag.optional_bool("has_more_patches");

    // Check for per-collection error (WA Web: `3JJWKHeu5-P.js:54222-54254`)
    let col_type = ag.optional_string("type");
    let error = parse_collection_error(collection, col_type.as_deref());

    ag.finish()?;

    // snapshot (optional)
    let mut snapshot_ref = None;
    // A `<snapshot>` we cannot read is not the same as no snapshot. Dropping it
    // silently made the collection look like a bootstrap the server answered with
    // nothing, which is recorded as a synced empty collection -- after which it
    // never asks for the snapshot again and a non-genesis patch over its empty
    // ltHash is refused for good.
    let mut unreadable_snapshot = false;
    if let Some(snapshot_node) = collection.get_optional_child("snapshot") {
        match &snapshot_node.content {
            Some(wacore_binary::node::NodeContent::Bytes(raw)) => {
                match waproto::codec::external_blob_reference_decode(raw.as_slice()) {
                    Ok(ext_ref) => snapshot_ref = Some(ext_ref),
                    Err(_) => unreadable_snapshot = true,
                }
            }
            _ => unreadable_snapshot = true,
        }
    }
    let snapshot = None; // external only currently

    // patches list
    let children_ref = collection
        .get_optional_child("patches")
        .and_then(|n| n.children());
    let mut patches: Vec<wa::SyncdPatch> =
        Vec::with_capacity(children_ref.as_ref().map_or(0, |c| c.len()));
    if let Some(children) = children_ref {
        for child in children {
            if child.tag == "patch"
                && let Some(wacore_binary::node::NodeContent::Bytes(raw)) = &child.content
            {
                match waproto::codec::syncd_patch_decode(raw.as_slice()) {
                    Ok(p) => patches.push(p),
                    Err(e) => return Err(PatchDecodeError::UnmarshalPatch(e)),
                }
            }
        }
    }

    Ok(PatchList {
        name: WAPatchName::from_str(&name_str).unwrap_or(WAPatchName::Unknown),
        has_more_patches: has_more,
        patches,
        snapshot,
        snapshot_ref,
        error: error.or_else(|| {
            unreadable_snapshot.then(|| CollectionSyncError::Retry {
                code: 0,
                text: "unreadable snapshot reference".to_string(),
            })
        }),
    })
}

/// Parse per-collection error from `<collection type="error"><error code="..." text="..."/>`.
/// Returns `None` for successful collections.
fn parse_collection_error(
    collection: &Node,
    col_type: Option<&str>,
) -> Option<CollectionSyncError> {
    if col_type? != "error" {
        return None;
    }

    // Parse error details from child node, or fall back to a default retryable
    // error if the <error> child is missing/malformed.
    let (code, text) = if let Some(error_node) = collection.get_optional_child("error") {
        let mut error_attrs = error_node.attrs();
        let code_str = error_attrs.optional_string("code");
        let text = error_attrs
            .optional_string("text")
            .as_deref()
            .unwrap_or("")
            .to_string();
        let code: u16 = code_str.as_deref().unwrap_or("0").parse().unwrap_or(0);
        (code, text)
    } else {
        (0u16, "missing <error> child".to_string())
    };

    Some(match code {
        409 => CollectionSyncError::Conflict {
            has_more: collection.attrs().optional_bool("has_more_patches"),
        },
        400 | 404 => CollectionSyncError::Fatal { code, text },
        _ => CollectionSyncError::Retry { code, text },
    })
}

/// Borrowed counterpart of [`parse_single_collection`]. Kept as its own body
/// rather than generic over the two node types: the owned and borrowed trees
/// expose different attribute parsers and content enums, and the shared shape is
/// three field reads.
fn parse_single_collection_with_version_ref(
    collection: &NodeRef<'_>,
) -> Result<(PatchList, Option<u64>)> {
    let mut ag = collection.attrs();
    let name_str = ag
        .optional_string("name")
        .ok_or(PatchDecodeError::MissingCollectionName)?;
    let has_more = ag.optional_bool("has_more_patches");
    let server_version = ag
        .optional_string("version")
        .as_deref()
        .and_then(|s| s.parse::<u64>().ok());

    // Check for per-collection error (WA Web: `3JJWKHeu5-P.js:54222-54254`)
    let col_type = ag.optional_string("type");
    let error = parse_collection_error_ref(collection, col_type.as_deref());

    ag.finish()?;

    // snapshot (optional)
    let mut snapshot_ref = None;
    // See the sibling parser: an unreadable `<snapshot>` must not read as none.
    let mut unreadable_snapshot = false;
    if let Some(snapshot_node) = collection.get_optional_child("snapshot") {
        match snapshot_node
            .content_bytes()
            .map(waproto::codec::external_blob_reference_decode)
        {
            Some(Ok(ext_ref)) => snapshot_ref = Some(ext_ref),
            _ => unreadable_snapshot = true,
        }
    }
    let snapshot = None; // external only currently

    // patches list
    let children_ref = collection
        .get_optional_child("patches")
        .and_then(|n| n.children());
    let mut patches: Vec<wa::SyncdPatch> = Vec::with_capacity(children_ref.map_or(0, |c| c.len()));
    if let Some(children) = children_ref {
        for child in children {
            if child.tag == "patch"
                && let Some(raw) = child.content_bytes()
            {
                match waproto::codec::syncd_patch_decode(raw) {
                    Ok(p) => patches.push(p),
                    Err(e) => return Err(PatchDecodeError::UnmarshalPatch(e)),
                }
            }
        }
    }

    Ok((
        PatchList {
            name: WAPatchName::from_str(&name_str).unwrap_or(WAPatchName::Unknown),
            has_more_patches: has_more,
            patches,
            snapshot,
            snapshot_ref,
            error: error.or_else(|| {
                unreadable_snapshot.then(|| CollectionSyncError::Retry {
                    code: 0,
                    text: "unreadable snapshot reference".to_string(),
                })
            }),
        },
        server_version,
    ))
}

/// Borrowed counterpart of [`parse_collection_error`].
fn parse_collection_error_ref(
    collection: &NodeRef<'_>,
    col_type: Option<&str>,
) -> Option<CollectionSyncError> {
    if col_type? != "error" {
        return None;
    }

    // Parse error details from child node, or fall back to a default retryable
    // error if the <error> child is missing/malformed.
    let (code, text) = if let Some(error_node) = collection.get_optional_child("error") {
        let mut error_attrs = error_node.attrs();
        let code_str = error_attrs.optional_string("code");
        let text = error_attrs
            .optional_string("text")
            .as_deref()
            .unwrap_or("")
            .to_string();
        let code: u16 = code_str.as_deref().unwrap_or("0").parse().unwrap_or(0);
        (code, text)
    } else {
        (0u16, "missing <error> child".to_string())
    };

    Some(match code {
        409 => CollectionSyncError::Conflict {
            has_more: collection.attrs().optional_bool("has_more_patches"),
        },
        400 | 404 => CollectionSyncError::Fatal { code, text },
        _ => CollectionSyncError::Retry { code, text },
    })
}

#[cfg(test)]
// Fixtures encode protos the pinned `waproto::codec` wrappers don't cover; the
// binary-size reason for pinning them doesn't apply to test code.
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use wacore_binary::builder::NodeBuilder;
    use waproto::protobuf::Message;

    /// Every collection, in an order no caller uses, so the ranks and not the
    /// input decide the result.
    const SHUFFLED: [WAPatchName; 6] = [
        WAPatchName::RegularLow,
        WAPatchName::Unknown,
        WAPatchName::Regular,
        WAPatchName::CriticalBlock,
        WAPatchName::RegularHigh,
        WAPatchName::CriticalUnblockLow,
    ];

    /// The reservation order used to be "sorted by `as_str`", and the batched
    /// sync puts the collections on the wire in it, so it is pinned rather than
    /// left to whatever the ranks happen to say.
    #[test]
    fn reservation_rank_reproduces_as_str_order() {
        let mut ordered = SHUFFLED;
        ordered.sort_unstable_by_key(|name| name.reservation_rank());
        let names: Vec<&str> = ordered.iter().map(|name| name.as_str()).collect();

        assert_eq!(
            names,
            [
                "critical_block",
                "critical_unblock_low",
                "regular",
                "regular_high",
                "regular_low",
                "unknown",
            ]
        );

        let mut by_name: Vec<&str> = SHUFFLED.iter().map(|name| name.as_str()).collect();
        by_name.sort_unstable();
        assert_eq!(names, by_name, "the ranks are the `as_str` order");
    }

    /// Catalog growth must reach runtime parsing without a second name list.
    #[test]
    fn every_generated_collection_round_trips_through_sync() {
        for collection in crate::schemas::COLLECTIONS {
            let name = collection.as_str();
            let runtime = WAPatchName::from_str(name).unwrap();
            assert_ne!(runtime, WAPatchName::Unknown);
            assert_eq!(runtime.as_str(), name);
        }
    }

    /// Two collections sharing a rank would leave their relative order up to the
    /// caller, which is the cycle the shared order exists to rule out.
    #[test]
    fn every_collection_has_its_own_rank() {
        let mut ranks: Vec<u8> = crate::schemas::COLLECTIONS
            .iter()
            .map(|name| {
                name.as_str()
                    .parse::<WAPatchName>()
                    .unwrap()
                    .reservation_rank()
            })
            .collect();
        ranks.push(WAPatchName::Unknown.reservation_rank());
        let collection_count = ranks.len();
        ranks.sort_unstable();
        ranks.dedup();

        assert_eq!(ranks.len(), collection_count, "ranks collide");
        assert_eq!(
            ranks.last().copied().map(usize::from),
            Some(collection_count - 1),
            "the ranks cover the entire catalog and the fallback contiguously"
        );
    }

    /// Length-delimited field 1 announcing 5 bytes but carrying 1, so every
    /// protobuf decoder in the tests below fails deterministically.
    const TRUNCATED_PROTOBUF: [u8; 3] = [0x0A, 0x05, 0x01];

    fn patch_bytes(version: u64) -> Vec<u8> {
        waproto::codec::syncd_patch_to_vec(&{
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(version);
                proto
            });
            proto.snapshot_mac = Some(vec![0xAB; 32]);
            proto
        })
    }

    fn snapshot_ref_bytes(direct_path: &str) -> Vec<u8> {
        {
            let mut proto = wa::ExternalBlobReference::default();
            proto.direct_path = Some(direct_path.to_string());
            proto.file_size_bytes = Some(4096);
            proto
        }
        .encode_to_vec()
    }

    /// `<collection>` carrying a snapshot ref and two patches.
    fn full_collection() -> Node {
        NodeBuilder::new("collection")
            .attr("name", "regular")
            .attr("has_more_patches", "true")
            .children([
                NodeBuilder::new("snapshot")
                    .bytes(snapshot_ref_bytes("/appstate/snapshot.enc"))
                    .build(),
                NodeBuilder::new("patches")
                    .children([
                        NodeBuilder::new("patch").bytes(patch_bytes(1)).build(),
                        NodeBuilder::new("patch").bytes(patch_bytes(2)).build(),
                    ])
                    .build(),
            ])
            .build()
    }

    fn sync_node(collections: impl IntoIterator<Item = Node>) -> Node {
        NodeBuilder::new("sync").children(collections).build()
    }

    fn iq_with(collections: impl IntoIterator<Item = Node>) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "result")
            .children([sync_node(collections)])
            .build()
    }

    #[test]
    fn patch_name_roundtrips_every_wire_string() {
        for name in [
            WAPatchName::CriticalBlock,
            WAPatchName::CriticalUnblockLow,
            WAPatchName::RegularLow,
            WAPatchName::RegularHigh,
            WAPatchName::Regular,
        ] {
            assert_eq!(WAPatchName::from_str(name.as_str()), Ok(name));
        }
        assert_eq!(
            WAPatchName::from_str("something_new"),
            Ok(WAPatchName::Unknown)
        );
    }

    #[test]
    fn parse_patch_list_reads_name_patches_and_snapshot_ref() {
        let list = parse_patch_list(&iq_with([full_collection()])).expect("well-formed collection");

        assert_eq!(list.name, WAPatchName::Regular);
        assert!(list.has_more_patches);
        assert!(list.error.is_none());
        // Inline snapshots are never sent; only the external reference is parsed.
        assert!(list.snapshot.is_none());
        assert_eq!(
            list.snapshot_ref
                .as_ref()
                .and_then(|r| r.direct_path.as_deref()),
            Some("/appstate/snapshot.enc")
        );

        let versions: Vec<Option<u64>> = list
            .patches
            .iter()
            .map(|p| p.version.as_option().and_then(|v| v.version))
            .collect();
        assert_eq!(versions, vec![Some(1), Some(2)]);
    }

    /// Comparable summary of a PatchList: it has no `PartialEq`, and the point
    /// of the borrowed parser is that it produces the same thing as the owned
    /// one, field for field.
    fn summarize(list: &PatchList) -> String {
        format!(
            "{:?}|{}|{:?}|{:?}|{:?}|{:?}",
            list.name,
            list.has_more_patches,
            list.patches
                .iter()
                .map(|p| (
                    p.version.as_option().and_then(|v| v.version),
                    p.snapshot_mac.clone()
                ))
                .collect::<Vec<_>>(),
            list.snapshot.is_some(),
            list.snapshot_ref
                .as_ref()
                .map(|r| (r.direct_path.clone(), r.file_size_bytes)),
            list.error.as_ref().map(|e| e.to_string()),
        )
    }

    /// Every collection shape the two parsers can meet, so the differential
    /// tests below cover the snapshot ref, the patch blobs and each error class
    /// rather than only the happy path.
    fn every_collection_shape() -> Vec<Node> {
        vec![
            full_collection(),
            NodeBuilder::new("collection")
                .attr("name", "regular_high")
                .build(),
            NodeBuilder::new("collection")
                .attr("name", "collection_from_the_future")
                .build(),
            error_collection(Some(NodeBuilder::new("error").attr("code", "409").build())),
            error_collection(Some(
                NodeBuilder::new("error")
                    .attr("code", "404")
                    .attr("text", "not found")
                    .build(),
            )),
            error_collection(Some(
                NodeBuilder::new("error")
                    .attr("code", "500")
                    .attr("text", "internal")
                    .build(),
            )),
            error_collection(None),
            NodeBuilder::new("collection")
                .attr("name", "regular")
                .children([NodeBuilder::new("snapshot")
                    .bytes(TRUNCATED_PROTOBUF.to_vec())
                    .build()])
                .build(),
        ]
    }

    #[test]
    fn parse_patch_list_ref_matches_owned_path() {
        for collection in every_collection_shape() {
            let node = iq_with([collection]);
            let owned = parse_patch_list(&node).expect("owned parser accepts the shape");
            let borrowed =
                parse_patch_list_ref(&node.as_node_ref()).expect("borrowed parser agrees");
            assert_eq!(summarize(&owned), summarize(&borrowed));
        }
    }

    /// The two parsers must also agree on rejection, not just on results.
    #[test]
    fn parse_patch_list_ref_matches_owned_path_on_errors() {
        let cases = [
            NodeBuilder::new("iq").build(),
            iq_with([]),
            iq_with([NodeBuilder::new("collection")
                .attr("has_more_patches", "true")
                .build()]),
            iq_with([NodeBuilder::new("collection")
                .attr("name", "regular")
                .children([NodeBuilder::new("patches")
                    .children([NodeBuilder::new("patch")
                        .bytes(TRUNCATED_PROTOBUF.to_vec())
                        .build()])
                    .build()])
                .build()]),
        ];

        for node in cases {
            let owned = parse_patch_list(&node).expect_err("owned parser rejects");
            let borrowed =
                parse_patch_list_ref(&node.as_node_ref()).expect_err("borrowed parser rejects");
            assert_eq!(owned.to_string(), borrowed.to_string());
        }
    }

    #[test]
    fn parse_patch_list_defaults_missing_optional_fields() {
        let collection = NodeBuilder::new("collection")
            .attr("name", "critical_block")
            .build();
        let list = parse_patch_list(&iq_with([collection])).expect("name alone is enough");

        assert_eq!(list.name, WAPatchName::CriticalBlock);
        assert!(!list.has_more_patches);
        assert!(list.patches.is_empty());
        assert!(list.snapshot_ref.is_none());
        assert!(list.error.is_none());
    }

    #[test]
    fn parse_patch_list_maps_unknown_collection_name() {
        let collection = NodeBuilder::new("collection")
            .attr("name", "collection_from_the_future")
            .build();
        let list = parse_patch_list(&iq_with([collection])).expect("unknown names are tolerated");

        assert_eq!(list.name, WAPatchName::Unknown);
    }

    #[test]
    fn parse_patch_list_rejects_missing_sync_collection_path() {
        let err = parse_patch_list(&NodeBuilder::new("iq").build())
            .expect_err("no sync/collection to descend into");
        assert!(err.to_string().contains("missing sync/collection"));

        let err = parse_patch_list(&iq_with([]))
            .expect_err("a sync node without collections is still unusable here");
        assert!(err.to_string().contains("missing sync/collection"));
    }

    #[test]
    fn parse_single_collection_rejects_missing_name() {
        let collection = NodeBuilder::new("collection")
            .attr("has_more_patches", "true")
            .build();
        let err = parse_patch_list(&iq_with([collection]))
            .expect_err("a nameless collection cannot be routed anywhere");
        assert!(
            err.to_string()
                .contains("collection missing 'name' attribute")
        );
    }

    #[test]
    fn parse_single_collection_rejects_undecodable_patch() {
        let collection = NodeBuilder::new("collection")
            .attr("name", "regular")
            .children([NodeBuilder::new("patches")
                .children([
                    NodeBuilder::new("patch").bytes(patch_bytes(1)).build(),
                    NodeBuilder::new("patch")
                        .bytes(TRUNCATED_PROTOBUF.to_vec())
                        .build(),
                ])
                .build()])
            .build();

        let err = parse_patch_list(&iq_with([collection]))
            .expect_err("a garbled patch must not be silently dropped");
        assert!(err.to_string().contains("failed to unmarshal patch"));
    }

    #[test]
    fn parse_single_collection_skips_unusable_snapshot_nodes() {
        // Unlike patches, a snapshot that fails to decode is tolerated: the
        // caller falls back to applying patches from the current version.
        let collection = NodeBuilder::new("collection")
            .attr("name", "regular")
            .children([NodeBuilder::new("snapshot")
                .bytes(TRUNCATED_PROTOBUF.to_vec())
                .build()])
            .build();
        let list = parse_patch_list(&iq_with([collection])).expect("snapshot errors are tolerated");
        assert!(list.snapshot_ref.is_none());

        // A snapshot carrying a string instead of bytes is likewise ignored.
        let collection = NodeBuilder::new("collection")
            .attr("name", "regular")
            .children([NodeBuilder::new("snapshot")
                .string_content("not-bytes")
                .build()])
            .build();
        let list = parse_patch_list(&iq_with([collection])).expect("snapshot errors are tolerated");
        assert!(list.snapshot_ref.is_none());
    }

    #[test]
    fn parse_patch_lists_accepts_both_iq_and_bare_sync_roots() {
        let collections = || {
            [
                full_collection(),
                NodeBuilder::new("collection")
                    .attr("name", "regular_high")
                    .build(),
            ]
        };

        for root in [iq_with(collections()), sync_node(collections())] {
            let lists = parse_patch_lists(&root).expect("well-formed sync node");
            let names: Vec<WAPatchName> = lists.iter().map(|l| l.name).collect();
            assert_eq!(names, vec![WAPatchName::Regular, WAPatchName::RegularHigh]);
        }
    }

    #[test]
    fn parse_patch_lists_ref_matches_owned_path() {
        // Both accepted roots, and a childless sync, which returns empty rather
        // than erroring.
        let roots = [
            sync_node(every_collection_shape()),
            iq_with(every_collection_shape()),
            NodeBuilder::new("sync").build(),
        ];

        for root in roots {
            let owned = parse_patch_lists(&root).expect("owned parser accepts the root");
            let borrowed =
                parse_patch_lists_ref(&root.as_node_ref()).expect("borrowed parser agrees");
            assert_eq!(owned.len(), borrowed.len());
            for (o, b) in owned.iter().zip(borrowed.iter()) {
                assert_eq!(summarize(o), summarize(b));
            }
        }

        // A root with no sync node at all is rejected identically.
        let bare = NodeBuilder::new("iq").build();
        assert_eq!(
            parse_patch_lists(&bare).expect_err("owned").to_string(),
            parse_patch_lists_ref(&bare.as_node_ref())
                .expect_err("borrowed")
                .to_string()
        );
    }

    #[test]
    fn parse_patch_lists_ignores_non_collection_children() {
        let root = NodeBuilder::new("sync")
            .children([NodeBuilder::new("unexpected").build(), full_collection()])
            .build();
        let lists = parse_patch_lists(&root).expect("unknown siblings are skipped");
        assert_eq!(lists.len(), 1);
    }

    #[test]
    fn parse_patch_lists_rejects_missing_sync_node() {
        let err = parse_patch_lists(&NodeBuilder::new("iq").build())
            .expect_err("no sync node to read collections from");
        assert!(err.to_string().contains("missing sync node in response"));
    }

    #[test]
    fn parse_patch_lists_returns_empty_for_childless_sync() {
        let lists = parse_patch_lists(&NodeBuilder::new("sync").build())
            .expect("an empty sync node is not an error");
        assert!(lists.is_empty());
    }

    #[test]
    fn parse_patch_lists_propagates_a_single_bad_collection() {
        let root = sync_node([
            full_collection(),
            NodeBuilder::new("collection").build(), // no name
        ]);
        let err = parse_patch_lists(&root).expect_err("one bad collection fails the batch");
        assert!(
            err.to_string()
                .contains("collection missing 'name' attribute")
        );
    }

    fn error_collection(error_child: Option<Node>) -> Node {
        let mut children = Vec::new();
        children.extend(error_child);
        NodeBuilder::new("collection")
            .attr("name", "regular")
            .attr("type", "error")
            .attr("has_more_patches", "true")
            .children(children)
            .build()
    }

    fn parse_error(collection: Node) -> Option<CollectionSyncError> {
        parse_patch_list(&iq_with([collection]))
            .expect("an error collection still parses")
            .error
    }

    #[test]
    fn collection_error_409_becomes_conflict_carrying_has_more() {
        let error = parse_error(error_collection(Some(
            NodeBuilder::new("error").attr("code", "409").build(),
        )));
        assert!(matches!(
            error,
            Some(CollectionSyncError::Conflict { has_more: true })
        ));
    }

    #[test]
    fn collection_errors_400_and_404_are_fatal() {
        for code in ["400", "404"] {
            let error = parse_error(error_collection(Some(
                NodeBuilder::new("error")
                    .attr("code", code)
                    .attr("text", "bad request")
                    .build(),
            )));
            let Some(CollectionSyncError::Fatal { code: got, text }) = error else {
                panic!("expected a fatal error for code {code}, got {error:?}");
            };
            assert_eq!(got.to_string(), code);
            assert_eq!(text, "bad request");
        }
    }

    #[test]
    fn other_collection_errors_are_retryable() {
        let error = parse_error(error_collection(Some(
            NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "internal")
                .build(),
        )));
        assert!(matches!(
            error,
            Some(CollectionSyncError::Retry { code: 500, .. })
        ));
    }

    #[test]
    fn unparseable_error_codes_fall_back_to_retry() {
        // Missing child, missing code and a non-numeric code all land on the
        // same conservative "retry with code 0" answer.
        let cases = [
            (None, "missing <error> child"),
            (Some(NodeBuilder::new("error").build()), ""),
            (
                Some(
                    NodeBuilder::new("error")
                        .attr("code", "not-a-number")
                        .build(),
                ),
                "",
            ),
        ];

        for (child, expected_text) in cases {
            let error = parse_error(error_collection(child));
            let Some(CollectionSyncError::Retry { code, text }) = error else {
                panic!("expected a retryable error, got {error:?}");
            };
            assert_eq!(code, 0);
            assert_eq!(text, expected_text);
        }
    }

    #[test]
    fn non_error_collection_type_yields_no_error() {
        let collection = NodeBuilder::new("collection")
            .attr("name", "regular")
            .attr("type", "result")
            .children([NodeBuilder::new("error").attr("code", "500").build()])
            .build();
        // The `<error>` child only counts when the collection is typed as one.
        assert!(parse_error(collection).is_none());
    }

    #[test]
    fn collection_sync_error_display_names_each_variant() {
        assert_eq!(
            CollectionSyncError::Conflict { has_more: false }.to_string(),
            "conflict (has_more=false)"
        );
        assert_eq!(
            CollectionSyncError::Fatal {
                code: 404,
                text: "not found".to_string(),
            }
            .to_string(),
            "fatal error 404: not found"
        );
        assert_eq!(
            CollectionSyncError::Retry {
                code: 503,
                text: "try later".to_string(),
            }
            .to_string(),
            "retryable error 503: try later"
        );
    }
}
