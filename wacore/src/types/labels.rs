use serde::{Deserialize, Serialize};
use wacore_binary::Jid;
use waproto::whatsapp as wa;

/// `LabelEditAction.ListType` wire value for custom user-created lists.
const LIST_TYPE_NONE: i32 = 0;
const LIST_TYPE_CUSTOM: i32 = 5;
const META_AI_LIST_ID: &str = "__meta_ai_list__";

/// A chat label definition materialized from the `regular` app-state collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ChatLabel {
    pub id: String,
    pub name: String,
    pub color: Option<i32>,
    pub predefined_id: Option<i32>,
    pub order_index: Option<i32>,
    pub is_active: Option<bool>,
    /// Wire integer value of `LabelEditAction.ListType` (`5` = `CUSTOM`).
    pub list_type: Option<i32>,
    pub is_immutable: Option<bool>,
    pub mute_end_time_ms: Option<i64>,
    pub action_timestamp_ms: Option<i64>,
}

impl ChatLabel {
    /// Construct a `ChatLabel` definition.
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            color: None,
            predefined_id: None,
            order_index: None,
            is_active: None,
            list_type: None,
            is_immutable: None,
            mute_end_time_ms: None,
            action_timestamp_ms: None,
        }
    }

    /// Construct an active custom chat list with a caller-supplied ID.
    /// This sets the type and activity fields; it neither allocates nor validates
    /// the ID. IDs are account-wide upsert keys. For new lists, reserve positive
    /// decimal IDs and coordinate allocation across writers. Keep existing IDs
    /// unchanged when updating a definition.
    pub fn custom(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            list_type: Some(LIST_TYPE_CUSTOM),
            is_active: Some(true),
            ..Self::new(id, name)
        }
    }

    /// Returns `true` when this label represents a custom user-created label/list.
    ///
    /// Includes modern `ListType::CUSTOM` (`5`) entries as well as legacy/SDK-created
    /// labels that omit `type` and `predefined_id`, while excluding predefined/system
    /// lists (`UNREAD`, `GROUPS`, `FAVORITES`, `SERVER_ASSIGNED`, `META_AI_THREAD`, etc.).
    pub fn is_custom(&self) -> bool {
        if self.id == META_AI_LIST_ID {
            return false;
        }
        match self.list_type {
            Some(LIST_TYPE_CUSTOM) => true,
            None | Some(LIST_TYPE_NONE) => self.predefined_id.is_none(),
            Some(_) => false,
        }
    }

    /// Decode `list_type` as a known `LabelEditAction::ListType` variant, if recognized.
    pub fn list_type_enum(&self) -> Option<wa::sync_action_value::label_edit_action::ListType> {
        use waproto::protobuf::Enumeration as _;
        self.list_type
            .and_then(wa::sync_action_value::label_edit_action::ListType::from_i32)
    }
}

/// A chat-to-label association materialized from `label_jid` mutations in `regular`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ChatLabelMembership {
    pub label_id: String,
    pub chat_jid: Jid,
    pub action_timestamp_ms: Option<i64>,
}

impl ChatLabelMembership {
    /// Construct a `ChatLabelMembership`.
    pub fn new(label_id: impl Into<String>, chat_jid: Jid) -> Self {
        Self {
            label_id: label_id.into(),
            chat_jid,
            action_timestamp_ms: None,
        }
    }
}

/// Completeness and verified position of the persisted `regular` label projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ChatLabelsSyncState {
    /// No verified baseline exists for this device's label projection.
    ///
    /// Covers never-synced devices, already-paired stores predating label
    /// materialization, stood-down rebuilds, and snapshot requests that were not served.
    Uninitialized,
    /// A snapshot baseline landed (for example with `has_more_patches = true`),
    /// but the terminal page has not finished committing yet.
    Partial { version: u64 },
    /// The `regular` collection has reached a complete, verified baseline at `version`
    /// (including `version == 0` for a confirmed empty collection).
    Synced { version: u64 },
}

/// Consistent, per-device read view of chat labels and their memberships.
///
/// `Labels::view` / `AppSyncStore::read_chat_labels` populates this with
/// custom user-created labels and their memberships; `Labels::view_all` /
/// `AppSyncStore::read_all_chat_labels` populates it with every persisted
/// definition and membership (including predefined, favorites, and system lists).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ChatLabelsView {
    pub sync_state: ChatLabelsSyncState,
    pub labels: Vec<ChatLabel>,
    pub memberships: Vec<ChatLabelMembership>,
}

impl ChatLabelsView {
    /// Construct a `ChatLabelsView`.
    pub fn new(
        sync_state: ChatLabelsSyncState,
        labels: Vec<ChatLabel>,
        memberships: Vec<ChatLabelMembership>,
    ) -> Self {
        Self {
            sync_state,
            labels,
            memberships,
        }
    }

    /// Convenience constructor for an uninitialized view.
    pub fn uninitialized() -> Self {
        Self::new(ChatLabelsSyncState::Uninitialized, Vec::new(), Vec::new())
    }

    /// True when the label projection matches a complete, verified `regular` baseline.
    pub fn is_synced(&self) -> bool {
        matches!(self.sync_state, ChatLabelsSyncState::Synced { .. })
    }

    /// Verified `regular` collection version when [`Self::is_synced`] holds.
    pub fn verified_version(&self) -> Option<u64> {
        match self.sync_state {
            ChatLabelsSyncState::Synced { version } => Some(version),
            ChatLabelsSyncState::Uninitialized | ChatLabelsSyncState::Partial { .. } => None,
        }
    }

    /// Collection version carried by the projection (`Synced` or `Partial`), if any.
    pub fn version(&self) -> Option<u64> {
        match self.sync_state {
            ChatLabelsSyncState::Synced { version } | ChatLabelsSyncState::Partial { version } => {
                Some(version)
            }
            ChatLabelsSyncState::Uninitialized => None,
        }
    }

    /// True only when the server confirmed a complete empty collection (distinct from
    /// an uninitialized or incomplete rebuild).
    pub fn is_complete_empty(&self) -> bool {
        self.is_synced() && self.labels.is_empty() && self.memberships.is_empty()
    }

    /// Look up a label definition by ID.
    pub fn label(&self, label_id: &str) -> Option<&ChatLabel> {
        self.labels.iter().find(|label| label.id == label_id)
    }

    /// Iterate over chat JIDs currently associated with `label_id`.
    pub fn chats_for_label<'a>(&'a self, label_id: &'a str) -> impl Iterator<Item = &'a Jid> + 'a {
        self.memberships
            .iter()
            .filter(move |membership| membership.label_id == label_id)
            .map(|membership| &membership.chat_jid)
    }

    /// Return all labels in this view currently associated with `chat_jid`.
    pub fn labels_for_chat(&self, chat_jid: &Jid) -> Vec<&ChatLabel> {
        self.memberships
            .iter()
            .filter(|membership| &membership.chat_jid == chat_jid)
            .filter_map(|membership| self.label(&membership.label_id))
            .collect()
    }
}

/// Ordered delta extracted from validated `regular` label mutations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LabelMutationOp {
    UpsertLabel(ChatLabel),
    DeleteLabel { label_id: String },
    UpsertMembership(ChatLabelMembership),
    RemoveMembership { label_id: String, chat_jid: Jid },
}

/// Materialized label state update committed atomically with a `regular` collection write.
#[derive(Debug, Clone, Copy)]
pub struct LabelCommit<'a> {
    /// Replace the collection's materialized labels and memberships before applying `ops`
    /// (true on snapshot, snapshot recovery, and empty bootstrap confirmation).
    pub replace: bool,
    /// Ordered label and membership mutations derived from the committed batch.
    pub ops: &'a [LabelMutationOp],
}

fn heapsort_by<T>(slice: &mut [T], cmp: fn(&T, &T) -> std::cmp::Ordering) {
    let len = slice.len();
    if len < 2 {
        return;
    }
    for start in (0..len / 2).rev() {
        sift_down(slice, start, len, cmp);
    }
    for end in (1..len).rev() {
        slice.swap(0, end);
        sift_down(slice, 0, end, cmp);
    }
}

fn sift_down<T>(
    slice: &mut [T],
    mut root: usize,
    end: usize,
    cmp: fn(&T, &T) -> std::cmp::Ordering,
) {
    loop {
        let left = 2 * root + 1;
        if left >= end {
            return;
        }
        let mut swap = root;
        if cmp(&slice[swap], &slice[left]) == std::cmp::Ordering::Less {
            swap = left;
        }
        let right = left + 1;
        if right < end && cmp(&slice[swap], &slice[right]) == std::cmp::Ordering::Less {
            swap = right;
        }
        if swap == root {
            return;
        }
        slice.swap(root, swap);
        root = swap;
    }
}

fn cmp_chat_labels(a: &ChatLabel, b: &ChatLabel) -> std::cmp::Ordering {
    let ord = match (a.order_index, b.order_index) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    };
    if ord != std::cmp::Ordering::Equal {
        return ord;
    }
    match (a.id.parse::<i64>(), b.id.parse::<i64>()) {
        (Ok(x), Ok(y)) => x.cmp(&y).then_with(|| a.id.cmp(&b.id)),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => a.id.cmp(&b.id),
    }
}

fn cmp_chat_label_memberships(
    a: &ChatLabelMembership,
    b: &ChatLabelMembership,
) -> std::cmp::Ordering {
    a.label_id
        .cmp(&b.label_id)
        .then_with(|| a.chat_jid.user.cmp(&b.chat_jid.user))
        .then_with(|| a.chat_jid.server.cmp(&b.chat_jid.server))
        .then_with(|| a.chat_jid.agent.cmp(&b.chat_jid.agent))
        .then_with(|| a.chat_jid.device.cmp(&b.chat_jid.device))
}

fn cmp_str_ref(a: &&str, b: &&str) -> std::cmp::Ordering {
    (*a).cmp(*b)
}

/// Sort labels by optional `order_index` (`None` last), breaking ties with a
/// total order over label IDs (numeric IDs before non-numeric IDs, then lexical tie-break).
pub fn sort_chat_labels(labels: &mut [ChatLabel]) {
    heapsort_by(labels, cmp_chat_labels);
}

fn parse_membership(
    (label_id, chat_jid, action_timestamp_ms): (String, String, Option<i64>),
) -> Option<ChatLabelMembership> {
    let Ok(chat_jid) = chat_jid.parse::<Jid>() else {
        return None;
    };
    let mut membership = ChatLabelMembership::new(label_id, chat_jid);
    membership.action_timestamp_ms = action_timestamp_ms;
    Some(membership)
}

fn assemble_chat_labels_view(
    hash_state: Option<&crate::appstate::hash::HashState>,
    label_state: Option<(u64, bool)>,
    raw_labels: Vec<ChatLabel>,
    raw_memberships: Vec<(String, String, Option<i64>)>,
    custom_only: bool,
) -> ChatLabelsView {
    let (Some(hash_state), Some((label_version, label_complete))) = (hash_state, label_state)
    else {
        return ChatLabelsView::uninitialized();
    };
    if hash_state.version != label_version {
        return ChatLabelsView::uninitialized();
    }

    let mut labels: Vec<ChatLabel> = if custom_only {
        raw_labels
            .into_iter()
            .filter(ChatLabel::is_custom)
            .collect()
    } else {
        raw_labels
    };
    sort_chat_labels(&mut labels);

    let mut memberships: Vec<ChatLabelMembership> = if custom_only {
        let mut custom_ids: Vec<&str> = labels.iter().map(|label| label.id.as_str()).collect();
        heapsort_by(&mut custom_ids, cmp_str_ref);
        raw_memberships
            .into_iter()
            .filter(|(label_id, _, _)| custom_ids.binary_search(&label_id.as_str()).is_ok())
            .filter_map(parse_membership)
            .collect()
    } else {
        raw_memberships
            .into_iter()
            .filter_map(parse_membership)
            .collect()
    };
    heapsort_by(&mut memberships, cmp_chat_label_memberships);

    let sync_state = if !hash_state.mac_trust.is_mismatch_fatal()
        && hash_state.bootstrap.is_complete()
        && label_complete
    {
        ChatLabelsSyncState::Synced {
            version: hash_state.version,
        }
    } else {
        ChatLabelsSyncState::Partial {
            version: hash_state.version,
        }
    };

    ChatLabelsView::new(sync_state, labels, memberships)
}

/// Assemble a consistent [`ChatLabelsView`] of custom chat labels and their
/// memberships from persisted `regular` hash state, label completeness
/// metadata, and raw label/membership rows.
pub fn build_chat_labels_view(
    hash_state: Option<&crate::appstate::hash::HashState>,
    label_state: Option<(u64, bool)>,
    raw_labels: Vec<ChatLabel>,
    raw_memberships: Vec<(String, String, Option<i64>)>,
) -> ChatLabelsView {
    assemble_chat_labels_view(hash_state, label_state, raw_labels, raw_memberships, true)
}

/// Assemble a consistent [`ChatLabelsView`] of all persisted chat labels
/// (including predefined, favorites, and system lists) and all persisted
/// memberships from `regular` hash state, label completeness metadata, and
/// raw label/membership rows.
pub fn build_all_chat_labels_view(
    hash_state: Option<&crate::appstate::hash::HashState>,
    label_state: Option<(u64, bool)>,
    raw_labels: Vec<ChatLabel>,
    raw_memberships: Vec<(String, String, Option<i64>)>,
) -> ChatLabelsView {
    assemble_chat_labels_view(hash_state, label_state, raw_labels, raw_memberships, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_list_is_active_with_explicit_custom_type() {
        let label = ChatLabel::custom("42", "Work");
        assert_eq!(label.id, "42");
        assert_eq!(label.name, "Work");
        assert!(label.is_custom());
        assert_eq!(
            label.list_type_enum(),
            Some(wa::sync_action_value::label_edit_action::ListType::CUSTOM)
        );
        assert_eq!(label.is_active, Some(true));
        assert_eq!(label.color, None);
        assert_eq!(label.predefined_id, None);
        assert_eq!(label.order_index, None);
    }

    #[test]
    fn mixed_ids_sort_with_total_order_and_mac_mismatch_stays_partial() {
        let mut l2 = ChatLabel::new("2", "Two");
        l2.list_type = Some(5);
        l2.order_index = Some(1);
        let mut l10 = ChatLabel::new("10", "Ten");
        l10.list_type = Some(5);
        l10.order_index = Some(1);
        let mut l1a = ChatLabel::new("1a", "Alpha");
        l1a.list_type = Some(5);
        l1a.order_index = Some(1);

        let hash_state = crate::appstate::hash::HashState {
            version: 7,
            hash: crate::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
            bootstrap: crate::appstate::hash::CollectionBootstrap::Complete,
            mac_trust: crate::appstate::hash::MacTrust::MismatchFatal,
            ..Default::default()
        };
        let view = build_chat_labels_view(
            Some(&hash_state),
            Some((7, true)),
            vec![l1a, l10, l2],
            vec![("2".into(), "12025550111@s.whatsapp.net".into(), Some(42))],
        );
        assert_eq!(view.sync_state, ChatLabelsSyncState::Partial { version: 7 });
        assert!(!view.is_synced());
        assert_eq!(
            view.labels
                .iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>(),
            vec!["2", "10", "1a"]
        );
    }

    #[test]
    fn build_all_chat_labels_view_keeps_predefined_favorites_and_custom_with_same_version_semantics()
     {
        use waproto::whatsapp::sync_action_value::label_edit_action::ListType;

        let mut custom = ChatLabel::custom("5", "Work");
        custom.order_index = Some(3);

        let mut predefined_typed = ChatLabel::new("1", "New Customer");
        predefined_typed.predefined_id = Some(1);
        predefined_typed.list_type = Some(ListType::PREDEFINED as i32);
        predefined_typed.order_index = Some(1);

        let mut predefined_legacy = ChatLabel::new("2", "Pending Payment");
        predefined_legacy.predefined_id = Some(2);
        predefined_legacy.order_index = Some(2);

        let mut favorites = ChatLabel::new("3", "Favorites");
        favorites.list_type = Some(ListType::FAVORITES as i32);
        favorites.order_index = Some(0);

        let meta_ai = ChatLabel::new(META_AI_LIST_ID, "Meta AI");

        let hash_state = crate::appstate::hash::HashState {
            version: 9,
            hash: crate::appstate::hash::AppStateLtHash::from_bytes([3; 128]),
            bootstrap: crate::appstate::hash::CollectionBootstrap::Complete,
            mac_trust: crate::appstate::hash::MacTrust::Trusted,
            ..Default::default()
        };
        let raw_labels = vec![
            custom,
            predefined_typed,
            predefined_legacy,
            favorites,
            meta_ai,
        ];
        let raw_memberships = vec![
            ("5".into(), "12025550111@s.whatsapp.net".into(), Some(10)),
            ("1".into(), "12025550111@s.whatsapp.net".into(), Some(20)),
            ("2".into(), "12025550112@s.whatsapp.net".into(), Some(30)),
            ("3".into(), "12025550113@s.whatsapp.net".into(), Some(40)),
            ("99".into(), "12025550114@s.whatsapp.net".into(), Some(50)),
        ];

        let custom_view = build_chat_labels_view(
            Some(&hash_state),
            Some((9, true)),
            raw_labels.clone(),
            raw_memberships.clone(),
        );
        assert_eq!(custom_view.verified_version(), Some(9));
        assert_eq!(
            custom_view
                .labels
                .iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>(),
            vec!["5"]
        );
        assert_eq!(custom_view.memberships.len(), 1);
        assert_eq!(custom_view.memberships[0].label_id, "5");

        let all_view = build_all_chat_labels_view(
            Some(&hash_state),
            Some((9, true)),
            raw_labels,
            raw_memberships,
        );
        assert_eq!(all_view.verified_version(), Some(9));
        assert_eq!(
            all_view
                .labels
                .iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>(),
            vec!["3", "1", "2", "5", META_AI_LIST_ID]
        );
        assert_eq!(all_view.memberships.len(), 5);
        assert_eq!(
            all_view.label("3").and_then(|l| l.list_type_enum()),
            Some(ListType::FAVORITES)
        );
        assert_eq!(all_view.label("1").and_then(|l| l.predefined_id), Some(1));
        assert_eq!(all_view.label("2").and_then(|l| l.predefined_id), Some(2));

        let mismatch = build_all_chat_labels_view(
            Some(&hash_state),
            Some((8, true)),
            vec![ChatLabel::custom("5", "Work")],
            Vec::new(),
        );
        assert_eq!(mismatch, ChatLabelsView::uninitialized());
    }
}
