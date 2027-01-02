mod contact_mapping;
pub mod preparation;
pub use contact_mapping::pn_for_lid_chat_pair;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use async_lock::Mutex;
use async_trait::async_trait;
use thiserror::Error;

use crate::appstate::expand_app_state_keys;
use crate::appstate::hash::HashState;
use crate::appstate::hash::generate_index_mac;
use crate::appstate::keys::{AppStateKeyVersions, ExpandedAppStateKeys};
use crate::appstate::patch_decode::{CollectionSyncError, PatchList, PatchSnapshot, WAPatchName};
use crate::appstate::processor::AppStateMutationMAC;
use crate::store::traits::{AppStateCommit, AppStateSyncKey, Backend, WasaAppStateRevision};
use crate::types::byte_roles::AppStateKeyId;
use crate::types::labels::{ChatLabel, ChatLabelMembership, LabelCommit, LabelMutationOp};
use waproto::whatsapp as wa;

// Re-export Mutation from appstate for convenience
pub use crate::appstate::Mutation;

/// Decoded mutations whose app-state cursor has committed.
///
/// These records retain protocol order. A later patch failure can return the
/// committed prefix in [`CommittedMutationsError`].
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct AppStateDelta {
    mutations: Vec<Mutation>,
}

impl AppStateDelta {
    pub fn mutations(&self) -> &[Mutation] {
        &self.mutations
    }

    pub fn into_mutations(self) -> Vec<Mutation> {
        self.mutations
    }

    pub fn len(&self) -> usize {
        self.mutations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.mutations.is_empty()
    }
}

#[derive(Error)]
#[error("{source}")]
/// An error after earlier mutations in the same collection were committed.
///
/// Callers must dispatch the returned mutations even though a later patch
/// failed. The state is the cursor that was committed with those mutations.
pub struct CommittedMutationsError {
    mutations: AppStateDelta,
    state: HashState,
    collection: WAPatchName,
    #[source]
    source: AppStateProcessingError,
}

impl std::fmt::Debug for CommittedMutationsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommittedMutationsError")
            .field("mutations", &self.mutations.len())
            .field("state", &self.state)
            .field("collection", &self.collection)
            .field("source", &self.source)
            .finish()
    }
}

impl CommittedMutationsError {
    /// Split the committed work from the error that stopped the next patch.
    pub fn into_parts(
        self,
    ) -> (
        AppStateDelta,
        HashState,
        WAPatchName,
        AppStateProcessingError,
    ) {
        (self.mutations, self.state, self.collection, self.source)
    }
}

#[derive(Error)]
#[error("{source}")]
/// An error after earlier collections in a batch were committed.
///
/// Callers must consume the returned results even though a later collection
/// failed. The source may itself be a [`CommittedMutationsError`].
pub struct CommittedPatchListsError {
    results: Vec<(AppStateDelta, HashState, PatchList)>,
    #[source]
    source: AppStateProcessingError,
}

impl std::fmt::Debug for CommittedPatchListsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommittedPatchListsError")
            .field("results", &self.results.len())
            .field("source", &self.source)
            .finish()
    }
}

impl CommittedPatchListsError {
    /// Split the committed collection results from the later error.
    pub fn into_parts(
        self,
    ) -> (
        Vec<(AppStateDelta, HashState, PatchList)>,
        AppStateProcessingError,
    ) {
        (self.results, self.source)
    }
}

fn committed_mutations_error(
    source: AppStateProcessingError,
    mutations: Vec<Mutation>,
    state: &HashState,
    collection: WAPatchName,
) -> AppStateProcessingError {
    if mutations.is_empty() {
        source
    } else {
        CommittedMutationsError {
            mutations: AppStateDelta { mutations },
            state: state.clone(),
            collection,
            source,
        }
        .into()
    }
}

/// Ownership token for one prepared directory commit. The last
/// strong clone dropping fires completion, including clones held
/// by a backend worker that outlives a cancelled caller future
/// (for example a SQLite `spawn_blocking` write admitted before
/// the cancellation). Holders that detach the write must clone
/// this into the worker; the processor holds one clone for the
/// whole commit future, so dropping the lease before submission
/// or on failure is always safe and releases waiters promptly.
#[derive(Clone)]
pub struct DirectoryCommitLease {
    inner: Arc<DirectoryCommitLeaseInner>,
}

struct DirectoryCommitLeaseInner {
    done: event_listener::Event,
}

impl DirectoryCommitLease {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(DirectoryCommitLeaseInner {
                done: event_listener::Event::new(),
            }),
        }
    }

    pub fn downgrade(&self) -> DirectoryCommitLeaseWeak {
        DirectoryCommitLeaseWeak {
            inner: Arc::downgrade(&self.inner),
        }
    }
}

impl Default for DirectoryCommitLease {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DirectoryCommitLeaseInner {
    fn drop(&mut self) {
        self.done.notify(usize::MAX);
    }
}

/// Weak view of a [`DirectoryCommitLease`] for slot-side tracking:
/// active while any prepared-write owner still holds the lease.
#[derive(Clone)]
pub struct DirectoryCommitLeaseWeak {
    inner: std::sync::Weak<DirectoryCommitLeaseInner>,
}

impl DirectoryCommitLeaseWeak {
    pub fn is_active(&self) -> bool {
        self.inner.strong_count() > 0
    }

    pub fn is_same(&self, other: &Self) -> bool {
        std::sync::Weak::ptr_eq(&self.inner, &other.inner)
    }

    /// Wait until the last strong lease holder drops.
    pub async fn wait(&self) {
        let Some(lease) = self.inner.upgrade() else {
            return;
        };
        // Register first, then release our own strong clone: held
        // over the await it would be the last owner preventing the
        // very drop that fires completion. Any later drop of the
        // last other owner notifies the registered listener.
        let listener = lease.done.listen();
        drop(lease);
        listener.await;
    }
}

/// A prepared business directory and the attempt identity its preparation
/// opened. The processor publishes exactly this attempt after the commit
/// carrying `bytes` succeeds, so a delayed completion from a retired sync
/// task cannot publish over a newer attempt. `lease` is held by the
/// prepared write until its backend worker drops it.
pub struct PreparedBusinessAssignments {
    pub bytes: Vec<u8>,
    pub attempt: u64,
    pub replace: bool,
    pub lease: Option<DirectoryCommitLease>,
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
/// Persists mutation-derived state that must not lag its app-state cursor.
///
/// The processor calls this hook before committing the cursor for a patch,
/// snapshot, or snapshot recovery. A hook error leaves that cursor unchanged
/// so the mutation can be replayed.
///
/// The business directory hook only prepares bytes. The processor passes
/// them into the same backend commit as the cursor itself (see
/// `AppSyncStore::commit_app_state_with_directory`), so a failed cursor
/// commit cannot leave an unreadable-as-committed or ahead-of-cursor
/// directory behind, and a later unrelated patch cannot strand it.
pub trait AppStateMutationPersistence: crate::sync_marker::MaybeSendSync {
    /// Materialize verified business assignments for the commit that
    /// follows. `None` means this batch does not touch the directory.
    /// `state` is the cursor state the prepared directory belongs to.
    async fn prepare_business_assignments(
        &self,
        _mutations: &[Mutation],
        _replace: bool,
        _state: &HashState,
    ) -> crate::store::error::Result<Option<PreparedBusinessAssignments>> {
        Ok(None)
    }

    /// Like [`Self::prepare_business_assignments`], plus the number of
    /// mutations already committed ahead of this segment in the combined
    /// batch the caller will dispatch. A snapshot followed by patches
    /// dispatches as one batch, so resolutions prepared for this segment
    /// belong at `delivery_offset` plus their segment-local positions.
    /// The default drops the offset, preserving the single-segment
    /// contract for adapters that keep no dispatch-time proof.
    async fn prepare_business_assignments_at(
        &self,
        mutations: &[Mutation],
        replace: bool,
        state: &HashState,
        _delivery_offset: u32,
    ) -> crate::store::error::Result<Option<PreparedBusinessAssignments>> {
        self.prepare_business_assignments(mutations, replace, state)
            .await
    }

    /// Advance the dispatch-time proof identity to the committed prefix
    /// `(version, total)`. The processor calls this after a segment commit
    /// succeeds, for every segment once a batch has prepared a directory,
    /// including segments that prepare none themselves. A segment whose
    /// preparation or commit failed is never confirmed, so an error
    /// dispatch still answers at the last confirmed prefix.
    async fn confirm_business_assignments(&self, _version: u64, _total: u32) {}

    /// Publish a replacement prepared by [`Self::prepare_business_assignments`]
    /// once the regular cursor has committed. `attempt` is the identity the
    /// preparation returned; only that attempt may publish.
    async fn publish_business_replacement(&self, _attempt: u64) {}

    /// Persist the complete status privacy action, including unknown modes.
    async fn persist_status_privacy(
        &self,
        action: &wa::sync_action_value::StatusPrivacyAction,
    ) -> crate::store::error::Result<()>;

    /// Persist validated pnForLidChat pairs before advancing the collection cursor.
    /// The default preserves compatibility with status-privacy-only adapters.
    async fn persist_lid_pn_mappings(
        &self,
        _mappings: Vec<(String, String)>,
    ) -> crate::store::error::Result<()> {
        Ok(())
    }
    /// Persist LID/PN observations from validated contact SETs before advancing the cursor.
    async fn persist_contact_lid_pn_mappings(
        &self,
        _mappings: Vec<(String, String)>,
    ) -> crate::store::error::Result<()> {
        Ok(())
    }

    /// Persist validated `wasa_root_secret` mutations before advancing the collection cursor.
    /// The default preserves compatibility with adapters that ignore WASA root secrets.
    async fn persist_wasa_root_secrets(
        &self,
        _updates: Vec<WasaRootMutation>,
    ) -> crate::store::error::Result<()> {
        Ok(())
    }

    /// Persist the disable-link-previews preference from a `regular`
    /// mutation before advancing the collection cursor. The default
    /// preserves compatibility with adapters that do not project it.
    async fn persist_link_previews_disabled(
        &self,
        _disabled: bool,
        _at_ms: i64,
    ) -> crate::store::error::Result<()> {
        Ok(())
    }

    /// Persist the primary's link-preview feature bits from a
    /// `primary_feature` mutation before advancing the collection cursor.
    /// The default preserves compatibility with adapters that do not
    /// project them.
    async fn persist_primary_link_preview_flags(
        &self,
        _link_preview: bool,
        _hq_thumbnail: bool,
        _at_ms: i64,
    ) -> crate::store::error::Result<()> {
        Ok(())
    }
}

/// The mutation-persistence hook that persists nothing: the default
/// [`AppStateProcessor`] parameter, for processors built without a hook.
pub struct NoAppStateMutationPersistence;

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl AppStateMutationPersistence for NoAppStateMutationPersistence {
    async fn persist_status_privacy(
        &self,
        _action: &wa::sync_action_value::StatusPrivacyAction,
    ) -> crate::store::error::Result<()> {
        Ok(())
    }
}

pub struct WasaRootMutation {
    pub bot: wacore_binary::Jid,
    pub revision: WasaAppStateRevision,
    pub action: wa::sync_action_value::WASARootSecretAction,
}

/// Return a complete `status_privacy` SET action with a mode.
///
/// Missing modes and other mutation indexes are not valid audience updates.
pub fn status_privacy_action(
    mutation: &Mutation,
) -> Option<&wa::sync_action_value::StatusPrivacyAction> {
    if mutation.operation != wa::syncd_mutation::SyncdOperation::Set
        || mutation.index.as_slice() != [crate::appstate::schemas::STATUS_PRIVACY.name]
    {
        return None;
    }
    mutation
        .action_value
        .as_ref()?
        .status_privacy
        .as_option()
        .filter(|action| action.mode.is_some())
}

/// The disable-link-previews preference from a SET mutation, with the
/// sync timestamp that established it. A missing flag is not a choice to
/// report or persist.
pub fn link_previews_disabled_action(mutation: &Mutation) -> Option<(bool, i64)> {
    if mutation.operation != wa::syncd_mutation::SyncdOperation::Set
        || mutation.index.as_slice() != [crate::appstate::schemas::DISABLE_LINK_PREVIEWS.name]
    {
        return None;
    }
    let disabled = mutation
        .action_value
        .as_ref()?
        .privacy_setting_disable_link_previews_action
        .as_option()?
        .is_previews_disabled?;
    let at_ms = mutation
        .action_value
        .as_ref()
        .and_then(|value| value.timestamp)
        .unwrap_or(0);
    Some((disabled, at_ms))
}

/// The newest preference write in a batch by sync timestamp. A batch can
/// carry the same setting more than once (snapshot plus patch segments,
/// recovery replays), and list order is not timestamp order, so the last
/// entry is not necessarily the newest choice.
pub fn latest_link_previews_disabled(mutations: &[Mutation]) -> Option<(bool, i64)> {
    mutations
        .iter()
        .filter_map(link_previews_disabled_action)
        .max_by_key(|(_, at_ms)| *at_ms)
}

/// The newest primary flag write in a batch by sync timestamp, for the
/// same reason as [`latest_link_previews_disabled`].
pub fn latest_primary_link_preview_flags(mutations: &[Mutation]) -> Option<(bool, bool, i64)> {
    mutations
        .iter()
        .filter_map(primary_link_preview_flags_action)
        .max_by_key(|(_, _, at_ms)| *at_ms)
}

/// Link-preview support bits from a `primary_feature` SET mutation, with
/// the sync timestamp of the flag list.
pub fn primary_link_preview_flags_action(mutation: &Mutation) -> Option<(bool, bool, i64)> {
    if mutation.operation != wa::syncd_mutation::SyncdOperation::Set
        || mutation.index.as_slice() != [crate::appstate::schemas::PRIMARY_FEATURE.name]
    {
        return None;
    }
    let flags = &mutation
        .action_value
        .as_ref()?
        .primary_feature
        .as_option()?
        .flags;
    let at_ms = mutation
        .action_value
        .as_ref()
        .and_then(|value| value.timestamp)
        .unwrap_or(0);
    Some((
        flags.iter().any(|flag| flag == "link_preview"),
        flags.iter().any(|flag| flag == "link_preview_hq_thumbnail"),
        at_ms,
    ))
}

/// Extract a validated `wasa_root_secret` SET action along with the bot JID it targets.
pub fn wasa_root_secret_action(
    m: &Mutation,
) -> Option<(
    wacore_binary::Jid,
    &wa::sync_action_value::WASARootSecretAction,
)> {
    let [command, bot] = m.index.as_slice() else {
        return None;
    };
    if command != crate::appstate::schemas::WASA_ROOT_SECRET.name
        || m.operation != wa::syncd_mutation::SyncdOperation::Set
    {
        return None;
    }
    let bot_jid: wacore_binary::Jid = bot.parse().ok()?;
    if bot_jid.server != wacore_binary::Server::Bot || bot_jid.user.is_empty() {
        return None;
    }
    let action = m
        .action_value
        .as_ref()?
        .wasa_root_secret_action
        .as_option()?;
    Some((bot_jid.to_non_ad(), action))
}

fn ordered_wasa_root_mutations(mutations: &[Mutation], version: u64) -> Vec<WasaRootMutation> {
    let mut bots = HashSet::new();
    let mut updates: Vec<_> = mutations
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(index, mutation)| {
            let (bot, action) = wasa_root_secret_action(mutation)?;
            // A snapshot at this version describes the same final root state as
            // the last patch mutation for this bot. Earlier aliases of the same
            // bot still need their own position when a write fails mid-patch.
            let revision = if bots.insert(bot.clone()) {
                WasaAppStateRevision::complete(version)
            } else {
                WasaAppStateRevision::mutation(version, index as u64)
            };
            Some(WasaRootMutation {
                bot,
                revision,
                action: action.clone(),
            })
        })
        .collect();
    updates.reverse();
    updates
}

/// Extract ordered chat label definitions and membership operations from
/// validated `regular` app-state mutations.
#[inline(never)]
pub fn extract_label_ops(mutations: &[Mutation]) -> Vec<LabelMutationOp> {
    use waproto::protobuf::Enumeration as _;

    let mut ops = Vec::new();
    for m in mutations {
        if m.operation != wa::syncd_mutation::SyncdOperation::Set {
            continue;
        }
        let action_timestamp_ms = m.action_value.as_ref().and_then(|v| v.timestamp);
        match m.index.as_slice() {
            [kind, label_id]
                if kind == crate::appstate::schemas::LABEL_EDIT.name && !label_id.is_empty() =>
            {
                let Some(action) = m
                    .action_value
                    .as_ref()
                    .and_then(|v| v.label_edit_action.as_option())
                else {
                    continue;
                };
                if action.deleted == Some(true) {
                    ops.push(LabelMutationOp::DeleteLabel {
                        label_id: label_id.clone(),
                    });
                } else {
                    let mut label = ChatLabel::new(
                        label_id.clone(),
                        action.name.as_deref().unwrap_or_default().to_string(),
                    );
                    label.color = action.color;
                    label.predefined_id = action.predefined_id;
                    label.order_index = action.order_index;
                    label.is_active = action.is_active;
                    label.list_type = action.r#type.map(|t| t.to_i32());
                    label.is_immutable = action.is_immutable;
                    label.mute_end_time_ms = action.mute_end_time_ms;
                    label.action_timestamp_ms = action_timestamp_ms;
                    ops.push(LabelMutationOp::UpsertLabel(label));
                }
            }
            [kind, label_id, chat_jid]
                if kind == crate::appstate::schemas::LABEL_JID.name && !label_id.is_empty() =>
            {
                let Ok(chat_jid) = chat_jid.parse::<wacore_binary::Jid>() else {
                    continue;
                };
                let Some(action) = m
                    .action_value
                    .as_ref()
                    .and_then(|v| v.label_association_action.as_option())
                else {
                    continue;
                };
                if action.labeled.unwrap_or(false) {
                    let mut membership = ChatLabelMembership::new(label_id.clone(), chat_jid);
                    membership.action_timestamp_ms = action_timestamp_ms;
                    ops.push(LabelMutationOp::UpsertMembership(membership));
                } else {
                    ops.push(LabelMutationOp::RemoveMembership {
                        label_id: label_id.clone(),
                        chat_jid,
                    });
                }
            }
            _ => {}
        }
    }
    ops
}

fn regular_label_commit<'a>(
    collection_name: &str,
    replace: bool,
    ops: &'a [LabelMutationOp],
) -> Option<LabelCommit<'a>> {
    (collection_name == WAPatchName::Regular.as_str()).then_some(LabelCommit { replace, ops })
}

/// Index MAC carried by a mutation's record, if present.
fn mutation_index_mac(m: &wa::SyncdMutation) -> Option<&[u8]> {
    m.record.as_option()?.index.as_option()?.blob.as_deref()
}

/// A mutation's index MAC as the fixed-size HMAC-SHA256 array; `None` for a
/// missing OR malformed (non-32-byte) blob. A malformed MAC could never match a
/// stored row, so dropping it from the batch lookup is equivalent to the miss
/// the lookup would return anyway.
fn mutation_index_mac_array(m: &wa::SyncdMutation) -> Option<IndexMac> {
    mutation_index_mac(m).and_then(|b| b.try_into().ok())
}

/// An appstate mutation index MAC: a full HMAC-SHA256 output, so always 32
/// bytes. Inline (`Copy`) so batch lookups sort/hash flat arrays with zero
/// per-MAC heap allocations.
pub type IndexMac = [u8; 32];

/// Distinct index MACs of a patch's mutations, feeding the batched
/// previous-value-MAC backend lookup. Both callers pass the result straight to a
/// `get_mutation_macs` HashMap fetch, so the order is unspecified.
///
/// Small patches dedup with a linear scan; larger patches sort + dedup the
/// inline arrays in place. Either way the only allocation is the returned `Vec`
/// itself: the comparator touches contiguous 32-byte elements without repeatedly
/// traversing the boxed record/index/blob `MessageField` chain.
pub fn collect_unique_index_macs(mutations: &[wa::SyncdMutation]) -> Vec<IndexMac> {
    if mutations.len() <= MAC_DEDUP_SCAN_LIMIT {
        let mut out: Vec<IndexMac> = Vec::with_capacity(mutations.len());
        for m in mutations {
            if let Some(mac) = mutation_index_mac_array(m)
                && !out.contains(&mac)
            {
                out.push(mac);
            }
        }
        return out;
    }

    let mut macs: Vec<IndexMac> = Vec::with_capacity(mutations.len());
    macs.extend(mutations.iter().filter_map(mutation_index_mac_array));
    macs.sort_unstable();
    macs.dedup();
    macs
}

#[derive(Error)]
#[non_exhaustive]
pub enum AppStatePreparationErrorKind {
    #[error("{0}")]
    Validation(#[source] crate::appstate::validation::ValidationError),
    #[error("{0}")]
    SnapshotIntegrity(#[source] crate::appstate::validation::ValidationError),
    #[error("{0}")]
    ExternalBlob(#[source] ExternalBlobError),
    #[error("download external snapshot for {name:?}")]
    DownloadSnapshot {
        name: WAPatchName,
        #[source]
        source: ExternalBlobError,
    },
    #[error("decode external snapshot for {name:?}")]
    DecodeSnapshot {
        name: WAPatchName,
        #[source]
        source: waproto::protobuf::DecodeError,
    },
    #[error("download external mutations for {name:?} v{version}")]
    DownloadMutations {
        name: WAPatchName,
        version: u64,
        #[source]
        source: ExternalBlobError,
    },
    #[error("decode external mutations for {name:?} v{version}")]
    DecodeMutations {
        name: WAPatchName,
        version: u64,
        #[source]
        source: waproto::protobuf::DecodeError,
    },
}

debug_as_display!(AppStatePreparationErrorKind);

pub struct AppStatePreparationError(Box<AppStatePreparationErrorKind>);

impl AppStatePreparationError {
    pub fn new(kind: AppStatePreparationErrorKind) -> Self {
        Self(Box::new(kind))
    }

    pub fn kind(&self) -> &AppStatePreparationErrorKind {
        &self.0
    }

    pub fn into_kind(self) -> AppStatePreparationErrorKind {
        *self.0
    }

    pub fn validation_error(&self) -> Option<&crate::appstate::validation::ValidationError> {
        match self.kind() {
            AppStatePreparationErrorKind::Validation(error)
            | AppStatePreparationErrorKind::SnapshotIntegrity(error) => Some(error),
            _ => None,
        }
    }
}

impl From<crate::appstate::validation::ValidationError> for AppStatePreparationError {
    fn from(error: crate::appstate::validation::ValidationError) -> Self {
        Self::new(AppStatePreparationErrorKind::Validation(error))
    }
}

impl From<ExternalBlobError> for AppStatePreparationError {
    fn from(error: ExternalBlobError) -> Self {
        Self::new(AppStatePreparationErrorKind::ExternalBlob(error))
    }
}

impl std::fmt::Display for AppStatePreparationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        display_error_chain(&*self.0, formatter)
    }
}

debug_as_display!(AppStatePreparationError);

impl std::error::Error for AppStatePreparationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.0)
    }
}

#[derive(Error)]
#[non_exhaustive]
pub enum AppStateProcessingErrorKind {
    #[error("{0}")]
    Preparation(#[source] AppStatePreparationError),
    #[error("{0}")]
    Store(#[source] crate::store::error::StoreError),
    #[error("{0}")]
    Sync(#[source] AppStateSyncError),
    #[error("{0}")]
    AppState(#[source] crate::appstate::AppStateError),
    #[error("{0}")]
    CommittedMutations(#[source] CommittedMutationsError),
    #[error("{0}")]
    CommittedPatchLists(#[source] CommittedPatchListsError),
}

debug_as_display!(AppStateProcessingErrorKind);

pub struct AppStateProcessingError(Box<AppStateProcessingErrorKind>);

impl AppStateProcessingError {
    pub fn new(kind: AppStateProcessingErrorKind) -> Self {
        Self(Box::new(kind))
    }

    pub fn kind(&self) -> &AppStateProcessingErrorKind {
        &self.0
    }

    pub fn into_kind(self) -> AppStateProcessingErrorKind {
        *self.0
    }

    pub fn preparation_error(&self) -> Option<&AppStatePreparationError> {
        match self.kind() {
            AppStateProcessingErrorKind::Preparation(error) => Some(error),
            _ => None,
        }
    }
}

macro_rules! processing_error_from {
    ($($source:ty => $variant:ident),+ $(,)?) => {
        $(impl From<$source> for AppStateProcessingError {
            fn from(error: $source) -> Self {
                Self::new(AppStateProcessingErrorKind::$variant(error))
            }
        })+
    };
}

processing_error_from!(
    AppStatePreparationError => Preparation,
    crate::store::error::StoreError => Store,
    AppStateSyncError => Sync,
    crate::appstate::AppStateError => AppState,
    CommittedMutationsError => CommittedMutations,
    CommittedPatchListsError => CommittedPatchLists,
);

impl std::fmt::Display for AppStateProcessingError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        display_error_chain(&*self.0, formatter)
    }
}

fn display_error_chain(
    error: &(dyn std::error::Error + 'static),
    formatter: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    write!(formatter, "{error}")?;
    if formatter.alternate() {
        let mut source = error.source();
        for _ in 0..16 {
            let Some(cause) = source else { return Ok(()) };
            write!(formatter, ": {cause}")?;
            source = cause.source();
        }
        if source.is_some() {
            formatter.write_str(": ...")?;
        }
    }
    Ok(())
}

debug_as_display!(AppStateProcessingError);

impl std::error::Error for AppStateProcessingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.0)
    }
}

/// Mutation count at or below which [`collect_unique_index_macs`] dedups with a
/// linear scan instead of a sort; above it the sort wins despite allocating
/// every MAC before deduping.
const MAC_DEDUP_SCAN_LIMIT: usize = 64;

// Only one owner holds the collection state across snapshot and patch phases.
// Their futures borrow this small state instead of embedding each other's locals.
struct PatchListProgress {
    state: HashState,
    committed_state: HashState,
    new_mutations: Vec<Mutation>,
    /// A segment of this list prepared a business directory. From then
    /// on every committed segment confirms the batch prefix identity,
    /// including segments that prepare no directory themselves.
    business_batch_active: bool,
}

/// Validate collection metadata before admitting external downloads.
/// Large lists belong on a blocking worker, as in [`AppStateProcessor::prepare_patch_list`].
#[inline(never)]
pub fn validate_patch_list_metadata(pl: &PatchList) -> Result<(), AppStatePreparationError> {
    #[cfg(all(test, not(target_arch = "wasm32")))]
    prepared_validation_tests::METADATA_VALIDATION_CALLS.with(|calls| calls.set(calls.get() + 1));
    let name = pl.name;
    // Validate the untrusted protobuf boundary before handing references to a
    // downloader or advancing any collection state.
    let collection = name.as_str();
    if let Some(reference) = &pl.snapshot_ref {
        crate::appstate::validation::validate_external_reference(collection, reference)?;
    }
    if let Some(snapshot) = &pl.snapshot {
        validate_snapshot_for_processing(collection, snapshot)?;
    }
    for patch in &pl.patches {
        crate::appstate::validation::validate_patch(collection, patch)?;
    }
    Ok(())
}

#[inline(never)]
fn validate_snapshot_for_processing(
    collection: &str,
    snapshot: &PatchSnapshot,
) -> Result<(), AppStatePreparationError> {
    let result = match snapshot {
        PatchSnapshot::Owned(snapshot) => {
            crate::appstate::validation::validate_snapshot(collection, snapshot)
        }
        PatchSnapshot::Downloaded(snapshot) => {
            crate::appstate::validation::validate_snapshot_view(collection, snapshot.view())
        }
    };
    result.map_err(|error| {
        if matches!(
            error.metric.as_deref(),
            Some("MISSING_SNAPSHOT_MAC" | "MISSING_SNAPSHOT_KEY_ID")
        ) {
            AppStatePreparationError::new(AppStatePreparationErrorKind::SnapshotIntegrity(error))
        } else {
            error.into()
        }
    })
}

#[cfg(test)]
fn download_external_blobs(
    pl: &mut PatchList,
    download: &BlobDownloadFn<'_>,
) -> Result<(), AppStatePreparationError> {
    validate_patch_list_metadata(pl)?;
    decode_external_blobs(pl, download, BlobValidation::Validate)
}

/// Whether a patch is the last page of its patch list, so applying it
/// completes the collection bootstrap.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PatchPagePosition {
    More,
    Final,
}

/// Whether external-blob decoding also runs the mutation validation pass.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BlobValidation {
    Validate,
    Skip,
}

#[inline(never)]
fn decode_external_blobs(
    pl: &mut PatchList,
    download: &BlobDownloadFn<'_>,
    validation: BlobValidation,
) -> Result<(), AppStatePreparationError> {
    let name = pl.name;
    let collection = name.as_str();
    if pl.snapshot.is_none()
        && let Some(ext) = &pl.snapshot_ref
    {
        let data = download(ext).map_err(|source| {
            AppStatePreparationError::new(AppStatePreparationErrorKind::DownloadSnapshot {
                name,
                source,
            })
        })?;
        let snapshot = wa::SyncdSnapshotOwnedView::decode(data).map_err(|source| {
            AppStatePreparationError::new(AppStatePreparationErrorKind::DecodeSnapshot {
                name,
                source,
            })
        })?;
        let snapshot = PatchSnapshot::Downloaded(snapshot);
        if validation == BlobValidation::Validate {
            validate_snapshot_for_processing(collection, &snapshot)?;
        }
        pl.snapshot = Some(snapshot);
    }

    for patch in &mut pl.patches {
        if let Some(ext) = patch.external_mutations.as_option() {
            let v = patch
                .version
                .as_option()
                .and_then(|x| x.version)
                .unwrap_or(0);
            let data = download(ext).map_err(|source| {
                AppStatePreparationError::new(AppStatePreparationErrorKind::DownloadMutations {
                    name,
                    version: v,
                    source,
                })
            })?;
            let ext_mutations =
                waproto::codec::syncd_mutations_decode(&data).map_err(|source| {
                    AppStatePreparationError::new(AppStatePreparationErrorKind::DecodeMutations {
                        name,
                        version: v,
                        source,
                    })
                })?;
            if validation == BlobValidation::Validate {
                for mutation in &ext_mutations.mutations {
                    crate::appstate::validation::validate_mutation(collection, mutation)?;
                }
            }
            patch.mutations = ext_mutations.mutations;
            // The validated external arm omits exitCode.
            patch.exit_code = waproto::protobuf::MessageField::none();
            // Consumed: the reference is what marks a patch as still external,
            // so leaving it would make the next pass (`missing_key_ids_after_inline`
            // runs before `process_one_patch_list`) download and decode the
            // blob — routinely multi-MB — a second time.
            patch.external_mutations = waproto::protobuf::MessageField::none();
        }
    }
    if validation == BlobValidation::Validate {
        crate::appstate::validation::validate_no_duplicate_patch_version(
            pl.patches.iter().filter_map(|patch| patch.version.version),
        )?;
    }
    Ok(())
}

/// An owned collection whose wire metadata has been checked before downloads.
///
/// The private fields prevent replacing or mutating the checked protobufs before
/// preparation. Metadata failures travel with their original collection so batch
/// processing can retain its existing per-collection error policy.
///
/// ```compile_fail
/// use wacore::appstate::patch_decode::PatchList;
/// use wacore::appstate_sync::MetadataValidatedPatchList;
/// fn forge(list: PatchList) -> MetadataValidatedPatchList {
///     MetadataValidatedPatchList { list, error: None }
/// }
/// ```
#[derive(Debug)]
pub struct MetadataValidatedPatchList {
    list: PatchList,
    error: Option<AppStatePreparationError>,
}
impl MetadataValidatedPatchList {
    /// Validate an owned list. Large collections belong on a blocking worker.
    pub fn validate(list: PatchList) -> Self {
        let error = if list.error.is_none() {
            validate_patch_list_metadata(&list).err()
        } else {
            None
        };
        Self { list, error }
    }
    pub fn list(&self) -> &PatchList {
        &self.list
    }
    pub fn can_download(&self) -> bool {
        self.error.is_none() && self.list.error.is_none()
    }
}

/// A collection whose wire metadata and downloaded content have been checked.
/// Owns preparation failures so batched callers can preserve per-collection policy.
#[derive(Debug)]
pub struct PreparedPatchList {
    list: PatchList,
    error: Option<AppStatePreparationError>,
}
impl PreparedPatchList {
    pub fn list(&self) -> &PatchList {
        &self.list
    }
    pub fn is_ready(&self) -> bool {
        self.error.is_none() && self.list.error.is_none()
    }
}

#[derive(Error)]
#[non_exhaustive]
pub enum ExternalBlobError {
    #[error("external blob has no directPath")]
    MissingDirectPath,
    #[error("external blob not pre-downloaded: {0}")]
    NotPrefetched(String),
    #[error("{0}")]
    Download(#[source] Box<dyn std::error::Error + Send + Sync>),
}

debug_as_display!(ExternalBlobError);

impl ExternalBlobError {
    pub fn download(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Download(Box::new(error))
    }
}

/// External-blob resolver as a trait object, so the large download/decode/apply
/// bodies below instantiate once instead of per closure type. Returns `Bytes`
/// so a resolver serving from a prefetch map hands out a refcount instead of
/// copying the blob.
pub type BlobDownloadFn<'a> = dyn Fn(&wa::ExternalBlobReference) -> Result<bytes::Bytes, ExternalBlobError>
    + Send
    + Sync
    + 'a;

/// Reason a SyncdSnapshotRecovery payload was refused.
#[derive(Error)]
#[non_exhaustive]
pub enum SnapshotRecoveryError {
    #[error("snapshot recovery names no collection")]
    MissingCollectionName,
    #[error("snapshot recovery is for {found}, not the {expected} that was asked for")]
    CollectionMismatch { found: String, expected: String },
    #[error("snapshot recovery for {collection} carries no version")]
    MissingVersion { collection: String },
    #[error("snapshot recovery for {collection} carries no ltHash")]
    MissingLtHash { collection: String },
    #[error("snapshot recovery for {collection} carries a {actual}-byte ltHash, not 128")]
    InvalidLtHashLength { collection: String, actual: usize },
    #[error("recovery record {record_index} of {collection} carries no key id")]
    MissingRecordKeyId {
        collection: String,
        record_index: usize,
    },
    #[error("recovery record {record_index} of {collection} carries no value")]
    MissingRecordValue {
        collection: String,
        record_index: usize,
    },
    #[error("recovery record {record_index} of {collection} carries no action value")]
    MissingRecordActionValue {
        collection: String,
        record_index: usize,
    },
    #[error("recovery record {record_index} of {collection} carries no MAC")]
    MissingRecordMac {
        collection: String,
        record_index: usize,
    },
    #[error("recovery record {record_index} of {collection} carries a {actual}-byte MAC, not 32")]
    InvalidRecordMacLength {
        collection: String,
        record_index: usize,
        actual: usize,
    },
    #[error("recovery record {record_index} of {collection} carries no index")]
    MissingRecordIndex {
        collection: String,
        record_index: usize,
    },
    #[error("recovery record {record_index} of {collection} has an unreadable index: {error}")]
    UnreadableRecordIndex {
        collection: String,
        record_index: usize,
        error: String,
    },
    #[error("recovery record {record_index} of {collection} carries an empty index")]
    EmptyRecordIndex {
        collection: String,
        record_index: usize,
    },
}

impl std::fmt::Debug for SnapshotRecoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AppStateSyncError {
    #[error("app state key not found: {0}")]
    KeyNotFound(String),
    #[error("{0}")]
    Store(#[from] crate::store::error::StoreError),
    #[error("{0}")]
    SnapshotRecovery(#[from] SnapshotRecoveryError),
    #[error("external blob was not resolved")]
    ExternalBlobNotResolved,
    #[error("no app state sync key available")]
    NoSyncKeyAvailable,
    #[error("{0}")]
    AppState(#[from] crate::appstate::AppStateError),
}

/// One outstanding ask, and the id the answer will carry back.
///
/// The id is what lets a reply that cannot be decoded still be recognised as
/// the answer to a request: the collection name is inside the payload, so a
/// truncated or corrupt one names nothing.
struct RecoveryRequest {
    asked_at: crate::time::Instant,
    request_id: Option<String>,
    /// Set once an answer carrying this id has been taken up, so a repeat of
    /// that answer is refused before it costs a decode.
    answering: bool,
    /// The caller's monotonic connection generation when the ask was made.
    /// It stops an older sender from replacing a newer request, since the
    /// marker survives a reconnect. It does not decide whether a reply applies:
    /// the phone answers whenever it answers, often to a connection or a
    /// process that never made the ask, and the version check in
    /// [`AppStateProcessor::apply_snapshot_recovery`] is what keeps a late
    /// answer from rolling a collection back.
    generation: u64,
}

/// What became of a collection the primary sent back.
///
/// Discarding is neither a failure nor a success, and a caller that could not
/// tell the two apart would log a recovery that did not happen.
#[derive(Debug)]
pub enum RecoveryOutcome {
    /// The collection was replaced; these are its records.
    Applied(AppStateDelta),
    /// The collection had already moved past what the primary offered, so it was
    /// left alone.
    Stale { held: u64, offered: u64 },
    /// The caller stopped standing behind the write before it began, so nothing
    /// was touched.
    Retired,
}

/// Which ask, if any, a recovery reply answers.
///
/// Three answers rather than an `Option`, because "nothing asked for this" and
/// "this is a copy of an answer already being handled" now lead to opposite
/// ends: the first is decoded and applied if it moves the collection forward,
/// the second is refused before it costs a decode.
#[derive(Debug, PartialEq, Eq)]
pub enum RecoveryClaim {
    /// The reply answers this outstanding ask, now claimed for it.
    Claimed(String),
    /// The ask this id was made under is already being answered by another
    /// copy of the reply.
    AlreadyAnswering(String),
    /// No outstanding ask carries this id: a reply to an ask made by an earlier
    /// process, to one a newer ask has since replaced, or to none at all.
    Unrequested,
}

/// App-state sync processor. Generic over the mutation-persistence hook so
/// the hook is statically dispatched: the set of hooks in a binary is finite
/// and known at compile time, unlike `backend`/`runtime`, which are the host
/// boundary and stay trait objects.
pub struct AppStateProcessor<P = NoAppStateMutationPersistence> {
    pub backend: Arc<dyn Backend>,
    pub runtime: Arc<dyn crate::runtime::Runtime>,
    mutation_persistence: Option<Arc<P>>,
    /// Expanded app-state keys, keyed by the raw key id: the lookup runs once
    /// per mutation, and a base64 key meant encoding (and allocating) the id for
    /// every one of them.
    key_cache: Arc<Mutex<KeyCache>>,
    /// Collections a recovery has been asked of the primary for.
    ///
    /// Held here rather than beside the connection because it has to outlive the
    /// sync that raised it: the phone answers whenever it answers, and by then
    /// the run that asked is long over. What each entry carries, and why, is on
    /// [`RecoveryRequest`].
    recovery_requested: Arc<Mutex<HashMap<String, RecoveryRequest>>>,
}

impl<P> Clone for AppStateProcessor<P> {
    fn clone(&self) -> Self {
        Self {
            backend: self.backend.clone(),
            runtime: self.runtime.clone(),
            mutation_persistence: self.mutation_persistence.clone(),
            key_cache: self.key_cache.clone(),
            recovery_requested: self.recovery_requested.clone(),
        }
    }
}

/// Expanded app-state keys, bounded and keyed by raw key id.
///
/// An expanded key is a pure function of the bytes stored under its id, and
/// those change only when a key share stores another key there; the share then
/// empties this ([`AppStateProcessor::clear_key_cache`]). Otherwise the only
/// reason to drop an entry is memory, so a small capacity is the whole bound
/// this needs: entries survive reconnects (a reconnect used to empty the
/// map, paying a backend read plus an HKDF expansion again for keys that had not
/// changed), and an account that references many distinct key ids over a long
/// connection still cannot grow it without limit.
///
/// [`CAPACITY`](Self::CAPACITY) is well above what a sync touches — WA Web sends
/// a handful of key ids per collection — so eviction is the pathological case,
/// not the steady state, and oldest-first is enough: an evicted key costs one
/// backend read to come back.
#[derive(Default)]
struct KeyCache {
    keys: HashMap<AppStateKeyId, AppStateKeyVersions>,
    /// Insertion order, oldest first. Only ids currently in `keys`.
    order: VecDeque<AppStateKeyId>,
    /// Moves on every clear, so a read that began before one cannot put what it
    /// saw back afterwards.
    epoch: u64,
}

impl KeyCache {
    const CAPACITY: usize = 32;

    fn get(&self, key_id: &AppStateKeyId) -> Option<AppStateKeyVersions> {
        self.keys.get(key_id).cloned()
    }

    fn insert(&mut self, key_id: AppStateKeyId, expanded: AppStateKeyVersions) {
        if self.keys.insert(key_id.clone(), expanded).is_none() {
            self.order.push_back(key_id);
            while self.order.len() > Self::CAPACITY
                && let Some(oldest) = self.order.pop_front()
            {
                self.keys.remove(&oldest);
            }
        }
    }

    fn len(&self) -> usize {
        self.keys.len()
    }
}

impl AppStateProcessor {
    /// Create a processor without a mutation persistence hook.
    ///
    /// This preserves the original processor contract. Mutations are returned
    /// to the caller, but mutation-derived state is not persisted separately.
    pub fn new(backend: Arc<dyn Backend>, runtime: Arc<dyn crate::runtime::Runtime>) -> Self {
        Self {
            runtime,
            backend,
            mutation_persistence: None,
            key_cache: Arc::new(Mutex::new(KeyCache::default())),
            recovery_requested: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl<P: AppStateMutationPersistence> AppStateProcessor<P> {
    /// Install durable storage for mutation-derived state, replacing any
    /// hook this processor already carries.
    ///
    /// Hook failures stop the affected cursor from advancing. Earlier work may
    /// still be returned through [`CommittedMutationsError`] or
    /// [`CommittedPatchListsError`].
    pub fn with_mutation_persistence<Q: AppStateMutationPersistence>(
        self,
        persistence: Arc<Q>,
    ) -> AppStateProcessor<Q> {
        AppStateProcessor {
            backend: self.backend,
            runtime: self.runtime,
            mutation_persistence: Some(persistence),
            key_cache: self.key_cache,
            recovery_requested: self.recovery_requested,
        }
    }

    /// Like [`Self::with_mutation_persistence`], for a hook whose presence
    /// is decided at runtime: `None` leaves the processor hookless while
    /// keeping one concrete processor type for both branches.
    pub fn with_optional_mutation_persistence<Q: AppStateMutationPersistence>(
        self,
        persistence: Option<Arc<Q>>,
    ) -> AppStateProcessor<Q> {
        AppStateProcessor {
            backend: self.backend,
            runtime: self.runtime,
            mutation_persistence: persistence,
            key_cache: self.key_cache,
            recovery_requested: self.recovery_requested,
        }
    }

    async fn persist_mutation_effects(
        &self,
        replace: bool,
        collection: &str,
        state: &HashState,
        mutations: &[Mutation],
        delivery_offset: u32,
    ) -> Result<Option<PreparedBusinessAssignments>, crate::store::error::StoreError> {
        let Some(persistence) = self.mutation_persistence.as_ref() else {
            return Ok(None);
        };
        if let Some(action) = mutations.iter().rev().find_map(status_privacy_action) {
            persistence.persist_status_privacy(action).await?;
        }
        if let Some((disabled, at_ms)) = latest_link_previews_disabled(mutations) {
            persistence
                .persist_link_previews_disabled(disabled, at_ms)
                .await?;
        }
        if let Some((link_preview, hq_thumbnail, at_ms)) =
            latest_primary_link_preview_flags(mutations)
        {
            persistence
                .persist_primary_link_preview_flags(link_preview, hq_thumbnail, at_ms)
                .await?;
        }
        contact_mapping::persist(persistence.as_ref(), collection, mutations).await?;
        let directory = if collection == WAPatchName::Regular.as_str()
            && (replace
                || mutations.iter().any(|m| {
                    m.index.first().is_some_and(|k| {
                        k == crate::appstate::schemas::AGENT.name
                            || k == crate::appstate::schemas::CHAT_ASSIGNMENT.name
                    })
                })) {
            persistence
                .prepare_business_assignments_at(mutations, replace, state, delivery_offset)
                .await?
        } else {
            None
        };
        if collection == WAPatchName::RegularHigh.as_str() {
            let updates = ordered_wasa_root_mutations(mutations, state.version);
            if !updates.is_empty() {
                persistence.persist_wasa_root_secrets(updates).await?;
            }
        }
        Ok(directory)
    }

    /// Confirm one committed segment as the dispatchable business prefix.
    /// Only called once a batch prepared a directory, so collections and
    /// batches without assignments pay nothing here.
    async fn confirm_business_prefix(&self, version: u64, total: usize) {
        if let Some(persistence) = self.mutation_persistence.as_ref() {
            persistence
                .confirm_business_assignments(version, u32::try_from(total).unwrap_or(u32::MAX))
                .await;
        }
    }

    /// Commit one cursor change. With a prepared business directory the
    /// backend writes it in the same atomic unit; without one the existing
    /// commit futures run unchanged, with no extra allocation.
    fn commit_with_directory<'a>(
        &'a self,
        name: &'a str,
        state: HashState,
        commit: AppStateCommit<'a>,
        label_commit: Option<LabelCommit<'a>>,
        directory: Option<PreparedBusinessAssignments>,
    ) -> crate::runtime::BoxFuture<'a, Result<(), crate::store::error::StoreError>> {
        match directory {
            Some(prepared) => Box::pin(async move {
                let result = self
                    .backend
                    .commit_app_state_with_directory_and_lease(
                        name,
                        state,
                        commit,
                        label_commit,
                        Some(crate::store::traits::DirectoryWrite {
                            bytes: prepared.bytes,
                            lease: prepared.lease,
                        }),
                    )
                    .await;
                // No reconcile on error here: a failed commit may follow
                // an earlier successful one whose mutations are still
                // owed ordered dispatch, and reloading the live view
                // now would advance its dispatch watermark past them
                // and suppress their events. The client layer
                // reconciles after that dispatch completes (or, when
                // no dispatch is owed, before propagating).
                if result.is_ok()
                    && prepared.replace
                    && let Some(persistence) = self.mutation_persistence.as_ref()
                {
                    persistence
                        .publish_business_replacement(prepared.attempt)
                        .await;
                }
                result
            }),
            None => match commit {
                AppStateCommit::Patch {
                    removed_index_macs,
                    added,
                } => self.backend.commit_patch_with_labels(
                    name,
                    state,
                    removed_index_macs,
                    added,
                    label_commit,
                ),
                AppStateCommit::Snapshot { mutation_macs } => {
                    self.backend
                        .commit_snapshot_batch(name, state, mutation_macs, label_commit)
                }
                AppStateCommit::Version => {
                    self.backend
                        .set_version_with_labels(name, state, label_commit)
                }
            },
        }
    }

    /// How long one outstanding request suppresses another for the same
    /// collection.
    ///
    /// Nothing rate-limits the escalation on its own: both call sites reach it
    /// on every failed apply, and the retry machinery re-runs those applies
    /// across rounds and again after a reconnect. Each request asks the primary
    /// to serialize and send a whole collection, so a stuck collection would
    /// have the phone rebuilding it in a loop.
    ///
    /// Bounded on both sides by what has to happen inside it. Longer than the
    /// reply takes -- WA Web waits 60s for one -- and shorter than the retry
    /// budget that produces the asks, or the escalation would fire once and
    /// never again: the sync retries at 1, 2, 4, 8, 16, 32, 64 and 128 seconds,
    /// so a window of 300s covers every one of them and the loop exits at 255s
    /// with the first request still unanswered and nothing left to re-ask.
    /// At 120s the rounds at 127s and 255s cross it, so a phone that stays
    /// silent is asked again within the same stuck sync rather than after some
    /// unrelated trigger.
    const RECOVERY_REQUEST_TTL: core::time::Duration = core::time::Duration::from_secs(120);

    /// How long a request that is *being answered* survives instead.
    ///
    /// The window above is sized for a phone that never replied. Once a reply
    /// has been taken up, a replacement ask would be sent while its answer is
    /// already being applied, and a repeat of that answer would no longer be
    /// recognised as one and would cost a decode of its own. An answer can
    /// legitimately take far longer than the ask's own window -- waiting its
    /// turn behind other replies, the key repair, and then the collection
    /// reservation, which waits up to 450 seconds on its own.
    ///
    /// Measured from the claim, not from the ask: expiry is lazy, so a phone
    /// that answers long after the window closed still claims successfully, and
    /// a ceiling counted from `asked_at` would already be spent the moment the
    /// handler took the reply up.
    ///
    /// Still an upper bound rather than none: a task that dies without ending
    /// its claim would otherwise keep the collection from ever being asked
    /// about again.
    const RECOVERY_ANSWER_TTL: core::time::Duration = core::time::Duration::from_secs(900);

    /// Records that the primary is being asked for this collection, answering
    /// whether the request is a new one.
    ///
    /// `false` means one is already outstanding and the caller should not send:
    /// the reply that is already coming answers this ask too.
    pub async fn mark_recovery_requested(&self, collection: &str) -> bool {
        self.mark_recovery_requested_on_generation(collection, 0)
            .await
    }

    /// Records the caller's connection generation for response validation.
    pub async fn mark_recovery_requested_on_generation(
        &self,
        collection: &str,
        generation: u64,
    ) -> bool {
        self.mark_recovery_request(collection, generation, None)
            .await
    }

    /// Records the id and generation atomically before a peer send.
    pub async fn mark_recovery_requested_with_id(
        &self,
        collection: &str,
        generation: u64,
        request_id: &str,
    ) -> bool {
        self.mark_recovery_request(collection, generation, Some(request_id))
            .await
    }

    async fn mark_recovery_request(
        &self,
        collection: &str,
        generation: u64,
        request_id: Option<&str>,
    ) -> bool {
        let mut outstanding = self.recovery_requested.lock().await;
        if let Some(request) = outstanding.get(collection)
            && (request.generation > generation
                || (request.generation == generation
                    && request.asked_at.elapsed()
                        < if request.answering {
                            Self::RECOVERY_ANSWER_TTL
                        } else {
                            Self::RECOVERY_REQUEST_TTL
                        }))
        {
            return false;
        }
        outstanding.insert(
            collection.to_string(),
            RecoveryRequest {
                asked_at: crate::time::Instant::now(),
                request_id: request_id.map(str::to_string),
                answering: false,
                generation,
            },
        );
        true
    }

    /// How many recovery requests are outstanding, for the memory report.
    pub async fn outstanding_recovery_requests(&self) -> usize {
        self.recovery_requested.lock().await.len()
    }

    /// Records the id the primary's answer will carry.
    ///
    /// Set before the send, like the marker itself: the id is minted by the
    /// caller rather than by the send, and a reply that beats the send's return
    /// would otherwise find the request recorded with no id at all -- which is
    /// unrecognisable, and so unable to free the ask it answers.
    pub async fn note_recovery_request_id(&self, collection: &str, request_id: &str) {
        if let Some(request) = self.recovery_requested.lock().await.get_mut(collection) {
            request.request_id = Some(request_id.to_string());
        }
    }

    /// The collection an answer's id was asked about, claimed for this answer.
    ///
    /// The payload names a collection too, and that name is the reply's own
    /// claim about itself; this is what the ask actually was. Comparing the two
    /// is what stops a reply carrying one collection's id and another's name
    /// from overwriting a collection nobody asked about.
    ///
    /// Claiming rather than reading, because one ask has one answer: a response
    /// repeating the result, or a second copy arriving before the first is
    /// consumed, would otherwise each inflate and decode a whole collection
    /// against the same request. `None` once it is claimed, and every path that
    /// ends an answer removes the request outright.
    pub async fn claim_recovery_request_by_id(&self, request_id: &str) -> Option<String> {
        self.claim_recovery_request_with_generation_by_id(request_id)
            .await
            .map(|(name, _)| name)
    }

    /// Claims a reply together with its request generation, before decoding.
    ///
    /// The reply path no longer compares the generation (see
    /// `RecoveryRequest`) and claims through [`Self::claim_recovery_reply`];
    /// this stays for callers outside this crate.
    pub async fn claim_recovery_request_with_generation_by_id(
        &self,
        request_id: &str,
    ) -> Option<(String, u64)> {
        let mut outstanding = self.recovery_requested.lock().await;
        let (name, request) = outstanding
            .iter_mut()
            .find(|(_, request)| request.request_id.as_deref() == Some(request_id))?;
        if request.answering {
            return None;
        }
        request.answering = true;
        // The clock restarts here, because from here the entry is protecting a
        // handler rather than recording an unanswered ask -- and a reply can
        // arrive long after the ask's own window closed.
        request.asked_at = crate::time::Instant::now();
        Some((name.clone(), request.generation))
    }

    /// [`Self::claim_recovery_request_by_id`], telling a reply nobody here is
    /// waiting for apart from a copy of an answer already being handled.
    ///
    /// The difference matters because an unrequested reply is no longer
    /// ignored: the primary answers late and in bursts, to asks this process
    /// may never have made, and any of those answers can be the one that moves
    /// a stuck collection forward. A repeat of an answer in progress cannot be,
    /// since the first copy is already on its way to the same version.
    pub async fn claim_recovery_reply(&self, request_id: &str) -> RecoveryClaim {
        let mut outstanding = self.recovery_requested.lock().await;
        let Some((name, request)) = outstanding
            .iter_mut()
            .find(|(_, request)| request.request_id.as_deref() == Some(request_id))
        else {
            return RecoveryClaim::Unrequested;
        };
        if request.answering {
            return RecoveryClaim::AlreadyAnswering(name.clone());
        }
        request.answering = true;
        // Restarted for the reason given in
        // `claim_recovery_request_with_generation_by_id`.
        request.asked_at = crate::time::Instant::now();
        RecoveryClaim::Claimed(name.clone())
    }

    /// Ends an answer for `collection`, releasing the ask it settled.
    ///
    /// The ask made under `request_id` goes, and so does any other ask for the
    /// collection that nothing is answering yet: a reply that reached the apply
    /// has settled the question that ask raised, whether it was applied or
    /// found behind, and a marker left standing would suppress the next
    /// escalation for the rest of the window. An ask another reply has already
    /// claimed is left to that reply, which ends it itself.
    pub async fn end_recovery_answer(&self, collection: &str, request_id: Option<&str>) -> bool {
        let mut outstanding = self.recovery_requested.lock().await;
        let settled = outstanding.get(collection).is_some_and(|request| {
            !request.answering
                || request_id.is_some_and(|id| request.request_id.as_deref() == Some(id))
        });
        if settled {
            outstanding.remove(collection);
        }
        settled
    }

    /// Takes the request an id answers, whatever its payload turned out to be.
    ///
    /// For a reply that cannot be decoded: the collection name lives inside the
    /// payload, so a truncated or corrupt one names nothing, and leaving the
    /// marker would suppress every retry for the rest of the window over an ask
    /// that has already been answered -- badly, but answered.
    pub async fn take_recovery_request_by_id(&self, request_id: &str) -> Option<String> {
        self.take_recovery_request_with_generation_by_id(request_id)
            .await
            .map(|(collection, _)| collection)
    }

    /// [`Self::take_recovery_request_by_id`], also returning the generation the
    /// ask was marked with.
    pub async fn take_recovery_request_with_generation_by_id(
        &self,
        request_id: &str,
    ) -> Option<(String, u64)> {
        let mut outstanding = self.recovery_requested.lock().await;
        let collection = outstanding
            .iter()
            .find(|(_, request)| request.request_id.as_deref() == Some(request_id))
            .map(|(name, _)| name.clone())?;
        let request = outstanding.remove(&collection)?;
        Some((collection, request.generation))
    }

    /// Whether a recovery for this collection is outstanding, without taking it.
    ///
    /// No longer a gate on a reply, since one the primary sends is applied
    /// whenever it moves the collection forward; kept for callers asking
    /// whether an escalation would be suppressed.
    pub async fn has_recovery_request(&self, collection: &str) -> bool {
        self.recovery_requested
            .lock()
            .await
            .contains_key(collection)
    }

    pub async fn take_recovery_request(&self, collection: &str) -> bool {
        self.recovery_requested
            .lock()
            .await
            .remove(collection)
            .is_some()
    }

    pub async fn get_app_state_key(
        &self,
        key_id: &AppStateKeyId,
    ) -> Result<Arc<ExpandedAppStateKeys>, AppStateSyncError> {
        let versions = self.get_app_state_key_versions(key_id).await?;
        Ok(versions.current().clone())
    }

    /// Every key held under `key_id`, for reading records: one sealed before
    /// the id was given another key still needs the one it replaced.
    async fn get_app_state_key_versions(
        &self,
        key_id: &AppStateKeyId,
    ) -> Result<AppStateKeyVersions, AppStateSyncError> {
        use base64::Engine;
        use base64::engine::general_purpose::STANDARD_NO_PAD;
        let epoch = {
            let cache = self.key_cache.lock().await;
            if let Some(cached) = cache.get(key_id) {
                return Ok(cached);
            }
            cache.epoch
        };
        let current = || async {
            let key = self.backend.get_sync_key(key_id).await?;
            key.ok_or_else(|| {
                AppStateSyncError::KeyNotFound(STANDARD_NO_PAD.encode(key_id.as_slice()))
            })
        };
        let mut key = current().await?;
        let mut replaced = self.backend.get_replaced_sync_keys(key_id).await?;
        // A key never replaces itself, so finding it there means a share stored
        // another one between the two reads, which this pair would be missing.
        if replaced.iter().any(|held| held.key_data == key.key_data) {
            key = current().await?;
            replaced = self.backend.get_replaced_sync_keys(key_id).await?;
        }
        let expand =
            |key: &AppStateSyncKey| Arc::new(expand_app_state_keys(key.key_data.as_slice()));
        let expanded = AppStateKeyVersions::new(expand(&key), replaced.iter().map(expand));
        let mut cache = self.key_cache.lock().await;
        if cache.epoch == epoch {
            cache.insert(key_id.clone(), expanded.clone());
        }
        Ok(expanded)
    }

    /// Rebuild a collection from what the primary device sent back.
    ///
    /// The escalation for a snapshot this side cannot validate. The server's
    /// snapshot is signed with a MAC we recompute, and when the two disagree
    /// there is no way forward through the server: the same bytes arrive on
    /// every retry and fail the same way, so the collection stays at version 0
    /// for ever. WA Web answers that by asking the phone, and this is the
    /// second half of that exchange.
    ///
    /// What arrives is not another snapshot. The records carry their
    /// `SyncActionData` **in the clear**, so nothing here decrypts and the
    /// app-state key is needed only to re-derive each index MAC -- which is why
    /// a collection whose value encryption we could not follow is still
    /// recoverable. The version and the ltHash are the primary's own, written
    /// as given rather than folded from the records: reproducing them would be
    /// this side recomputing the very thing it just failed to agree about.
    ///
    /// Trusting them is trusting the paired phone, over an end-to-end encrypted
    /// message, about an account it owns -- which is a weaker claim than the one
    /// already made by every key in the store.
    /// `still_current` is asked once more, immediately before the first write.
    /// Everything above it is reads and CPU and can be abandoned freely, but the
    /// three writes below replace a collection, and what makes that safe is the
    /// caller's exclusion of the other writers -- a reservation that a
    /// disconnect drops wholesale. The checks the caller made before calling are
    /// therefore stale by exactly the store lookups and the record work in
    /// between, which is the part of this that can take real time.
    pub async fn apply_snapshot_recovery(
        &self,
        recovery: wa::SyncdSnapshotRecovery,
        expected_collection: &str,
        still_current: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<RecoveryOutcome, AppStateSyncError> {
        // The response says which collection it is, and the request said which
        // one was asked for. WA Web compares the two and refuses on mismatch;
        // so does this, because the reply is not correlated by anything else.
        let name = recovery
            .collection_name
            .as_deref()
            .ok_or(SnapshotRecoveryError::MissingCollectionName)?;
        if name != expected_collection {
            return Err(SnapshotRecoveryError::CollectionMismatch {
                found: name.to_string(),
                expected: expected_collection.to_string(),
            }
            .into());
        }

        let version = recovery
            .version
            .as_option()
            .and_then(|v| v.version)
            .ok_or_else(|| SnapshotRecoveryError::MissingVersion {
                collection: name.to_string(),
            })?;

        // Asked here, before the ltHash is read and before a single record is
        // looked at. Nothing waits for this reply, so the collection can have
        // moved on while the phone was answering -- a later server sync that did
        // validate, or a recovery that already landed -- and rolling it back
        // would undo real state and leave the next patch conflicting with a
        // baseline nobody is at. Checking first also means a stale reply costs
        // one read rather than a key lookup and an HMAC per record, and cannot
        // be turned into an error by a payload nobody is going to apply. It is
        // also the whole guard against regression: the caller applies a reply
        // from the primary whether or not anything still remembers asking for
        // it, so a burst of late answers is settled here, one version at a time.
        let held = self
            .backend
            .get_version(name)
            .await?
            .map(|state| state.version)
            .unwrap_or(0);
        if snapshot_is_stale(held, version) {
            return Ok(RecoveryOutcome::Stale {
                held,
                offered: version,
            });
        }

        let lthash = recovery.collection_lthash.as_deref().ok_or_else(|| {
            SnapshotRecoveryError::MissingLtHash {
                collection: name.to_string(),
            }
        })?;
        let hash: crate::appstate::hash::AppStateLtHash =
            lthash
                .try_into()
                .map_err(|_| SnapshotRecoveryError::InvalidLtHashLength {
                    collection: name.to_string(),
                    actual: lthash.len(),
                })?;

        // The keys first, because looking one up may reach the store and the
        // work below may not. Distinct ids only: a collection is usually keyed
        // by one or two, and the cache behind this makes a repeat cheap anyway.
        let mut keys_by_id: HashMap<AppStateKeyId, Arc<ExpandedAppStateKeys>> = HashMap::new();
        for (i, record) in recovery.mutation_records.iter().enumerate() {
            let key_id = record.key_id.as_deref().ok_or_else(|| {
                SnapshotRecoveryError::MissingRecordKeyId {
                    collection: name.to_string(),
                    record_index: i,
                }
            })?;
            if !keys_by_id.contains_key(key_id) {
                let key_id = AppStateKeyId::from_vec(key_id.to_vec());
                let keys = self.get_app_state_key(&key_id).await?;
                keys_by_id.insert(key_id, keys);
            }
        }

        // And the rest off the caller's thread. A primary may send a whole
        // collection, and this is a JSON parse, an action clone and an HMAC per
        // record -- reached from the inbound message path, where holding a
        // worker stalls every message queued behind it. The recovery is taken by
        // value so the closure can consume it rather than deep-clone what it
        // needs.
        let owned_name = name.to_string();
        let (mutations, mut macs) = crate::runtime::blocking(&*self.runtime, move || {
            // One winner per index -- the last record for it -- which is the rule the
            // snapshot path already applies, for the reason it gives: the MAC store
            // keeps a single value per index, so a loser that was dispatched anyway
            // would hand a consumer a mute, a contact or a label the collection we
            // just persisted does not describe, and event delivery is concurrent, so
            // it could be the one that sticks.
            //
            // Keyed by the index *and the key id*, because that pair is what the
            // stored index MAC is derived from: two records naming the same index
            // under different app-state keys hash to different MACs and so occupy
            // different rows, and collapsing them would leave part of the primary's
            // ltHash with nothing standing for it -- the next patch then fails on
            // the collection this recovery just repaired. The snapshot path
            // deduplicates on the index MAC itself for the same reason; here the MAC
            // has not been derived yet, and the pair it comes from decides the same
            // thing for two HMACs less.
            //
            // Note what keying on the pair settles: a loser shares its winner's key
            // id by construction, so there is no such thing as a superseded record
            // whose key nobody else needs. Skipping losers below would save no
            // lookup, and a record referencing a key this side never received fails
            // the recovery whether or not it goes on to win.
            let winners: Vec<bool> = {
                let mut winners = vec![true; recovery.mutation_records.len()];
                // Hashed, not scanned: a whole collection is thousands of records
                // and every one of them is a membership test, so a linear `seen`
                // makes this quadratic in a payload whose size the primary chose.
                let mut seen: HashSet<(&[u8], &[u8])> = HashSet::new();
                // Backwards, so the first hit for an index is its last record.
                for (i, record) in recovery.mutation_records.iter().enumerate().rev() {
                    // A record missing its value, index or key id is not silently
                    // dropped here: it falls through to the loop below, which
                    // refuses the whole recovery over it.
                    let Some(index) = record.value.as_option().and_then(|v| v.index.as_deref())
                    else {
                        continue;
                    };
                    let Some(key_id) = record.key_id.as_deref() else {
                        continue;
                    };
                    if !seen.insert((index, key_id)) {
                        winners[i] = false;
                    }
                }
                winners
            };

            let mut mutations = Vec::with_capacity(recovery.mutation_records.len());
            let mut macs = Vec::with_capacity(recovery.mutation_records.len());
            for (i, record) in recovery.mutation_records.into_iter().enumerate() {
                if !winners[i] {
                    continue;
                }
                let action = record.value.into_option().ok_or_else(|| {
                    SnapshotRecoveryError::MissingRecordValue {
                        collection: owned_name.clone(),
                        record_index: i,
                    }
                })?;
                // The payload itself, not just the envelope around it. A record
                // whose `SyncActionData` omits its value produces a mutation
                // with nothing in it, and an index-specific dispatcher then
                // claims the index and emits no event -- while the MAC and the
                // version are committed, so the next sync starts past it and the
                // update is gone. The snapshot path does not count a value-less
                // record as part of the collection either.
                if action.value.is_unset() {
                    return Err(SnapshotRecoveryError::MissingRecordActionValue {
                        collection: owned_name.clone(),
                        record_index: i,
                    });
                }
                let key_id = AppStateKeyId::from_vec(record.key_id.ok_or_else(|| {
                    SnapshotRecoveryError::MissingRecordKeyId {
                        collection: owned_name.clone(),
                        record_index: i,
                    }
                })?);
                // The record's own MAC is the value MAC the store keeps: the
                // primary sends what it computed over the encrypted form, so
                // nothing here has to re-encrypt a record to arrive at it.
                let value_mac =
                    record
                        .mac
                        .ok_or_else(|| SnapshotRecoveryError::MissingRecordMac {
                            collection: owned_name.clone(),
                            record_index: i,
                        })?;
                // The store keeps this as a value MAC and a later patch
                // subtracts it from the ltHash to overwrite or remove the index.
                // A MAC of the wrong length would be subtracted just the same,
                // producing a state the server disagrees with and stranding the
                // collection behind another MAC failure -- the very thing this
                // recovery exists to end.
                if value_mac.len() != 32 {
                    return Err(SnapshotRecoveryError::InvalidRecordMacLength {
                        collection: owned_name.clone(),
                        record_index: i,
                        actual: value_mac.len(),
                    });
                }
                let index =
                    action
                        .index
                        .ok_or_else(|| SnapshotRecoveryError::MissingRecordIndex {
                            collection: owned_name.clone(),
                            record_index: i,
                        })?;
                let keys = keys_by_id
                    .get(&key_id)
                    .expect("every key id was fetched above");

                macs.push(AppStateMutationMAC {
                    index_mac: crate::appstate::processor::AppStateIndexMac::from_vec(
                        generate_index_mac(&index, keys.index.as_bytes()),
                    ),
                    value_mac: crate::appstate::processor::AppStateValueMac::from_vec(value_mac),
                });
                // Not `unwrap_or_default()`. An index that does not parse would
                // become an empty vec, `dispatch_app_state_mutation` returns
                // early on one, and the record would reach no consumer -- while
                // its MAC was committed and the version written with a baseline,
                // so nothing would ever ask for the collection again. Silently
                // losing a record is exactly the failure this recovery exists to
                // end, and every other field here is already required.
                let parsed_index: Vec<String> = serde_json::from_slice(&index).map_err(|e| {
                    SnapshotRecoveryError::UnreadableRecordIndex {
                        collection: owned_name.clone(),
                        record_index: i,
                        error: e.to_string(),
                    }
                })?;
                // `[]` parses, and then names nothing:
                // `dispatch_app_state_mutation` returns early on an empty index,
                // so the record would reach no consumer while its MAC was
                // committed and the version written -- the same silent loss the
                // unreadable index above is refused for, one step further along.
                if parsed_index.is_empty() {
                    return Err(SnapshotRecoveryError::EmptyRecordIndex {
                        collection: owned_name.clone(),
                        record_index: i,
                    });
                }

                mutations.push(Mutation {
                    action_value: action.value.into_option(),
                    index: parsed_index,
                    // A recovered collection is what exists, so every record is
                    // a SET -- there is nothing left to remove. WA Web forces
                    // the same.
                    operation: wa::syncd_mutation::SyncdOperation::SET,
                });
            }
            Ok((mutations, macs))
        })
        .await?;

        // Asked again here, with the reads and the record work behind us and the
        // first write in front. Whatever the caller checked before calling was
        // true a key lookup and a whole collection's worth of HMACs ago.
        if !still_current() {
            return Ok(RecoveryOutcome::Retired);
        }

        // Commit MACs, labels, and version atomically so a store failure cannot leave
        // the next sync thinking a baseline landed over stale MACs or stale labels.
        let label_ops = if name == WAPatchName::Regular.as_str() {
            extract_label_ops(&mutations)
        } else {
            Vec::new()
        };
        let state = HashState {
            version,
            hash,
            bootstrap: crate::appstate::hash::CollectionBootstrap::Complete,
            // The snapshot that could not be validated is the reason we
            // are here; the collection the primary just handed over is
            // not in that state.
            mac_trust: crate::appstate::hash::MacTrust::Trusted,
            ..Default::default()
        };
        let directory = self
            .persist_mutation_effects(true, name, &state, &mutations, 0)
            .await?;
        let business_directory = directory.is_some();
        let recovery_version = state.version;
        // The directory preparation above awaits store reads, so the check
        // before it can be stale by a disconnect and a newer sync. Ask again
        // immediately before the directory and cursor commit. Effects from
        // persist_mutation_effects may already be persisted by now; that is
        // the pre-existing hook order and is unchanged.
        if !still_current() {
            return Ok(RecoveryOutcome::Retired);
        }
        self.commit_with_directory(
            name,
            state,
            AppStateCommit::Snapshot {
                mutation_macs: &mut macs,
            },
            regular_label_commit(name, true, &label_ops),
            directory,
        )
        .await?;
        if business_directory {
            self.confirm_business_prefix(recovery_version, mutations.len())
                .await;
        }

        Ok(RecoveryOutcome::Applied(AppStateDelta { mutations }))
    }

    /// Drop every cached key, so the next access re-expands from the backend.
    ///
    /// Needed after storing a shared key, which may have replaced a cached one
    /// under the same id. Not part of the reconnect path: the cache bounds
    /// itself and nothing changes across a reconnect, so emptying it there only
    /// bought DB reads and HKDF expansions.
    pub async fn clear_key_cache(&self) {
        let mut cache = self.key_cache.lock().await;
        *cache = KeyCache {
            epoch: cache.epoch.wrapping_add(1),
            ..KeyCache::default()
        };
    }

    /// Expanded app-state keys held in memory, for `Client::memory_report()`.
    /// Bounded by `KeyCache::CAPACITY`.
    pub async fn cached_key_count(&self) -> usize {
        self.key_cache.lock().await.len()
    }

    /// Every key a patch list references, expanded, as the one map its blocking
    /// snapshot and patch closures look keys up in.
    ///
    /// Returned rather than read back out of `key_cache`: that cache is bounded,
    /// so a list referencing more keys than it holds would have evicted its first
    /// keys by the time its last was fetched, and the closures would then report
    /// a key the backend has as missing. Each key still passes through the cache
    /// on its way here, so the next list reuses whatever fits.
    ///
    /// A key the backend does not have is left out rather than failing the list:
    /// the closure that needs it reports it missing, and the caller asks the
    /// primary for it from that. Any other failure is the backend's, and is
    /// returned as such: swallowed, it would surface as that same missing-key
    /// report and ask the primary for a key this side already holds.
    async fn prefetch_keys(
        &self,
        pl: &PatchList,
    ) -> Result<HashMap<AppStateKeyId, AppStateKeyVersions>, AppStateSyncError> {
        let key_ids = pl.key_id_refs();
        let mut keys = HashMap::with_capacity(key_ids.len());
        for key_id in key_ids {
            let key_id = AppStateKeyId::from_vec(key_id.to_vec());
            match self.get_app_state_key_versions(&key_id).await {
                Ok(expanded) => {
                    keys.insert(key_id, expanded);
                }
                Err(AppStateSyncError::KeyNotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(keys)
    }

    /// Process an already-parsed single PatchList by downloading external blobs,
    /// then decoding and applying it.
    ///
    /// If a later patch fails after earlier mutations were committed, the error
    /// contains [`AppStateProcessingErrorKind::CommittedMutations`].
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.appstate.process_parsed", level = "debug", skip_all, fields(name = ?pl.name), err(Debug)))]
    pub async fn process_parsed_patch_list(
        &self,
        pl: PatchList,
        download: &BlobDownloadFn<'_>,
        mac_validation: crate::appstate::MacValidation,
    ) -> Result<(AppStateDelta, HashState, PatchList), AppStateProcessingError> {
        let prepared = self.prepare_patch_list(pl, download).await;
        self.process_prepared_patch_list(prepared, mac_validation)
            .await
    }

    /// Validate and inline an owned list on the runtime's blocking executor.
    /// Cache lookups remain borrowed callbacks; parsing and validation own their
    /// inputs across the worker handoff and never clone encrypted payloads.
    pub async fn prepare_patch_list(
        &self,
        pl: PatchList,
        download: &BlobDownloadFn<'_>,
    ) -> PreparedPatchList {
        if pl.error.is_some() {
            return PreparedPatchList {
                list: pl,
                error: None,
            };
        }
        // Keep the compatibility wrapper's validation and decoding frames apart.
        // Runtime callers already own a metadata token and call the next phase directly.
        let preparing = {
            let validated = crate::runtime::blocking(&*self.runtime, move || {
                MetadataValidatedPatchList::validate(pl)
            })
            .await;
            Box::pin(self.prepare_metadata_validated_patch_list(validated, download))
        };
        preparing.await
    }

    /// Inline downloaded content without revalidating the immutable wire metadata.
    /// Decoded snapshots/mutations and batch rules are still checked on the worker.
    pub async fn prepare_metadata_validated_patch_list(
        &self,
        validated: MetadataValidatedPatchList,
        download: &BlobDownloadFn<'_>,
    ) -> PreparedPatchList {
        if !validated.can_download() {
            return PreparedPatchList {
                list: validated.list,
                error: validated.error,
            };
        }
        let MetadataValidatedPatchList { list: pl, .. } = validated;
        let mut blobs = Vec::new();
        for reference in pl
            .snapshot_ref
            .iter()
            .filter(|_| pl.snapshot.is_none())
            .chain(
                pl.patches
                    .iter()
                    .filter_map(|patch| patch.external_mutations.as_option()),
            )
        {
            match download(reference) {
                Ok(bytes) => {
                    blobs.push(bytes);
                }
                Err(error) => {
                    return PreparedPatchList {
                        list: pl,
                        error: Some(error.into()),
                    };
                }
            }
        }
        crate::runtime::blocking(&*self.runtime, move || {
            let mut pl = pl;
            // Snapshot, then patch references, in the same order used above.
            // Do not merge distinct references merely because their paths match.
            let position = std::sync::atomic::AtomicUsize::new(0);
            let resolver = |_: &wa::ExternalBlobReference| {
                blobs
                    .get(position.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    .cloned()
                    .ok_or_else(|| {
                        ExternalBlobError::download(AppStateSyncError::ExternalBlobNotResolved)
                    })
            };
            let error = decode_external_blobs(&mut pl, &resolver, BlobValidation::Validate).err();
            PreparedPatchList { list: pl, error }
        })
        .await
    }

    pub async fn process_prepared_patch_list(
        &self,
        prepared: PreparedPatchList,
        mac_validation: crate::appstate::MacValidation,
    ) -> Result<(AppStateDelta, HashState, PatchList), AppStateProcessingError> {
        self.process_prepared_patch_list_tracking_baseline(prepared, mac_validation, None)
            .await
    }

    /// Record whether any page in this task committed a fresh baseline.
    #[doc(hidden)]
    pub async fn process_prepared_patch_list_tracking_baseline(
        &self,
        prepared: PreparedPatchList,
        mac_validation: crate::appstate::MacValidation,
        baseline_established: Option<&mut bool>,
    ) -> Result<(AppStateDelta, HashState, PatchList), AppStateProcessingError> {
        let PreparedPatchList { list, error } = prepared;
        if let Some(error) = error {
            return Err(error.into());
        }
        if list.error.is_some() {
            let state = self
                .backend
                .get_version(list.name.as_str())
                .await?
                .unwrap_or_default();
            return Ok((AppStateDelta::default(), state, list));
        }
        Box::pin(self.process_patch_list_tracking_baseline(
            list,
            mac_validation,
            baseline_established,
        ))
        .await
    }

    /// Process already-parsed patch lists and download any external blobs.
    ///
    /// If a later collection fails after earlier collections were committed,
    /// the error contains [`AppStateProcessingErrorKind::CommittedPatchLists`]. Its results still
    /// require dispatch. The source retains any [`CommittedMutationsError`]
    /// raised within the failed collection.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.appstate.process_lists", level = "debug", skip_all, fields(count = patch_lists.len()), err(Debug)))]
    pub async fn process_patch_lists(
        &self,
        patch_lists: Vec<PatchList>,
        download: &BlobDownloadFn<'_>,
        mac_validation: crate::appstate::MacValidation,
    ) -> Result<Vec<(AppStateDelta, HashState, PatchList)>, AppStateProcessingError> {
        let mut results = Vec::with_capacity(patch_lists.len());

        for pl in patch_lists {
            match self
                .process_one_patch_list(pl, download, mac_validation)
                .await
            {
                Ok(result) => results.push(result),
                Err(source) if results.is_empty() => return Err(source),
                Err(source) => {
                    return Err(CommittedPatchListsError { results, source }.into());
                }
            }
        }

        Ok(results)
    }

    /// One collection's share of [`Self::process_patch_lists`], exposed on its own.
    ///
    /// Each call persists what it applies, so a caller that must not write past
    /// some boundary — a connection being replaced, a deadline running out —
    /// needs to be able to stop between collections rather than hand over a
    /// batch it can no longer take back.
    pub async fn process_one_patch_list(
        &self,
        pl: PatchList,
        download: &BlobDownloadFn<'_>,
        mac_validation: crate::appstate::MacValidation,
    ) -> Result<(AppStateDelta, HashState, PatchList), AppStateProcessingError> {
        let prepared = self.prepare_patch_list(pl, download).await;
        self.process_one_prepared_patch_list(prepared, mac_validation)
            .await
    }

    pub async fn process_one_prepared_patch_list(
        &self,
        prepared: PreparedPatchList,
        mac_validation: crate::appstate::MacValidation,
    ) -> Result<(AppStateDelta, HashState, PatchList), AppStateProcessingError> {
        let PreparedPatchList {
            list: mut pl,
            error,
        } = prepared;
        // Skip collections with errors — caller handles them via pl.error
        if pl.error.is_some() {
            let state = self
                .backend
                .get_version(pl.name.as_str())
                .await?
                .unwrap_or_default();
            return Ok((AppStateDelta::default(), state, pl));
        }

        // A failed external-blob fetch must not advance the version with an empty
        // patch (silent data loss). Mark the collection retryable and skip it, so
        // the caller re-fetches it instead of persisting partial state.
        if let Some(e) = error {
            if matches!(e.kind(), AppStatePreparationErrorKind::SnapshotIntegrity(_)) {
                return Err(e.into());
            }
            if let Some(cause) = std::error::Error::source(e.kind()) {
                log::warn!(target: "AppState", "App-state preparation failed for {:?}, will refetch: {e}: {cause}", pl.name);
            } else {
                log::warn!(target: "AppState", "App-state preparation failed for {:?}, will refetch: {e}", pl.name);
            }
            pl.error = Some(CollectionSyncError::Retry {
                code: 0,
                text: e.to_string(),
            });
            let state = self
                .backend
                .get_version(pl.name.as_str())
                .await?
                .unwrap_or_default();
            return Ok((AppStateDelta::default(), state, pl));
        }

        Box::pin(self.process_patch_list_tracking_baseline(pl, mac_validation, None)).await
    }

    /// Process one patch list whose external blobs have already been inlined.
    ///
    /// If a later patch fails after earlier mutations were committed, the error
    /// contains [`AppStateProcessingErrorKind::CommittedMutations`]. Its mutations still require
    /// dispatch, and its state is the last committed cursor.
    pub fn process_patch_list(
        &self,
        pl: PatchList,
        mac_validation: crate::appstate::MacValidation,
    ) -> impl Future<Output = Result<(AppStateDelta, HashState, PatchList), AppStateProcessingError>> + '_
    {
        // An async wrapper would retain another PatchList across the await.
        self.process_patch_list_tracking_baseline(pl, mac_validation, None)
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.appstate.process_list", level = "debug", skip_all, fields(name = ?pl.name), err(Debug)))]
    async fn process_patch_list_tracking_baseline(
        &self,
        mut pl: PatchList,
        mac_validation: crate::appstate::MacValidation,
        mut baseline_established: Option<&mut bool>,
    ) -> Result<(AppStateDelta, HashState, PatchList), AppStateProcessingError> {
        // Arc so each blocking closure's handoff is a refcount bump, not a map copy.
        let keys_map = Arc::new(self.prefetch_keys(&pl).await?);

        let state = self
            .backend
            .get_version(pl.name.as_str())
            .await?
            .unwrap_or_default();
        let collection = pl.name;
        let collection_name = pl.name.as_str();

        // Process snapshot if present, unless it is stale. WA Web's
        // WAWebSyncdCollectionHandler (ot()/CollectionVersionStore) applies a snapshot only
        // when it is strictly newer than the persisted version; a stale or replayed snapshot
        // (persisted >= incoming) is discarded ("skip applying syncd old version") so it can't
        // roll the collection backward. No-op on the benign first-sync path, where snapshots
        // are requested only at version 0.
        let snapshot_fresh = pl.snapshot.as_ref().is_some_and(|snapshot| {
            let snapshot_version = snapshot.version().unwrap_or(0);
            if snapshot_is_stale(state.version, snapshot_version) {
                log::warn!(
                    target: "AppState",
                    "Skipping stale snapshot for {collection_name}: incoming v{snapshot_version} <= persisted v{}",
                    state.version
                );
                return false;
            }
            true
        });
        // A discarded snapshot alone carries no progress for an unfinished replay.
        if !snapshot_fresh && pl.snapshot.is_some() && pl.patches.is_empty() {
            if !state.bootstrap.is_complete() && !pl.has_more_patches && pl.error.is_none() {
                pl.error = Some(CollectionSyncError::Retry {
                    code: 0,
                    text: "stale snapshot left bootstrap incomplete".into(),
                });
            }
            return Ok((AppStateDelta::default(), state, pl));
        }

        let mut progress = Box::new(PatchListProgress {
            committed_state: state.clone(),
            state,
            new_mutations: Vec::new(),
            business_batch_active: false,
        });
        if snapshot_fresh && let Some(snapshot) = pl.snapshot.take() {
            Box::pin(self.apply_patch_list_snapshot(
                snapshot,
                &mut pl,
                keys_map.clone(),
                &mut progress,
                mac_validation,
            ))
            .await?;
            if let Some(established) = baseline_established.as_deref_mut() {
                *established = true;
            }
        }

        // WA Web AntiTampering: an unsynced collection (empty ltHash) can only be
        // seeded by a snapshot or the genesis patch (version 1). If no snapshot was
        // applied and the first patch is non-genesis, applying it would anchor the
        // aggregate ltHash to nothing and persist unverified mutations, then advance
        // the version so the next sync no longer requests a snapshot. Mark the
        // collection retryable instead; the version stays 0, so the refetch re-requests
        // a snapshot. (whatsmeow/WA Web force a snapshot re-sync here.)
        let starts_at_genesis = progress.state.version == 0 && progress.state.hash.is_zero();
        if starts_at_genesis {
            let first_version = pl
                .patches
                .first()
                .and_then(|p| p.version.as_option())
                .and_then(|v| v.version)
                .unwrap_or(0);
            if !pl.patches.is_empty() && first_version != 1 {
                log::warn!(
                    target: "AppState",
                    "Collection {collection_name} has empty ltHash and a non-genesis first patch v{first_version} without a snapshot; will refetch"
                );
                pl.error = Some(CollectionSyncError::Retry {
                    code: 0,
                    text: "empty lthash".to_string(),
                });
                return Ok((
                    AppStateDelta {
                        mutations: progress.new_mutations,
                    },
                    progress.state,
                    pl,
                ));
            }
            // Reached here with an empty baseline and no snapshot applied (a snapshot
            // would have advanced the version off 0): a genesis patch (v1), or no
            // patches. Any mutation MACs still on disk are from a prior, now-reset
            // state -- e.g. a version blob that no longer decoded and reset to 0 -- so
            // wipe them before the genesis patch runs, or its ltHash would be anchored
            // to stale index->value entries (REMOVE/overwrite lookups would subtract
            // MACs that aren't part of this fresh baseline). The snapshot branch above
            // already clears for the snapshot path.
            if let Err(error) = self.backend.clear_mutation_macs(collection_name).await {
                return Err(committed_mutations_error(
                    error.into(),
                    progress.new_mutations,
                    &progress.committed_state,
                    collection,
                ));
            }
        }

        let patches = std::mem::take(&mut pl.patches);
        let patch_count = patches.len();
        let mut processed_patches = Vec::with_capacity(patch_count);
        for (idx, patch) in patches.into_iter().enumerate() {
            let page = if !pl.has_more_patches && idx + 1 == patch_count {
                PatchPagePosition::Final
            } else {
                PatchPagePosition::More
            };
            match Box::pin(self.apply_patch_list_patch(
                patch,
                collection_name,
                keys_map.clone(),
                &mut progress,
                mac_validation,
                page,
            ))
            .await
            {
                Ok(patch) => processed_patches.push(patch),
                Err(error) => {
                    return Err(committed_mutations_error(
                        error,
                        progress.new_mutations,
                        &progress.committed_state,
                        collection,
                    ));
                }
            }
        }
        pl.patches = processed_patches;
        if starts_at_genesis
            && patch_count != 0
            && let Some(established) = baseline_established.as_deref_mut()
        {
            *established = true;
        }

        // Handle case where we only have a snapshot and no patches
        if pl.patches.is_empty() && pl.snapshot.is_some() {
            if !pl.has_more_patches {
                progress.state.bootstrap = crate::appstate::hash::CollectionBootstrap::Complete;
            }
            if let Err(error) = self
                .backend
                .set_version_with_labels(
                    collection_name,
                    progress.state.clone(),
                    regular_label_commit(collection_name, false, &[]),
                )
                .await
            {
                return Err(committed_mutations_error(
                    error.into(),
                    progress.new_mutations,
                    &progress.committed_state,
                    collection,
                ));
            }
        } else if pl.patches.is_empty()
            && !pl.has_more_patches
            && pl.snapshot_ref.is_none()
            && !progress.state.bootstrap.is_complete()
            && pl.error.is_none()
        {
            // The server answered with nothing to apply and nothing still to
            // come, so the collection is at its head, and that finishes a
            // bootstrap whether or not there was a baseline under it.
            //
            // Without one, this is WA Web's "sync X but there are no updates"
            // branch -- `if (isBootstrap(v)) updateCollectionVersionAndLtHash(0,
            // EMPTY_LT_HASH)` -- and the record is what stops the next sync
            // asking for the snapshot again. Without it an account whose
            // collection is legitimately empty re-requests one forever.
            //
            // With one, the version is already recorded and only the flag is
            // missing: a row written before it existed, or one a migration
            // reset. Nothing else would set it -- only an incoming patch does,
            // and a quiet collection never gets one -- while the patch send
            // refuses to build on a base that lacks it, so every write to the
            // collection failed for good.
            //
            // `has_more_patches` and an undownloaded `snapshot_ref` both mean this
            // is a page rather than the whole answer. Recording zero for either
            // would end the bootstrap early: the collection would never ask for a
            // snapshot again, and a non-genesis patch over its empty ltHash is
            // refused for good. Marking a baseline on one would let a patch be
            // built on a base still short of the head.
            //
            // A collection already marked is skipped: every sync of a quiet one
            // ends here, and has nothing to record.
            let empty_genesis = progress.state.version == 0 && progress.state.hash.is_zero();
            progress.state.bootstrap = crate::appstate::hash::CollectionBootstrap::Complete;
            let directory = if empty_genesis {
                self.persist_mutation_effects(
                    true,
                    collection_name,
                    &progress.state,
                    &[],
                    u32::try_from(progress.new_mutations.len()).unwrap_or(u32::MAX),
                )
                .await?
            } else {
                None
            };
            let business_batch = progress.business_batch_active || directory.is_some();
            self.commit_with_directory(
                collection_name,
                progress.state.clone(),
                AppStateCommit::Version,
                regular_label_commit(collection_name, empty_genesis, &[]),
                directory,
            )
            .await?;
            if business_batch {
                progress.business_batch_active = true;
                self.confirm_business_prefix(progress.state.version, progress.new_mutations.len())
                    .await;
            }
            if empty_genesis && let Some(established) = baseline_established {
                *established = true;
            }
        }

        Ok((
            AppStateDelta {
                mutations: progress.new_mutations,
            },
            progress.state,
            pl,
        ))
    }

    /// Build and encode a SyncdPatch for sending mutations to the server.
    ///
    /// Takes a list of pre-encoded mutations (from `encode_record`) and produces
    /// the protobuf-encoded patch bytes ready for inclusion in an IQ stanza.
    ///
    /// # Returns
    /// A tuple of (patch_bytes, updated_hash_state).
    /// Encode mutations into a SyncdPatch protobuf blob.
    ///
    /// Returns `(patch_bytes, base_version)` where `base_version` is the collection
    /// version before the patch (for the IQ `version` attribute). Does NOT persist
    /// state — the caller must only persist after the server acknowledges the patch.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.appstate.build_patch", level = "debug", skip_all, fields(name = %collection_name, count = mutations.len()), err(Debug)))]
    pub async fn build_patch(
        &self,
        collection_name: &str,
        mutations: Vec<wa::SyncdMutation>,
    ) -> Result<(Vec<u8>, u64), AppStateSyncError> {
        use crate::appstate::hash::generate_patch_mac;

        // Get active key
        let key_id = self
            .backend
            .get_latest_sync_key_id()
            .await?
            .ok_or(AppStateSyncError::NoSyncKeyAvailable)?;
        let keys = self.get_app_state_key(&key_id).await?;

        // Get current hash state — save base version for the caller
        let mut state = self
            .backend
            .get_version(collection_name)
            .await?
            .unwrap_or_default();
        let base_version = state.version;

        // Pre-fetch previous value MACs in one backend round-trip, mirroring
        // the inbound patch path: one batched query instead of a
        // spawn_blocking + single-row SELECT per mutation.
        let need_db_lookup = collect_unique_index_macs(&mutations);
        let db_prev: HashMap<IndexMac, crate::appstate::processor::AppStateValueMac> = self
            .backend
            .get_mutation_macs(collection_name, &need_db_lookup)
            .await?;

        // Update hash state
        let (_, hash_result) = state.update_hash(&mutations, |index_mac, _| {
            Ok(<&IndexMac>::try_from(index_mac)
                .ok()
                .and_then(|k| db_prev.get(k))
                .map(|mac| mac.as_slice().to_vec()))
        });
        hash_result?;

        state.version += 1;

        // Generate snapshot MAC
        let snapshot_mac =
            state.generate_snapshot_mac(collection_name, keys.snapshot_mac.as_bytes());

        // Build the patch — matching whatsmeow: no Version or DeviceIndex fields
        let mut patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.snapshot_mac = Some(snapshot_mac);
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone().into_vec());
                proto
            });
            proto.mutations = mutations;
            proto
        };

        // Generate and set patch MAC
        let patch_mac = generate_patch_mac(
            &patch,
            collection_name,
            keys.patch_mac.as_bytes(),
            state.version,
        );
        patch.patch_mac = Some(patch_mac);

        // Encode to protobuf
        let patch_bytes = waproto::codec::syncd_patch_to_vec(&patch);

        Ok((patch_bytes, base_version))
    }

    pub async fn get_missing_key_ids(
        &self,
        pl: &PatchList,
    ) -> crate::store::error::Result<Vec<AppStateKeyId>> {
        let key_ids = pl.key_id_refs();
        let mut missing = Vec::with_capacity(key_ids.len());
        for id in key_ids {
            let id = AppStateKeyId::from_vec(id.to_vec());
            if self.backend.get_sync_key(&id).await?.is_none() {
                missing.push(id);
            }
        }
        Ok(missing)
    }

    async fn apply_patch_list_snapshot(
        &self,
        snapshot: PatchSnapshot,
        pl: &mut PatchList,
        keys_map: Arc<HashMap<AppStateKeyId, AppStateKeyVersions>>,
        progress: &mut PatchListProgress,
        mac_validation: crate::appstate::MacValidation,
    ) -> Result<(), AppStateProcessingError> {
        let collection_name = pl.name.as_str();
        let collection_name_owned = collection_name.to_string();

        // Offload CPU-intensive snapshot processing to a blocking thread. The
        // snapshot moves into the closure (its 'static bound used to force a
        // multi-MB deep clone on bootstrap) and comes back via the return tuple
        // because the caller still reads pl.snapshot (get_missing_key_ids).
        let result = crate::runtime::blocking(&*self.runtime, move || {
            preparation::prepare_snapshot_with_versions(
                snapshot,
                &keys_map,
                mac_validation,
                &collection_name_owned,
            )
        })
        .await
        // Carried as itself rather than flattened to a string: a snapshot MAC
        // that does not match is the one error with an answer -- asking the
        // primary for the collection -- and a caller can only tell it apart
        // from a missing key or a bad decode by matching its variant.
        ?;

        let (snapshot, snapshot_state, mut snapshot_result) = result.into_parts();
        pl.snapshot = Some(snapshot);
        progress.state = snapshot_state;

        // A snapshot is a fresh baseline, so replace MACs, materialized labels, and
        // collection version together (or fallback in order with version last).
        let label_ops = if collection_name == WAPatchName::Regular.as_str() {
            extract_label_ops(&snapshot_result.mutations)
        } else {
            Vec::new()
        };
        // Only mark bootstrapped on the snapshot itself when no patches remain in this response;
        // otherwise the last trailing patch commits completeness after all patches land.
        if !pl.has_more_patches && pl.patches.is_empty() {
            progress.state.bootstrap = crate::appstate::hash::CollectionBootstrap::Complete;
        }
        let directory = self
            .persist_mutation_effects(
                true,
                collection_name,
                &progress.state,
                &snapshot_result.mutations,
                u32::try_from(progress.new_mutations.len()).unwrap_or(u32::MAX),
            )
            .await?;
        let business_batch = progress.business_batch_active || directory.is_some();
        self.commit_with_directory(
            collection_name,
            progress.state.clone(),
            AppStateCommit::Snapshot {
                mutation_macs: &mut snapshot_result.mutation_macs,
            },
            regular_label_commit(collection_name, true, &label_ops),
            directory,
        )
        .await?;
        // Snapshot owns the whole collection: move its Vec into the empty
        // accumulator rather than extend, which would allocate + copy a second
        // collection-sized buffer at the memory peak. is_empty falls back to extend.
        if progress.new_mutations.is_empty() {
            progress.new_mutations = snapshot_result.mutations;
        } else {
            progress.new_mutations.extend(snapshot_result.mutations);
        }
        progress.committed_state = progress.state.clone();
        if business_batch {
            progress.business_batch_active = true;
            self.confirm_business_prefix(progress.state.version, progress.new_mutations.len())
                .await;
        }
        Ok(())
    }

    async fn apply_patch_list_patch(
        &self,
        patch: wa::SyncdPatch,
        collection_name: &str,
        keys_map: Arc<HashMap<AppStateKeyId, AppStateKeyVersions>>,
        progress: &mut PatchListProgress,
        mac_validation: crate::appstate::MacValidation,
        page: PatchPagePosition,
    ) -> Result<wa::SyncdPatch, AppStateProcessingError> {
        let need_db_lookup = collect_unique_index_macs(&patch.mutations);

        // Fetch previous value MACs in one backend round-trip instead of a
        // spawn_blocking + query per mutation (N+1).
        let db_prev: HashMap<IndexMac, crate::appstate::processor::AppStateValueMac> = match self
            .backend
            .get_mutation_macs(collection_name, &need_db_lookup)
            .await
        {
            Ok(previous) => previous,
            Err(error) => return Err(error.into()),
        };

        let state_clone = progress.state.clone();
        let keys = keys_map;
        let coll = collection_name.to_string();

        // Offload CPU-intensive patch processing to a blocking thread
        let processed = crate::runtime::blocking(&*self.runtime, move || {
            preparation::prepare_patch_with_versions(
                patch,
                state_clone,
                &keys,
                &db_prev,
                mac_validation,
                &coll,
            )
        })
        .await;
        let mut prepared = match processed {
            Ok(prepared) => prepared,
            Err(error) => return Err(AppStateSyncError::AppState(error).into()),
        };
        if page == PatchPagePosition::Final {
            prepared.mark_bootstrapped();
        }
        let label_ops = if collection_name == WAPatchName::Regular.as_str() {
            extract_label_ops(&prepared.result().mutations)
        } else {
            Vec::new()
        };
        // A patch over the empty state starts a new baseline, as a snapshot does.
        let genesis = progress.state.version == 0 && progress.state.hash.is_zero();
        let directory = self
            .persist_mutation_effects(
                genesis,
                collection_name,
                &prepared.result().state,
                &prepared.result().mutations,
                u32::try_from(progress.new_mutations.len()).unwrap_or(u32::MAX),
            )
            .await?;
        let business_batch = progress.business_batch_active || directory.is_some();
        let committed_version = prepared.result().state.version;
        self.commit_with_directory(
            collection_name,
            prepared.result().state.clone(),
            AppStateCommit::Patch {
                removed_index_macs: &prepared.result().removed_index_macs,
                added: &prepared.result().added_macs,
            },
            regular_label_commit(collection_name, false, &label_ops),
            directory,
        )
        .await?;
        let patch = preparation::publish_patch(
            prepared,
            &mut progress.state,
            &mut progress.committed_state,
            &mut progress.new_mutations,
        );
        if business_batch {
            progress.business_batch_active = true;
            self.confirm_business_prefix(committed_version, progress.new_mutations.len())
                .await;
        }
        Ok(patch)
    }

    /// Inline the patch list's external blobs, then report which referenced decode keys
    /// are absent. Inlining first is load-bearing: the SNAPSHOT's `key_id` lives inside
    /// its external blob, so [`get_missing_key_ids`](Self::get_missing_key_ids) alone (called before download)
    /// can't see it and would miss the snapshot's key — letting processing later abort
    /// with `KeyNotFound`. Used by the sync paths to request missing keys up front.
    /// Compatibility key probe: metadata validation and decoding are synchronous.
    /// This does not establish a validated processing phase.
    /// Runtime sync paths use [`Self::prepare_patch_list`]
    /// and query its borrowed list, retaining ownership across blocking work.
    pub async fn missing_key_ids_after_inline(
        &self,
        pl: &mut PatchList,
        download: &BlobDownloadFn<'_>,
    ) -> Result<Vec<AppStateKeyId>, AppStateProcessingError> {
        // Check the original metadata before inlining can erase conflicting
        // inline mutations. Owned runtime callers use blocking preparation.
        validate_patch_list_metadata(pl)?;
        decode_external_blobs(pl, download, BlobValidation::Skip)?;
        Ok(self.get_missing_key_ids(pl).await?)
    }
}

/// A snapshot is stale when the collection already holds a version at or beyond the
/// incoming snapshot's; WA Web discards it ("skip applying syncd old version") rather
/// than rolling the collection backward. The `persisted_version > 0` guard keeps the
/// benign first-sync path (snapshots are requested only at version 0) unaffected.
///
/// Public so a caller can turn a stale recovery away before paying for it; the
/// check inside [`AppStateProcessor::apply_snapshot_recovery`] stays the one
/// that decides.
pub fn snapshot_is_stale(persisted_version: u64, snapshot_version: u64) -> bool {
    persisted_version > 0 && snapshot_version <= persisted_version
}

#[cfg(test)]
mod snapshot_guard_tests {
    use super::snapshot_is_stale;

    #[test]
    fn first_sync_is_never_stale() {
        // Benign path: nothing persisted yet (version 0), so any snapshot applies.
        assert!(!snapshot_is_stale(0, 1));
        assert!(!snapshot_is_stale(0, 0));
    }

    #[test]
    fn newer_snapshot_applies() {
        assert!(!snapshot_is_stale(5, 6));
    }

    #[test]
    fn equal_or_older_snapshot_is_stale() {
        // WA Web's `a.version >= t` skips equal versions too.
        assert!(snapshot_is_stale(5, 5));
        assert!(snapshot_is_stale(5, 3));
        assert!(snapshot_is_stale(5, 0));
    }
}

#[cfg(test)]
mod link_preview_action_tests {
    use super::*;

    fn set_mutation(index: &str, value: wa::SyncActionValue) -> Mutation {
        Mutation {
            index: vec![index.to_string()],
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some(value),
        }
    }

    #[test]
    fn extracts_disabled_preference_with_timestamp() {
        let mut value = wa::SyncActionValue::default();
        value.privacy_setting_disable_link_previews_action =
            waproto::protobuf::MessageField::some({
                let mut action =
                    wa::sync_action_value::PrivacySettingDisableLinkPreviewsAction::default();
                action.is_previews_disabled = Some(true);
                action
            });
        value.timestamp = Some(1234);
        let m = set_mutation("setting_disableLinkPreviews", value);
        assert_eq!(link_previews_disabled_action(&m), Some((true, 1234)));

        // Absent flag and wrong index are not choices to persist.
        let mut value = wa::SyncActionValue::default();
        value.privacy_setting_disable_link_previews_action =
            waproto::protobuf::MessageField::some({
                wa::sync_action_value::PrivacySettingDisableLinkPreviewsAction::default()
            });
        let m = set_mutation("setting_disableLinkPreviews", value);
        assert_eq!(link_previews_disabled_action(&m), None);
    }

    #[test]
    fn latest_write_wins_by_timestamp_not_list_order() {
        let disabled = |value: bool, at_ms: i64| {
            let mut action_value = wa::SyncActionValue::default();
            action_value.privacy_setting_disable_link_previews_action =
                waproto::protobuf::MessageField::some({
                    let mut action =
                        wa::sync_action_value::PrivacySettingDisableLinkPreviewsAction::default();
                    action.is_previews_disabled = Some(value);
                    action
                });
            action_value.timestamp = Some(at_ms);
            set_mutation("setting_disableLinkPreviews", action_value)
        };
        // Newer choice first, older replay second: timestamp order wins.
        let batch = [disabled(true, 2000), disabled(false, 1000)];
        assert_eq!(latest_link_previews_disabled(&batch), Some((true, 2000)));
        let batch = [disabled(false, 1000), disabled(true, 2000)];
        assert_eq!(latest_link_previews_disabled(&batch), Some((true, 2000)));
    }

    #[test]
    fn extracts_primary_flag_bits_with_timestamp() {
        let mut value = wa::SyncActionValue::default();
        value.primary_feature = waproto::protobuf::MessageField::some({
            let mut feature = wa::sync_action_value::PrimaryFeature::default();
            feature.flags = vec![
                "link_preview".to_string(),
                "link_preview_hq_thumbnail".to_string(),
            ];
            feature
        });
        value.timestamp = Some(99);
        let m = set_mutation("primary_feature", value);
        assert_eq!(
            primary_link_preview_flags_action(&m),
            Some((true, true, 99))
        );

        let mut value = wa::SyncActionValue::default();
        value.primary_feature = waproto::protobuf::MessageField::some({
            wa::sync_action_value::PrimaryFeature::default()
        });
        let m = set_mutation("primary_feature", value);
        assert_eq!(
            primary_link_preview_flags_action(&m),
            Some((false, false, 0))
        );
    }
}

#[cfg(test)]
mod external_blob_tests {
    use super::*;
    use crate::appstate::patch_decode::WAPatchName;

    fn valid_reference(path: &str) -> wa::ExternalBlobReference {
        let mut reference = wa::ExternalBlobReference::default();
        reference.direct_path = Some(path.into());
        reference.media_key = Some(vec![]);
        reference.file_sha256 = Some(vec![]);
        reference.file_enc_sha256 = Some(vec![]);
        reference
    }
    fn valid_external_patch() -> wa::SyncdPatch {
        let mut patch = wa::SyncdPatch::default();
        let mut version = wa::SyncdVersion::default();
        version.version = Some(1);
        patch.version = version.into();
        patch.snapshot_mac = Some(vec![]);
        patch.patch_mac = Some(vec![]);
        let mut key = wa::KeyId::default();
        key.id = Some(vec![]);
        patch.key_id = key.into();
        patch.external_mutations = valid_reference("/mutations").into();
        patch
    }

    fn pl_with_snapshot_ref(snapshot_ref: Option<wa::ExternalBlobReference>) -> PatchList {
        PatchList {
            name: WAPatchName::Regular,
            has_more_patches: false,
            patches: Vec::new(),
            snapshot: None,
            snapshot_ref,
            error: None,
        }
    }

    #[test]
    fn external_snapshot_download_failure_propagates() {
        // A referenced blob that fails to download must error, not be swallowed
        // (which would apply an empty patch and advance the version).
        let mut pl = pl_with_snapshot_ref(Some(valid_reference("/blob")));
        let download = |_: &wa::ExternalBlobReference| -> Result<bytes::Bytes, ExternalBlobError> {
            Err(ExternalBlobError::download(std::io::Error::other(
                "simulated failure",
            )))
        };
        let error = download_external_blobs(&mut pl, &download).unwrap_err();
        assert!(format!("{error:#}").contains("simulated failure"));
    }

    #[test]
    fn external_snapshot_decode_failure_propagates() {
        // Download succeeds but the bytes aren't a valid SyncdSnapshot: the decode
        // error must propagate too, not just download errors.
        let mut pl = pl_with_snapshot_ref(Some(valid_reference("/blob")));
        let download = |_: &wa::ExternalBlobReference| -> Result<bytes::Bytes, ExternalBlobError> {
            Ok(bytes::Bytes::from_static(&[0xFF, 0xFF, 0xFF]))
        };
        let error = download_external_blobs(&mut pl, &download).unwrap_err();
        assert!(format!("{error:#}").contains("decode external snapshot"));
    }

    #[test]
    fn external_mutation_download_failure_propagates() {
        // The patch-level external_mutations path must propagate failures as well.
        let mut pl = PatchList {
            name: WAPatchName::Regular,
            has_more_patches: false,
            patches: vec![valid_external_patch()],
            snapshot: None,
            snapshot_ref: None,
            error: None,
        };
        let download = |_: &wa::ExternalBlobReference| -> Result<bytes::Bytes, ExternalBlobError> {
            Err(ExternalBlobError::download(std::io::Error::other(
                "simulated failure",
            )))
        };
        let error = download_external_blobs(&mut pl, &download).unwrap_err();
        assert!(format!("{error:#}").contains("simulated failure"));
    }

    /// The missing-key probe inlines before `process_one_patch_list` inlines
    /// again; the second pass must find nothing left to fetch.
    #[test]
    fn external_mutations_are_fetched_once() {
        let mut pl = PatchList {
            name: WAPatchName::Regular,
            has_more_patches: false,
            patches: vec![valid_external_patch()],
            snapshot: None,
            snapshot_ref: None,
            error: None,
        };
        let fetches = std::sync::atomic::AtomicUsize::new(0);
        // An empty buffer decodes as a `SyncdMutations` with no mutations.
        let download = |_: &wa::ExternalBlobReference| -> Result<bytes::Bytes, ExternalBlobError> {
            fetches.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(bytes::Bytes::new())
        };
        download_external_blobs(&mut pl, &download).expect("first inline");
        download_external_blobs(&mut pl, &download).expect("second inline");
        assert_eq!(fetches.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(pl.patches[0].external_mutations.is_unset());
    }

    #[test]
    fn no_external_refs_is_ok() {
        let mut pl = pl_with_snapshot_ref(None);
        let download = |_: &wa::ExternalBlobReference| -> Result<bytes::Bytes, ExternalBlobError> {
            Ok(bytes::Bytes::new())
        };
        assert!(download_external_blobs(&mut pl, &download).is_ok());
    }

    #[test]
    fn conflicting_mutation_sources_are_rejected_before_downloading() {
        let mut pl = pl_with_snapshot_ref(None);
        let mut patch = valid_external_patch();
        patch.mutations.push(wa::SyncdMutation::default());
        pl.patches.push(patch);
        let download = |_: &wa::ExternalBlobReference| -> Result<bytes::Bytes, ExternalBlobError> {
            panic!("invalid patch reached downloader")
        };
        let error = download_external_blobs(&mut pl, &download).unwrap_err();
        assert_eq!(
            error.validation_error().unwrap().metric.as_deref(),
            Some("PATCH_WITH_BOTH_INLINE_AND_EXTERNAL_MUTATIONS")
        );
        assert!(pl.patches[0].external_mutations.is_set());
    }
}

#[cfg(test)]
mod dedup_tests {
    use super::*;

    fn mutation(index_mac: &[u8]) -> wa::SyncdMutation {
        {
            let mut proto = wa::SyncdMutation::default();
            proto.record = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdRecord::default();
                proto.index = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdIndex::default();
                    proto.blob = Some(index_mac.to_vec());
                    proto
                });
                proto
            });
            proto
        }
    }

    /// Builds `n` mutations whose index MACs repeat every `distinct` values, so
    /// the distinct set is the first `distinct` MACs.
    fn build(n: usize, distinct: usize) -> Vec<wa::SyncdMutation> {
        (0..n)
            .map(|i| {
                let mut mac = vec![0u8; 32];
                mac[..8].copy_from_slice(&((i % distinct) as u64).to_le_bytes());
                mutation(&mac)
            })
            .collect()
    }

    fn mac_bytes(i: usize) -> IndexMac {
        let mut mac = [0u8; 32];
        mac[..8].copy_from_slice(&(i as u64).to_le_bytes());
        mac
    }

    fn expected(distinct: usize) -> Vec<IndexMac> {
        (0..distinct).map(mac_bytes).collect()
    }

    /// Dedups to the distinct index MACs across small and large N, dropping
    /// repeats. Order is unspecified (callers feed a HashMap lookup), so compare
    /// as sorted sets.
    #[test]
    fn dedups_to_distinct_macs() {
        for &n in &[8usize, 64, 65, 1000] {
            let distinct = (n / 2).max(1);
            let mut got = collect_unique_index_macs(&build(n, distinct));
            got.sort_unstable();
            let mut want = expected(distinct);
            want.sort_unstable();
            assert_eq!(got, want, "n = {n}");
        }
    }

    #[test]
    fn skips_mutations_without_index_blob() {
        let mutations = vec![
            mutation(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            wa::SyncdMutation::default(),
            mutation(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            mutation(b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        ];
        let mut macs = collect_unique_index_macs(&mutations);
        macs.sort_unstable();
        assert_eq!(
            macs,
            vec![
                *b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                *b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            ]
        );
    }
}

#[cfg(test)]
mod key_cache_tests {
    use super::*;

    fn expanded(byte: u8) -> AppStateKeyVersions {
        Arc::new(expand_app_state_keys(&[byte; 32])).into()
    }

    /// The cap is the whole bound: short of a clear, entries are only crowded
    /// out, and the oldest is the one that goes.
    #[test]
    fn the_key_cache_keeps_the_newest_entries_up_to_its_capacity() {
        let mut cache = KeyCache::default();
        for i in 0..(KeyCache::CAPACITY + 4) {
            cache.insert(AppStateKeyId::from_vec(vec![i as u8]), expanded(i as u8));
        }

        assert_eq!(cache.len(), KeyCache::CAPACITY);
        for evicted in 0..4u8 {
            assert!(
                cache.get(&AppStateKeyId::from_vec(vec![evicted])).is_none(),
                "key {evicted} is one of the four oldest and must have been evicted"
            );
        }
        for kept in 4..(KeyCache::CAPACITY + 4) {
            assert!(
                cache
                    .get(&AppStateKeyId::from_vec(vec![kept as u8]))
                    .is_some(),
                "key {kept} must be kept"
            );
        }
    }

    /// Re-expanding a key already held must not consume a second slot: the same
    /// key id can be looked up any number of times.
    #[test]
    fn re_inserting_a_key_id_does_not_grow_the_cache() {
        let mut cache = KeyCache::default();
        for _ in 0..(KeyCache::CAPACITY * 2) {
            cache.insert(AppStateKeyId::from_vec(vec![7]), expanded(7));
        }

        assert_eq!(cache.len(), 1);
        assert!(cache.get(&AppStateKeyId::from_vec(vec![7])).is_some());
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod future_layout_tests {
    use super::*;
    use crate::runtime::{AbortHandle, Runtime};
    use std::future::Future;
    use std::mem::{size_of, size_of_val};
    use std::pin::Pin;
    use std::time::Duration;

    struct LayoutRuntime;
    #[async_trait]
    impl Runtime for LayoutRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, _: Pin<Box<dyn Future<Output = ()> + Send>>) -> AbortHandle {
            unreachable!()
        }
        fn sleep(&self, _: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            unreachable!()
        }
        fn spawn_blocking(
            &self,
            _: Box<dyn FnOnce() + Send>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            unreachable!()
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    #[test]
    fn boxed_processing_phases_and_their_state_have_small_layouts() {
        let processor = AppStateProcessor::new(
            Arc::new(crate::store::InMemoryBackend::new()),
            Arc::new(LayoutRuntime),
        );
        let mut pl = PatchList {
            name: WAPatchName::Regular,
            has_more_patches: false,
            patches: Vec::new(),
            snapshot: None,
            snapshot_ref: None,
            error: None,
        };
        let keys = Arc::new(HashMap::new());
        let mut progress = PatchListProgress {
            state: HashState::default(),
            committed_state: HashState::default(),
            new_mutations: Vec::new(),
            business_batch_active: false,
        };
        let snapshot = {
            let future = processor.apply_patch_list_snapshot(
                wa::SyncdSnapshot::default().into(),
                &mut pl,
                keys.clone(),
                &mut progress,
                crate::appstate::MacValidation::Enabled,
            );
            size_of_val(&future)
        };
        let patch = {
            let future = processor.apply_patch_list_patch(
                wa::SyncdPatch::default(),
                "regular",
                keys,
                &mut progress,
                crate::appstate::MacValidation::Enabled,
                PatchPagePosition::Final,
            );
            size_of_val(&future)
        };
        let list =
            size_of_val(&processor.process_patch_list(pl, crate::appstate::MacValidation::Enabled));
        assert!(size_of::<PatchListProgress>() <= 512);
        assert!(
            snapshot <= 2048 && patch <= 2048 && list <= 2048,
            "snapshot={snapshot}, patch={patch}, controller={list}"
        );
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod prepared_validation_tests {
    use super::*;
    use crate::runtime::{AbortHandle, Runtime};
    use std::{
        future::Future,
        pin::Pin,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    std::thread_local! {
        pub(super) static METADATA_VALIDATION_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    struct TestRuntime {
        calls: Arc<AtomicUsize>,
        metadata_calls: Arc<AtomicUsize>,
        owner: std::thread::ThreadId,
    }
    #[async_trait]
    impl Runtime for TestRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) -> AbortHandle {
            let handle = tokio::spawn(future);
            AbortHandle::new(move || handle.abort())
        }
        fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(tokio::time::sleep(duration))
        }
        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let calls = self.calls.clone();
            let metadata_calls = self.metadata_calls.clone();
            let owner = self.owner;
            Box::pin(async move {
                tokio::task::spawn_blocking(move || {
                    assert_ne!(std::thread::current().id(), owner);
                    calls.fetch_add(1, Ordering::SeqCst);
                    METADATA_VALIDATION_CALLS.with(|calls| calls.set(0));
                    f();
                    METADATA_VALIDATION_CALLS.with(|calls| {
                        metadata_calls.fetch_add(calls.get(), Ordering::SeqCst);
                    });
                })
                .await
                .expect("blocking validation worker");
            })
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }
    fn snapshot(missing_mac: bool) -> wa::SyncdSnapshot {
        let mut snapshot = wa::SyncdSnapshot::default();
        let mut version = wa::SyncdVersion::default();
        version.version = Some(1);
        snapshot.version = version.into();
        if !missing_mac {
            snapshot.mac = Some(vec![]);
        }
        let mut key = wa::KeyId::default();
        key.id = Some(vec![]);
        snapshot.key_id = key.into();
        snapshot
    }
    fn list(snapshot: wa::SyncdSnapshot) -> PatchList {
        PatchList {
            name: WAPatchName::Regular,
            has_more_patches: false,
            patches: vec![],
            snapshot: Some(snapshot.into()),
            snapshot_ref: None,
            error: None,
        }
    }
    fn processor(calls: Arc<AtomicUsize>) -> AppStateProcessor {
        processor_with_metadata_calls(calls, Arc::new(AtomicUsize::new(0)))
    }
    fn processor_with_metadata_calls(
        calls: Arc<AtomicUsize>,
        metadata_calls: Arc<AtomicUsize>,
    ) -> AppStateProcessor {
        AppStateProcessor::new(
            Arc::new(crate::store::InMemoryBackend::new()),
            Arc::new(TestRuntime {
                calls,
                metadata_calls,
                owner: std::thread::current().id(),
            }),
        )
    }
    async fn metadata_token(
        processor: &AppStateProcessor,
        list: PatchList,
    ) -> MetadataValidatedPatchList {
        crate::runtime::blocking(&*processor.runtime, move || {
            MetadataValidatedPatchList::validate(list)
        })
        .await
    }

    #[tokio::test(flavor = "current_thread")]
    async fn compatibility_probe_rejects_conflicting_sources_without_mutating_or_downloading() {
        let processor = processor(Arc::new(AtomicUsize::new(0)));
        let mut patch = wa::SyncdPatch::default();
        let mut version = wa::SyncdVersion::default();
        version.version = Some(1);
        patch.version = version.into();
        patch.mutations.push(wa::SyncdMutation::default());
        patch.external_mutations = wa::ExternalBlobReference::default().into();
        let mut pl = PatchList {
            name: WAPatchName::Regular,
            has_more_patches: false,
            patches: vec![patch],
            snapshot: None,
            snapshot_ref: None,
            error: None,
        };
        let before = pl.patches[0].clone();
        let error = processor
            .missing_key_ids_after_inline(&mut pl, &|_| panic!("must reject before download"))
            .await
            .unwrap_err();
        assert_eq!(
            error
                .preparation_error()
                .and_then(AppStatePreparationError::validation_error)
                .unwrap()
                .metric
                .as_deref(),
            Some("PATCH_WITH_BOTH_INLINE_AND_EXTERNAL_MUTATIONS")
        );
        assert_eq!(pl.patches[0], before);
        pl.patches[0].version = Default::default();
        let error = processor
            .missing_key_ids_after_inline(&mut pl, &|_| panic!("must reject before download"))
            .await
            .unwrap_err();
        assert_eq!(
            error
                .preparation_error()
                .and_then(AppStatePreparationError::validation_error)
                .unwrap()
                .metric
                .as_deref(),
            Some("MISSING_PATCH_VERSION")
        );
        assert_eq!(pl.patches[0].mutations.len(), 1);
        assert!(pl.patches[0].external_mutations.as_option().is_some());
    }
    #[tokio::test(flavor = "current_thread")]
    async fn preparation_uses_blocking_workers_and_retains_snapshot_ownership() {
        let calls = Arc::new(AtomicUsize::new(0));
        let metadata_calls = Arc::new(AtomicUsize::new(0));
        let processor = processor_with_metadata_calls(calls.clone(), metadata_calls.clone());
        METADATA_VALIDATION_CALLS.with(|calls| calls.set(0));
        let mut snapshot = snapshot(false);
        let mut record = wa::SyncdRecord::default();
        let mut index = wa::SyncdIndex::default();
        index.blob = Some(vec![]);
        record.index = index.into();
        let mut value = wa::SyncdValue::default();
        value.blob = Some(vec![7; 64]);
        record.value = value.into();
        let mut key = wa::KeyId::default();
        key.id = Some(vec![]);
        record.key_id = key.into();
        snapshot.records.push(record);
        let ptr = snapshot.records[0].value.blob.as_ref().unwrap().as_ptr() as usize;
        let validated = metadata_token(&processor, list(snapshot)).await;
        assert!(validated.can_download());
        assert_eq!(metadata_calls.load(Ordering::SeqCst), 1);
        let prepared = processor
            .prepare_metadata_validated_patch_list(validated, &|_| {
                panic!("inline snapshot must not download")
            })
            .await;
        assert!(prepared.is_ready());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(metadata_calls.load(Ordering::SeqCst), 1);
        METADATA_VALIDATION_CALLS.with(|calls| assert_eq!(calls.get(), 0));
        let Some(PatchSnapshot::Owned(snapshot)) = &prepared.list().snapshot else {
            panic!("an inline snapshot must preserve its owned records");
        };
        assert_eq!(
            snapshot.records[0].value.blob.as_ref().unwrap().as_ptr() as usize,
            ptr
        );
        assert!(
            processor
                .process_prepared_patch_list(prepared, crate::appstate::MacValidation::Disabled)
                .await
                .is_err()
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "processing adds only its crypto worker, not another validation pass"
        );
    }
    #[tokio::test(flavor = "current_thread")]
    async fn both_processing_adapters_preserve_missing_snapshot_integrity_recovery() {
        let processor = processor(Arc::new(AtomicUsize::new(0)));
        for missing_mac in [true, false] {
            let mut snapshot = snapshot(missing_mac);
            if !missing_mac {
                snapshot.key_id = Default::default();
            }
            let prepared = processor
                .prepare_patch_list(list(snapshot.clone()), &|_| panic!("inline"))
                .await;
            let error = processor
                .process_prepared_patch_list(prepared, crate::appstate::MacValidation::Enabled)
                .await
                .unwrap_err();
            assert!(matches!(
                error
                    .preparation_error()
                    .map(AppStatePreparationError::kind),
                Some(AppStatePreparationErrorKind::SnapshotIntegrity(_))
            ));
            assert!(
                error
                    .preparation_error()
                    .and_then(AppStatePreparationError::validation_error)
                    .is_some()
            );
            let prepared = processor
                .prepare_patch_list(list(snapshot), &|_| panic!("inline"))
                .await;
            let error = processor
                .process_one_prepared_patch_list(prepared, crate::appstate::MacValidation::Enabled)
                .await
                .unwrap_err();
            assert!(matches!(
                error
                    .preparation_error()
                    .map(AppStatePreparationError::kind),
                Some(AppStatePreparationErrorKind::SnapshotIntegrity(_))
            ));
            assert!(
                error
                    .preparation_error()
                    .and_then(AppStatePreparationError::validation_error)
                    .is_some()
            );
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn metadata_failure_is_retained_before_any_download_or_second_validation() {
        let calls = Arc::new(AtomicUsize::new(0));
        let metadata_calls = Arc::new(AtomicUsize::new(0));
        let processor = processor_with_metadata_calls(calls.clone(), metadata_calls.clone());
        let mut snapshot = snapshot(true);
        snapshot.key_id = Default::default();
        let validated = metadata_token(&processor, list(snapshot)).await;
        assert!(!validated.can_download());
        assert!(matches!(
            validated.error.as_ref().map(AppStatePreparationError::kind),
            Some(AppStatePreparationErrorKind::SnapshotIntegrity(_))
        ));
        let prepared = processor
            .prepare_metadata_validated_patch_list(validated, &|_| panic!("invalid metadata"))
            .await;
        let error = processor
            .process_prepared_patch_list(prepared, crate::appstate::MacValidation::Enabled)
            .await
            .unwrap_err();
        assert_eq!(
            error
                .preparation_error()
                .and_then(AppStatePreparationError::validation_error)
                .unwrap()
                .metric
                .as_deref(),
            Some("MISSING_SNAPSHOT_MAC")
        );
        assert!(matches!(
            error
                .preparation_error()
                .map(AppStatePreparationError::kind),
            Some(AppStatePreparationErrorKind::SnapshotIntegrity(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(metadata_calls.load(Ordering::SeqCst), 1);
    }

    fn external_reference() -> wa::ExternalBlobReference {
        let mut reference = wa::ExternalBlobReference::default();
        reference.direct_path = Some("/synthetic-appstate".into());
        reference.media_key = Some(vec![1; 32]);
        reference.file_sha256 = Some(vec![2; 32]);
        reference.file_enc_sha256 = Some(vec![3; 32]);
        reference
    }

    #[tokio::test(flavor = "current_thread")]
    #[allow(clippy::disallowed_methods)]
    async fn checked_metadata_still_validates_decoded_content_and_then_batch_versions() {
        use waproto::protobuf::Message;
        let processor = processor(Arc::new(AtomicUsize::new(0)));
        let mut external_snapshot = list(snapshot(false));
        external_snapshot.snapshot = None;
        external_snapshot.snapshot_ref = Some(external_reference());
        let validated = metadata_token(&processor, external_snapshot).await;
        assert!(validated.can_download());
        let downloads = AtomicUsize::new(0);
        let invalid_snapshot = bytes::Bytes::from(snapshot(true).encode_to_vec());
        let prepared = processor
            .prepare_metadata_validated_patch_list(validated, &|_| {
                downloads.fetch_add(1, Ordering::SeqCst);
                Ok(invalid_snapshot.clone())
            })
            .await;
        assert_eq!(downloads.load(Ordering::SeqCst), 1);
        let error = processor
            .process_prepared_patch_list(prepared, crate::appstate::MacValidation::Enabled)
            .await
            .unwrap_err();
        assert_eq!(
            error
                .preparation_error()
                .and_then(AppStatePreparationError::validation_error)
                .unwrap()
                .metric
                .as_deref(),
            Some("MISSING_SNAPSHOT_MAC")
        );

        let mut patch = wa::SyncdPatch::default();
        let mut version = wa::SyncdVersion::default();
        version.version = Some(1);
        patch.version = version.into();
        patch.snapshot_mac = Some(vec![]);
        patch.patch_mac = Some(vec![]);
        let mut key = wa::KeyId::default();
        key.id = Some(vec![]);
        patch.key_id = key.into();
        patch.external_mutations = external_reference().into();
        let mut duplicate_versions = list(snapshot(false));
        duplicate_versions.snapshot = None;
        duplicate_versions.patches = vec![patch.clone(), patch];
        let validated = metadata_token(&processor, duplicate_versions).await;
        assert!(
            validated.can_download(),
            "batch errors belong after inlining"
        );
        downloads.store(0, Ordering::SeqCst);
        let prepared = processor
            .prepare_metadata_validated_patch_list(validated, &|_| {
                downloads.fetch_add(1, Ordering::SeqCst);
                Ok(bytes::Bytes::new())
            })
            .await;
        assert_eq!(downloads.load(Ordering::SeqCst), 2);
        let error = processor
            .process_prepared_patch_list(prepared, crate::appstate::MacValidation::Enabled)
            .await
            .unwrap_err();
        assert_eq!(
            error
                .preparation_error()
                .and_then(AppStatePreparationError::validation_error)
                .unwrap()
                .metric
                .as_deref(),
            Some("DUPLICATE_PATCH_VERSION_IN_COLLECTION")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn raw_collection_errors_skip_metadata_and_downloads() {
        let calls = Arc::new(AtomicUsize::new(0));
        let metadata_calls = Arc::new(AtomicUsize::new(0));
        let processor = processor_with_metadata_calls(calls.clone(), metadata_calls.clone());
        let mut list = list(snapshot(true));
        list.error = Some(CollectionSyncError::Retry {
            code: 503,
            text: "synthetic retry".into(),
        });
        let validated = metadata_token(&processor, list).await;
        assert!(!validated.can_download());
        let prepared = processor
            .prepare_metadata_validated_patch_list(validated, &|_| panic!("collection error"))
            .await;
        assert!(prepared.list().error.is_some());
        assert!(!prepared.is_ready());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(metadata_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    #[allow(clippy::disallowed_methods)]
    async fn preparation_keeps_distinct_references_with_the_same_path_separate() {
        use waproto::protobuf::Message;
        let processor = processor(Arc::new(AtomicUsize::new(0)));
        let mut pl = PatchList {
            name: WAPatchName::Regular,
            has_more_patches: false,
            patches: vec![],
            snapshot: None,
            snapshot_ref: None,
            error: None,
        };
        let mut blobs = Vec::new();
        for index in [1u8, 2] {
            let mut patch = wa::SyncdPatch::default();
            let mut version = wa::SyncdVersion::default();
            version.version = Some(u64::from(index));
            patch.version = version.into();
            patch.snapshot_mac = Some(vec![]);
            patch.patch_mac = Some(vec![]);
            let mut key = wa::KeyId::default();
            key.id = Some(vec![]);
            patch.key_id = key.clone().into();
            let mut reference = wa::ExternalBlobReference::default();
            reference.direct_path = Some("/same".into());
            reference.media_key = Some(vec![index]);
            reference.file_sha256 = Some(vec![]);
            reference.file_enc_sha256 = Some(vec![]);
            patch.external_mutations = reference.into();
            pl.patches.push(patch);
            let mut record = wa::SyncdRecord::default();
            let mut blob = wa::SyncdIndex::default();
            blob.blob = Some(vec![index]);
            record.index = blob.into();
            let mut value = wa::SyncdValue::default();
            value.blob = Some(vec![index]);
            record.value = value.into();
            record.key_id = key.into();
            let mut mutation = wa::SyncdMutation::default();
            mutation.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
            mutation.record = record.into();
            let mut mutations = wa::SyncdMutations::default();
            mutations.mutations.push(mutation);
            blobs.push(bytes::Bytes::from(mutations.encode_to_vec()));
        }
        let resolver = |reference: &wa::ExternalBlobReference| {
            Ok(blobs[usize::from(reference.media_key.as_ref().unwrap()[0] - 1)].clone())
        };
        let prepared = processor.prepare_patch_list(pl, &resolver).await;
        assert!(prepared.is_ready());
        for (position, patch) in prepared.list().patches.iter().enumerate() {
            assert_eq!(
                patch.mutations[0].record.index.blob.as_deref(),
                Some(&[(position + 1) as u8][..])
            );
        }
    }

    #[test]
    fn wasa_root_secret_action_rejects_non_bot_jids() {
        let mut act = wa::sync_action_value::WASARootSecretAction::default();
        act.secrets =
            vec![wa::sync_action_value::wasa_root_secret_action::RootSecretEntry::default()];
        let mut val = wa::SyncActionValue::default();
        val.wasa_root_secret_action = waproto::protobuf::MessageField::some(act);

        for invalid_jid in ["12345@s.whatsapp.net", "12345@lid", "@bot", "not-a-jid"] {
            let m = Mutation {
                index: vec!["wasa_root_secret".into(), invalid_jid.into()],
                operation: wa::syncd_mutation::SyncdOperation::Set,
                action_value: Some(val.clone()),
            };
            assert!(
                wasa_root_secret_action(&m).is_none(),
                "expected non-bot JID {invalid_jid} to be rejected"
            );
        }

        let valid = Mutation {
            index: vec!["wasa_root_secret".into(), "1807055946647697@bot".into()],
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some(val),
        };
        let (bot, _) = wasa_root_secret_action(&valid).expect("valid @bot JID should parse");
        assert_eq!(bot.server, wacore_binary::Server::Bot);
        assert_eq!(bot.user, "1807055946647697");

        let mut other = valid.clone();
        other.index[1] = "1807055946647698@bot".into();
        let ordered = ordered_wasa_root_mutations(&[valid.clone(), other, valid], 12);
        assert_eq!(
            ordered
                .iter()
                .map(|update| update.revision)
                .collect::<Vec<_>>(),
            vec![
                WasaAppStateRevision::mutation(12, 0),
                WasaAppStateRevision::complete(12),
                WasaAppStateRevision::complete(12),
            ]
        );
    }
}
