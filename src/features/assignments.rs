//! WhatsApp Business chat assignment requires an SMB account with
//! `smb_md_agent_chat_assignment_enabled`. Reads reflect synced regular state.
//! Older sessions may need a full regular sync. Opened status is independent.

use crate::appstate_sync::Mutation;
use crate::client::{AppStateDispatchOutcome, Client};
use crate::features::chat_actions::AppStateError;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use wa::syncd_mutation::SyncdOperation;
use wacore::appstate::schemas;
use wacore::store::error::{Result as StoreResult, StoreError};
pub use wacore::types::events::BusinessAgent;
use wacore::types::events::{AppStateSyncOrigin, ChatAssignmentUpdate, DeviceAgentUpdate, Event};
use wacore_binary::Jid;
use waproto::whatsapp as wa;

#[derive(Clone, Serialize, Deserialize)]
struct Agent {
    name: String,
    device_id: Option<i32>,
    deleted: bool,
}

/// One chat's assignment: the owning agent (empty for an explicit
/// clear) and the sequence that orders competing aliases of the same
/// chat. Entries are kept even when the referenced agent has not
/// synced yet.
#[derive(Clone)]
struct ChatEntry {
    agent: String,
    sequence: u64,
}

/// Marks a comparison tombstone left by a clear that actually
/// dispatched: minted at dispatch into the comparison, or attached
/// at merge time only to clears dispatched in this process (see
/// `LiveDirectory::dispatched_clears`). The tag rides in the
/// persisted sequence so the evidence survives restarts and merges
/// with its delivery position against competing alias owners;
/// manifestly stored clears stay untagged and prove no delivery.
/// Order comparisons mask the tag off. Real counters never
/// approach the tag bit.
const LIVE_ORDER_TAG: u64 = 1 << 63;

/// Scans of one mapping view finalization tolerates before giving
/// up as not-ready. A genuine mid-scan mapping change settles on
/// the next scan; three covers back-to-back changes without letting
/// a flapping store hold the directory slot.
const MAX_FINALIZATION_SCAN_ATTEMPTS: usize = 3;

#[derive(Default, Clone)]
pub(crate) struct Directory {
    agents: HashMap<String, Agent>,
    chats: HashMap<String, ChatEntry>,
    sequence: u64,
    // Comparison snapshot for an unfinished replacement, persisted with
    // this directory so a restart mid-snapshot can still announce the
    // removals. Flat by invariant: its own previous and pending are
    // always empty. Absent on rows written before this field existed.
    pending: Option<Box<Directory>>,
    // An unfinished snapshot spans pages. Never serialize the previous view.
    previous: Option<Box<Directory>>,
}

impl Directory {
    fn agent(&self, id: &str) -> Option<&Agent> {
        self.agents.get(id)
    }

    fn insert_agent(&mut self, id: String, agent: Agent) {
        self.agents.insert(id, agent);
    }

    fn remove_agent(&mut self, id: &str) {
        self.agents.remove(id);
    }

    fn entry(&self, key: &str) -> Option<&ChatEntry> {
        self.chats.get(key)
    }

    #[cfg(test)]
    pub(crate) fn pending_present_for_test(&self) -> bool {
        self.pending.is_some()
    }

    fn insert_entry(&mut self, key: String, entry: ChatEntry) {
        self.chats.insert(key, entry);
    }

    /// Overlay additions the live view already announced onto an
    /// outstanding comparison, so a superseding snapshot's
    /// finalization can remove them if it omits them. Entries the
    /// comparison already holds keep their relative order (and any
    /// dispatched-clear tag) across merges; only entries the live
    /// view announces differently move to the derived segment,
    /// ordered by live sequence. A live empty entry never displaces
    /// a comparison entry, and it earns the delivery tag only when
    /// dispatch actually ran for that key in this process
    /// (`dispatched_clears`); a clear merely loaded from storage
    /// stays untagged and proves no delivery.
    fn merge_announced(
        mut obligation: Directory,
        live: &Directory,
        dispatched_clears: &HashSet<String>,
    ) -> Directory {
        for (id, agent) in &live.agents {
            let changed = obligation.agent(id).is_none_or(|old| {
                old.name != agent.name
                    || old.device_id != agent.device_id
                    || old.deleted != agent.deleted
            });
            if changed {
                obligation.insert_agent(id.clone(), agent.clone());
            }
        }
        // A live assignment overlays the comparison by delivery order,
        // never by raw sequence rank: publication resets the counter,
        // so a later announcement can carry a lower sequence than the
        // older entry it supersedes (including an empty tombstone).
        // An empty-owner live entry is a stored clear, not an announced
        // addition: never overwrite the still-owed owner with it, so an
        // undispatched clear cannot hide the owner finalization owes.
        let mut derived: Vec<(&String, &ChatEntry)> = Vec::new();
        for (key, entry) in &live.chats {
            let superseded = match obligation.chats.get(key) {
                // Same owner, or an empty entry against any comparison
                // entry: the comparison position stands.
                Some(old) => !entry.agent.is_empty() && old.agent != entry.agent,
                None => true,
            };
            if superseded {
                obligation.chats.remove(key);
                derived.push((key, entry));
            }
        }
        derived.sort_by(|a, b| a.1.sequence.cmp(&b.1.sequence).then_with(|| a.0.cmp(b.0)));
        // Renumber into one shared order: surviving comparison
        // entries in their existing relative order (tags preserved),
        // then derived entries in live order. Finalization compares
        // aliases within this map, so its sequences must come from a
        // single counter space; order comparisons mask the tag off.
        let mut merged: Vec<(String, ChatEntry)> = obligation.chats.into_iter().collect();
        merged.sort_by(|a, b| {
            (a.1.sequence & !LIVE_ORDER_TAG)
                .cmp(&(b.1.sequence & !LIVE_ORDER_TAG))
                .then_with(|| a.0.cmp(&b.0))
        });
        let mut chats: HashMap<String, ChatEntry> =
            HashMap::with_capacity(merged.len() + derived.len());
        let mut sequence = 0;
        for (key, mut entry) in merged {
            sequence += 1;
            entry.sequence = (entry.sequence & LIVE_ORDER_TAG) | sequence;
            chats.insert(key, entry);
        }
        for (key, entry) in derived {
            sequence += 1;
            let delivered = entry.agent.is_empty() && dispatched_clears.contains(key);
            chats.insert(
                key.clone(),
                ChatEntry {
                    agent: entry.agent.clone(),
                    sequence: sequence | if delivered { LIVE_ORDER_TAG } else { 0 },
                },
            );
        }
        obligation.chats = chats;
        obligation.sequence = sequence;
        obligation
    }

    /// Borrowed entries in key order, for the few outputs whose order
    /// is observable: serialization, API results, and announcements.
    fn sorted_agents(&self) -> Vec<(&String, &Agent)> {
        let mut entries: Vec<(&String, &Agent)> = self.agents.iter().collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
        entries
    }

    fn sorted_chats(&self) -> Vec<(&String, &ChatEntry)> {
        let mut entries: Vec<(&String, &ChatEntry)> = self.chats.iter().collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
        entries
    }

    /// Keys of chats assigned to `agent_id`, in lexical order.
    /// Filtering before sorting keeps this proportional to matches,
    /// not to the whole directory.
    fn keys_for_agent(&self, agent_id: &str) -> Vec<&String> {
        let mut keys: Vec<&String> = self
            .chats
            .iter()
            .filter(|(_, entry)| entry.agent == agent_id)
            .map(|(key, _)| key)
            .collect();
        keys.sort_unstable();
        keys
    }

    fn current<'a>(&'a self, jid: &str, alternate: Option<&str>) -> Option<&'a str> {
        let latest = [Some(jid), alternate]
            .into_iter()
            .flatten()
            .filter_map(|key| self.entry(key).map(|entry| (key, entry.sequence)))
            .max_by_key(|(_, sequence)| *sequence)?;
        self.entry(latest.0)
            .map(|entry| entry.agent.as_str())
            .filter(|id| !id.is_empty())
    }

    fn forget(&mut self, key: &str) {
        self.chats.remove(key);
    }

    /// Move one dispatched owner announcement to the end of every
    /// pending comparison order, under the announced JID itself.
    /// The entry comparison already holds for that form is updated
    /// in place, or inserted at the new rank when absent. Recording
    /// the rank under the other form instead would let a later clear
    /// of that form, dispatched after the alias expired, leave this
    /// form absent from the comparison, and a merge would then
    /// insert it after the clear tombstone and emit a duplicate
    /// clear. Recording under the announced form keeps this
    /// announcement ahead of that later tombstone in either
    /// direction, so the tombstone settles it.
    ///
    /// When the caller proved the alias reciprocal (`alternate`), a
    /// non-empty owner under that other form is superseded by this
    /// announcement and retires from the comparison. A single
    /// surviving direction proves nothing: the other form can
    /// already belong to a newer LID, and retiring it would suppress
    /// its legitimate clear. Leaving a superseded owner in place
    /// would let finalization treat it as a separate omitted chat
    /// once the alias expires. Empty entries stay: a tombstone
    /// there is delivery evidence an older dispatched clear left
    /// behind, and it never queues a clear of its own. With no
    /// verified alias the other form stays untouched, which is what
    /// keeps the later-clear case above working. Callers run this
    /// only for an announcement that actually dispatched, never for
    /// a preparation or publication copy.
    /// Returns whether any comparison order changed.
    fn refresh_announced_owner(&mut self, key: &str, owner: &str, alternate: Option<&str>) -> bool {
        if self.previous.is_none() && self.pending.is_none() {
            return false;
        }
        let mut changed = false;
        for comparison in [self.previous.as_mut(), self.pending.as_mut()]
            .into_iter()
            .flatten()
        {
            comparison.sequence = comparison.sequence.saturating_add(1);
            let sequence = comparison.sequence;
            match comparison.chats.get_mut(key) {
                Some(entry) => {
                    if entry.agent != owner {
                        entry.agent.clear();
                        entry.agent.push_str(owner);
                        changed = true;
                    }
                    if entry.sequence != sequence {
                        entry.sequence = sequence;
                        changed = true;
                    }
                }
                None => {
                    comparison.insert_entry(
                        key.to_owned(),
                        ChatEntry {
                            agent: owner.to_owned(),
                            sequence,
                        },
                    );
                    changed = true;
                }
            }
            if let Some(other) = alternate
                && other != key
                && comparison
                    .entry(other)
                    .is_some_and(|entry| !entry.agent.is_empty())
            {
                comparison.forget(other);
                changed = true;
            }
        }
        changed
    }
}

// The persisted shape splits each entry across the `chats` and `order`
// maps, as rows written before the two were merged in memory. Manual
// serialization over sorted borrowed entries keeps that format
// byte-compatible and deterministic; deserialization goes through a
// derived shadow with the same required/duplicate-field strictness
// as the derived form it replaces, merging both maps into the
// in-memory entries with last-wins map semantics.
struct ChatOwners<'a>(&'a [(&'a String, &'a ChatEntry)]);

impl Serialize for ChatOwners<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, entry) in self.0 {
            map.serialize_entry(key, &entry.agent)?;
        }
        map.end()
    }
}

struct ChatSequences<'a>(&'a [(&'a String, &'a ChatEntry)]);

impl Serialize for ChatSequences<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, entry) in self.0 {
            map.serialize_entry(key, &entry.sequence)?;
        }
        map.end()
    }
}

struct AgentEntries<'a>(&'a [(&'a String, &'a Agent)]);

impl Serialize for AgentEntries<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, agent) in self.0 {
            map.serialize_entry(key, agent)?;
        }
        map.end()
    }
}

impl Serialize for Directory {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let agents = self.sorted_agents();
        let chats = self.sorted_chats();
        let mut state = serializer.serialize_struct("Directory", 5)?;
        state.serialize_field("agents", &AgentEntries(&agents))?;
        state.serialize_field("chats", &ChatOwners(&chats))?;
        state.serialize_field("order", &ChatSequences(&chats))?;
        state.serialize_field("sequence", &self.sequence)?;
        state.serialize_field("pending", &self.pending)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for Directory {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct DirectoryIn {
            agents: HashMap<String, Agent>,
            chats: HashMap<String, String>,
            #[serde(default)]
            order: HashMap<String, u64>,
            #[serde(default)]
            sequence: u64,
            #[serde(default)]
            pending: Option<Box<Directory>>,
        }
        let DirectoryIn {
            agents,
            chats: chats_in,
            order,
            sequence,
            pending,
        } = DirectoryIn::deserialize(deserializer)?;
        let mut chats = HashMap::with_capacity(chats_in.len());
        for (key, agent) in chats_in {
            let sequence = order.get(&key).copied().unwrap_or_default();
            chats.insert(key, ChatEntry { agent, sequence });
        }
        Ok(Directory {
            agents,
            chats,
            sequence,
            pending,
            previous: None,
        })
    }
}

/// One replacement attempt opened by a preparation. Publication is bound
/// to its token, so a delayed completion from a retired sync task cannot
/// publish over a newer view. Finalization is serialized by the
/// operation lock instead; see `begin_operation`.
struct PendingAttempt {
    token: u64,
    version: u64,
    total: u32,
}

/// Live view plus publication state for its dispatch stream. The
/// watermark `(version, position, total)` is the last assignment dispatch
/// context actually applied, so a delayed older dispatch cannot overwrite
/// a newer one under the same lock. `pending` is the replacement attempt
/// its preparation opened, still awaiting its publication. `durable_seen`
/// records that a directory row was actually observed; without it the
/// backend may be a legacy one that drops directory bytes, and reloads
/// Prune lifecycle for the pending-removal comparison: explicit
/// removals dispatch into `Dirty`, the batch-end flush attempts the
/// captured-byte CAS, and a failure is owed a retry (`Failed` against
/// the captured row, `Carried` when a successor preparation's pending
/// lineage still derives from the pruned live copies). A successful
/// prune (or a discharge, or adopting a different durable row)
/// returns to `Clean`. The retry flag is independent: it is cleared
/// by a prune success only when the state proves the retry was owed
/// to that prune.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum PruneState {
    #[default]
    Clean,
    Dirty,
    Failed,
    Carried,
}

/// must never clear the in-memory view. `retry_reconcile` marks a failed
/// reconciliation for retry on the next public read. None of this is
/// stored in the durable directory blob.
#[derive(Default)]
pub(crate) struct LiveDirectory {
    directory: Directory,
    version: u64,
    position: u32,
    total: u32,
    generation: u64,
    pending: Option<PendingAttempt>,
    finalize_generation: Option<u64>,
    durable_seen: bool,
    /// Set only by an in-session snapshot discharge. Loading a durable
    /// row never sets it: a partial snapshot can persist the same shape.
    snapshot_complete: bool,
    retry_reconcile: bool,
    prune_state: PruneState,
    // Captured row bytes: the latest proposal once preparation runs,
    // so prunes and discharges CAS against the row they were built
    // from. `committed_bytes` is kept separate: the last row actually
    // observed in storage. A rolled-back successor must match against
    // the committed row, not the unlanded proposal, or reconciliation
    // would restore owners the pruned comparison already dropped.
    durable_bytes: Option<Vec<u8>>,
    committed_bytes: Option<Vec<u8>>,
    // Chat keys whose clear actually dispatched in this process.
    // Merge-time tagging of a live empty entry requires this
    // provenance; entries loaded from storage are absent here, and
    // a reload from storage clears the set. Delivery already
    // recorded as a tagged tombstone inside a comparison survives
    // independently of this set.
    dispatched_clears: HashSet<String>,
    // Alias resolutions prepared for one combined dispatch batch,
    // one per prepared chat-assignment position across every
    // committed segment of that batch. Dispatch applies the
    // committed resolution for its combined position instead of
    // resolving the cache again, so an expiry between the phases
    // cannot diverge from the committed directory. The identity
    // names the last confirmed prefix, so an error dispatch answers
    // from committed segments only. Entries leave as their dispatch
    // consumes them. The rest clear at the batch end, at operation
    // end, or on reload, and never persist.
    committed_alternates: Option<CommittedAlternates>,
}

/// The committed alias resolutions for one combined batch. The
/// map holds chat positions only, keyed by combined delivery
/// position, so a batch of mostly foreign mutations retains
/// nothing for them. A present key with a `None` value is a
/// resolution that came back empty at preparation time. An absent
/// key means no preparation covered that position, and dispatch
/// resolves the cache live instead.
struct CommittedAlternates {
    version: u64,
    total: u32,
    alternates: HashMap<u32, CommittedAlternate>,
}

/// One preparation-time alias resolution. `verified` carries the
/// other form only when the pair was reciprocal while preparation
/// resolved it, so dispatch can retire that form even when the
/// cache expires between preparation and dispatch. A resolution
/// whose reverse direction already named a different counterpart
/// stays unverified and retires nothing.
#[derive(Debug, PartialEq)]
struct CommittedAlternate {
    alternate: Option<String>,
    verified: Option<String>,
}

impl LiveDirectory {
    fn new(directory: Directory, durable_version: u64, durable_seen: bool) -> Self {
        let snapshot_complete = false;
        Self {
            directory,
            version: durable_version,
            position: if durable_seen { u32::MAX } else { 0 },
            total: 0,
            generation: 0,
            pending: None,
            finalize_generation: None,
            durable_seen,
            snapshot_complete,
            retry_reconcile: false,
            prune_state: PruneState::Clean,
            durable_bytes: None,
            committed_bytes: None,
            dispatched_clears: HashSet::new(),
            committed_alternates: None,
        }
    }

    fn is_complete(&self, slot_incomplete: bool, commit_settled: bool) -> bool {
        self.snapshot_complete
            && self.pending.is_none()
            && self.directory.previous.is_none()
            && self.directory.pending.is_none()
            && !self.retry_reconcile
            && !slot_incomplete
            && commit_settled
    }
}

/// Held across one sync operation's process, dispatch, and finalization
/// for the regular collection. Dropping it releases the operation.
pub(crate) struct AssignmentsOperation {
    _guard: async_lock::MutexGuardArc<()>,
}

/// The persistent lazy slot: created without any IO, it owns the
/// operation lock every caller shares plus the live view once storage
/// has been read. The lock therefore exists even when initializing the
/// live view from storage fails, and cold slots cost nothing until a
/// read, preparation, or dispatch initializes them.
#[derive(Default)]
pub(crate) struct LiveSlot {
    operation: Arc<async_lock::Mutex<()>>,
    live: Option<LiveDirectory>,
    /// An operation is in flight (armed by `begin_operation` after it
    /// acquires the operation lock, disarmed by `end_operation` or a
    /// successful reconcile). Kept on the slot, not the live view, so
    /// arming works before the first preparation initializes the view:
    /// a cold operation cancelled after its first commit must still
    /// reconcile on the next read. Cancellation while waiting for the
    /// operation lock never touches it, so it cannot disarm the active
    /// writer.
    incomplete: bool,
    /// Weak view of the last prepared directory commit's lease.
    /// The strong lease lives in the prepared write (and, for
    /// SQLite, in the write record cloned into the worker), so it
    /// stays active until the actual backend commit completes,
    /// even when the owning future was cancelled after admission.
    /// Reads leave the marker armed while it is active; the next
    /// operation awaits its actual release before reconciling.
    commit_in_flight: Option<wacore::appstate_sync::DirectoryCommitLeaseWeak>,
}

/// Outcome of a compare-and-swap rewrite of the durable directory
/// starting from bytes this manager captured. `Stale` installs and
/// adopts nothing; it carries the proposed replacement bytes when
/// one could be built, so a caller
/// whose acknowledgement was lost can prove the write landed by
/// comparing authoritative bytes (empty when no proposal could be
/// built).
enum DirectoryRewrite {
    Replaced(Vec<u8>),
    AlreadyCurrent,
    Stale(Option<Vec<u8>>),
}

enum Change {
    Agent(String, Option<Agent>),
    Chat(Jid, Option<String>),
}

/// The live chat keys one `Change::Chat` application touched.
/// `alternate` names the other alias form, forgotten when the chat
/// key was written. `verified_alternate` names that form only when
/// the pair was reciprocal at resolution time. `delivered_clear`
/// is true only when a dispatch left the chat key as a live empty
/// tombstone. Dispatch uses this to update clear provenance for
/// exactly these keys.
struct ChatTouch {
    key: String,
    alternate: Option<String>,
    verified_alternate: Option<String>,
    delivered_clear: bool,
}

fn parse(m: &Mutation) -> Option<Change> {
    let [kind, key] = m.index.as_slice() else {
        return None;
    };
    if key.is_empty() {
        return None;
    }
    if kind == schemas::AGENT.name {
        if m.operation == SyncdOperation::Remove {
            return Some(Change::Agent(key.clone(), None));
        }
        let a = m.action_value.as_ref()?.agent_action.as_option()?;
        return Some(Change::Agent(
            key.clone(),
            Some(Agent {
                name: a.name.clone().unwrap_or_default(),
                device_id: a.device_id,
                deleted: a.is_deleted.unwrap_or_default(),
            }),
        ));
    }
    if kind != schemas::CHAT_ASSIGNMENT.name
        || m.operation != SyncdOperation::Set
        || !key.contains('@')
    {
        return None;
    }
    let chat = key.parse::<Jid>().ok()?.to_non_ad();
    if chat.user.is_empty() {
        return None;
    }
    let a = m.action_value.as_ref()?.chat_assignment.as_option()?;
    Some(Change::Chat(
        chat,
        a.device_agent_id.clone().filter(|s| !s.is_empty()),
    ))
}

/// Completeness of the synced regular assignments collection.
///
/// Only an in-session discharge earns `Complete`; no durable row shape,
/// login state, or row count does. This is a point-in-time answer:
/// hosts that need the directory itself should use the `*_if_complete`
/// reads, which evaluate completeness inside the same lock hold as the
/// read instead of asking callers to revalidate across two calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ChatAssignmentsReadiness {
    Complete,
    Incomplete,
}

/// One chat's persisted assignment to a business agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ChatAssignment {
    pub chat_jid: Jid,
    /// The owning agent's ID, or `None` for an explicit clear
    /// (unassignment). A clear is kept, not dropped: recorded under
    /// one alias form, it can supersede an older assignment under
    /// the other form, and dropping it would report that older
    /// owner as current. The agent record itself may not have
    /// synced yet, so an ID here is not guaranteed to appear in
    /// [`ChatAssignmentsView::agents`].
    pub agent_id: Option<String>,
    /// Orders competing alias forms (PN and LID) of the same chat:
    /// when both forms carry an entry, the higher sequence is the
    /// later one. Only relative order within one view matters.
    pub sequence: u64,
}

/// The persisted business agents directory, read without a live
/// [`Client`]: the agents and chat assignments a store holds for a
/// paused or logged-out account, an export, or an admin view.
///
/// `readiness` is always [`ChatAssignmentsReadiness::Incomplete`]
/// here: completeness is earned only by an in-session snapshot
/// discharge (see [`ChatAssignmentsReadiness`]), and no durable row
/// proves it, so a persisted view never claims the collection is
/// whole. Agents include soft-deleted records, sorted by ID, with
/// `is_me` and the primary agent's name resolved from the stored
/// device exactly as [`ChatAssignments::agents`] resolves them.
/// Assignments are sorted lexically by chat JID and include
/// explicit clears; both alias forms of a chat may appear, with
/// [`ChatAssignment::sequence`] ordering them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ChatAssignmentsView {
    pub readiness: ChatAssignmentsReadiness,
    pub agents: Vec<BusinessAgent>,
    pub assignments: Vec<ChatAssignment>,
}

impl ChatAssignmentsView {
    /// Read the persisted directory from `backend`, without a live
    /// [`Client`]. `Ok(None)` means the store holds no directory
    /// row: the collection never synced into this store, or the
    /// backend does not persist the directory. A row that cannot be
    /// decoded is a typed [`StoreError::Serialization`], the same
    /// error the live reads report for it.
    pub async fn read_persisted<B: wacore::store::traits::Backend + ?Sized>(
        backend: &B,
    ) -> StoreResult<Option<Self>> {
        let Some(bytes) = backend.read_business_directory().await? else {
            return Ok(None);
        };
        let directory = decode_directory(&bytes)?;
        // The device only resolves agent presentation (`is_me`, the
        // primary agent's name); a store whose device row is gone
        // still yields its directory, unresolved.
        let device = backend.load().await?;
        Ok(Some(Self::from_directory(&directory, device.as_ref())?))
    }

    fn from_directory(
        directory: &Directory,
        device: Option<&wacore::store::Device>,
    ) -> StoreResult<Self> {
        Ok(Self {
            readiness: ChatAssignmentsReadiness::Incomplete,
            agents: directory
                .sorted_agents()
                .into_iter()
                .map(|(id, agent)| describe_agent(id, agent, device))
                .collect(),
            assignments: directory
                .sorted_chats()
                .into_iter()
                .map(|(key, entry)| {
                    Ok(ChatAssignment {
                        chat_jid: parse_persisted_chat_key(key)?,
                        agent_id: (!entry.agent.is_empty()).then(|| entry.agent.clone()),
                        sequence: entry.sequence & !LIVE_ORDER_TAG,
                    })
                })
                .collect::<StoreResult<Vec<_>>>()?,
        })
    }
}

/// Decode one persisted directory row. Pending comparisons are flat
/// by invariant; a nested one is corruption, reported typed like
/// any other unreadable row. The live loader and the persisted view
/// share this so both reject exactly the same rows.
fn decode_directory(bytes: &[u8]) -> StoreResult<Directory> {
    let directory: Directory =
        serde_json::from_slice(bytes).map_err(|e| StoreError::Serialization(Box::new(e)))?;
    if let Some(pending) = directory.pending.as_ref()
        && (pending.previous.is_some() || pending.pending.is_some())
    {
        return Err(StoreError::Serialization(Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "nested pending directory comparison",
        ))));
    }
    // Chat keys deserialize as plain strings; sync only ever writes
    // JIDs, so a key that is not one is corruption, reported typed
    // instead of silently dropping that assignment from every read.
    for key in directory.chats.keys().chain(
        directory
            .pending
            .iter()
            .flat_map(|pending| pending.chats.keys()),
    ) {
        parse_persisted_chat_key(key)?;
    }
    Ok(directory)
}

fn parse_persisted_chat_key(key: &str) -> StoreResult<Jid> {
    key.parse::<Jid>()
        .ok()
        .filter(|jid| !jid.user.is_empty())
        .ok_or_else(|| {
            StoreError::Serialization(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "persisted assignment key is not a JID",
            )))
        })
}

/// Present one stored agent record. With the account's device, the
/// primary agent takes the device push name and `is_me` marks the
/// agent on this device; without it, the stored name stands and no
/// agent is `is_me`.
fn describe_agent(id: &str, a: &Agent, me: Option<&wacore::store::Device>) -> BusinessAgent {
    let name = match me {
        Some(me) if a.device_id == Some(0) && !me.push_name.is_empty() => &me.push_name,
        _ => &a.name,
    };
    BusinessAgent::builder()
        .id(id.to_owned())
        .name(name.clone())
        .maybe_device_id(a.device_id)
        .deleted(a.deleted)
        .is_me(me.is_some_and(|me| {
            me.pn
                .as_ref()
                .or(me.lid.as_ref())
                .is_some_and(|jid| Some(i32::from(jid.device)) == a.device_id)
        }))
        .build()
}

/// Linked agents and chat ownership on a WhatsApp Business account with
/// `smb_md_agent_chat_assignment_enabled`. Only the sync format is verified.
///
/// Reads use the synced regular collection. An existing session may need a
/// one-time full sync for historical records. Writes use the standard patch
/// send and resync path. The separate opened-status action is unsupported.
pub struct ChatAssignments<'a>(&'a Client);

impl Client {
    pub fn chat_assignments(&self) -> ChatAssignments<'_> {
        ChatAssignments(self)
    }
}

impl ChatAssignments<'_> {
    fn directory(&self) -> &async_lock::Mutex<LiveSlot> {
        self.0.persistence_manager.business_directory_slot()
    }

    /// Lock the directory slot only if it already exists. Observation and
    /// settlement paths must not initialize assignments state a client
    /// never used, so they share this outlined prologue instead of
    /// restating it per caller.
    #[cold]
    #[inline(never)]
    async fn existing_slot(&self) -> Option<async_lock::MutexGuard<'_, LiveSlot>> {
        let slot = self.0.persistence_manager.business_directory_existing()?;
        Some(slot.lock().await)
    }

    fn describe(&self, id: &str, a: &Agent) -> BusinessAgent {
        let me = self.0.persistence_manager.get_device_snapshot();
        describe_agent(id, a, Some(&me.core))
    }

    #[inline(never)]
    async fn load_state(&self) -> StoreResult<Option<(Vec<u8>, Directory)>> {
        let Some(bytes) = self
            .0
            .persistence_manager
            .backend()
            .read_business_directory()
            .await?
        else {
            return Ok(None);
        };
        let directory = decode_directory(&bytes)?;
        Ok(Some((bytes, directory)))
    }

    #[cfg(test)]
    async fn load_row(&self) -> StoreResult<Option<Directory>> {
        Ok(self.load_state().await?.map(|(_, directory)| directory))
    }

    #[cfg(test)]
    pub(crate) async fn load(&self) -> StoreResult<Directory> {
        Ok(self.load_row().await?.unwrap_or_default())
    }

    async fn durable_version(&self) -> StoreResult<u64> {
        Ok(self
            .0
            .persistence_manager
            .backend()
            .get_version(schemas::WAPatchName::Regular.as_str())
            .await?
            .map(|state| state.version)
            .unwrap_or(0))
    }

    async fn init_live(&self) -> StoreResult<LiveDirectory> {
        let row = self.load_state().await?;
        let version = self.durable_version().await?;
        Ok(match row {
            Some((bytes, directory)) => {
                let mut live = LiveDirectory::new(directory, version, true);
                live.committed_bytes = Some(bytes.clone());
                live.durable_bytes = Some(bytes);
                live
            }
            None => LiveDirectory::new(Directory::default(), version, false),
        })
    }

    /// Replace the live directory with the verified durable row and
    /// cursor, clearing any pending attempt and previous view. Returns
    /// whether a row was present. Absence is not evidence of an empty
    /// replacement: backends without directory support answer `None`
    /// forever, and their in-memory view must survive. The retry flag is
    /// the single record of that decision: set when a row that was seen
    /// before is now missing, cleared when a row is found or when the
    /// backend never showed one.
    #[inline(never)]
    async fn reload_locked(
        &self,
        live: &mut LiveDirectory,
        durable_version: u64,
    ) -> StoreResult<bool> {
        live.committed_alternates = None;
        match self.load_state().await? {
            Some((bytes, directory)) => {
                // Match either capture: the committed row survives a
                // rolled-back proposal replacing `durable_bytes`.
                let same_row = live.committed_bytes.as_deref() == Some(bytes.as_slice())
                    || live.durable_bytes.as_deref() == Some(bytes.as_slice());
                if same_row && matches!(live.prune_state, PruneState::Failed | PruneState::Carried)
                {
                    // Proven pending-prune failure against this exact
                    // row: adopt the authoritative directory and
                    // watermark, but keep the already-pruned comparison
                    // and attempt identity. Replacing them from the
                    // stored (unpruned) row would resurrect removals
                    // already announced; preserving the whole live view
                    // would instead strand undispatched state behind a
                    // completed watermark.
                    let mut directory = directory;
                    if live.directory.previous.is_some() || live.directory.pending.is_some() {
                        directory.previous = live.directory.previous.take();
                        directory.pending = live.directory.pending.take();
                    }
                    live.directory = directory;
                    // Live entries now come from storage: no dispatch
                    // provenance survives the reload. Tagged tombstones
                    // inside the preserved comparison are unaffected.
                    live.dispatched_clears.clear();
                    live.version = durable_version;
                    live.total = 0;
                    live.position = u32::MAX;
                    live.pending = None;
                    // finalize_generation intentionally preserved.
                    live.durable_seen = true;
                    live.retry_reconcile = true;
                    live.committed_bytes = Some(bytes.clone());
                    live.durable_bytes = Some(bytes);
                    return Ok(true);
                }
                let snapshot_complete = false;
                live.directory = directory;
                live.dispatched_clears.clear();
                live.version = durable_version;
                live.total = 0;
                live.position = u32::MAX;
                live.pending = None;
                live.finalize_generation = None;
                live.durable_seen = true;
                live.snapshot_complete = snapshot_complete;
                live.retry_reconcile = false;
                live.prune_state = PruneState::Clean;
                live.committed_bytes = Some(bytes.clone());
                live.durable_bytes = Some(bytes);
                Ok(true)
            }
            None => {
                live.retry_reconcile = live.durable_seen;
                Ok(false)
            }
        }
    }

    /// Reload the live view from durable storage at its current
    /// cursor. Shared by the read-side retry, the abandoned-operation
    /// reconcile, and `begin_operation`.
    #[inline(never)]
    async fn reload_from_durable_locked(&self, live: &mut LiveDirectory) -> StoreResult<bool> {
        let version = self.durable_version().await?;
        self.reload_locked(live, version).await
    }

    #[inline(never)]
    async fn retry_reconcile_locked(&self, live: &mut LiveDirectory) -> StoreResult<()> {
        if !live.retry_reconcile {
            return Ok(());
        }
        match self.reload_from_durable_locked(live).await? {
            true => Ok(()),
            false if !live.durable_seen => Ok(()),
            false => Err(StoreError::Serialization(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "durable business directory vanished",
            )))),
        }
    }

    /// Serialize one whole assignments operation: preparation, commit,
    /// publication, dispatch, and finalization for one sync task.
    /// Acquiring the operation reconciles work a previous operation left
    /// committed but undispatched (its task died or was cancelled after
    /// the commit landed) before this operation's preparations begin.
    /// Readers never take this lock. The slot lock is only ever taken
    /// after it, never the other way around.
    #[inline(never)]
    pub(crate) async fn begin_operation(&self) -> AssignmentsOperation {
        let operation = {
            let slot = self.directory().lock().await;
            slot.operation.clone()
        };
        let guard = operation.lock_arc().await;
        // A previous operation cancelled while its backend commit
        // was still landing (the native worker outlives the dropped
        // future) must resolve before this operation reconciles or
        // prepares: preparing from the pre-commit row would lose
        // that commit when ours lands after it. Await the lease's
        // actual release outside the slot lock; a commit that was
        // never submitted released it at drop time, so this never
        // waits on a timer or a database poll.
        if let Some(witness) = {
            let slot = self.directory().lock().await;
            slot.commit_in_flight.clone()
        } {
            witness.wait().await;
            let mut slot = self.directory().lock().await;
            if slot
                .commit_in_flight
                .as_ref()
                .is_none_or(|current| current.is_same(&witness))
            {
                slot.commit_in_flight = None;
            }
        }
        {
            let mut slot = self.directory().lock().await;
            let incomplete = slot.incomplete;
            if let Some(live) = slot.live.as_mut()
                && (incomplete || live.pending.is_some() || live.durable_seen)
            {
                // Reconcile before preparing when the previous
                // operation never disarmed, left an attempt pending,
                // or the durable cursor moved past the live version.
                // One version read serves the drift check and the
                // reload it may trigger.
                match self.durable_version().await {
                    Ok(durable)
                        if incomplete || live.pending.is_some() || durable != live.version =>
                    {
                        if self.reload_locked(live, durable).await.is_err() {
                            live.retry_reconcile = true;
                        }
                        live.pending = None;
                    }
                    Ok(_) => {}
                    Err(_) => {
                        live.retry_reconcile = true;
                        live.pending = None;
                    }
                }
            }
            // This operation is in flight until its explicit disarm
            // points (dispatch completion and finalization). Arming the
            // slot marker here, after the operation lock is held and
            // regardless of whether the live view exists yet, means
            // cancellation drops the guard without disarming, which is
            // exactly how abandonment is detected later.
            slot.incomplete = true;
        }
        AssignmentsOperation { _guard: guard }
    }

    /// Disarm the in-flight marker after this operation's dispatch (and
    /// finalization where applicable) completed through the durable
    /// commit. Callers hold the operation lock when they call this.
    #[inline(never)]
    pub(crate) async fn end_operation(&self) {
        // Disarming a slot that was never initialized must not initialize
        // it: an unrelated sync owes no assignments state at all. A live
        // view still awaiting a retry reconciliation keeps the marker
        // armed, so disarming here cannot erase that recovery.
        let Some(mut slot) = self.existing_slot().await else {
            return;
        };
        if !slot.live.as_ref().is_some_and(|live| live.retry_reconcile)
            && slot
                .commit_in_flight
                .as_ref()
                .is_none_or(|witness| !witness.is_active())
        {
            slot.commit_in_flight = None;
            slot.incomplete = false;
            // The operation that owned preparation has ended, and
            // callers hold its lock here. No successor preparation
            // can have installed a stash yet. Drop whatever entries
            // dispatch skipped so they cannot answer a later batch.
            if let Some(live) = slot.live.as_mut() {
                live.committed_alternates = None;
            }
        }
    }

    /// If a previous operation was abandoned after committing (its lock
    /// is free again but its completion marker is still set), reconcile
    /// the live view from durable storage before serving reads. While an
    /// operation is legitimately in progress the lock is held and reads
    /// keep serving the ordered live state. Legacy backends with no
    /// durable row have nothing to reconcile against.
    #[inline(never)]
    async fn reconcile_abandoned(&self) -> StoreResult<()> {
        let Some(slot_mutex) = self.0.persistence_manager.business_directory_existing() else {
            return Ok(());
        };
        let operation = {
            let slot = slot_mutex.lock().await;
            if slot.incomplete || slot.commit_in_flight.is_some() {
                slot.operation.clone()
            } else {
                return Ok(());
            }
        };
        let Some(_guard) = operation.try_lock_arc() else {
            return Ok(());
        };
        let mut slot = slot_mutex.lock().await;
        if !slot.incomplete && slot.commit_in_flight.is_none() {
            return Ok(());
        }
        // Still landing: serve the existing view untouched. Sampling
        // activity only after a reload could clear the marker on a
        // pre-landing row if the worker lands in between; activity
        // is therefore sampled before any reload, under the
        // operation guard this path holds.
        if slot
            .commit_in_flight
            .as_ref()
            .is_some_and(|witness| witness.is_active())
        {
            return Ok(());
        }
        let Some(live) = slot.live.as_mut() else {
            // Armed before the live view was ever initialized and
            // cancelled before any preparation: nothing committed, and
            // the next read initializes from storage anyway.
            slot.incomplete = false;
            slot.commit_in_flight = None;
            return Ok(());
        };
        let version = self.durable_version().await?;
        let reloaded = match self.reload_locked(live, version).await {
            Ok(found) => found,
            Err(error) => return Err(error),
        };
        if !reloaded && live.durable_seen {
            return Err(StoreError::Serialization(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "durable business directory vanished",
            ))));
        }
        // The entry check above already proved any lease inactive
        // before this reload, and the slot lock held throughout
        // excludes a replacement prepare, so a successful reload
        // here settles both markers unconditionally.
        slot.commit_in_flight = None;
        slot.incomplete = false;
        Ok(())
    }

    /// Initialize the live view from storage on first use, or retry a
    /// reconciliation a previous read left pending.
    async fn ensure_live<'a>(
        &self,
        live: &'a mut Option<LiveDirectory>,
        operation: &Arc<async_lock::Mutex<()>>,
    ) -> StoreResult<&'a mut LiveDirectory> {
        if live.is_none() {
            *live = Some(self.init_live().await?);
        }
        if live.as_ref().is_some_and(|live| live.retry_reconcile)
            && let Some(_guard) = operation.try_lock_arc()
        {
            // Only retry-reload when no operation owns the live view:
            // under a held operation the durable row is the future
            // state whose dispatch is still owed, and reloading here
            // would serve it prematurely and stamp the watermark past
            // the undispached mutations.
            let current = live.as_mut().expect("initialized above");
            self.retry_reconcile_locked(current).await?;
        }
        Ok(live.get_or_insert_with(LiveDirectory::default))
    }

    async fn read<T>(&self, f: impl FnOnce(&Directory) -> T) -> StoreResult<T> {
        self.reconcile_abandoned().await?;
        let mut slot = self.directory().lock().await;
        let operation = slot.operation.clone();
        let live = self.ensure_live(&mut slot.live, &operation).await?;
        Ok(f(&live.directory))
    }

    /// Point-in-time completeness of the synced regular collection.
    pub async fn readiness(&self) -> StoreResult<ChatAssignmentsReadiness> {
        self.reconcile_abandoned().await?;
        let mut slot = self.directory().lock().await;
        let operation = slot.operation.clone();
        // Sampled before `ensure_live` borrows the live view; settling
        // during that await still reads as outstanding, never complete.
        let slot_incomplete = slot.incomplete;
        let commit_settled = slot
            .commit_in_flight
            .as_ref()
            .is_none_or(|lease| !lease.is_active());
        let live = self.ensure_live(&mut slot.live, &operation).await?;
        Ok(if live.is_complete(slot_incomplete, commit_settled) {
            ChatAssignmentsReadiness::Complete
        } else {
            ChatAssignmentsReadiness::Incomplete
        })
    }

    /// The directory read behind the `*_if_complete` family: completeness
    /// is evaluated on the live view inside the same slot lock hold the
    /// read itself uses, so a dispatch landing between a separate
    /// readiness check and this read cannot split them.
    async fn read_if_complete<T>(&self, f: impl FnOnce(&Directory) -> T) -> StoreResult<Option<T>> {
        self.reconcile_abandoned().await?;
        let mut slot = self.directory().lock().await;
        let operation = slot.operation.clone();
        let slot_incomplete = slot.incomplete;
        let commit_settled = slot
            .commit_in_flight
            .as_ref()
            .is_none_or(|lease| !lease.is_active());
        let live = self.ensure_live(&mut slot.live, &operation).await?;
        Ok(live
            .is_complete(slot_incomplete, commit_settled)
            .then(|| f(&live.directory)))
    }

    fn select_agents(&self, d: &Directory) -> Vec<BusinessAgent> {
        d.sorted_agents()
            .iter()
            .map(|(id, a)| self.describe(id, a))
            .collect()
    }

    /// `agents` when the collection is complete, otherwise `None`.
    pub async fn agents_if_complete(&self) -> StoreResult<Option<Vec<BusinessAgent>>> {
        self.read_if_complete(|d| self.select_agents(d)).await
    }

    /// `assigned_agent` when the collection is complete, otherwise
    /// `None`. The inner value keeps the plain read's meaning.
    pub async fn assigned_agent_if_complete(
        &self,
        jid: &Jid,
    ) -> StoreResult<Option<Option<BusinessAgent>>> {
        let chat = jid.to_non_ad();
        let alt = self.reciprocal_alternate(&chat).await;
        self.read_if_complete(|d| self.select_assigned_agent(d, &chat, alt.as_deref()))
            .await
    }

    /// Includes soft-deleted agents until a hard removal arrives.
    pub async fn agents(&self) -> StoreResult<Vec<BusinessAgent>> {
        self.read(|d| self.select_agents(d)).await
    }

    /// Returns None for unassigned chats and while the agent record is pending.
    fn select_assigned_agent(
        &self,
        d: &Directory,
        chat: &Jid,
        alt: Option<&str>,
    ) -> Option<BusinessAgent> {
        let id = d.current(&chat.to_string(), alt)?;
        Some(self.describe(id, d.agent(id)?))
    }

    pub async fn assigned_agent(&self, jid: &Jid) -> StoreResult<Option<BusinessAgent>> {
        let chat = jid.to_non_ad();
        let alt = self.reciprocal_alternate(&chat).await;
        self.read(|d| self.select_assigned_agent(d, &chat, alt.as_deref()))
            .await
    }

    async fn alternate(&self, chat: &Jid) -> Option<String> {
        self.0
            .swap_pn_lid_namespace(chat)
            .await
            .map(|jid| jid.to_non_ad().to_string())
    }

    /// The other alias form only when both cache directions agree
    /// on the pair in one snapshot. A stale reverse row survives a
    /// remap (`oldLID -> PN` kept after `PN -> newLID`), so the
    /// single-direction swap above can name a form that now belongs
    /// to a different chat. Retirement decisions use this proof,
    /// taken at resolution time: preparation carries it into the
    /// committed stash, so an expiry before dispatch cannot undo a
    /// pair preparation verified, and a pair already stale at
    /// preparation stays unverified at dispatch.
    async fn reciprocal_alternate(&self, chat: &Jid) -> Option<String> {
        let (user, server) = if chat.server.is_lid_family() {
            let pn = self
                .0
                .lid_pn_cache
                .reciprocal_phone_number(&chat.user)
                .await?;
            let server = if chat.server == wacore_binary::Server::HostedLid {
                wacore_binary::Server::Hosted
            } else {
                wacore_binary::Server::Pn
            };
            (pn, server)
        } else if chat.server.is_pn_family() {
            let lid = self.0.lid_pn_cache.reciprocal_lid(&chat.user).await?;
            let server = if chat.server == wacore_binary::Server::Hosted {
                wacore_binary::Server::HostedLid
            } else {
                wacore_binary::Server::Lid
            };
            (lid, server)
        } else {
            return None;
        };
        Some(
            Jid {
                user,
                server,
                device: chat.device,
                agent: chat.agent,
                integrator: chat.integrator,
            }
            .to_non_ad()
            .to_string(),
        )
    }

    async fn is_current(&self, d: &Directory, key: &str, chat: &Jid) -> bool {
        let alt = self.reciprocal_alternate(chat).await;
        Self::is_current_with_alternate(d, key, alt.as_deref())
    }

    fn is_current_with_alternate(d: &Directory, key: &str, alternate: Option<&str>) -> bool {
        let Some(other) = alternate else {
            return true;
        };
        d.entry(other).is_none()
            || d.entry(key).map(|entry| entry.sequence) > d.entry(other).map(|entry| entry.sequence)
    }

    async fn collect_assigned_chats(&self, d: &Directory, id: &str) -> Vec<Jid> {
        let mut out = Vec::new();
        if d.agent(id).is_some() {
            for key in d.keys_for_agent(id) {
                if let Ok(chat) = key.parse()
                    && self.is_current(d, key, &chat).await
                {
                    out.push(chat);
                }
            }
        }
        out
    }

    /// Returns the known agent's chat JIDs in lexical order.
    pub async fn assigned_chats(&self, id: &str) -> StoreResult<Vec<Jid>> {
        self.reconcile_abandoned().await?;
        let mut slot = self.directory().lock().await;
        let operation = slot.operation.clone();
        let live = self.ensure_live(&mut slot.live, &operation).await?;
        let d = &live.directory;
        Ok(self.collect_assigned_chats(d, id).await)
    }

    /// `assigned_chats` when the collection is complete, otherwise
    /// `None`. Completeness and the roster are evaluated under one lock
    /// hold, including the per-key currency checks the roster needs.
    pub async fn assigned_chats_if_complete(&self, id: &str) -> StoreResult<Option<Vec<Jid>>> {
        self.reconcile_abandoned().await?;
        let mut slot = self.directory().lock().await;
        let operation = slot.operation.clone();
        let slot_incomplete = slot.incomplete;
        let commit_settled = slot
            .commit_in_flight
            .as_ref()
            .is_none_or(|lease| !lease.is_active());
        let live = self.ensure_live(&mut slot.live, &operation).await?;
        if !live.is_complete(slot_incomplete, commit_settled) {
            return Ok(None);
        }
        let d = &live.directory;
        Ok(Some(self.collect_assigned_chats(d, id).await))
    }

    /// Assign or transfer a chat. Supply its LID when available, as for labels.
    pub async fn assign_chat(&self, jid: &Jid, agent_id: &str) -> Result<(), AppStateError> {
        if agent_id.trim().is_empty() {
            return Err(AppStateError::InvalidRequest("empty agent ID".into()));
        }
        self.send(jid, agent_id).await
    }

    pub async fn unassign_chat(&self, jid: &Jid) -> Result<(), AppStateError> {
        self.send(jid, "").await
    }

    async fn send(&self, jid: &Jid, agent_id: &str) -> Result<(), AppStateError> {
        let mut action = wa::sync_action_value::ChatAssignmentAction::default();
        action.device_agent_id = Some(agent_id.to_owned());
        let mut value = wa::SyncActionValue::default();
        value.chat_assignment = waproto::protobuf::MessageField::some(action);
        value.timestamp = Some(self.0.runtime.wall_time_millis());
        self.0
            .send_app_state_action(
                &schemas::CHAT_ASSIGNMENT,
                &[&jid.to_non_ad().to_string()],
                &value,
            )
            .await
    }

    // The store can be several patches ahead of event delivery on a paged sync.
    // Fold the same deltas into the live view only as the committed mutations
    // dispatch, preserving transfers and the order of orphan resolution.
    //
    // This only prepares the directory bytes. The caller commits them
    // atomically with the cursor inside the backend commit, so nothing
    // durable is written here and a failed cursor commit leaves the stored
    // directory at the state the stored cursor still describes.
    #[cfg(test)]
    #[inline(never)]
    pub(crate) async fn prepare(
        &self,
        mutations: &[Mutation],
        replace: bool,
        state: &wacore::appstate::hash::HashState,
    ) -> StoreResult<Option<wacore::appstate_sync::PreparedBusinessAssignments>> {
        self.prepare_at(mutations, replace, state, 0).await
    }

    /// Prepare one segment of a combined dispatch batch.
    /// `delivery_offset` counts the mutations already committed ahead of
    /// this segment in that batch, so each resolution is stashed at its
    /// combined position. Later segments append to the stash instead of
    /// replacing it, and the stash identity stays at the last confirmed
    /// prefix until the processor confirms this segment's commit.
    #[inline(never)]
    pub(crate) async fn prepare_at(
        &self,
        mutations: &[Mutation],
        replace: bool,
        state: &wacore::appstate::hash::HashState,
        delivery_offset: u32,
    ) -> StoreResult<Option<wacore::appstate_sync::PreparedBusinessAssignments>> {
        let mut slot = self.directory().lock().await;
        // One storage read serves both the cold live initialization and
        // the durable base this preparation builds on. A malformed blob
        // is recoverable only by a full replacement, which overwrites
        // it atomically on commit without using it as a baseline;
        // incremental preparations and actual read errors still fail.
        let loaded = match self.load_state().await {
            Ok(loaded) => loaded,
            Err(e) if replace && matches!(e, StoreError::Serialization(_)) => None,
            Err(e) => return Err(e),
        };
        if slot.live.is_none() {
            let version = self.durable_version().await?;
            slot.live = Some(match &loaded {
                Some((bytes, directory)) => {
                    let mut live = LiveDirectory::new(directory.clone(), version, true);
                    live.committed_bytes = Some(bytes.clone());
                    live.durable_bytes = Some(bytes.clone());
                    live
                }
                None => LiveDirectory::new(Directory::default(), version, false),
            });
        }
        let loaded_dir = loaded.as_ref().map(|(_, directory)| directory);
        let mut next = if replace {
            Directory::default()
        } else {
            loaded_dir.cloned().unwrap_or_default()
        };
        if loaded.is_some() {
            slot.live.as_mut().expect("initialized above").durable_seen = true;
        }
        {
            // The pending comparison lives in the directory itself, in
            // exactly one place: captured here on the first replacement
            // from the durable row it replaces, carried unchanged into
            // every later preparation, taken into the previous view at
            // publication, and discharged at finalization. No sticky
            // cleared flag: after discharge both copies are gone, so the
            // next replacement captures fresh.
            let current = slot.live.as_mut().expect("initialized above");
            if replace
                && current.directory.pending.is_none()
                && current.directory.previous.is_none()
                && let Some(row) = loaded_dir
                && row.pending.is_none()
            {
                let mut captured = row.clone();
                captured.previous = None;
                captured.pending = None;
                current.directory.pending = Some(Box::new(captured));
            }
            let obligation = current
                .directory
                .previous
                .clone()
                .or_else(|| current.directory.pending.clone())
                .or_else(|| loaded_dir.and_then(|row| row.pending.clone()));
            next.pending = obligation.map(|obligation| {
                Box::new(Directory::merge_announced(
                    *obligation,
                    &current.directory,
                    &current.dispatched_clears,
                ))
            });
        }
        // Detach the comparison while applying: removals prune
        // previous/pending as they are announced at dispatch, and
        // pruning the prepared copy here would lose exactly the
        // removals a restart must re-announce if this commit lands
        // but dispatch never runs. The full comparison is restored
        // before serialization.
        let pending = next.pending.take();
        let mut alternates: HashMap<u32, CommittedAlternate> = HashMap::new();
        for (index, mutation) in mutations.iter().enumerate() {
            let Some(change) = parse(mutation) else {
                continue;
            };
            let (_, touch, _) = self.apply(&mut next, change, None, None).await;
            if let Some(touch) = touch {
                let position =
                    delivery_offset.saturating_add(u32::try_from(index + 1).unwrap_or(u32::MAX));
                alternates.insert(
                    position,
                    CommittedAlternate {
                        alternate: touch.alternate,
                        verified: touch.verified_alternate,
                    },
                );
            }
        }
        next.pending = pending;
        let bytes =
            serde_json::to_vec(&next).map_err(|e| StoreError::Serialization(Box::new(e)))?;
        let lease = wacore::appstate_sync::DirectoryCommitLease::new();
        let attempt = {
            slot.commit_in_flight = Some(lease.downgrade());
            let current = slot.live.as_mut().expect("live view initialized above");
            // A previous proposal now found verbatim in storage has
            // landed: advance the committed target to it before this
            // preparation replaces the capture with its own proposal.
            // A rolled-back proposal instead leaves storage at the
            // committed row, which stays the prune CAS target.
            if let Some((stored, _)) = &loaded
                && current.durable_bytes.as_deref() == Some(stored.as_slice())
            {
                current.committed_bytes = Some(stored.clone());
            }
            if current.durable_bytes.as_deref() != Some(bytes.as_slice()) {
                // A different captured row: a failed prune carries to
                // this preparation only when its pending obligation
                // still derives from the live pruned copies.
                let lineage_from_live =
                    current.directory.previous.is_some() || current.directory.pending.is_some();
                current.prune_state = match current.prune_state {
                    PruneState::Failed if lineage_from_live => PruneState::Carried,
                    PruneState::Failed => PruneState::Clean,
                    other => other,
                };
            }
            current.durable_bytes = Some(bytes.clone());
            // A segment at offset zero opens a new combined batch and
            // replaces any predecessor stash. A later segment appends
            // at combined positions without touching the identity,
            // which still names the last confirmed prefix an error
            // dispatch owes. An empty segment at offset zero clears
            // the predecessor instead of letting it answer this batch;
            // at a later offset it leaves earlier segments intact.
            let segment_total =
                delivery_offset.saturating_add(u32::try_from(mutations.len()).unwrap_or(u32::MAX));
            if delivery_offset == 0 {
                current.committed_alternates = if alternates.is_empty() {
                    None
                } else {
                    Some(CommittedAlternates {
                        version: state.version,
                        total: segment_total,
                        alternates,
                    })
                };
            } else if let Some(stash) = current.committed_alternates.as_mut() {
                stash.alternates.extend(alternates);
            } else if !alternates.is_empty() {
                current.committed_alternates = Some(CommittedAlternates {
                    version: state.version,
                    total: segment_total,
                    alternates,
                });
            }
            if replace {
                current.generation += 1;
                let token = current.generation;
                current.pending = Some(PendingAttempt {
                    token,
                    version: state.version,
                    total: segment_total,
                });
                token
            } else {
                current.generation
            }
        };
        Ok(Some(wacore::appstate_sync::PreparedBusinessAssignments {
            bytes,
            attempt,
            replace,
            lease: Some(lease),
        }))
    }

    /// Rewrite the durable directory from the exact bytes this
    /// manager captured: parse them, mutate the row, serialize the
    /// proposal once, and replace storage only if it still holds the
    /// captured bytes. A proposal that serializes back to the
    /// captured bytes is already current; anything else (storage
    /// moved, a newer obligation landed, a failed write) is stale and
    /// installs and adopts nothing, so a delayed writer can never
    /// clobber or resurrect a newer row. The cursor and MACs are
    /// never touched.
    #[inline(never)]
    async fn rewrite_captured_directory(
        &self,
        expected: &[u8],
        pending: Option<Box<Directory>>,
    ) -> DirectoryRewrite {
        let Ok(mut row) = serde_json::from_slice::<Directory>(expected) else {
            return DirectoryRewrite::Stale(None);
        };
        row.pending = pending;
        let Ok(replacement) = serde_json::to_vec(&row) else {
            return DirectoryRewrite::Stale(None);
        };
        if replacement == expected {
            return DirectoryRewrite::AlreadyCurrent;
        }
        let backend = self.0.persistence_manager.backend();
        match backend
            .replace_business_directory_if_match(expected, &replacement)
            .await
        {
            Ok(true) => DirectoryRewrite::Replaced(replacement),
            _ => DirectoryRewrite::Stale(Some(replacement)),
        }
    }

    /// True only when this backend has never shown a durable row:
    /// a trait-default backend drops directory bytes, so an absent
    /// row with `durable_seen=false` proves unsupported storage. A
    /// previously-seen row that vanished, or a read error, is not
    /// unsupported and stays retryable.
    async fn durable_row_unsupported(&self, current: &LiveDirectory) -> bool {
        !current.durable_seen && matches!(self.load_state().await, Ok(None))
    }

    /// Persist explicit removals already pruned from the in-memory
    /// comparison, so a restart mid-snapshot does not announce them
    /// again. Runs at dispatch batch end, the only point where pruning
    /// is both complete for the batch and still under the operation
    /// lock. The write is a compare-and-swap on the captured blob:
    /// a newer obligation that landed meanwhile is never clobbered, the
    /// cursor and MACs are untouched, and failure just leaves the dirty
    /// mark for the next flush. No-op when nothing was pruned.
    #[inline(never)]
    pub(crate) async fn flush_pending_prune(&self) {
        let Some(mut slot) = self.existing_slot().await else {
            return;
        };
        let Some(current) = slot.live.as_mut() else {
            return;
        };
        self.flush_pending_prune_locked(current).await;
    }

    /// Advance the stash identity to one committed segment prefix.
    /// The processor confirms only after the segment commit landed, so
    /// a failed later segment never moves the identity past the prefix
    /// an error dispatch still owes. A client that never initialized
    /// assignments state pays nothing here.
    #[inline(never)]
    pub(crate) async fn confirm_business_commit(&self, version: u64, total: u32) {
        let Some(mut slot) = self.existing_slot().await else {
            return;
        };
        if let Some(stash) = slot
            .live
            .as_mut()
            .and_then(|live| live.committed_alternates.as_mut())
        {
            stash.version = version;
            stash.total = total;
        }
    }

    /// Release the committed resolutions of one finished batch.
    /// The identity check matters. A delayed finish for an older
    /// batch runs after a successor preparation installed its own
    /// stash, and it must leave that stash alone. Only the batch
    /// the caller names clears, and only while it still owns the
    /// stash. A client that never initialized assignments state
    /// pays nothing here.
    #[inline(never)]
    pub(crate) async fn clear_committed_alternates(&self, version: u64, total: u32) {
        let Some(mut slot) = self.existing_slot().await else {
            return;
        };
        if let Some(live) = slot.live.as_mut()
            && live
                .committed_alternates
                .as_ref()
                .is_some_and(|stash| stash.version == version && stash.total == total)
        {
            live.committed_alternates = None;
        }
    }

    /// Locked core of [`Self::flush_pending_prune`]: true when no prune
    /// remains outstanding. A failed CAS is adopted only when the
    /// authoritative bytes exactly equal the proposed pruned row (the
    /// write landed but its acknowledgement was lost); any other
    /// mismatch is a newer writer or a genuine failure and stays
    /// retryable without looping on the stale capture.
    async fn flush_pending_prune_locked(&self, current: &mut LiveDirectory) -> bool {
        if current.prune_state == PruneState::Clean {
            return true;
        }
        let Some(mut snapshot) = current
            .directory
            .previous
            .clone()
            .or_else(|| current.directory.pending.clone())
        else {
            current.prune_state = PruneState::Clean;
            return true;
        };
        snapshot.previous = None;
        snapshot.pending = None;
        // A successor that rolled back leaves storage at the committed
        // row while the capture holds its unlanded proposal. Retarget
        // the CAS at the committed row so the pruned comparison is
        // retained against it instead of chasing the proposal. When
        // the captures differ and storage cannot confirm either row,
        // stay retryable: rewriting the unlanded proposal could
        // self-match (`AlreadyCurrent`) and falsely mark it committed,
        // discarding the pruned comparison a later reload would need.
        if current.committed_bytes.is_some() && current.committed_bytes != current.durable_bytes {
            match self.load_state().await {
                Ok(Some((stored, _))) if Some(&stored) == current.committed_bytes.as_ref() => {
                    current.durable_bytes = current.committed_bytes.clone();
                }
                Ok(Some((stored, _))) if Some(&stored) == current.durable_bytes.as_ref() => {
                    current.committed_bytes = Some(stored);
                }
                Ok(Some(_)) => {
                    current.prune_state = PruneState::Failed;
                    current.retry_reconcile = true;
                    return false;
                }
                // A backend that never showed a row keeps the legacy
                // in-memory path below; a vanished row or a failed
                // read after one was seen stays retryable.
                Ok(None) if !current.durable_seen => {}
                Ok(None) | Err(_) => {
                    current.prune_state = PruneState::Failed;
                    current.retry_reconcile = true;
                    return false;
                }
            }
        }
        let Some(expected) = current.durable_bytes.as_deref() else {
            // No captured durable row: nothing to prune against. The
            // in-memory comparison stays authoritative for this client.
            current.prune_state = PruneState::Clean;
            return true;
        };
        // Whether the retry flag is owed to this prune's earlier
        // failure. Only then may a successful prune clear it; an
        // unrelated reconciliation retry must survive.
        let retry_owed_by_prune = matches!(
            current.prune_state,
            PruneState::Failed | PruneState::Carried
        );
        let outcome = self
            .rewrite_captured_directory(expected, Some(snapshot))
            .await;
        let mut adopted: Option<Vec<u8>> = None;
        let landed = match outcome {
            DirectoryRewrite::Replaced(replacement) => {
                current.committed_bytes = Some(replacement.clone());
                current.durable_bytes = Some(replacement);
                true
            }
            DirectoryRewrite::AlreadyCurrent => {
                current.committed_bytes = current.durable_bytes.clone();
                true
            }
            DirectoryRewrite::Stale(proposed) => {
                let landed = matches!(
                    (proposed.as_deref(), self.load_state().await),
                    (Some(proposed), Ok(Some((bytes, _)))) if bytes == proposed
                );
                if landed {
                    adopted = proposed;
                }
                landed
            }
        };
        if landed {
            if let Some(proposed) = adopted {
                current.committed_bytes = Some(proposed.clone());
                current.durable_bytes = Some(proposed);
            }
            current.prune_state = PruneState::Clean;
            if retry_owed_by_prune {
                current.retry_reconcile = false;
            }
            true
        } else if self.durable_row_unsupported(current).await {
            // The backend never had a durable row (trait-default
            // storage drops the bytes): proposed bytes are not proof
            // of support, and there is nothing to prune or discharge
            // against. Skip both; the in-memory comparison remains
            // authoritative for this client.
            current.prune_state = PruneState::Clean;
            if retry_owed_by_prune {
                current.retry_reconcile = false;
            }
            current.committed_bytes = None;
            current.durable_bytes = None;
            true
        } else {
            current.prune_state = PruneState::Failed;
            current.retry_reconcile = true;
            false
        }
    }

    /// Reload the live view from committed storage without emitting
    /// events. Runs after a directory commit reported failure, which may
    /// still have landed durably. Callers must hold the assignments
    /// operation for the failed Regular collection: settling here clears
    /// the in-flight lease and pending attempt, which belong to that
    /// operation alone. The blob and cursor are only paired
    /// when both were verified; any fetch failure keeps the retained view
    /// and marks it for retry on the next public read. An absent row
    /// keeps the live view too: it is the only copy on backends without
    /// directory support, and never-written state otherwise.
    #[inline(never)]
    pub(crate) async fn reconcile_business_assignments(&self) {
        let Some(mut slot) = self.existing_slot().await else {
            return;
        };
        if slot.live.is_none() {
            return;
        }
        slot.commit_in_flight = None;
        let current = slot.live.as_mut().expect("checked above");
        match self.reload_from_durable_locked(current).await {
            Ok(_) => {
                current.pending = None;
            }
            Err(_) => {
                current.retry_reconcile = true;
                current.pending = None;
            }
        }
    }

    // Until the cursor commits, reads keep the view it still describes.
    // A publication only lands for the attempt its preparation opened;
    // a delayed completion from a retired sync task finds no matching
    // pending attempt and cannot wipe the newer live view.
    #[inline(never)]
    pub(crate) async fn publish_replacement(&self, attempt: u64) {
        let Some(mut slot) = self.existing_slot().await else {
            return;
        };
        // Only a proven owner settles the witness: a stale publish
        // must not disarm the newer attempt's in-flight commit.
        let proven = slot.live.as_ref().is_some_and(|live| {
            live.pending
                .as_ref()
                .is_some_and(|pending| pending.token == attempt)
        });
        if !proven {
            return;
        }
        slot.commit_in_flight = None;
        let Some(current) = slot.live.as_mut() else {
            return;
        };
        let pending = current.pending.take().expect("checked above");
        // Publication proves this attempt's commit landed: advance the
        // committed prune target to the captured proposal.
        current.committed_bytes = current.durable_bytes.clone();
        // Explicit clears already announced carry forward renumbered, so
        // finalization does not announce them again after this reset even
        // when a later snapshot supersedes the one that cleared them.
        let mut clears: Vec<String> = current
            .directory
            .chats
            .iter()
            .filter(|(_, entry)| entry.agent.is_empty())
            .map(|(key, _)| key.clone())
            .collect();
        clears.sort_unstable();
        let mut previous = match current.directory.pending.take() {
            Some(obligation) => obligation,
            None => match current.directory.previous.take() {
                Some(obligation) => obligation,
                None => Box::new(std::mem::take(&mut current.directory)),
            },
        };
        *previous =
            Directory::merge_announced(*previous, &current.directory, &current.dispatched_clears);
        current.directory = Directory {
            previous: Some(previous),
            ..Default::default()
        };
        for key in clears {
            current.directory.sequence += 1;
            let sequence = current.directory.sequence;
            current.directory.insert_entry(
                key,
                ChatEntry {
                    agent: String::new(),
                    sequence,
                },
            );
        }
        current.version = pending.version;
        current.total = pending.total;
        current.position = 0;
        current.finalize_generation = Some(attempt);
        current.snapshot_complete = false;
    }

    /// The attempt identity a following finalization must match: the
    /// publication currently setting the previous view, if any. Callers
    /// capture it inside their operation lock right after their process
    /// returns, never by sampling after dispatch.
    #[cfg(test)]
    pub(crate) async fn operation_armed_for_test(&self) -> bool {
        let Some(slot_mutex) = self.0.persistence_manager.business_directory_existing() else {
            return false;
        };
        slot_mutex.lock().await.incomplete
    }

    #[cfg(test)]
    pub(crate) async fn operation_lock_held_for_test(&self) -> bool {
        let Some(slot_mutex) = self.0.persistence_manager.business_directory_existing() else {
            return false;
        };
        let operation = slot_mutex.lock().await.operation.clone();
        operation.try_lock_arc().is_none()
    }

    pub(crate) async fn snapshot_attempt(&self) -> Option<u64> {
        let slot = self.existing_slot().await?;
        slot.live.as_ref().and_then(|live| live.finalize_generation)
    }

    /// Whether storage confirms a PN/LID pair without conflict.
    /// One durable direction matching the pair proves it when the
    /// other direction is absent. A durable row for either side
    /// naming a different counterpart conflicts, and a read error
    /// confirms nothing.
    async fn authoritative_alias_pair(&self, first: &str, second: &str) -> bool {
        let (Ok(first_jid), Ok(second_jid)) = (first.parse::<Jid>(), second.parse::<Jid>()) else {
            return false;
        };
        let (pn, lid) = if first_jid.server.is_pn_family() && second_jid.server.is_lid_family() {
            (&first_jid, &second_jid)
        } else if second_jid.server.is_pn_family() && first_jid.server.is_lid_family() {
            (&second_jid, &first_jid)
        } else {
            return false;
        };
        let backend = self.0.persistence_manager.backend();
        let (Ok(by_lid), Ok(by_pn)) = (
            backend.get_lid_mapping(lid.user.as_str()).await,
            backend.get_pn_mapping(pn.user.as_str()).await,
        ) else {
            return false;
        };
        let matches = |row: &Option<wacore::store::traits::LidPnMappingEntry>| {
            row.as_ref().is_some_and(|row| {
                row.lid == lid.user.as_str() && row.phone_number == pn.user.as_str()
            })
        };
        let conflicts = |row: &Option<wacore::store::traits::LidPnMappingEntry>| {
            row.as_ref().is_some_and(|row| {
                !(row.lid == lid.user.as_str() && row.phone_number == pn.user.as_str())
            })
        };
        (matches(&by_lid) || matches(&by_pn)) && !conflicts(&by_lid) && !conflicts(&by_pn)
    }

    /// Collect the removals finalization must announce: chats in the
    /// comparison that the live view no longer holds, plus agents
    /// with no live record. Alias resolution must observe one
    /// consistent PN/LID mapping view: the scan records every
    /// resolution, then re-resolves each chat and repeats the
    /// collection unless every resolution still matches and the
    /// write generation is unchanged (nothing has been emitted and
    /// the comparison is untouched). Re-resolution is the freshness
    /// check that also covers mapping expiry or eviction, which do
    /// not bump the write generation, and writes whose generation
    /// bump lands after both directions became visible. When a
    /// storage confirmation ran, every resolution is revalidated
    /// once more after the last confirmation, because another pair
    /// can change during that wait under a constant generation.
    ///
    /// The repeat is bounded: a store that keeps answering
    /// differently (intermittent errors surface as misses, eviction
    /// without a generation bump) would otherwise spin here while
    /// holding the directory slot. When the bound is reached the
    /// result is `None`, and the caller reports not-ready before
    /// emitting anything, leaving the comparison for the next sync.
    ///
    /// Resolutions for both forms are grouped before any clear is
    /// chosen, so one pair emits at most one clear. A reciprocal
    /// pair groups on the scan evidence alone. A single surviving
    /// direction groups only when `confirm` proves the pair from
    /// storage. Without that proof the collection defers as
    /// not-ready and emits nothing. A direction resolving to a
    /// third form is a stale alias, not a reciprocal pair, and
    /// those entries stay separate.
    async fn collect_finalization_removals<'a, R, G, CF, Fut, Fut2>(
        previous: &'a Directory,
        live: &Directory,
        mut generation: G,
        mut resolve: R,
        mut confirm: CF,
    ) -> Option<(Vec<Jid>, Vec<String>)>
    where
        G: FnMut() -> u64,
        R: FnMut(Jid) -> Fut,
        Fut: Future<Output = Option<String>>,
        CF: FnMut(String, String) -> Fut2,
        Fut2: Future<Output = bool>,
    {
        struct Scanned<'a> {
            key: &'a str,
            jid: Jid,
            agent_empty: bool,
            masked_sequence: u64,
            tagged_clear: bool,
            alternate: Option<String>,
        }
        fn find(parent: &mut [usize], mut index: usize) -> usize {
            while parent[index] != index {
                let next = parent[index];
                parent[index] = parent[next];
                index = next;
            }
            index
        }
        'attempts: for _ in 0..MAX_FINALIZATION_SCAN_ATTEMPTS {
            let generation_at_scan = generation();
            let mut scanned: Vec<Scanned<'a>> = Vec::new();
            for (key, entry) in previous.sorted_chats() {
                let Ok(jid) = key.parse::<Jid>() else {
                    continue;
                };
                let alternate = resolve(jid.clone()).await;
                scanned.push(Scanned {
                    key,
                    masked_sequence: entry.sequence & !LIVE_ORDER_TAG,
                    tagged_clear: entry.agent.is_empty() && entry.sequence & LIVE_ORDER_TAG != 0,
                    jid,
                    agent_empty: entry.agent.is_empty(),
                    alternate,
                });
            }
            if generation() == generation_at_scan {
                let mut stable = true;
                for entry in &scanned {
                    if resolve(entry.jid.clone()).await != entry.alternate {
                        stable = false;
                        break;
                    }
                }
                if stable {
                    let mut index_of: HashMap<&str, usize> = HashMap::with_capacity(scanned.len());
                    for (index, entry) in scanned.iter().enumerate() {
                        index_of.insert(entry.key, index);
                    }
                    // Pairs as scan indices. Scanned entries are
                    // in key order, so index order is key order
                    // and sorting pairs settles confirm calls in
                    // the same sequence key pairs did. No key
                    // string clones for edges that never group.
                    let mut pairs: Vec<(usize, usize)> = Vec::new();
                    for (index, entry) in scanned.iter().enumerate() {
                        if let Some(other) = entry.alternate.as_deref()
                            && let Some(&other_index) = index_of.get(other)
                        {
                            pairs.push((index.min(other_index), index.max(other_index)));
                        }
                    }
                    pairs.sort_unstable();
                    pairs.dedup();
                    // Edges the grouping step proved, kept so the
                    // live-owner check below can refuse to follow a
                    // rejected edge. A set keeps that lookup cheap
                    // instead of rescanning the pairs per candidate.
                    let mut verified_edges: HashSet<(usize, usize)> =
                        HashSet::with_capacity(pairs.len());
                    let mut parent: Vec<usize> = Vec::new();
                    let mut grouped = false;
                    let mut any_confirm = false;
                    for &(first, second) in &pairs {
                        let first_alt = scanned[first].alternate.as_deref();
                        let second_alt = scanned[second].alternate.as_deref();
                        let reciprocal = first_alt == Some(scanned[second].key)
                            && second_alt == Some(scanned[first].key);
                        let single = (first_alt == Some(scanned[second].key)
                            && second_alt.is_none())
                            || (second_alt == Some(scanned[first].key) && first_alt.is_none());
                        let proved = if reciprocal {
                            true
                        } else if single {
                            any_confirm = true;
                            confirm(
                                scanned[first].key.to_owned(),
                                scanned[second].key.to_owned(),
                            )
                            .await
                        } else {
                            false
                        };
                        if proved {
                            verified_edges.insert((first, second));
                            if parent.is_empty() {
                                parent = (0..scanned.len()).collect();
                            }
                            let first_root = find(&mut parent, first);
                            let second_root = find(&mut parent, second);
                            if first_root != second_root {
                                parent[first_root.max(second_root)] = first_root.min(second_root);
                                grouped = true;
                            }
                        } else if single {
                            return None;
                        }
                    }
                    if generation() != generation_at_scan {
                        continue 'attempts;
                    }
                    // The recheck above ran before every confirm
                    // await. With a constant generation, as under
                    // TTL expiry, another pair can change during
                    // those waits. Revalidate once after the last
                    // confirmation, and only when one ran, so a
                    // collection with no confirmations pays no
                    // extra resolutions. A mismatch repeats the
                    // whole attempt, bounded like every other repeat.
                    if any_confirm {
                        let mut stable = true;
                        for entry in &scanned {
                            if resolve(entry.jid.clone()).await != entry.alternate {
                                stable = false;
                                break;
                            }
                        }
                        if !stable || generation() != generation_at_scan {
                            continue 'attempts;
                        }
                    }
                    let agent_removals: Vec<String> = previous
                        .sorted_agents()
                        .into_iter()
                        .filter(|(id, _)| live.agent(id).is_none())
                        .map(|(id, _)| id.to_owned())
                        .collect();
                    // Delivery evidence is a tagged tombstone in the
                    // group, sequenced (tag masked off) after the
                    // candidate owner was announced. An older
                    // dispatched clear never settles a newer
                    // assignment, and an untagged stored clear proves
                    // no delivery at all, so a clear whose dispatch
                    // never ran still emits here.
                    let mut candidates: Vec<usize> = Vec::new();
                    let consider = |run: &[(usize, usize)], candidates: &mut Vec<usize>| {
                        let Some(candidate) = run
                            .iter()
                            .map(|&(_, index)| index)
                            .filter(|&index| !scanned[index].agent_empty)
                            .max_by_key(|&index| {
                                (scanned[index].masked_sequence, scanned[index].key)
                            })
                        else {
                            return;
                        };
                        let settled = run.iter().any(|&(_, index)| {
                            scanned[index].tagged_clear
                                && scanned[index].masked_sequence
                                    > scanned[candidate].masked_sequence
                        });
                        if settled {
                            return;
                        }
                        // Runs arrive in key order and the
                        // candidate alternate checks last. On
                        // a sequence tie the last entry wins,
                        // as it did when the alternate was
                        // appended after the component keys.
                        let mut best: Option<(u64, &str, &ChatEntry)> = None;
                        for &(_, index) in run {
                            if let Some(entry) = live.entry(scanned[index].key) {
                                let named =
                                    (entry.sequence & !LIVE_ORDER_TAG, scanned[index].key, entry);
                                if best.is_none_or(|current| {
                                    (named.0, named.1) >= (current.0, current.1)
                                }) {
                                    best = Some(named);
                                }
                            }
                        }
                        // Follow the candidate alternate into the
                        // live view only when no grouping decision
                        // rejected that edge. An alternate outside
                        // the comparison has no such decision and
                        // still counts, so a chat retained under its
                        // other form emits no false clear. An edge
                        // inside the comparison counts only when the
                        // grouping step proved it.
                        let follow_alternate = match scanned[candidate].alternate.as_deref() {
                            None => false,
                            Some(other) => match index_of.get(other) {
                                None => true,
                                Some(&other_index) => verified_edges.contains(&(
                                    candidate.min(other_index),
                                    candidate.max(other_index),
                                )),
                            },
                        };
                        if follow_alternate
                            && let Some(other) = scanned[candidate].alternate.as_deref()
                            && let Some(entry) = live.entry(other)
                        {
                            let named = (entry.sequence & !LIVE_ORDER_TAG, other, entry);
                            if best
                                .is_none_or(|current| (named.0, named.1) >= (current.0, current.1))
                            {
                                best = Some(named);
                            }
                        }
                        let still_assigned =
                            best.is_some_and(|(_, _, entry)| !entry.agent.is_empty());
                        if !still_assigned {
                            candidates.push(candidate);
                        }
                    };
                    if grouped {
                        let mut order: Vec<(usize, usize)> = (0..scanned.len())
                            .map(|index| (find(&mut parent, index), index))
                            .collect();
                        order.sort_unstable();
                        let mut start = 0;
                        while start < order.len() {
                            let mut end = start + 1;
                            while end < order.len() && order[end].0 == order[start].0 {
                                end += 1;
                            }
                            consider(&order[start..end], &mut candidates);
                            start = end;
                        }
                    } else {
                        for index in 0..scanned.len() {
                            consider(&[(index, index)], &mut candidates);
                        }
                    }
                    candidates.sort_by_key(|&index| scanned[index].key);
                    let chat_clears = candidates
                        .into_iter()
                        .map(|index| scanned[index].jid.clone())
                        .collect();
                    return Some((chat_clears, agent_removals));
                }
            }
        }
        None
    }

    // Diff only after all committed pages have dispatched, including a recovery or 409.
    // Callers capture `attempt` from `snapshot_attempt` inside their
    // operation lock right after their process returns, and run this
    // under the operation lock (reacquired where a sync path dropped
    // its per-page guard), so the previous view being taken belongs
    // to the completing operation. Identity is checked against
    // `finalize_generation` rather than lock continuity: a stale
    // completion whose attempt was superseded, or a `None` captured
    // before a successor published, leaves the obligation intact for
    // its owner instead of finalizing against a newer live view. A
    // cold restart captures and finds `None` on both sides and still
    // discharges the durable pending comparison.
    #[inline(never)]
    pub(crate) async fn finish_snapshot(&self, attempt: Option<u64>) -> bool {
        let mut slot = self.directory().lock().await;
        // A cold slot after a mid-snapshot restart initializes from the
        // durable row, whose pending comparison carries the view this
        // finalization must diff against. A transient read failure
        // leaves a retry-marked placeholder instead of silently
        // completing: callers propagate `false` as retryable, the
        // durable pending stays intact, and the next finish or read
        // reconciles from it.
        if slot.live.is_none() {
            match self.init_live().await {
                Ok(live) => slot.live = Some(live),
                Err(_) => {
                    slot.live = Some(LiveDirectory {
                        retry_reconcile: true,
                        ..Default::default()
                    });
                    slot.incomplete = true;
                    return false;
                }
            }
        }
        let Some(current) = slot.live.as_mut() else {
            return false;
        };
        if current.retry_reconcile {
            let same_attempt = attempt.is_some() && attempt == current.finalize_generation;
            if same_attempt
                && matches!(
                    current.prune_state,
                    PruneState::Failed | PruneState::Carried
                )
            {
                // Retry the captured-byte prune while this attempt is
                // still the live owner. Reloading first would discard
                // the pruned comparison and clear the attempt identity,
                // turning a transient failure into a false success at
                // the identity check below. Uncertain recovery stays
                // retryable with the attempt intact for the next finish.
                if !self.flush_pending_prune_locked(current).await {
                    slot.incomplete = true;
                    return false;
                }
            } else if match self.reload_from_durable_locked(current).await {
                Ok(false) if current.retry_reconcile => true,
                Ok(_) => false,
                Err(_) => true,
            } {
                slot.incomplete = true;
                return false;
            }
        }
        if current.directory.previous.is_none() && current.directory.pending.is_none() {
            return true;
        }
        if attempt != current.finalize_generation {
            return true;
        }
        // Phase 1: resolve every alias against the borrowed baseline.
        // Nothing is taken or mutated yet, so cancellation here leaves
        // the comparison intact for a retry. A mapping view that never
        // stabilizes within the scan bound is not-ready the same way:
        // nothing was emitted, and the comparison stays for a retry.
        let collected = {
            let previous: &Directory = match &current.directory.previous {
                Some(previous) => previous,
                None => current.directory.pending.as_deref().expect("checked above"),
            };
            Self::collect_finalization_removals(
                previous,
                &current.directory,
                || self.0.lid_pn_cache.mapping_generation(),
                |jid: Jid| {
                    let this = self;
                    async move { this.alternate(&jid).await }
                },
                |first: String, second: String| {
                    let this = self;
                    async move { this.authoritative_alias_pair(&first, &second).await }
                },
            )
            .await
        };
        let Some((chat_clears, agent_removals)) = collected else {
            slot.incomplete = true;
            return false;
        };
        // Phase 2: emit synchronously. No awaits remain in this phase, so
        // cancellation cannot land halfway through the announcements.
        for jid in chat_clears {
            self.emit_chat(jid, None, AppStateSyncOrigin::FullSync);
        }
        for id in agent_removals {
            self.0.core.event_bus.dispatch(Event::DeviceAgentUpdate(
                DeviceAgentUpdate::builder()
                    .agent_id(id)
                    .sync_origin(AppStateSyncOrigin::FullSync)
                    .build(),
            ));
        }
        // Phase 3: discharge. The obligation leaves live ownership now;
        // the durable copy clears by compare-and-swap against the exact
        // blob it was loaded from, so a newer obligation that landed
        // meanwhile is never clobbered and the cursor and MACs are never
        // rewritten. Failure here (crash or store error) leaves the
        // durable obligation for a repeated finish to announce from, so
        // delivery across such a crash is at-least-once, never
        // exactly-once; the next preparation carries it and clears it.
        current.directory.previous = None;
        current.directory.pending = None;
        current.finalize_generation = None;
        let outcome = match current.durable_bytes.as_deref() {
            Some(expected) => Some(self.rewrite_captured_directory(expected, None).await),
            None => None,
        };
        let discharged = match outcome {
            None => true,
            // The captured row already has no pending comparison (an
            // empty genesis, or a successor already discharged it):
            // storage needs no rewrite for this obligation to be done.
            Some(DirectoryRewrite::AlreadyCurrent) => {
                current.committed_bytes = current.durable_bytes.clone();
                true
            }
            Some(DirectoryRewrite::Replaced(replacement)) => {
                current.committed_bytes = Some(replacement.clone());
                current.durable_bytes = Some(replacement);
                true
            }
            Some(DirectoryRewrite::Stale(_)) => {
                let unsupported = self.durable_row_unsupported(current).await;
                if unsupported {
                    current.committed_bytes = None;
                    current.durable_bytes = None;
                }
                unsupported
            }
        };
        if discharged {
            current.prune_state = PruneState::Clean;
            current.snapshot_complete = true;
        } else {
            current.retry_reconcile = true;
        }
        slot.incomplete = !discharged;
        discharged
    }

    // `ctx` is `(version, position, total)` for the batch this mutation
    // committed with, when the caller supplies it. A dispatch from a
    // retired sync task carries an older version than the watermark the
    // live view already applied, or a position this batch already passed,
    // and is dropped under the lock instead of overwriting newer state.
    #[inline(never)]
    pub(crate) async fn dispatch(
        &self,
        m: &Mutation,
        sync_origin: AppStateSyncOrigin,
        ctx: Option<(u64, u32, u32)>,
    ) -> AppStateDispatchOutcome {
        if m.index[0] == schemas::CHAT_ASSIGNMENT.name && m.operation == SyncdOperation::Remove {
            return AppStateDispatchOutcome::Skipped("unsupported assignment removal");
        }
        let Some(change) = parse(m) else {
            return AppStateDispatchOutcome::Malformed("business assignment");
        };
        let mut slot = self.directory().lock().await;
        let current = slot.live.get_or_insert_with(LiveDirectory::default);
        if let Some((version, position, total)) = ctx {
            let accept = version > current.version
                || (version == current.version
                    && total == current.total
                    && position > current.position)
                || (version == current.version
                    && total != current.total
                    && position == 1
                    && current.position == 0);
            if !accept {
                return AppStateDispatchOutcome::Skipped("stale assignment dispatch");
            }
        }
        let explicit_removal = matches!(change, Change::Agent(_, None) | Change::Chat(_, None));
        // Consume this position's committed resolution. Removal
        // moves the string instead of cloning it here and again
        // in apply, and it frees each entry as dispatch passes it.
        // An absent key keeps the outer `None` that tells apply
        // to resolve the cache live. A present key holding `None`
        // keeps the inner `None` preparation resolved.
        let mut committed_alternate: Option<CommittedAlternate> = None;
        let mut stash_drained = false;
        if let Some((version, position, total)) = ctx
            && let Some(stash) = current.committed_alternates.as_mut()
            && stash.version == version
            && stash.total == total
        {
            committed_alternate = stash.alternates.remove(&position);
            stash_drained = stash.alternates.is_empty();
        }
        if stash_drained {
            current.committed_alternates = None;
        }
        let (outcome, touch, rank_changed) = self
            .apply(
                &mut current.directory,
                change,
                Some(sync_origin),
                committed_alternate,
            )
            .await;
        // Provenance is usable only while its live empty tombstone
        // exists. An agent change touches no live chat entry, and a
        // chat change touched only the two keys apply reported, so
        // updating those keys keeps the set exact. A mapped clear
        // leaves no tombstone and drops both keys. Persisted
        // comparison tags are separate and survive independently.
        if let Some(touch) = touch {
            if let Some(other) = &touch.alternate {
                current.dispatched_clears.remove(other);
            }
            if touch.delivered_clear {
                current.dispatched_clears.insert(touch.key);
            } else {
                current.dispatched_clears.remove(&touch.key);
            }
        }
        if (explicit_removal || rank_changed) && current.prune_state == PruneState::Clean {
            current.prune_state = PruneState::Dirty;
        }
        if let Some((version, position, total)) = ctx
            && position == total
            && current
                .committed_alternates
                .as_ref()
                .is_some_and(|stash| stash.version == version && stash.total == total)
        {
            current.committed_alternates = None;
        }
        if let Some((version, position, total)) = ctx {
            current.version = version;
            current.position = position;
            current.total = total;
            // The commit witness is deliberately not settled here: a
            // completed commit has already dropped its lease, and a
            // still-active one belongs to its owning worker. Version
            // equality cannot tell the two apart (a competing write
            // may carry the same version), so only actual lease
            // release plus the owning operation's end settles it.
        }
        outcome
    }

    fn emit_chat(&self, jid: Jid, id: Option<String>, sync_origin: AppStateSyncOrigin) {
        self.0.core.event_bus.dispatch(Event::ChatAssignmentUpdate(
            ChatAssignmentUpdate::builder()
                .chat_jid(jid)
                .maybe_agent_id(id)
                .sync_origin(sync_origin)
                .build(),
        ));
    }

    #[inline(never)]
    async fn apply(
        &self,
        d: &mut Directory,
        change: Change,
        emit: Option<AppStateSyncOrigin>,
        committed_alternate: Option<CommittedAlternate>,
    ) -> (AppStateDispatchOutcome, Option<ChatTouch>, bool) {
        match change {
            Change::Agent(id, agent) => {
                let new = agent.is_some() && d.agent(&id).is_none();
                if let Some(a) = agent {
                    d.insert_agent(id.clone(), a);
                } else {
                    d.remove_agent(&id);
                    if let Some(old) = d.previous.as_mut() {
                        old.remove_agent(&id);
                    }
                    if let Some(pending) = d.pending.as_mut() {
                        pending.remove_agent(&id);
                    }
                }
                let mut rank_changed = false;
                if let Some(sync_origin) = emit {
                    self.0.core.event_bus.dispatch(Event::DeviceAgentUpdate(
                        DeviceAgentUpdate::builder()
                            .agent_id(id.clone())
                            .maybe_agent(d.agent(&id).map(|a| self.describe(&id, a)))
                            .sync_origin(sync_origin)
                            .build(),
                    ));
                    if new {
                        // Collect first because the refresh below
                        // mutates the comparisons the borrowed keys
                        // point into. Each chat here was stored while
                        // its agent was unknown and never dispatched,
                        // so this dispatch is its first announcement
                        // and must refresh its comparison rank.
                        let has_comparison = d.previous.is_some() || d.pending.is_some();
                        let mut announce: Vec<(Option<String>, Option<String>, Jid)> = Vec::new();
                        for key in d.keys_for_agent(&id) {
                            if let Ok(chat) = key.parse::<Jid>() {
                                let verified = self.reciprocal_alternate(&chat).await;
                                if Self::is_current_with_alternate(d, key, verified.as_deref()) {
                                    // Retirement proof is taken at
                                    // this announcement instant: the
                                    // pair must be reciprocal now, or
                                    // the other form stays in both
                                    // the live view and the comparison
                                    // as the separate chat it is.
                                    let key = has_comparison.then(|| key.clone());
                                    announce.push((key, verified, chat));
                                }
                            }
                        }
                        for (key, verified, chat) in announce {
                            // A verified alias retires in the live
                            // view too, as a direct assignment does.
                            // Leaving the superseded owner live lets
                            // a later merge derive it back into the
                            // comparison after a dispatched clear of
                            // the announced form, past that clear's
                            // delivery evidence.
                            if let Some(other) = &verified {
                                d.forget(other);
                            }
                            if let Some(key) = &key {
                                rank_changed |=
                                    d.refresh_announced_owner(key, &id, verified.as_deref());
                            }
                            self.emit_chat(chat, Some(id.clone()), sync_origin);
                        }
                    }
                }
                (
                    AppStateDispatchOutcome::Event("DeviceAgentUpdate"),
                    None,
                    rank_changed,
                )
            }
            Change::Chat(chat, id) => {
                let key = chat.to_string();
                // A committed resolution carries the reciprocal
                // proof preparation verified, so an expiry between
                // preparation and dispatch still retires the other
                // form. A live resolution verifies the pair now.
                // Only a verified alternate retires the other form
                // from the live view; a stale single direction
                // names a different chat's form, which stays.
                let (alt, verified_alt) = match committed_alternate {
                    Some(committed) => (committed.alternate, committed.verified),
                    None => {
                        let alt = self.alternate(&chat).await;
                        let verified = match &alt {
                            Some(_) => self.reciprocal_alternate(&chat).await,
                            None => None,
                        };
                        (alt, verified)
                    }
                };
                if let Some(other) = &verified_alt {
                    d.forget(other);
                }
                if id.is_none() {
                    if emit.is_some() {
                        // Dispatched clear: leave a tagged tombstone in
                        // any live comparison, sequenced after every
                        // entry it already holds. Presence in the
                        // comparison then proves delivery (and its
                        // order), unlike a merely stored clear.
                        for comparison in [d.previous.as_mut(), d.pending.as_mut()]
                            .into_iter()
                            .flatten()
                        {
                            comparison.forget(&key);
                            if let Some(other) = &verified_alt {
                                comparison.forget(other);
                            }
                            comparison.sequence = comparison.sequence.saturating_add(1);
                            let sequence = comparison.sequence | LIVE_ORDER_TAG;
                            comparison.insert_entry(
                                key.clone(),
                                ChatEntry {
                                    agent: String::new(),
                                    sequence,
                                },
                            );
                        }
                    } else {
                        if let Some(old) = d.previous.as_mut() {
                            old.forget(&key);
                            if let Some(other) = &verified_alt {
                                old.forget(other);
                            }
                        }
                        if let Some(pending) = d.pending.as_mut() {
                            pending.forget(&key);
                            if let Some(other) = &verified_alt {
                                pending.forget(other);
                            }
                        }
                    }
                }
                let tombstone = id.is_none()
                    && alt.is_none()
                    && (chat.server.is_lid_family() || chat.server.is_pn_family());
                if id.is_some() || tombstone {
                    d.sequence = d.sequence.saturating_add(1);
                    let sequence = d.sequence;
                    d.insert_entry(
                        key.clone(),
                        ChatEntry {
                            agent: id.clone().unwrap_or_default(),
                            sequence,
                        },
                    );
                } else {
                    d.forget(&key);
                }
                let delivered_clear = emit.is_some() && tombstone;
                if id.as_ref().is_some_and(|owner| d.agent(owner).is_none()) {
                    return (
                        AppStateDispatchOutcome::Skipped("pending agent"),
                        Some(ChatTouch {
                            key,
                            alternate: alt,
                            verified_alternate: verified_alt,
                            delivered_clear,
                        }),
                        false,
                    );
                }
                let mut rank_changed = false;
                if emit.is_some()
                    && let Some(owner) = id.as_deref()
                {
                    // Preparation copies (emit None) never advance
                    // the rank. Only this dispatched announcement
                    // does, even when the owner is unchanged.
                    rank_changed = d.refresh_announced_owner(&key, owner, verified_alt.as_deref());
                }
                if let Some(sync_origin) = emit {
                    self.emit_chat(chat, id, sync_origin);
                }
                (
                    AppStateDispatchOutcome::Event("ChatAssignmentUpdate"),
                    Some(ChatTouch {
                        key,
                        alternate: alt,
                        verified_alternate: verified_alt,
                        delivered_clear,
                    }),
                    rank_changed,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::chat_actions::capture_app_state_mutation;
    use std::sync::{Arc, Mutex};
    use wacore::store::commands::DeviceCommand;
    use wacore::types::events::{EventHandler, EventInterest};
    use wacore::types::{LearningSource, LidPnEntry};

    #[derive(Default)]
    struct Recorder(Mutex<Vec<Arc<Event>>>);
    impl EventHandler for Recorder {
        fn handle_event(&self, event: Arc<Event>) {
            self.0.lock().unwrap().push(event);
        }
        fn interest(&self) -> EventInterest {
            EventInterest::ALL
        }
    }

    fn agent(id: &str, device: Option<i32>, deleted: bool) -> Mutation {
        let mut v = wa::SyncActionValue::default();
        let a = v.agent_action.get_or_insert_default();
        a.name = Some(id.to_owned());
        a.device_id = device;
        a.is_deleted = Some(deleted);
        Mutation {
            index: vec!["deviceAgent".into(), id.into()],
            operation: SyncdOperation::Set,
            action_value: Some(v),
        }
    }
    fn chat(jid: &str, id: Option<&str>) -> Mutation {
        let mut v = wa::SyncActionValue::default();
        v.chat_assignment.get_or_insert_default().device_agent_id = id.map(str::to_owned);
        Mutation {
            index: vec!["agentChatAssignment".into(), jid.into()],
            operation: SyncdOperation::Set,
            action_value: Some(v),
        }
    }

    /// Finalize whatever snapshot is currently published, sampling
    /// its identity first (the production callers' pattern).
    async fn finish_current(api: &ChatAssignments<'_>) {
        let attempt = api.snapshot_attempt().await;
        api.finish_snapshot(attempt).await;
    }

    /// Commit a prepared directory through the leased backend path,
    /// consuming the preparation exactly as the processor does. The
    /// lease moves into the write and releases when the commit future
    /// completes, so no fixture-held strong clone can block the next
    /// `begin_operation` or read-side reconcile.
    async fn commit_prepared(
        backend: &Arc<dyn wacore::store::traits::Backend>,
        state: wacore::appstate::hash::HashState,
        prepared: wacore::appstate_sync::PreparedBusinessAssignments,
    ) -> StoreResult<()> {
        backend
            .commit_app_state_with_directory_and_lease(
                "regular",
                state,
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(wacore::store::traits::DirectoryWrite {
                    bytes: prepared.bytes,
                    lease: prepared.lease,
                }),
            )
            .await
    }

    async fn sync(client: &Client, batch: Vec<Mutation>, replace: bool) {
        // Mirror the production lifecycle: one operation spans
        // preparation, commit, publication, and dispatch, and its
        // explicit end disarms the slot markers. Without the end, the
        // stale commit witness would survive dispatch (the lease is
        // already dropped) and a later read would reload the stored
        // row over newer dispatched state.
        let _operation = client.chat_assignments().begin_operation().await;
        // Simulate the processor commit that follows the directory save: the
        // cursor advances to the state the saved directory was prepared for.
        let backend = client.persistence_manager.backend();
        let version = backend
            .get_version("regular")
            .await
            .unwrap()
            .map_or(1, |s| s.version + 1);
        let mut hash = [0u8; 128];
        hash[0] = version as u8;
        let state = wacore::appstate::hash::HashState {
            version,
            hash: wacore::appstate::hash::AppStateLtHash::from_bytes(hash),
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = client
            .chat_assignments()
            .prepare(&batch, replace, &state)
            .await
            .unwrap()
            .expect("sync helper always prepares a directory");
        let attempt = prepared.attempt;
        commit_prepared(&backend, state, prepared).await.unwrap();
        client
            .chat_assignments()
            .confirm_business_commit(version, u32::try_from(batch.len()).unwrap_or(u32::MAX))
            .await;
        if replace {
            client.chat_assignments().publish_replacement(attempt).await;
        }
        let total = batch.len();
        for (n, m) in batch.iter().enumerate() {
            client
                .dispatch_app_state_mutation(
                    m,
                    AppStateSyncOrigin::from_full_sync(replace),
                    (schemas::WAPatchName::Regular, version, n + 1, total),
                )
                .await;
        }
        client.chat_assignments().end_operation().await;
        drop(_operation);
    }

    #[tokio::test]
    async fn readiness_is_incomplete_before_any_sync() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        assert_eq!(
            api.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Incomplete,
            "no slot state may read as complete merely because a client exists"
        );
        assert_eq!(api.agents_if_complete().await.unwrap(), None);
    }

    #[tokio::test]
    async fn readiness_tracks_snapshot_lifecycle_and_restart() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();

        sync(&client, vec![agent("a", None, false)], true).await;
        assert_eq!(
            api.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Incomplete,
            "a published but unfinished replacement is not complete"
        );
        assert_eq!(api.agents_if_complete().await.unwrap(), None);

        finish_current(&api).await;
        assert_eq!(
            api.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Complete
        );
        assert_eq!(api.agents_if_complete().await.unwrap().unwrap().len(), 1);
        assert_eq!(
            api.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Complete,
            "steady-state readiness checks do not disturb completeness"
        );

        // An operation arming against the directory makes it incomplete
        // again until it disarms through its durable commit.
        let operation = api.begin_operation().await;
        assert_eq!(
            api.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Incomplete
        );
        assert_eq!(api.agents_if_complete().await.unwrap(), None);
        api.end_operation().await;
        drop(operation);
        assert_eq!(
            api.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Complete
        );

        // Restart on the same backend: a durable row shape alone never
        // proves completeness. The new client earns it by finishing a
        // snapshot in-session.
        drop(client);
        let client2 = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api2 = client2.chat_assignments();
        assert_eq!(
            api2.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Incomplete
        );
        sync(&client2, vec![agent("a", None, false)], true).await;
        finish_current(&api2).await;
        assert_eq!(
            api2.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Complete
        );
    }

    #[tokio::test]
    async fn typed_reads_stay_incomplete_when_finish_does_not_discharge() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        sync(&client, vec![agent("a", None, false)], true).await;
        finish_current(&api).await;
        assert!(api.agents_if_complete().await.unwrap().is_some());

        // A new replacement begins: completeness is lost until it
        // discharges, and a finish call for a stale attempt is a no-op
        // that must not restore the typed reads.
        sync(&client, vec![agent("b", None, false)], true).await;
        assert!(api.finish_snapshot(Some(u64::MAX)).await);
        assert_eq!(
            api.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Incomplete
        );
        assert_eq!(api.agents_if_complete().await.unwrap(), None);

        finish_current(&api).await;
        assert_eq!(
            api.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Complete
        );
        assert_eq!(api.agents_if_complete().await.unwrap().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn typed_reads_see_incremental_commits_without_resync() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        sync(&client, vec![agent("a", None, false)], true).await;
        finish_current(&api).await;
        assert_eq!(api.agents_if_complete().await.unwrap().unwrap().len(), 1);

        // An incremental batch lands on the completed snapshot. The
        // typed read serves it directly, with no new snapshot cycle.
        sync(&client, vec![agent("b", None, false)], false).await;
        assert_eq!(api.agents_if_complete().await.unwrap().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn readiness_is_per_client() {
        let client_a = crate::test_utils::create_test_client().await;
        let api_a = client_a.chat_assignments();
        sync(&client_a, vec![agent("a", None, false)], true).await;
        finish_current(&api_a).await;
        assert_eq!(
            api_a.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Complete
        );

        let client_b = crate::test_utils::create_test_client().await;
        assert_eq!(
            client_b.chat_assignments().readiness().await.unwrap(),
            ChatAssignmentsReadiness::Incomplete
        );
        assert_eq!(
            api_a.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Complete
        );
    }

    #[tokio::test]
    async fn assigned_agent_if_complete_distinguishes_incomplete_from_unassigned() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer: Jid = "peer@s.whatsapp.net".parse().unwrap();

        assert_eq!(api.assigned_agent_if_complete(&peer).await.unwrap(), None);

        sync(
            &client,
            vec![
                agent("a", None, false),
                chat("peer@s.whatsapp.net", Some("a")),
            ],
            true,
        )
        .await;
        finish_current(&api).await;

        let assigned = api
            .assigned_agent_if_complete(&peer)
            .await
            .unwrap()
            .expect("complete");
        assert_eq!(assigned.as_ref().map(|agent| agent.id.as_str()), Some("a"));

        let other: Jid = "other@s.whatsapp.net".parse().unwrap();
        assert_eq!(
            api.assigned_agent_if_complete(&other).await.unwrap(),
            Some(None),
            "complete without an assignment keeps the inner None"
        );
    }

    #[tokio::test]
    async fn assigned_chats_if_complete_preserves_order_and_empty_complete() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();

        assert_eq!(api.assigned_chats_if_complete("a").await.unwrap(), None);

        sync(
            &client,
            vec![
                agent("a", None, false),
                chat("zeta@s.whatsapp.net", Some("a")),
                chat("alpha@s.whatsapp.net", Some("a")),
            ],
            true,
        )
        .await;
        finish_current(&api).await;
        assert_eq!(
            api.assigned_chats_if_complete("a").await.unwrap().unwrap(),
            vec![
                "alpha@s.whatsapp.net".parse::<Jid>().unwrap(),
                "zeta@s.whatsapp.net".parse::<Jid>().unwrap(),
            ]
        );
        assert_eq!(
            api.assigned_chats_if_complete("unknown").await.unwrap(),
            Some(vec![])
        );
    }

    #[tokio::test]
    async fn readiness_is_incomplete_for_unfinished_durable_snapshot() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        sync(&client, vec![agent("a", None, false)], true).await;
        drop(client);

        let client2 = crate::test_utils::create_test_client_with_backend(backend).await;
        assert_eq!(
            client2.chat_assignments().readiness().await.unwrap(),
            ChatAssignmentsReadiness::Incomplete,
            "a persisted row carrying an unfinished snapshot is not complete"
        );
        assert_eq!(
            client2
                .chat_assignments()
                .agents_if_complete()
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn readiness_complete_for_applied_empty_snapshot() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        sync(&client, vec![], true).await;
        finish_current(&api).await;
        assert_eq!(
            api.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Complete
        );
        assert_eq!(api.agents_if_complete().await.unwrap(), Some(vec![]));
        assert!(api.agents().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn persisted_view_reads_the_directory_without_a_client() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![
                agent("b", Some(2), true),
                agent("a", Some(0), false),
                chat("peer@lid", Some("a")),
                chat("peer@s.whatsapp.net", Some("b")),
                chat("alpha@s.whatsapp.net", None),
                chat("ghost@s.whatsapp.net", Some("missing")),
            ],
            true,
        )
        .await;
        finish_current(&api).await;
        assert_eq!(
            api.readiness().await.unwrap(),
            ChatAssignmentsReadiness::Complete
        );
        // The stored device resolves the primary agent exactly as the
        // live read does, even with no client holding the store.
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(
                "owner@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetPushName("Owner".into()))
            .await;
        // Commands only mark the snapshot dirty; flush so the read
        // below sees the device as persisted, not as cached.
        client.persistence_manager.flush().await.unwrap();
        drop(client);

        let view = ChatAssignmentsView::read_persisted(&*backend)
            .await
            .unwrap()
            .expect("the synced directory row is persisted");
        // A durable row never proves completeness: the in-session
        // discharge that earned `Complete` above does not persist.
        assert_eq!(view.readiness, ChatAssignmentsReadiness::Incomplete);
        assert_eq!(
            view.agents
                .iter()
                .map(|agent| (
                    agent.id.as_str(),
                    agent.name.as_str(),
                    agent.deleted,
                    agent.is_me
                ))
                .collect::<Vec<_>>(),
            vec![("a", "Owner", false, true), ("b", "b", true, false)],
            "agents sort by ID, keep soft deletes, and resolve is_me"
        );
        assert_eq!(
            view.assignments
                .iter()
                .map(|assignment| (
                    assignment.chat_jid.to_string(),
                    assignment.agent_id.as_deref()
                ))
                .collect::<Vec<_>>(),
            vec![
                ("alpha@s.whatsapp.net".to_owned(), None),
                ("ghost@s.whatsapp.net".to_owned(), Some("missing")),
                ("peer@lid".to_owned(), Some("a")),
                ("peer@s.whatsapp.net".to_owned(), Some("b")),
            ],
            "clears stay visible and an unsynced agent stays referenced"
        );
        let lid = &view.assignments[2];
        let pn = &view.assignments[3];
        assert!(
            lid.sequence < pn.sequence,
            "sequence orders the alias forms: the later assignment wins"
        );
    }

    #[tokio::test]
    async fn persisted_view_is_none_without_a_row_and_typed_on_corruption() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        assert_eq!(
            ChatAssignmentsView::read_persisted(&*backend)
                .await
                .unwrap(),
            None,
            "no directory row is absence, not an empty directory"
        );

        // Seed rows the live loader would reject: undecodable bytes,
        // a nested pending comparison, and a chat key that is not a
        // JID.
        for bytes in [
            b"not json".to_vec(),
            br#"{"agents":{},"chats":{},"pending":{"agents":{},"chats":{},"pending":{"agents":{},"chats":{}}}}"#
                .to_vec(),
            br#"{"agents":{},"chats":{"not-a-jid":"a"}}"#.to_vec(),
        ] {
            let state = wacore::appstate::hash::HashState {
                version: 1,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            };
            commit_prepared(
                &(backend.clone() as Arc<dyn wacore::store::traits::Backend>),
                state,
                wacore::appstate_sync::PreparedBusinessAssignments {
                    bytes,
                    attempt: 0,
                    replace: true,
                    lease: None,
                },
            )
            .await
            .unwrap();
            assert!(
                matches!(
                    ChatAssignmentsView::read_persisted(&*backend).await,
                    Err(StoreError::Serialization(_))
                ),
                "a corrupt row is a typed error, never an empty view"
            );
        }
    }

    #[tokio::test]
    async fn stale_reverse_alias_does_not_change_assignment_reads() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let lid: Jid = "alias@lid".parse().unwrap();
        let pn: Jid = "peer@s.whatsapp.net".parse().unwrap();
        sync(
            &client,
            vec![
                agent("a", Some(1), false),
                agent("b", Some(2), false),
                chat("alias@lid", Some("a")),
                chat("peer@s.whatsapp.net", Some("b")),
            ],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                "alias",
                "peer",
                1,
                LearningSource::Other,
            ))
            .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                "other",
                "peer",
                2,
                LearningSource::Other,
            ))
            .await;

        assert_eq!(
            api.assigned_agent(&lid).await.unwrap().unwrap().device_id,
            Some(1)
        );
        assert_eq!(
            api.assigned_agent(&pn).await.unwrap().unwrap().device_id,
            Some(2)
        );
        assert_eq!(api.assigned_chats("a").await.unwrap(), vec![lid]);
        assert_eq!(api.assigned_chats("b").await.unwrap(), vec![pn]);
    }

    #[tokio::test]
    async fn stale_reverse_alias_does_not_hide_waiting_assignment() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("b", None, false),
                chat("alias@lid", Some("c")),
                chat("peer@s.whatsapp.net", Some("b")),
            ],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                "alias",
                "peer",
                1,
                LearningSource::Other,
            ))
            .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                "other",
                "peer",
                2,
                LearningSource::Other,
            ))
            .await;
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![agent("c", None, false)], false).await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:alias@lid:c")
        );
    }

    #[tokio::test]
    async fn business_agent_lifecycle_and_orphans() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(
                "self:2@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetPushName("Shop".into()))
            .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let api = client.chat_assignments();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let peer = pn.parse::<Jid>().unwrap();
        let alias = lid.parse::<Jid>().unwrap();
        sync(&client, vec![chat(lid, Some("a"))], true).await;
        assert!(api.assigned_agent(&peer).await.unwrap().is_none());
        assert!(recorder.0.lock().unwrap().is_empty());
        sync(
            &client,
            vec![agent("a", Some(2), false), agent("b", Some(0), false)],
            false,
        )
        .await;
        assert!(api.assigned_agent(&peer).await.unwrap().unwrap().is_me);
        assert!(
            matches!(&*recorder.0.lock().unwrap()[1],Event::ChatAssignmentUpdate(e) if e.agent_id.as_deref()==Some("a"))
        );
        let mut ignored = chat(pn, None);
        ignored.operation = SyncdOperation::Remove;
        let mut malformed = chat(lid, None);
        malformed.action_value = Some(Default::default());
        let mut bad_agent = agent("b", None, false);
        bad_agent.action_value = None;
        sync(
            &client,
            vec![
                chat(pn, Some("b")),
                ignored,
                malformed,
                bad_agent,
                chat("invalid", Some("a")),
            ],
            false,
        )
        .await;
        assert_eq!(
            api.assigned_agent(&alias).await.unwrap().unwrap().name,
            "Shop"
        );
        assert!(api.assigned_chats("a").await.unwrap().is_empty());
        assert_eq!(
            api.assigned_chats("b").await.unwrap(),
            std::slice::from_ref(&peer)
        );
        for id in [None, Some("")] {
            sync(&client, vec![chat(pn, Some("a")), chat(lid, id)], false).await;
            assert!(api.assigned_agent(&peer).await.unwrap().is_none());
            assert!(
                matches!(&**recorder.0.lock().unwrap().last().unwrap(), Event::ChatAssignmentUpdate(e) if e.agent_id.is_none())
            );
        }
        sync(&client, vec![agent("a", None, true)], false).await;
        let agents = api.agents().await.unwrap();
        assert!(agents[0].deleted);
        assert_eq!(agents[0].device_id, None);
        let mut remove = agent("a", None, false);
        remove.operation = SyncdOperation::Remove;
        remove.action_value = None;
        sync(&client, vec![remove], false).await;
        assert!(
            matches!(&**recorder.0.lock().unwrap().last().unwrap(),Event::DeviceAgentUpdate(e) if e.agent.is_none())
        );
        assert_eq!(api.agents().await.unwrap().len(), 1);
        assert_eq!(api.load().await.unwrap().agents.len(), 1);
        sync(&client, vec![], true).await;
        assert!(api.agents().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn assignment_wire_uses_regular_set_and_present_empty_id() {
        assert_eq!(schemas::CHAT_ASSIGNMENT.version, 7);
        assert_eq!(schemas::CHAT_ASSIGNMENT.collection.as_str(), "regular");
        for id in ["a", ""] {
            let m = capture_app_state_mutation("regular", move |client| async move {
                let chat = "alias@lid".parse().unwrap();
                if id.is_empty() {
                    client.chat_assignments().unassign_chat(&chat).await
                } else {
                    client.chat_assignments().assign_chat(&chat, id).await
                }
            })
            .await;
            assert_eq!(m.operation, SyncdOperation::Set);
            assert_eq!(m.index, ["agentChatAssignment", "alias@lid"]);
            assert_eq!(
                m.action_value
                    .unwrap()
                    .chat_assignment
                    .device_agent_id
                    .as_deref(),
                Some(id)
            );
        }
    }
    async fn late(clear: bool) {
        for (first, second) in [
            ("peer@s.whatsapp.net", "alias@lid"),
            ("alias@lid", "peer@s.whatsapp.net"),
        ] {
            let client = crate::test_utils::create_test_client().await;
            let api = client.chat_assignments();
            let owner = (!clear).then_some("b");
            sync(
                &client,
                vec![
                    agent("a", None, false),
                    agent("b", None, false),
                    chat(first, Some("a")),
                    chat(second, owner),
                ],
                false,
            )
            .await;
            client
                .lid_pn_cache
                .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
                .await;
            for address in [first, second] {
                assert_eq!(
                    api.assigned_agent(&address.parse().unwrap())
                        .await
                        .unwrap()
                        .map(|a| a.id),
                    owner.map(str::to_owned)
                );
            }
            assert!(api.assigned_chats("a").await.unwrap().is_empty());
            assert_eq!(
                api.assigned_chats("b").await.unwrap().len(),
                usize::from(!clear)
            );
        }
    }

    #[tokio::test]
    async fn late_assignment() {
        late(false).await;
    }

    #[tokio::test]
    async fn late_clear() {
        late(true).await;
    }

    #[tokio::test]
    async fn replaced_directory() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat("peer@s.whatsapp.net", Some("a")),
            ],
            false,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![], true).await;
        finish_current(&client.chat_assignments()).await;
        finish_current(&client.chat_assignments()).await;
        let got = recorder.0.lock().unwrap();
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e,Event::ChatAssignmentUpdate(c) if c.agent_id.is_none()))
                .count(),
            1
        );
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e,Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn observation_paths_do_not_initialize_assignments_state() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        assert_eq!(api.snapshot_attempt().await, None);
        api.end_operation().await;
        api.flush_pending_prune().await;
        assert!(
            client
                .persistence_manager
                .business_directory_existing()
                .is_none()
        );
    }

    #[test]
    fn directory_serde_keeps_the_split_chats_and_order_format() {
        // A blob written before chats and order merged in memory: the
        // owner lives in `chats`, its rank in `order`.
        let old_format = r#"{"agents":{},"chats":{"peer@s.whatsapp.net":"a"},"order":{"peer@s.whatsapp.net":7},"sequence":7,"pending":null}"#;
        let directory: Directory = serde_json::from_str(old_format).unwrap();
        let entry = directory.entry("peer@s.whatsapp.net").unwrap();
        assert_eq!(entry.agent, "a");
        assert_eq!(entry.sequence, 7);
        let written = serde_json::to_string(&directory).unwrap();
        assert!(written.contains(r#""chats":{"peer@s.whatsapp.net":"a"}"#));
        assert!(written.contains(r#""order":{"peer@s.whatsapp.net":7}"#));
        assert_eq!(directory.sequence, 7);
    }

    #[test]
    fn directory_deserialize_rejects_malformed_shapes() {
        // Missing required fields and duplicate top-level fields are
        // rejected, never silently decoded to an empty roster.
        for malformed in [
            "{}",
            r#"{"agents":{}}"#,
            r#"{"chats":{}}"#,
            r#"{"agents":{},"agents":{},"chats":{}}"#,
        ] {
            assert!(
                serde_json::from_str::<Directory>(malformed).is_err(),
                "must reject {malformed}"
            );
        }
        // Field order in the blob does not matter, and duplicate map
        // keys keep map last-wins semantics.
        let reordered = r#"{"sequence":7,"pending":null,"order":{"peer@s.whatsapp.net":1,"peer@s.whatsapp.net":7},"chats":{"peer@s.whatsapp.net":"x","peer@s.whatsapp.net":"a"},"agents":{}}"#;
        let directory: Directory = serde_json::from_str(reordered).unwrap();
        let entry = directory.entry("peer@s.whatsapp.net").unwrap();
        assert_eq!(entry.agent, "a");
        assert_eq!(entry.sequence, 7);
    }

    #[tokio::test]
    async fn clear_before_its_alias_links_is_announced_once() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat("peer@s.whatsapp.net", Some("a")),
            ],
            false,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        sync(
            &client,
            vec![agent("a", None, false), chat("alias@lid", None)],
            true,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&client.chat_assignments()).await;
        assert_eq!(
            recorder
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(&***e, Event::ChatAssignmentUpdate(_)))
                .count(),
            1
        );
    }

    /// Regression: an undispatched PN clear stored in the old
    /// comparison at sequence 3 must not shadow a later LID
    /// assignment at sequence 2 from a reset snapshot. When a
    /// superseding snapshot omits the chat and the addresses link
    /// late, before finalization, the announced LID owner must
    /// still be removed.
    #[tokio::test]
    async fn superseded_lid_assignment_removed_despite_older_pn_clear() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let other = "other@s.whatsapp.net";
        // Seed a durable row whose pending comparison carries the old
        // PN clear at sequence 3.
        let seed = Directory {
            agents: Default::default(),
            chats: Default::default(),
            sequence: 0,
            pending: Some(Box::new(Directory {
                agents: Default::default(),
                chats: [(
                    pn.to_owned(),
                    ChatEntry {
                        agent: String::new(),
                        sequence: 3,
                    },
                )]
                .into_iter()
                .collect(),
                sequence: 3,
                pending: None,
                previous: None,
            })),
            previous: None,
        };
        backend
            .commit_app_state_with_directory(
                "regular",
                wacore::appstate::hash::HashState {
                    version: 1,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(serde_json::to_vec(&seed).unwrap()),
            )
            .await
            .unwrap();
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let api = client.chat_assignments();
        // Replacement snapshot: the counter resets, so the LID
        // assignment lands at sequence 2 (after the unrelated chat).
        // The addresses are still unlinked, so it announces under
        // the LID.
        sync(
            &client,
            vec![
                agent("b", None, false),
                chat(other, Some("b")),
                chat(lid, Some("b")),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:alias@lid:b"),
            "LID assignment announced at dispatch: {:?}",
            recorded_events(&recorder)
        );
        recorder.0.lock().unwrap().clear();
        // Superseding snapshot omits the aliased chat (keeps other).
        sync(
            &client,
            vec![agent("b", None, false), chat(other, Some("b"))],
            true,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:alias@lid:none"],
            "announced LID owner removed once despite the older PN clear"
        );
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:alias@lid:none"],
            "second finish announces nothing more"
        );
    }

    /// Regression (same-key variant): the baseline holds an empty
    /// tombstone at sequence 2; snapshot A carries the clear at
    /// sequence 1, then announces a new assignment for the same PN
    /// chat at sequence 2. Snapshot B omits the chat. Both merges
    /// must carry the announced assignment by delivery order (the
    /// new sequence is not strictly greater), so finalization emits
    /// its clear instead of discharging silently.
    #[tokio::test]
    async fn superseded_assignment_removed_despite_older_same_key_clear() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
                chat(peer, None),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("b")),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:peer@s.whatsapp.net:b"),
            "reassignment announced at dispatch: {:?}",
            recorded_events(&recorder)
        );
        recorder.0.lock().unwrap().clear();
        sync(
            &client,
            vec![agent("a", None, false), agent("b", None, false)],
            true,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:peer@s.whatsapp.net:none"],
            "announced reassignment removed once despite the older clear"
        );
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:peer@s.whatsapp.net:none"],
            "second finish announces nothing more"
        );
    }

    /// Regression: a PN clear dispatched before a newer unlinked
    /// LID assignment must not settle that assignment. Replacement
    /// A dispatches the PN clear and then assigns the LID;
    /// replacement B omits the chat and the addresses link before
    /// finalization. Exactly one removal, for the LID assignment,
    /// must emit.
    #[tokio::test]
    async fn older_dispatched_pn_clear_does_not_settle_newer_lid_assignment() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(pn, Some("a")),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(pn, None),
                chat(lid, Some("b")),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:peer@s.whatsapp.net:none")
                && recorded_events(&recorder)
                    .iter()
                    .any(|event| event == "chat:alias@lid:b"),
            "PN clear and LID assignment both announced at dispatch: {:?}",
            recorded_events(&recorder)
        );
        recorder.0.lock().unwrap().clear();
        // Replacement B omits the aliased chat entirely.
        sync(
            &client,
            vec![agent("a", None, false), agent("b", None, false)],
            true,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        // One more replacement (C) omits both forms again before the
        // addresses link: B's publication copied the PN tombstone
        // into the live view, which must not make the older clear
        // newer than the LID assignment it predates.
        sync(
            &client,
            vec![agent("a", None, false), agent("b", None, false)],
            true,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:alias@lid:none"],
            "newer LID assignment removed despite the older dispatched PN clear"
        );
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:alias@lid:none"],
            "second finish announces nothing more"
        );
    }

    /// Regression: a same-owner re-announcement is the chat's
    /// latest delivery and must outrank an earlier dispatched clear
    /// for the other alias form. The PN chat is assigned to a,
    /// replacement A dispatches an unlinked LID clear and then
    /// re-assigns PN to a; replacement B omits both forms and the
    /// addresses link before completion.
    #[tokio::test]
    async fn same_owner_pn_reannouncement_outranks_older_lid_clear() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        sync(
            &client,
            vec![agent("a", None, false), chat(pn, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat(lid, None),
                chat(pn, Some("a")),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:alias@lid:none")
                && recorded_events(&recorder)
                    .iter()
                    .any(|event| event == "chat:peer@s.whatsapp.net:a"),
            "LID clear and PN re-assignment both announced: {:?}",
            recorded_events(&recorder)
        );
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![agent("a", None, false)], true).await;
        recorder.0.lock().unwrap().clear();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:peer@s.whatsapp.net:none"],
            "re-announced PN assignment removed despite the older LID clear"
        );
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:peer@s.whatsapp.net:none"],
            "second finish announces nothing more"
        );
    }

    /// Regression (alias mirror): a same-owner LID re-announcement
    /// after a dispatched PN clear is the latest delivery. The
    /// newer assignment must outrank the older clear when a later
    /// snapshot omits both forms and the addresses link.
    #[tokio::test]
    async fn same_owner_lid_reannouncement_outranks_older_pn_clear() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        sync(
            &client,
            vec![agent("b", None, false), chat(lid, Some("b"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("b", None, false),
                chat(pn, None),
                chat(lid, Some("b")),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:peer@s.whatsapp.net:none")
                && recorded_events(&recorder)
                    .iter()
                    .any(|event| event == "chat:alias@lid:b"),
            "PN clear and LID re-assignment both announced: {:?}",
            recorded_events(&recorder)
        );
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![agent("b", None, false)], true).await;
        recorder.0.lock().unwrap().clear();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:alias@lid:none"],
            "re-announced LID assignment removed despite the older PN clear"
        );
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:alias@lid:none"],
            "second finish announces nothing more"
        );
    }

    /// Regression: a same-owner assignment that dispatched while its
    /// agent was still unknown announces later through the agent
    /// registration. That later announcement is a real dispatch and
    /// must outrank the earlier dispatched clear for the other alias.
    #[tokio::test]
    async fn pending_agent_pn_announcement_outranks_older_lid_clear() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        sync(&client, vec![chat(pn, Some("c"))], false).await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                chat(lid, None),
                chat(pn, Some("c")),
                agent("c", None, false),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:alias@lid:none")
                && recorded_events(&recorder)
                    .iter()
                    .any(|event| event == "chat:peer@s.whatsapp.net:c"),
            "LID clear and agent-triggered PN assignment both announced: {:?}",
            recorded_events(&recorder)
        );
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![agent("c", None, false)], true).await;
        recorder.0.lock().unwrap().clear();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:peer@s.whatsapp.net:none"],
            "agent-announced PN assignment removed despite the older LID clear"
        );
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:peer@s.whatsapp.net:none"],
            "second finish announces nothing more"
        );
    }

    /// Regression (alias mirror): a LID assignment pending its agent
    /// announces through the agent registration after a dispatched PN
    /// clear, and that announcement must outrank the clear.
    #[tokio::test]
    async fn pending_agent_lid_announcement_outranks_older_pn_clear() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        sync(&client, vec![chat(lid, Some("c"))], false).await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                chat(pn, None),
                chat(lid, Some("c")),
                agent("c", None, false),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:peer@s.whatsapp.net:none")
                && recorded_events(&recorder)
                    .iter()
                    .any(|event| event == "chat:alias@lid:c"),
            "PN clear and agent-triggered LID assignment both announced: {:?}",
            recorded_events(&recorder)
        );
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![agent("c", None, false)], true).await;
        recorder.0.lock().unwrap().clear();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:alias@lid:none"],
            "agent-announced LID assignment removed despite the older PN clear"
        );
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:alias@lid:none"],
            "second finish announces nothing more"
        );
    }

    /// Regression: a first PN announcement during a replacement, for
    /// a chat absent from the open comparison, must take a rank
    /// there. A later dispatched LID clear settles it, so a
    /// superseding snapshot that omits both forms emits no second
    /// clear once the addresses link.
    #[tokio::test]
    async fn first_pn_announcement_recorded_in_open_comparison() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        sync(&client, vec![agent("a", None, false)], false).await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat(pn, Some("a")),
                chat(lid, None),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:peer@s.whatsapp.net:a")
                && recorded_events(&recorder)
                    .iter()
                    .any(|event| event == "chat:alias@lid:none"),
            "PN assignment and LID clear both announced: {:?}",
            recorded_events(&recorder)
        );
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![agent("a", None, false)], true).await;
        recorder.0.lock().unwrap().clear();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            Vec::<String>::new(),
            "later LID clear settles the earlier PN assignment"
        );
        finish_current(&api).await;
        assert_eq!(recorded_events(&recorder), Vec::<String>::new());
    }

    /// Regression: an announcement for one alias form must take its
    /// rank in the open comparison under its own JID, even when the
    /// comparison holds only the other form. Otherwise a later clear
    /// of that other form, dispatched after the alias expired, leaves
    /// the announced form to be merged after its tombstone, and
    /// finalization emits a duplicate clear for the pair. Both
    /// directions run here: seeded PN announced as LID then cleared
    /// as PN, and seeded LID announced as PN then cleared as LID.
    #[tokio::test]
    async fn announced_rank_recorded_under_own_jid_when_only_alternate_in_comparison() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        // (seeded form, announced form, later cleared form)
        for &(seeded, announced, cleared) in &[(pn, lid, pn), (lid, pn, lid)] {
            let client = crate::test_utils::create_test_client().await;
            let api = client.chat_assignments();
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            sync(
                &client,
                vec![agent("b", None, false), chat(seeded, Some("b"))],
                false,
            )
            .await;
            recorder.0.lock().unwrap().clear();
            client
                .lid_pn_cache
                .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
                .await;
            sync(
                &client,
                vec![agent("b", None, false), chat(announced, Some("b"))],
                true,
            )
            .await;
            assert!(
                recorded_events(&recorder)
                    .iter()
                    .any(|event| event == &format!("chat:{announced}:b")),
                "announced form {announced} assignment announced: {:?}",
                recorded_events(&recorder)
            );
            client.lid_pn_cache.evict_reverse_for_tests("alias").await;
            client.lid_pn_cache.evict_forward_for_tests("peer").await;
            sync(&client, vec![chat(cleared, None)], false).await;
            assert!(
                recorded_events(&recorder)
                    .iter()
                    .any(|event| event == &format!("chat:{cleared}:none")),
                "later {cleared} clear announced: {:?}",
                recorded_events(&recorder)
            );
            recorder.0.lock().unwrap().clear();
            sync(&client, vec![agent("b", None, false)], true).await;
            recorder.0.lock().unwrap().clear();
            client
                .lid_pn_cache
                .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
                .await;
            finish_current(&api).await;
            assert_eq!(
                recorded_events(&recorder),
                Vec::<String>::new(),
                "later {cleared} clear settles the {announced} announcement; no duplicate clear"
            );
            finish_current(&api).await;
            assert_eq!(recorded_events(&recorder), Vec::<String>::new());
        }
    }

    /// Regression: within one replacement, a linked LID announcement
    /// followed by the same-owner PN announcement supersedes the LID
    /// owner in the comparison. When both alias directions expire
    /// before finalization, finalization must not clear the LID form
    /// of a chat the replacement kept assigned under PN.
    #[tokio::test]
    async fn superseded_lid_owner_retired_when_pn_announced_over_it() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(pn, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat(lid, Some("a")),
                chat(pn, Some("a")),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:alias@lid:a")
                && recorded_events(&recorder)
                    .iter()
                    .any(|event| event == "chat:peer@s.whatsapp.net:a"),
            "both forms announced at dispatch: {:?}",
            recorded_events(&recorder)
        );
        api.flush_pending_prune().await;
        let stored = api.load().await.unwrap();
        let pending = stored.pending.expect("pruned comparison persists");
        assert!(
            pending.entry(pn).is_some(),
            "retained PN owner persists in the comparison"
        );
        assert!(
            pending.entry(lid).is_none(),
            "superseded LID owner retired from the persisted comparison: {:?}",
            pending.chats.keys().collect::<Vec<_>>()
        );
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        recorder.0.lock().unwrap().clear();
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            Vec::<String>::new(),
            "expired alias must not clear a chat retained under PN"
        );
        assert_eq!(
            api.assigned_agent(&pn.parse::<Jid>().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
    }

    /// Regression (agent-triggered mirror): a linked announcement
    /// released when its agent arrives retires the seeded owner under
    /// the other alias form, so expiry before finalization cannot
    /// clear the form the replacement kept.
    #[tokio::test]
    async fn superseded_pn_owner_retired_when_agent_announces_lid() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(pn, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat(lid, Some("c")),
                agent("c", None, false),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:alias@lid:c"),
            "agent-triggered LID assignment announced: {:?}",
            recorded_events(&recorder)
        );
        api.flush_pending_prune().await;
        let stored = api.load().await.unwrap();
        let pending = stored.pending.expect("pruned comparison persists");
        assert!(
            pending.entry(lid).is_some(),
            "announced LID owner persists in the comparison"
        );
        assert!(
            pending.entry(pn).is_none(),
            "superseded PN owner retired from the persisted comparison: {:?}",
            pending.chats.keys().collect::<Vec<_>>()
        );
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        recorder.0.lock().unwrap().clear();
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            Vec::<String>::new(),
            "expired alias must not clear a chat retained under LID"
        );
        assert_eq!(
            api.assigned_agent(&lid.parse::<Jid>().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "c"
        );
    }

    /// Regression: announcing the old LID must not retire the PN
    /// owner from the comparison when PN has moved to a newer LID.
    /// The old LID still resolves to PN, so a single-direction swap
    /// names PN as its alternate, but the reverse direction names a
    /// different LID and the pair is not one chat. When the
    /// replacement omits PN, finalization must still clear PN. The
    /// mirror runs the announcement through agent arrival instead
    /// of a direct dispatched assignment.
    #[tokio::test]
    async fn rejected_alias_edge_keeps_omitted_pn_clear() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        for agent_triggered in [false, true] {
            let client = crate::test_utils::create_test_client().await;
            let api = client.chat_assignments();
            sync(
                &client,
                vec![agent("a", None, false), chat(pn, Some("a"))],
                false,
            )
            .await;
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            client
                .lid_pn_cache
                .add(&LidPnEntry::with_timestamp(
                    "alias".to_string(),
                    "peer".to_string(),
                    1,
                    LearningSource::Other,
                ))
                .await;
            client
                .lid_pn_cache
                .add(&LidPnEntry::with_timestamp(
                    "other".to_string(),
                    "peer".to_string(),
                    2,
                    LearningSource::Other,
                ))
                .await;
            assert!(
                client
                    .lid_pn_cache
                    .reciprocal_phone_number("alias")
                    .await
                    .is_none(),
                "alias is a rejected alias edge for peer"
            );
            let owner = if agent_triggered { "c" } else { "a" };
            if agent_triggered {
                sync(
                    &client,
                    vec![
                        agent("a", None, false),
                        chat(lid, Some("c")),
                        agent("c", None, false),
                    ],
                    true,
                )
                .await;
            } else {
                sync(
                    &client,
                    vec![agent("a", None, false), chat(lid, Some("a"))],
                    true,
                )
                .await;
            }
            assert!(
                recorded_events(&recorder)
                    .iter()
                    .any(|event| event == &format!("chat:{lid}:{owner}")),
                "old LID assignment announced (agent_triggered={agent_triggered}): {:?}",
                recorded_events(&recorder)
            );
            api.flush_pending_prune().await;
            let stored = api.load().await.unwrap();
            let pending = stored.pending.expect("pruned comparison persists");
            assert!(
                pending.entry(pn).is_some(),
                "rejected edge keeps the PN comparison owner (agent_triggered={agent_triggered}): {:?}",
                pending.chats.keys().collect::<Vec<_>>()
            );
            recorder.0.lock().unwrap().clear();
            finish_current(&api).await;
            assert_eq!(
                recorded_events(&recorder),
                ["chat:peer@s.whatsapp.net:none"],
                "omitted PN queues its clear and old LID stays assigned (agent_triggered={agent_triggered})"
            );
            assert_eq!(
                api.assigned_agent(&lid.parse::<Jid>().unwrap())
                    .await
                    .unwrap()
                    .unwrap()
                    .id,
                owner
            );
        }
    }

    #[tokio::test]
    async fn clearing_stale_lid_preserves_omitted_pn_removal() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat(pn, Some("a")),
                chat(lid, Some("a")),
            ],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                "alias",
                "peer",
                1,
                LearningSource::Other,
            ))
            .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                "other",
                "peer",
                2,
                LearningSource::Other,
            ))
            .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![agent("a", None, false), chat(lid, None)],
            true,
        )
        .await;
        api.flush_pending_prune().await;
        recorder.0.lock().unwrap().clear();
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:peer@s.whatsapp.net:none"]
        );
    }

    /// Regression: an agent-triggered announcement retires the
    /// superseded alias form from the comparison. That retirement
    /// must also hold in the live view, or a later merge derives the
    /// surviving live owner back into the comparison after a
    /// dispatched clear of the announced form, and finalization
    /// emits a duplicate clear once the alias relinks. Both alias
    /// directions run through the full sequence.
    #[tokio::test]
    async fn agent_retired_alias_stays_retired_through_later_alias_clear() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        for (kept, stored) in [(pn, lid), (lid, pn)] {
            let client = crate::test_utils::create_test_client().await;
            let api = client.chat_assignments();
            sync(
                &client,
                vec![
                    agent("a", None, false),
                    chat(kept, Some("a")),
                    chat(stored, Some("c")),
                ],
                true,
            )
            .await;
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            client
                .lid_pn_cache
                .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
                .await;
            sync(&client, vec![agent("c", None, false)], false).await;
            assert!(
                recorded_events(&recorder)
                    .iter()
                    .any(|event| event == &format!("chat:{stored}:c")),
                "agent-triggered {stored} assignment announced: {:?}",
                recorded_events(&recorder)
            );
            client.lid_pn_cache.evict_reverse_for_tests("alias").await;
            client.lid_pn_cache.evict_forward_for_tests("peer").await;
            assert!(
                api.assigned_agent(&kept.parse::<Jid>().unwrap())
                    .await
                    .unwrap()
                    .is_none(),
                "retired {kept} owner leaves the live view once the alias expires"
            );
            assert_eq!(
                api.assigned_agent(&stored.parse::<Jid>().unwrap())
                    .await
                    .unwrap()
                    .unwrap()
                    .id,
                "c"
            );
            sync(&client, vec![chat(stored, None)], false).await;
            assert!(
                recorded_events(&recorder)
                    .iter()
                    .any(|event| event == &format!("chat:{stored}:none")),
                "dispatched {stored} clear announced: {:?}",
                recorded_events(&recorder)
            );
            sync(
                &client,
                vec![agent("a", None, false), agent("c", None, false)],
                true,
            )
            .await;
            recorder.0.lock().unwrap().clear();
            client
                .lid_pn_cache
                .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
                .await;
            finish_current(&api).await;
            assert_eq!(
                recorded_events(&recorder),
                Vec::<String>::new(),
                "delivered {stored} clear settles the retired {kept} assignment; no duplicate clear"
            );
        }
    }

    /// Regression (agent-triggered mirror): a chat stored while its
    /// agent is unknown takes its first announcement when the agent
    /// arrives. That release must record the rank in the open
    /// comparison even when neither alias form is present there.
    #[tokio::test]
    async fn first_agent_triggered_announcement_recorded_in_open_comparison() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        sync(&client, vec![agent("a", None, false)], false).await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                chat(pn, Some("c")),
                agent("c", None, false),
                chat(lid, None),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:peer@s.whatsapp.net:c")
                && recorded_events(&recorder)
                    .iter()
                    .any(|event| event == "chat:alias@lid:none"),
            "agent-triggered PN assignment and LID clear both announced: {:?}",
            recorded_events(&recorder)
        );
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![agent("a", None, false)], true).await;
        recorder.0.lock().unwrap().clear();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["agent:c:false"],
            "later LID clear settles the agent-announced PN assignment"
        );
        finish_current(&api).await;
        assert_eq!(recorded_events(&recorder), ["agent:c:false"]);
    }

    /// Regression: a same-owner reannouncement refreshes the
    /// comparison rank in memory only at dispatch. The batch-end
    /// flush must persist that order, or a restart before the next
    /// commit revives the older rank and a later omission skips
    /// the owed PN clear.
    #[tokio::test]
    async fn same_owner_reannouncement_rank_survives_restart() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(pn, Some("a"))],
            false,
        )
        .await;
        let backend2 = backend.clone();
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[
                    agent("a", None, false),
                    chat(lid, None),
                    chat(pn, Some("a")),
                ],
                true,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend2, state, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 3)),
        )
        .await;
        api.dispatch(
            &chat(lid, None),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 3)),
        )
        .await;
        api.flush_pending_prune().await;
        api.dispatch(
            &chat(pn, Some("a")),
            AppStateSyncOrigin::FullSync,
            Some((2, 3, 3)),
        )
        .await;
        api.flush_pending_prune().await;
        api.end_operation().await;
        drop(operation);
        drop(client);
        let client2 = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let recorder2 = Arc::new(Recorder::default());
        client2
            .core
            .event_bus
            .subscribe_handler(recorder2.clone())
            .detach();
        let api2 = client2.chat_assignments();
        sync(&client2, vec![agent("a", None, false)], true).await;
        recorder2.0.lock().unwrap().clear();
        client2
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&api2).await;
        assert_eq!(
            recorded_events(&recorder2),
            ["chat:peer@s.whatsapp.net:none"],
            "re-announced PN assignment removed after restart despite the older LID clear"
        );
        finish_current(&api2).await;
        assert_eq!(
            recorded_events(&recorder2),
            ["chat:peer@s.whatsapp.net:none"],
            "second finish announces nothing more"
        );
    }

    /// Regression (agent-triggered mirror): an announcement released
    /// by a late agent registration refreshes the rank at dispatch.
    /// That order must reach storage at the batch-end flush even
    /// though the owner is unchanged, or a restart loses it.
    #[tokio::test]
    async fn agent_announced_rank_survives_restart() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(&client, vec![chat(pn, Some("c"))], false).await;
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[
                    chat(lid, None),
                    chat(pn, Some("c")),
                    agent("c", None, false),
                ],
                true,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        api.dispatch(
            &chat(lid, None),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 3)),
        )
        .await;
        api.flush_pending_prune().await;
        api.dispatch(
            &chat(pn, Some("c")),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 3)),
        )
        .await;
        api.dispatch(
            &agent("c", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 3, 3)),
        )
        .await;
        api.flush_pending_prune().await;
        api.end_operation().await;
        drop(operation);
        drop(client);
        let client2 = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let recorder2 = Arc::new(Recorder::default());
        client2
            .core
            .event_bus
            .subscribe_handler(recorder2.clone())
            .detach();
        let api2 = client2.chat_assignments();
        sync(&client2, vec![agent("c", None, false)], true).await;
        recorder2.0.lock().unwrap().clear();
        client2
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        finish_current(&api2).await;
        assert_eq!(
            recorded_events(&recorder2),
            ["chat:peer@s.whatsapp.net:none"],
            "agent-announced PN assignment removed after restart despite the older LID clear"
        );
    }

    /// Regression: with only the LID to PN cache direction left, a
    /// stable scan of both comparison entries must still emit one
    /// clear for the pair when storage confirms the alias.
    #[tokio::test]
    async fn single_direction_alias_pair_emits_one_clear() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("b", None, false),
                chat(pn, Some("b")),
                chat(lid, Some("b")),
            ],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        backend
            .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
                lid: "alias".to_owned(),
                phone_number: "peer".to_owned(),
                created_at: 1,
                updated_at: 1,
                learning_source: "test".to_owned(),
            })
            .await
            .unwrap();
        sync(&client, vec![agent("b", None, false)], true).await;
        recorder.0.lock().unwrap().clear();
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:alias@lid:none"],
            "one clear for the pair despite the missing PN to LID direction"
        );
        finish_current(&api).await;
        assert_eq!(
            recorded_events(&recorder),
            ["chat:alias@lid:none"],
            "second finish announces nothing more"
        );
    }

    /// Regression: one surviving alias edge is enough to group the
    /// pair before choosing the newest owner, so a stable scan does
    /// not queue a clear per address form.
    #[tokio::test]
    async fn single_edge_pair_groups_before_choosing_newest() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let previous = Directory {
            agents: Default::default(),
            chats: [
                (
                    pn.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 1,
                    },
                ),
                (
                    lid.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 2,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            sequence: 2,
            pending: None,
            previous: None,
        };
        let live = Directory::default();
        let (clears, removals) = ChatAssignments::collect_finalization_removals(
            &previous,
            &live,
            || 0u64,
            |jid: Jid| {
                let alt = (jid.to_non_ad().to_string() == lid).then(|| pn.to_owned());
                std::future::ready(alt)
            },
            |_, _| std::future::ready(true),
        )
        .await
        .expect("stable single-edge view");
        assert_eq!(
            clears,
            vec![lid.parse::<Jid>().unwrap()],
            "only the newest alias queues a clear"
        );
        assert!(removals.is_empty());
    }

    /// Regression: a single surviving direction without storage
    /// proof must defer without emitting. Grouping on that edge
    /// alone could suppress a clear owed to a different chat.
    #[tokio::test]
    async fn single_edge_pair_without_proof_defers() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let previous = Directory {
            agents: Default::default(),
            chats: [
                (
                    pn.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 1,
                    },
                ),
                (
                    lid.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 2,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            sequence: 2,
            pending: None,
            previous: None,
        };
        let live = Directory::default();
        let result = ChatAssignments::collect_finalization_removals(
            &previous,
            &live,
            || 0u64,
            |jid: Jid| {
                let alt = (jid.to_non_ad().to_string() == lid).then(|| pn.to_owned());
                std::future::ready(alt)
            },
            |_, _| std::future::ready(false),
        )
        .await;
        assert!(
            result.is_none(),
            "unproven single-edge pair is not-ready, not a collection: {result:?}"
        );
    }

    /// Regression: when the remaining direction resolves to a
    /// third form, the surviving edge is stale and must not group
    /// the pair. Both entries stay separate and each queues a clear.
    #[tokio::test]
    async fn conflicting_direction_is_not_reciprocal() {
        use std::cell::Cell;
        use std::rc::Rc;
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let previous = Directory {
            agents: Default::default(),
            chats: [
                (
                    pn.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 1,
                    },
                ),
                (
                    lid.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 2,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            sequence: 2,
            pending: None,
            previous: None,
        };
        let live = Directory::default();
        let confirmations = Rc::new(Cell::new(0usize));
        let counter = confirmations.clone();
        let (clears, removals) = ChatAssignments::collect_finalization_removals(
            &previous,
            &live,
            || 0u64,
            |jid: Jid| {
                let form = jid.to_non_ad().to_string();
                let alt = if form == lid {
                    Some(pn.to_owned())
                } else {
                    Some("other@lid".to_owned())
                };
                std::future::ready(alt)
            },
            move |_, _| {
                counter.set(counter.get() + 1);
                std::future::ready(true)
            },
        )
        .await
        .expect("conflicting directions stay separate");
        assert_eq!(
            clears,
            vec![lid.parse::<Jid>().unwrap(), pn.parse::<Jid>().unwrap(),],
            "stale edge does not suppress either clear"
        );
        assert!(removals.is_empty());
        assert_eq!(
            confirmations.get(),
            0,
            "a conflicting direction needs no storage proof"
        );
    }

    /// Regression: the rejected alias edge above must not suppress
    /// the old LID clear through the live-owner check either. The
    /// live directory retains PN, but PN resolves to a newer LID, so
    /// the pair stays separate and only the old LID queues a clear.
    /// The reciprocal control keeps suppressing through the group.
    #[tokio::test]
    async fn rejected_alias_edge_does_not_suppress_old_lid_clear_when_pn_retained() {
        use std::cell::Cell;
        use std::rc::Rc;
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let previous = Directory {
            agents: Default::default(),
            chats: [
                (
                    pn.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 1,
                    },
                ),
                (
                    lid.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 2,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            sequence: 2,
            pending: None,
            previous: None,
        };
        let live = Directory {
            agents: Default::default(),
            chats: [(
                pn.to_owned(),
                ChatEntry {
                    agent: "b".to_owned(),
                    sequence: 1,
                },
            )]
            .into_iter()
            .collect(),
            sequence: 1,
            pending: None,
            previous: None,
        };
        let confirmations = Rc::new(Cell::new(0usize));
        let counter = confirmations.clone();
        let (clears, removals) = ChatAssignments::collect_finalization_removals(
            &previous,
            &live,
            || 0u64,
            |jid: Jid| {
                let form = jid.to_non_ad().to_string();
                let alt = if form == lid {
                    Some(pn.to_owned())
                } else {
                    Some("other@lid".to_owned())
                };
                std::future::ready(alt)
            },
            move |_, _| {
                counter.set(counter.get() + 1);
                std::future::ready(true)
            },
        )
        .await
        .expect("conflicting directions collect with a retained PN");
        assert_eq!(
            clears,
            vec![lid.parse::<Jid>().unwrap()],
            "retained PN survives and only the old LID queues a clear"
        );
        assert!(removals.is_empty());
        assert_eq!(
            confirmations.get(),
            0,
            "a conflicting direction needs no storage proof"
        );
        let (clears, removals) = ChatAssignments::collect_finalization_removals(
            &previous,
            &live,
            || 0u64,
            |jid: Jid| {
                let form = jid.to_non_ad().to_string();
                let alt = if form == lid {
                    Some(pn.to_owned())
                } else {
                    Some(lid.to_owned())
                };
                std::future::ready(alt)
            },
            |_, _| std::future::ready(false),
        )
        .await
        .expect("reciprocal directions collect");
        assert!(
            clears.is_empty(),
            "verified reciprocal pair retained under PN emits no clear: {clears:?}"
        );
        assert!(removals.is_empty());
    }

    /// Regression: dispatch must apply the alias resolution that
    /// preparation committed. When the cache direction expires
    /// between the two phases, the alternate owner still leaves
    /// the live directory.
    #[tokio::test]
    async fn dispatch_uses_committed_alias_when_cache_expires() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(pn, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("b", None, false), chat(lid, Some("b"))],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        api.dispatch(
            &agent("b", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 2)),
        )
        .await;
        api.dispatch(
            &chat(lid, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 2)),
        )
        .await;
        api.end_operation().await;
        drop(operation);
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:alias@lid:b"),
            "LID assignment announced at dispatch: {:?}",
            recorded_events(&recorder)
        );
        assert!(
            api.assigned_agent(&pn.parse().unwrap())
                .await
                .unwrap()
                .is_none(),
            "PN owner removed by the committed resolution"
        );
        assert_eq!(
            api.assigned_agent(&lid.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b"
        );
    }

    /// Regression (clear mirror): a dispatched LID clear whose
    /// preparation resolved the PN alias removes the PN owner from
    /// the live directory even when the cache expires before
    /// dispatch.
    #[tokio::test]
    async fn dispatch_clear_uses_committed_alias_when_cache_expires() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(pn, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[agent("a", None, false), chat(lid, None)], false, &state)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 2)),
        )
        .await;
        api.dispatch(
            &chat(lid, None),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 2)),
        )
        .await;
        api.end_operation().await;
        drop(operation);
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:alias@lid:none"),
            "LID clear announced at dispatch: {:?}",
            recorded_events(&recorder)
        );
        assert!(
            api.assigned_agent(&pn.parse().unwrap())
                .await
                .unwrap()
                .is_none(),
            "PN owner removed by the committed clear resolution"
        );
    }

    /// Regression: a mixed Regular batch whose tail is not an
    /// assignment must still release the committed alias
    /// resolutions. Positions 3 and 4 never reach assignment
    /// dispatch, so a stash freed only by a dispatch at the last
    /// position would outlive the batch.
    #[tokio::test]
    async fn committed_alternates_released_when_batch_tail_is_not_assignment() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(pn, Some("a"))],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let unrelated = || Mutation {
            index: vec!["somethingElse".into()],
            operation: SyncdOperation::Set,
            action_value: Some(Default::default()),
        };
        let prepared = api
            .prepare(
                &[
                    agent("b", None, false),
                    chat(lid, Some("b")),
                    unrelated(),
                    unrelated(),
                ],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        api.dispatch(
            &agent("b", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 4)),
        )
        .await;
        api.dispatch(
            &chat(lid, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 4)),
        )
        .await;
        // Positions 3 and 4 are foreign mutations. Production
        // routing never calls assignment dispatch for them.
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.committed_alternates.is_none(),
                "committed resolutions released despite the foreign tail"
            );
        }
        assert!(
            api.assigned_agent(&pn.parse().unwrap())
                .await
                .unwrap()
                .is_none(),
            "PN owner removed by the committed resolution"
        );
        assert_eq!(
            api.assigned_agent(&lid.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b"
        );
        api.end_operation().await;
        drop(operation);
    }

    /// Regression: an invalid assignment in the tail reaches
    /// dispatch and stops there. It must not keep the committed
    /// resolutions of the valid chat before it alive.
    #[tokio::test]
    async fn committed_alternates_released_when_batch_tail_is_invalid() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(pn, Some("a"))],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let mut malformed = chat(lid, None);
        malformed.action_value = Some(Default::default());
        let prepared = api
            .prepare(&[chat(lid, Some("b")), malformed.clone()], false, &state)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        api.dispatch(
            &chat(lid, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 2)),
        )
        .await;
        let outcome = api
            .dispatch(&malformed, AppStateSyncOrigin::FullSync, Some((2, 2, 2)))
            .await;
        assert_eq!(
            outcome,
            AppStateDispatchOutcome::Malformed("business assignment")
        );
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.committed_alternates.is_none(),
                "committed resolutions released despite the invalid tail"
            );
            assert!(
                live.directory.entry(pn).is_none(),
                "PN owner removed by the committed resolution"
            );
        }
        api.end_operation().await;
        drop(operation);
    }

    /// Regression: a resolution that came back empty at
    /// preparation time is committed evidence. It stays in the
    /// stash as a present key holding `None`, so dispatch uses
    /// it instead of resolving a link learned after preparation.
    /// A dispatch with no preparation for its batch resolves
    /// live, as before.
    #[tokio::test]
    async fn committed_empty_resolution_wins_over_late_link() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(pn, Some("a"))],
            false,
        )
        .await;
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("b", None, false), chat(lid, Some("b"))],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            let stash = live
                .committed_alternates
                .as_ref()
                .expect("chat position committed a resolution");
            assert_eq!(
                stash.alternates.len(),
                1,
                "only the chat position holds an entry, not the agent position"
            );
            assert_eq!(
                stash.alternates.get(&2),
                Some(&CommittedAlternate {
                    alternate: None,
                    verified: None,
                }),
                "the empty resolution is present, not absent"
            );
        }
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        api.dispatch(
            &agent("b", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 2)),
        )
        .await;
        api.dispatch(
            &chat(lid, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 2)),
        )
        .await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert_eq!(
                live.directory.entry(pn).map(|entry| entry.agent.as_str()),
                Some("a"),
                "committed empty resolution kept the PN owner"
            );
            assert_eq!(
                live.directory.entry(lid).map(|entry| entry.agent.as_str()),
                Some("b")
            );
            assert!(live.committed_alternates.is_none());
        }
        // No preparation covered version 3. Dispatch resolves
        // the live cache, which now links the pair.
        api.dispatch(
            &chat(lid, Some("a")),
            AppStateSyncOrigin::FullSync,
            Some((3, 1, 1)),
        )
        .await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.directory.entry(pn).is_none(),
                "unprepared dispatch resolved the live link and dropped the PN owner"
            );
        }
        api.end_operation().await;
        drop(operation);
    }

    /// Regression: a batch-end prune flush in the middle of a
    /// batch must not release the stash. Dispatch still owes
    /// the later positions their committed resolutions, even
    /// if the first dispatch already ran and the cache moved.
    #[tokio::test]
    async fn prune_flush_mid_batch_preserves_committed_alternates() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let pn2 = "peer2@s.whatsapp.net";
        let lid2 = "alias2@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(pn, Some("a")),
                chat(pn2, Some("a")),
            ],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias2", "peer2", LearningSource::Other))
            .await;
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[chat(lid, Some("b")), chat(lid2, Some("b"))],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        client.lid_pn_cache.evict_reverse_for_tests("alias2").await;
        client.lid_pn_cache.evict_forward_for_tests("peer2").await;
        api.dispatch(
            &chat(lid, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 2)),
        )
        .await;
        api.flush_pending_prune().await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            let stash = live
                .committed_alternates
                .as_ref()
                .expect("flush left the second position committed");
            assert!(
                stash.alternates.contains_key(&2),
                "second position resolution survived the flush"
            );
        }
        api.dispatch(
            &chat(lid2, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 2)),
        )
        .await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(live.committed_alternates.is_none());
            assert!(live.directory.entry(pn).is_none());
            assert!(live.directory.entry(pn2).is_none());
            assert_eq!(
                live.directory.entry(lid2).map(|entry| entry.agent.as_str()),
                Some("b")
            );
        }
        api.end_operation().await;
        drop(operation);
    }

    /// Regression: finishing one page must not release the next
    /// page stash. A stale dispatch leaves its entry in place,
    /// the guarded batch-end clear for page one releases only
    /// that page, and page two keeps its committed resolution
    /// through a clear named for page one and a prune flush.
    #[tokio::test]
    async fn old_page_finish_preserves_next_page_committed_alternates() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let pn2 = "peer2@s.whatsapp.net";
        let lid2 = "alias2@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(pn, Some("a")),
                chat(pn2, Some("a")),
            ],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias2", "peer2", LearningSource::Other))
            .await;
        let unrelated = || Mutation {
            index: vec!["somethingElse".into()],
            operation: SyncdOperation::Set,
            action_value: Some(Default::default()),
        };
        // Page one.
        let operation = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[chat(lid, Some("b")), chat(lid2, Some("b")), unrelated()],
                false,
                &state2,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state2, prepared).await.unwrap();
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        client.lid_pn_cache.evict_reverse_for_tests("alias2").await;
        client.lid_pn_cache.evict_forward_for_tests("peer2").await;
        api.dispatch(
            &chat(lid, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 3)),
        )
        .await;
        let stale = api
            .dispatch(
                &chat(lid2, Some("b")),
                AppStateSyncOrigin::FullSync,
                Some((1, 2, 3)),
            )
            .await;
        assert_eq!(
            stale,
            AppStateDispatchOutcome::Skipped("stale assignment dispatch")
        );
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.committed_alternates
                    .as_ref()
                    .is_some_and(|stash| stash.alternates.contains_key(&2)),
                "stale dispatch left its entry for the batch end"
            );
        }
        api.clear_committed_alternates(2, 3).await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(live.committed_alternates.is_none());
            assert_eq!(
                live.directory.entry(pn2).map(|entry| entry.agent.as_str()),
                Some("a"),
                "batch-end clear released the stash without applying the skipped chat"
            );
        }
        api.end_operation().await;
        drop(operation);
        // Page two. The second pair links again before preparation.
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias2", "peer2", LearningSource::Other))
            .await;
        let operation = api.begin_operation().await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[chat(lid2, Some("b")), unrelated()], false, &state3)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state3, prepared).await.unwrap();
        api.clear_committed_alternates(2, 3).await;
        api.flush_pending_prune().await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.committed_alternates
                    .as_ref()
                    .is_some_and(|stash| stash.version == 3 && stash.total == 2),
                "old page finish left the new page stash alone"
            );
            assert_eq!(
                live.directory.entry(pn2).map(|entry| entry.agent.as_str()),
                Some("a")
            );
        }
        client.lid_pn_cache.evict_reverse_for_tests("alias2").await;
        client.lid_pn_cache.evict_forward_for_tests("peer2").await;
        api.dispatch(
            &chat(lid2, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((3, 1, 2)),
        )
        .await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(live.committed_alternates.is_none());
            assert!(
                live.directory.entry(pn2).is_none(),
                "new page dispatch used its committed resolution"
            );
            assert_eq!(
                live.directory.entry(lid2).map(|entry| entry.agent.as_str()),
                Some("b")
            );
        }
        api.end_operation().await;
        drop(operation);
    }

    /// Regression: an operation that ends after a partial
    /// dispatch releases the entries dispatch never reached.
    #[tokio::test]
    async fn end_operation_releases_unreached_committed_alternates() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(pn, Some("a"))],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[chat(lid, Some("a")), chat(lid, Some("a"))], false, &state)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.dispatch(
            &chat(lid, Some("a")),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 2)),
        )
        .await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.committed_alternates
                    .as_ref()
                    .is_some_and(|stash| stash.alternates.contains_key(&2)),
                "unreached position still held before operation end"
            );
        }
        api.end_operation().await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.committed_alternates.is_none(),
                "operation end released the unreached entry"
            );
        }
        drop(operation);
    }

    /// Regression: a snapshot followed by patches dispatches as one
    /// combined batch. Each segment's committed resolution must answer
    /// at its combined position under the final version and total, so
    /// an expiry between commit and dispatch cannot resurrect the PN
    /// owner a segment removed from storage.
    #[tokio::test]
    async fn snapshot_and_patches_dispatch_use_each_segments_committed_alias() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let pn2 = "peer2@s.whatsapp.net";
        let lid2 = "alias2@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(pn, Some("a")),
                chat(pn2, Some("a")),
            ],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias2", "peer2", LearningSource::Other))
            .await;
        let operation = api.begin_operation().await;
        let snapshot = vec![
            agent("a", None, false),
            agent("b", None, false),
            chat(pn, Some("a")),
            chat(pn2, Some("a")),
        ];
        let patch_reassign = vec![chat(lid, Some("b"))];
        let patch_clear = vec![chat(lid2, None)];
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&snapshot, true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        api.confirm_business_commit(2, 4).await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare_at(&patch_reassign, false, &state3, 4)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state3, prepared).await.unwrap();
        api.confirm_business_commit(3, 5).await;
        let state4 = wacore::appstate::hash::HashState {
            version: 4,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare_at(&patch_clear, false, &state4, 5)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state4, prepared).await.unwrap();
        api.confirm_business_commit(4, 6).await;
        // Storage already dropped both PN owners.
        let stored = api.load().await.unwrap();
        assert!(stored.entry(pn).is_none(), "stored reassignment dropped PN");
        assert!(stored.entry(pn2).is_none(), "stored clear dropped PN2");
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        client.lid_pn_cache.evict_reverse_for_tests("alias2").await;
        client.lid_pn_cache.evict_forward_for_tests("peer2").await;
        let combined: Vec<Mutation> = snapshot
            .into_iter()
            .chain(patch_reassign.into_iter().chain(patch_clear.into_iter()))
            .collect();
        let total = u32::try_from(combined.len()).unwrap();
        for (index, mutation) in combined.iter().enumerate() {
            api.dispatch(
                mutation,
                AppStateSyncOrigin::FullSync,
                Some((4, u32::try_from(index + 1).unwrap(), total)),
            )
            .await;
        }
        api.clear_committed_alternates(4, total).await;
        assert!(
            api.assigned_agent(&pn.parse().unwrap())
                .await
                .unwrap()
                .is_none(),
            "PN owner removed by the first patch committed resolution"
        );
        assert_eq!(
            api.assigned_agent(&lid.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b"
        );
        assert!(
            api.assigned_agent(&pn2.parse().unwrap())
                .await
                .unwrap()
                .is_none(),
            "PN2 owner removed by the clear patch committed resolution"
        );
        api.end_operation().await;
        drop(operation);
    }

    /// Regression: when a later patch fails to commit, dispatch owes
    /// only the committed prefix. The failed segment's preparation
    /// must neither replace the prefix resolutions nor answer at
    /// prefix positions.
    #[tokio::test]
    async fn failed_later_commit_keeps_prefix_committed_alias() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let pn2 = "peer2@s.whatsapp.net";
        let lid2 = "alias2@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(pn, Some("a")),
                chat(pn2, Some("a")),
            ],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias2", "peer2", LearningSource::Other))
            .await;
        let operation = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[chat(lid, Some("b"))], false, &state2)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.confirm_business_commit(2, 1).await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let failed = api
            .prepare_at(&[chat(lid2, Some("b"))], false, &state3, 1)
            .await
            .unwrap()
            .unwrap();
        // The processor commit for this segment fails here. Its
        // mutations never join the committed prefix.
        drop(failed);
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        client.lid_pn_cache.evict_reverse_for_tests("alias2").await;
        client.lid_pn_cache.evict_forward_for_tests("peer2").await;
        api.dispatch(
            &chat(lid, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 1)),
        )
        .await;
        api.clear_committed_alternates(2, 1).await;
        assert!(
            api.assigned_agent(&pn.parse().unwrap())
                .await
                .unwrap()
                .is_none(),
            "prefix dispatch used the committed prefix resolution"
        );
        assert_eq!(
            api.assigned_agent(&pn2.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a",
            "failed segment resolution leaked into the prefix dispatch"
        );
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.committed_alternates.is_none(),
                "batch-end clear released the prefix stash"
            );
        }
        api.end_operation().await;
        drop(operation);
    }

    /// Regression: a patch with no assignments never prepares a
    /// directory, but its mutations still occupy combined dispatch
    /// positions. The assignment patch behind it resolves at its
    /// displaced combined position, not at its patch-local one.
    #[tokio::test]
    async fn foreign_patch_before_assignment_displaces_combined_position() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(pn, Some("a")),
            ],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let unrelated = || Mutation {
            index: vec!["somethingElse".into()],
            operation: SyncdOperation::Set,
            action_value: Some(Default::default()),
        };
        let operation = api.begin_operation().await;
        // The foreign patch commits without a directory preparation.
        // It contributes positions 1 and 2 of the combined batch.
        let _ = (unrelated(), unrelated());
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare_at(&[chat(lid, Some("b"))], false, &state3, 2)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state3, prepared).await.unwrap();
        api.confirm_business_commit(3, 3).await;
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        api.dispatch(
            &chat(lid, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((3, 3, 3)),
        )
        .await;
        api.clear_committed_alternates(3, 3).await;
        assert!(
            api.assigned_agent(&pn.parse().unwrap())
                .await
                .unwrap()
                .is_none(),
            "displaced assignment used its committed resolution"
        );
        assert_eq!(
            api.assigned_agent(&lid.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b"
        );
        api.end_operation().await;
        drop(operation);
    }

    /// Regression: a later preparation that fails must leave the
    /// committed prefix resolutions in place for the prefix dispatch
    /// the processor error still owes.
    #[tokio::test]
    async fn failed_later_prepare_keeps_prefix_committed_alias() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let pn2 = "peer2@s.whatsapp.net";
        let lid2 = "alias2@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(pn, Some("a")),
                chat(pn2, Some("a")),
            ],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias2", "peer2", LearningSource::Other))
            .await;
        let operation = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[chat(lid, Some("b"))], false, &state2)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state2.clone(), prepared)
            .await
            .unwrap();
        api.confirm_business_commit(2, 1).await;
        // An unreadable durable row fails the next incremental
        // preparation before it can install anything.
        backend
            .commit_app_state_with_directory(
                "regular",
                state2,
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(vec![255u8; 3]),
            )
            .await
            .unwrap();
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        assert!(
            api.prepare_at(&[chat(lid2, Some("b"))], false, &state3, 1)
                .await
                .is_err(),
            "later preparation failed"
        );
        client.lid_pn_cache.evict_reverse_for_tests("alias").await;
        client.lid_pn_cache.evict_forward_for_tests("peer").await;
        client.lid_pn_cache.evict_reverse_for_tests("alias2").await;
        client.lid_pn_cache.evict_forward_for_tests("peer2").await;
        api.dispatch(
            &chat(lid, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 1)),
        )
        .await;
        api.clear_committed_alternates(2, 1).await;
        assert!(
            api.assigned_agent(&pn.parse().unwrap())
                .await
                .unwrap()
                .is_none(),
            "prefix dispatch kept its committed resolution"
        );
        assert_eq!(
            api.assigned_agent(&pn2.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
        api.end_operation().await;
        drop(operation);
    }

    /// Regression: clear provenance is retained only while its live
    /// tombstone exists. Clearing many mapped chats (known PN/LID
    /// mapping, so apply leaves no live tombstone) must not grow
    /// the dispatched_clears set on a client that never reloads.
    #[tokio::test]
    async fn dispatched_clear_provenance_retained_only_with_live_tombstone() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        sync(&client, vec![agent("a", None, false)], false).await;
        let mut clears = Vec::new();
        for i in 0..24 {
            let pn = format!("peer{i}@s.whatsapp.net");
            client
                .lid_pn_cache
                .add(&LidPnEntry::new(
                    format!("alias{i}"),
                    format!("peer{i}"),
                    LearningSource::Other,
                ))
                .await;
            clears.push(chat(&pn, None));
        }
        sync(&client, clears, false).await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.dispatched_clears.is_empty(),
                "mapped clears leave no live tombstone and no provenance: {:?}",
                live.dispatched_clears
            );
        }
        // Positive control: an unlinked clear leaves a live
        // tombstone and its provenance; re-assigning replaces the
        // tombstone and drops the provenance again.
        let solo = "solo@s.whatsapp.net";
        sync(&client, vec![chat(solo, None)], false).await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.dispatched_clears.contains(solo),
                "unlinked dispatched clear retained with its tombstone"
            );
        }
        sync(&client, vec![chat(solo, Some("a"))], false).await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                !live.dispatched_clears.contains(solo),
                "provenance dropped once the tombstone is replaced"
            );
        }
    }

    /// Regression: a clear loaded from storage is not delivery
    /// evidence. Replacement A saves a PN clear and stops before
    /// dispatch; after a restart replacement B omits the chat and
    /// its preparation loads A's undispatched clear. The clear must
    /// stay untagged, so finishing B after another restart still
    /// announces the owed LID removal exactly once.
    #[tokio::test]
    async fn loaded_undispatched_clear_does_not_settle_lid_owner_after_restarts() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        sync(
            &client,
            vec![agent("b", None, false), chat(lid, Some("b"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        // Replacement A saves the PN clear and stops before dispatch.
        let api = client.chat_assignments();
        let op = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[chat(pn, None)], true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        assert!(
            recorded_events(&recorder).is_empty(),
            "A stopped before dispatch: {:?}",
            recorded_events(&recorder)
        );
        drop(op);
        drop(client);
        // Restart: replacement B omits the chat; its preparation
        // loads A's undispatched clear into the live view.
        let client2 = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api2 = client2.chat_assignments();
        let op2 = api2.begin_operation().await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared2 = api2
            .prepare(&[agent("b", None, false)], true, &state3)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state3, prepared2).await.unwrap();
        let row = api2.load().await.unwrap();
        if let Some(pending) = row.pending.as_deref()
            && let Some(entry) = pending.entry(pn)
        {
            assert_eq!(
                entry.sequence & LIVE_ORDER_TAG,
                0,
                "loaded undispatched clear must not be tagged as delivered"
            );
        }
        drop(op2);
        drop(client2);
        // Restart before B publication: link the addresses and
        // finish the snapshot from the durable pending comparison.
        let client3 = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let recorder3 = Arc::new(Recorder::default());
        client3
            .core
            .event_bus
            .subscribe_handler(recorder3.clone())
            .detach();
        client3
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let api3 = client3.chat_assignments();
        assert!(api3.finish_snapshot(None).await);
        assert_eq!(
            recorded_events(&recorder3),
            ["chat:alias@lid:none"],
            "owed LID removal emitted once despite the loaded undispatched PN clear"
        );
        assert!(api3.finish_snapshot(None).await);
        assert_eq!(
            recorded_events(&recorder3),
            ["chat:alias@lid:none"],
            "second finish announces nothing more"
        );
    }

    /// Regression: clear-delivery evidence must survive a restart
    /// plus another replacement. A dispatches an unlinked LID
    /// clear for a chat whose PN owner sits in the comparison; B
    /// omits both forms. After a restart, replacement C runs before
    /// the addresses link: survivor renumbering must not strip the
    /// delivered-clear evidence, or finalization duplicates the
    /// clear under the PN form.
    #[tokio::test]
    async fn delivered_clear_evidence_survives_restart_and_replacement() {
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(pn, Some("a")),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        // A dispatches the unlinked LID clear; B omits both forms.
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(lid, None),
            ],
            true,
        )
        .await;
        assert!(
            recorded_events(&recorder)
                .iter()
                .any(|event| event == "chat:alias@lid:none"),
            "LID clear announced at dispatch: {:?}",
            recorded_events(&recorder)
        );
        sync(
            &client,
            vec![agent("a", None, false), agent("b", None, false)],
            true,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        drop(client);
        // Restart, then replacement C omits both forms again before
        // the addresses link.
        let client2 = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let recorder2 = Arc::new(Recorder::default());
        client2
            .core
            .event_bus
            .subscribe_handler(recorder2.clone())
            .detach();
        sync(
            &client2,
            vec![agent("a", None, false), agent("b", None, false)],
            true,
        )
        .await;
        recorder2.0.lock().unwrap().clear();
        client2
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let api2 = client2.chat_assignments();
        finish_current(&api2).await;
        assert!(
            recorded_events(&recorder2).is_empty(),
            "delivered LID clear not duplicated under the PN form: {:?}",
            recorded_events(&recorder2)
        );
        finish_current(&api2).await;
        assert!(recorded_events(&recorder2).is_empty());
    }

    /// Regression: the finalization scan must observe one mapping
    /// view. When the mapping lands between the LID and PN lookups
    /// of one pass, the collection repeats and the
    /// higher-sequence alias alone queues the clear.
    #[tokio::test]
    async fn finalization_scan_repeats_when_mapping_lands_mid_scan() {
        use std::cell::Cell;
        use std::rc::Rc;
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let previous = Directory {
            agents: Default::default(),
            chats: [
                (
                    lid.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 1,
                    },
                ),
                (
                    pn.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 2,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            sequence: 2,
            pending: None,
            previous: None,
        };
        let live = Directory::default();
        let generation = Rc::new(Cell::new(0u64));
        let linked = Rc::new(Cell::new(false));
        let lid_lookups = Rc::new(Cell::new(0usize));
        let gen_at = generation.clone();
        let (clears, removals) = ChatAssignments::collect_finalization_removals(
            &previous,
            &live,
            move || gen_at.get(),
            |jid: Jid| {
                let generation = generation.clone();
                let linked = linked.clone();
                let lid_lookups = lid_lookups.clone();
                let alt = if jid.to_non_ad().to_string() == lid {
                    lid_lookups.set(lid_lookups.get() + 1);
                    if linked.get() {
                        Some(pn.to_owned())
                    } else {
                        linked.set(true);
                        generation.set(1);
                        None
                    }
                } else if linked.get() {
                    Some(lid.to_owned())
                } else {
                    None
                };
                std::future::ready(alt)
            },
            |_, _| std::future::ready(true),
        )
        .await
        .expect("scan stabilizes within the bound");
        assert_eq!(
            clears,
            vec![pn.parse::<Jid>().unwrap()],
            "only the higher-sequence alias queues a clear on the consistent view"
        );
        assert!(removals.is_empty());
        assert_eq!(
            lid_lookups.get(),
            3,
            "collection repeated after the flip, then rechecked"
        );
    }

    /// Regression: mapping expiry does not bump the write
    /// generation, so generation equality alone cannot validate a
    /// scan. When the PN direction expires after its first
    /// resolution, the recheck observes the change and the
    /// collection repeats against the expired view, still queuing
    /// exactly one clear.
    #[tokio::test]
    async fn finalization_scan_repeats_when_mapping_expires_mid_scan() {
        use std::cell::Cell;
        use std::rc::Rc;
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let previous = Directory {
            agents: Default::default(),
            chats: [
                (
                    lid.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 1,
                    },
                ),
                (
                    pn.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 2,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            sequence: 2,
            pending: None,
            previous: None,
        };
        let live = Directory::default();
        let lid_calls = Rc::new(Cell::new(0usize));
        let pn_calls = Rc::new(Cell::new(0usize));
        let lid_for_resolve = lid_calls.clone();
        let pn_for_resolve = pn_calls.clone();
        let (clears, removals) = ChatAssignments::collect_finalization_removals(
            &previous,
            &live,
            || 0u64,
            move |jid: Jid| {
                let alt = if jid.to_non_ad().to_string() == lid {
                    lid_for_resolve.set(lid_for_resolve.get() + 1);
                    Some(pn.to_owned())
                } else {
                    pn_for_resolve.set(pn_for_resolve.get() + 1);
                    if pn_for_resolve.get() == 1 {
                        Some(lid.to_owned())
                    } else {
                        None
                    }
                };
                std::future::ready(alt)
            },
            |_, _| std::future::ready(true),
        )
        .await
        .expect("scan stabilizes within the bound");
        assert_eq!(
            clears,
            vec![pn.parse::<Jid>().unwrap()],
            "one clear total despite the mid-scan expiry"
        );
        assert!(removals.is_empty());
        assert_eq!(
            lid_calls.get(),
            5,
            "scan plus recheck, repeated once, plus post-confirmation revalidation"
        );
        assert_eq!(
            pn_calls.get(),
            5,
            "scan plus recheck, repeated once, plus post-confirmation revalidation"
        );
    }

    /// Regression: a store that answers every resolution
    /// differently (intermittent failures read as misses, constant
    /// generation) must not spin the scan forever while holding the
    /// directory slot. The collection gives up at the attempt bound
    /// as not-ready, so finalization emits nothing and retries on
    /// the next sync with the comparison intact.
    #[tokio::test]
    async fn finalization_scan_gives_up_when_mapping_never_stabilizes() {
        use std::cell::Cell;
        use std::rc::Rc;
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let previous = Directory {
            agents: Default::default(),
            chats: [
                (
                    lid.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 1,
                    },
                ),
                (
                    pn.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 2,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            sequence: 2,
            pending: None,
            previous: None,
        };
        let live = Directory::default();
        let lid_calls = Rc::new(Cell::new(0usize));
        let pn_calls = Rc::new(Cell::new(0usize));
        let lid_for_resolve = lid_calls.clone();
        let pn_for_resolve = pn_calls.clone();
        // Each form alternates its own answer on every call, so no
        // scan and its recheck ever agree. The generation never
        // moves, as with a custom store without change tracking.
        let result = ChatAssignments::collect_finalization_removals(
            &previous,
            &live,
            || 0u64,
            move |jid: Jid| {
                let alt = if jid.to_non_ad().to_string() == lid {
                    lid_for_resolve.set(lid_for_resolve.get() + 1);
                    lid_for_resolve
                        .get()
                        .is_multiple_of(2)
                        .then(|| pn.to_owned())
                } else {
                    pn_for_resolve.set(pn_for_resolve.get() + 1);
                    pn_for_resolve
                        .get()
                        .is_multiple_of(2)
                        .then(|| lid.to_owned())
                };
                std::future::ready(alt)
            },
            |_, _| std::future::ready(true),
        )
        .await;
        assert!(
            result.is_none(),
            "unstable mapping view is not-ready, not a collection: {result:?}"
        );
        // Per attempt the scan resolves both forms and the recheck
        // breaks on the first form, so the LID form is asked twice
        // per attempt and the PN form once, exactly bound times.
        assert_eq!(
            lid_calls.get(),
            2 * MAX_FINALIZATION_SCAN_ATTEMPTS,
            "scan plus failed recheck, bounded"
        );
        assert_eq!(
            pn_calls.get(),
            MAX_FINALIZATION_SCAN_ATTEMPTS,
            "scan only, bounded"
        );
    }

    /// Regression: the alias recheck runs before the storage
    /// confirmations, so a mapping change during a confirm await is
    /// invisible when the generation stays constant, as it does for
    /// TTL expiry in a custom cache. Pair P needs a confirmation;
    /// pair Q is reciprocal at scan time and expires during that
    /// wait. Emitting on the stale scan would group Q and queue one
    /// clear, where the expired view owes one per form. The
    /// collection must revalidate after the last confirmation and
    /// repeat against the expired view within the attempt bound.
    #[tokio::test]
    async fn alias_change_during_confirm_revalidates_before_emitting() {
        use std::cell::Cell;
        use std::rc::Rc;
        let pn_p = "peerp@s.whatsapp.net";
        let lid_p = "aliasp@lid";
        let pn_q = "peerq@s.whatsapp.net";
        let lid_q = "aliasq@lid";
        let previous = Directory {
            agents: Default::default(),
            chats: [
                (
                    pn_p.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 1,
                    },
                ),
                (
                    lid_p.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 2,
                    },
                ),
                (
                    pn_q.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 3,
                    },
                ),
                (
                    lid_q.to_owned(),
                    ChatEntry {
                        agent: "b".to_owned(),
                        sequence: 4,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            sequence: 4,
            pending: None,
            previous: None,
        };
        let live = Directory::default();
        let expired = Rc::new(Cell::new(false));
        let expired_for_resolve = expired.clone();
        let expired_for_confirm = expired.clone();
        let confirms = Rc::new(Cell::new(0usize));
        let confirms_for_closure = confirms.clone();
        let (clears, removals) = ChatAssignments::collect_finalization_removals(
            &previous,
            &live,
            || 0u64,
            move |jid: Jid| {
                let form = jid.to_non_ad().to_string();
                let alt = match form.as_str() {
                    // Pair P keeps its single surviving direction.
                    x if x == lid_p => Some(pn_p.to_owned()),
                    x if x == pn_p => None,
                    // Pair Q starts reciprocal and expires during
                    // pair P confirmation, with no generation bump.
                    x if x == lid_q => (!expired_for_resolve.get()).then(|| pn_q.to_owned()),
                    x if x == pn_q => (!expired_for_resolve.get()).then(|| lid_q.to_owned()),
                    _ => None,
                };
                std::future::ready(alt)
            },
            move |_, _| {
                confirms_for_closure.set(confirms_for_closure.get() + 1);
                expired_for_confirm.set(true);
                std::future::ready(true)
            },
        )
        .await
        .expect("expired view stabilizes within the bound");
        assert_eq!(
            clears,
            vec![
                lid_p.parse::<Jid>().unwrap(),
                lid_q.parse::<Jid>().unwrap(),
                pn_q.parse::<Jid>().unwrap(),
            ],
            "pair Q emitted against the expired view, not the stale reciprocal scan"
        );
        assert!(removals.is_empty());
        assert_eq!(
            confirms.get(),
            2,
            "pair P confirmed once per attempt; the revalidation repeat reconfirms it"
        );
    }

    #[tokio::test]
    async fn uncommitted_replacement_keeps_the_view() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        // Prepare a replacement directory, then fail the cursor commit that
        // would have carried it: nothing durable was written.
        let _prepared = api
            .prepare(
                &[],
                true,
                &wacore::appstate::hash::HashState {
                    version: 999,
                    hash: wacore::appstate::hash::AppStateLtHash::from_bytes([7u8; 128]),
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(api.load().await.unwrap().agents.len(), 1);
        finish_current(&api).await;
        assert!(recorder.0.lock().unwrap().is_empty());
        assert!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .is_some()
        );
    }

    #[cfg(feature = "sqlite-storage")]
    #[tokio::test]
    async fn failed_cursor_commit_keeps_committed_directory_across_restart() {
        use portable_atomic::AtomicU64;
        use std::sync::atomic::Ordering;
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wa_assignments_restart_{}_{}.db",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_file(&path);
        let url = path.to_string_lossy().into_owned();
        let peer = "peer@s.whatsapp.net";
        {
            let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
            let client = crate::test_utils::create_test_client_with_backend(
                store as Arc<dyn wacore::store::traits::Backend>,
            )
            .await;
            sync(
                &client,
                vec![agent("a", None, false), chat(peer, Some("a"))],
                false,
            )
            .await;
            // The replacement directory is prepared, then the cursor commit
            // fails: no publish, no dispatch, process exits.
            let _prepared = client
                .chat_assignments()
                .prepare(
                    &[],
                    true,
                    &wacore::appstate::hash::HashState {
                        version: 2,
                        hash: wacore::appstate::hash::AppStateLtHash::from_bytes([9u8; 128]),
                        bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
        let client = crate::test_utils::create_test_client_with_backend(
            store as Arc<dyn wacore::store::traits::Backend>,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let api = client.chat_assignments();
        assert_eq!(
            api.agents().await.unwrap().len(),
            1,
            "committed view must survive a failed cursor commit and restart"
        );
        assert!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .is_some()
        );
        // The replayed replacement lands and removes the agent exactly once.
        sync(&client, vec![], true).await;
        finish_current(&api).await;
        finish_current(&api).await;
        let got = recorder.0.lock().unwrap();
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e, Event::ChatAssignmentUpdate(c) if c.agent_id.is_none()))
                .count(),
            1
        );
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                .count(),
            1
        );
        drop(got);
        drop(client);
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(p);
        }
    }

    #[tokio::test]
    async fn delayed_older_dispatch_does_not_overwrite_newer_assignment() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        assert!(
            !api.operation_armed_for_test().await,
            "sync fixture ends its operation like a production sync task"
        );
        // A newer assignment dispatches first (reconnect won the race).
        api.dispatch(
            &chat(peer, Some("b")),
            AppStateSyncOrigin::Incremental,
            Some((2, 1, 1)),
        )
        .await;
        // The delayed older assignment arrives afterwards.
        api.dispatch(
            &chat(peer, Some("a")),
            AppStateSyncOrigin::Incremental,
            Some((1, 1, 1)),
        )
        .await;
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b"
        );
    }

    #[tokio::test]
    async fn same_version_batch_applies_in_order_and_duplicate_skips() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        // Two valid changes in one version apply in position order.
        api.dispatch(
            &chat(peer, Some("b")),
            AppStateSyncOrigin::Incremental,
            Some((5, 1, 2)),
        )
        .await;
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b"
        );
        api.dispatch(
            &chat(peer, Some("a")),
            AppStateSyncOrigin::Incremental,
            Some((5, 2, 2)),
        )
        .await;
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
        // A duplicate replay of the first item does not regress the view.
        api.dispatch(
            &chat(peer, Some("b")),
            AppStateSyncOrigin::Incremental,
            Some((5, 1, 2)),
        )
        .await;
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
    }

    #[tokio::test]
    async fn stale_publish_does_not_wipe_newer_view() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        api.dispatch(
            &chat(peer, Some("b")),
            AppStateSyncOrigin::Incremental,
            Some((2, 1, 1)),
        )
        .await;
        // A delayed snapshot completion publishes without a preceding
        // replacement preparation in this generation.
        api.publish_replacement(999).await;
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b"
        );
    }

    #[tokio::test]
    async fn premature_finish_does_not_announce_unseen_removals() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let backend = client.persistence_manager.backend();
        let version = backend
            .get_version("regular")
            .await
            .unwrap()
            .map_or(1, |s| s.version + 1);
        // First serialized operation: replacement snapshot with only
        // agent a. Its finalization announces only b's removal.
        {
            let _operation = api.begin_operation().await;
            let state = wacore::appstate::hash::HashState {
                version,
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            };
            let prepared = api
                .prepare(
                    &[agent("a", None, false), chat(peer, Some("a"))],
                    true,
                    &state,
                )
                .await
                .unwrap()
                .unwrap();
            let attempt = prepared.attempt;
            commit_prepared(&backend, state, prepared).await.unwrap();
            api.publish_replacement(attempt).await;
            api.dispatch(
                &agent("a", None, false),
                AppStateSyncOrigin::FullSync,
                Some((version, 1, 2)),
            )
            .await;
            api.dispatch(
                &chat(peer, Some("a")),
                AppStateSyncOrigin::FullSync,
                Some((version, 2, 2)),
            )
            .await;
            finish_current(&api).await;
            let got = recorder.0.lock().unwrap();
            assert_eq!(
                got.iter()
                    .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                    .count(),
                1
            );
            assert_eq!(
                got.iter()
                    .filter(
                        |e| matches!(&***e, Event::ChatAssignmentUpdate(c) if c.agent_id.is_none())
                    )
                    .count(),
                0
            );
            drop(got);
            recorder.0.lock().unwrap().clear();
        }
        // Second serialized operation: replacement snapshot with only
        // agent b. Its finalization announces agent a and the chat
        // assignment removals, exactly once.
        {
            let _operation = api.begin_operation().await;
            let state = wacore::appstate::hash::HashState {
                version: version + 1,
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            };
            let prepared = api
                .prepare(&[agent("b", None, false)], true, &state)
                .await
                .unwrap()
                .unwrap();
            let attempt = prepared.attempt;
            commit_prepared(&backend, state, prepared).await.unwrap();
            api.publish_replacement(attempt).await;
            api.dispatch(
                &agent("b", None, false),
                AppStateSyncOrigin::FullSync,
                Some((version + 1, 1, 1)),
            )
            .await;
            finish_current(&api).await;
            let got = recorder.0.lock().unwrap();
            assert_eq!(
                got.iter()
                    .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                    .count(),
                1
            );
            assert_eq!(
                got.iter()
                    .filter(
                        |e| matches!(&***e, Event::ChatAssignmentUpdate(c) if c.agent_id.is_none())
                    )
                    .count(),
                1
            );
        }
    }

    #[tokio::test]
    async fn uncertain_commit_reconciles_live_with_durable_on_next_prepare() {
        use crate::store::release::tests::ProbeBackend;
        let (probe, _dropped) = ProbeBackend::new();
        let mut probe = probe;
        probe.fail_after_method = Some("commit_app_state_with_directory");
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        // Seed durable v1 (agent a) directly; the probe reports the seed
        // commit as failed after it lands, which this test ignores.
        let seed = Directory {
            agents: [(
                "a".to_owned(),
                Agent {
                    name: "a".to_owned(),
                    device_id: None,
                    deleted: false,
                },
            )]
            .into_iter()
            .collect(),
            chats: [(
                "peer@s.whatsapp.net".to_owned(),
                ChatEntry {
                    agent: "a".to_owned(),
                    sequence: 1,
                },
            )]
            .into_iter()
            .collect(),
            sequence: 1,
            pending: None,
            previous: None,
        };
        let _ = backend
            .commit_app_state_with_directory(
                "regular",
                wacore::appstate::hash::HashState {
                    version: 1,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(serde_json::to_vec(&seed).unwrap()),
            )
            .await;
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
        recorder.0.lock().unwrap().clear();
        // Prepare the b assignment and commit through the failing probe:
        // the commit lands durably but reports an error.
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let bytes = api
            .prepare(
                &[agent("b", None, false), chat(peer, Some("b"))],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        let result = commit_prepared(&backend, state, bytes).await;
        assert!(result.is_err());
        assert_eq!(
            api.load()
                .await
                .unwrap()
                .entry(peer)
                .map(|entry| entry.agent.as_str()),
            Some("b")
        );
        // The client layer reconciles through this entry on this error
        // path.
        api.reconcile_business_assignments().await;
        // Preparation and reads after that serve the reconciled view,
        // without inventing a notification.
        let _ = api
            .prepare(
                &[],
                false,
                &wacore::appstate::hash::HashState {
                    version: 3,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(
            recorder.0.lock().unwrap().is_empty(),
            "reconciliation invented a notification"
        );
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b"
        );
        assert_eq!(
            api.assigned_chats("b").await.unwrap(),
            vec![peer.parse::<Jid>().unwrap()]
        );
        // A second uncertain commit lands durably without the processor
        // hook running (direct backend call). The next operation's begin
        // reconciles the live view before anything serves from it.
        let state = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[chat(peer, Some("a"))], false, &state)
            .await
            .unwrap()
            .unwrap();
        // Model the owned in-flight path: the lease stays with this
        // fixture while the direct commit lands, exactly as a detached
        // backend worker would hold it, so reads keep serving the stale
        // view until the lease releases below.
        let wacore::appstate_sync::PreparedBusinessAssignments { bytes, lease, .. } = prepared;
        let result = backend
            .commit_app_state_with_directory(
                "regular",
                state,
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(bytes),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b",
            "live view is stale until the next operation begins"
        );
        // Releasing the fixture-held lease models the completed
        // worker, which releases the witness begin_operation waits on.
        drop(lease);
        let _operation = api.begin_operation().await;
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
        drop(_operation);
        // A reopened manager agrees.
        let reopened = crate::test_utils::create_test_client_with_backend(backend).await;
        assert_eq!(
            reopened
                .chat_assignments()
                .assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
    }

    #[tokio::test]
    async fn definite_rollback_keeps_live_and_durable() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = Arc::new(AtomicBool::new(false));
        let (probe, _dropped) = ProbeBackend::new();
        let mut probe = probe;
        probe.fail_before_method = Some(("commit_app_state_with_directory", flag.clone()));
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        flag.store(true, Ordering::SeqCst);
        let state = wacore::appstate::hash::HashState {
            version: 99,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let bytes = api
            .prepare(
                &[agent("b", None, false), chat(peer, Some("b"))],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        let result = commit_prepared(&backend, state, bytes).await;
        assert!(result.is_err());
        api.reconcile_business_assignments().await;
        assert_eq!(
            api.load()
                .await
                .unwrap()
                .entry(peer)
                .map(|entry| entry.agent.as_str()),
            Some("a")
        );
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
    }

    #[tokio::test]
    async fn finish_after_unrelated_tail_mutations_still_finalizes() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let backend = client.persistence_manager.backend();
        let version = backend
            .get_version("regular")
            .await
            .unwrap()
            .map_or(1, |s| s.version + 1);
        let state = wacore::appstate::hash::HashState {
            version,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("a", None, false), chat(peer, Some("a"))],
                true,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        // Batch positions run over ALL regular mutations: position 3 is an
        // unrelated action dispatched through other handlers.
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((version, 1, 3)),
        )
        .await;
        api.dispatch(
            &chat(peer, Some("a")),
            AppStateSyncOrigin::FullSync,
            Some((version, 2, 3)),
        )
        .await;
        finish_current(&api).await;
        let got = recorder.0.lock().unwrap();
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                .count(),
            1,
            "unrelated tail must not block finalization"
        );
    }

    #[tokio::test]
    async fn zero_assignment_snapshot_still_finalizes() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let backend = client.persistence_manager.backend();
        let version = backend
            .get_version("regular")
            .await
            .unwrap()
            .map_or(1, |s| s.version + 1);
        let unrelated = || Mutation {
            index: vec!["somethingElse".into()],
            operation: SyncdOperation::Set,
            action_value: Some(Default::default()),
        };
        let state = wacore::appstate::hash::HashState {
            version,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[unrelated(), unrelated()], true, &state)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        finish_current(&api).await;
        let got = recorder.0.lock().unwrap();
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e, Event::ChatAssignmentUpdate(c) if c.agent_id.is_none()))
                .count(),
            1
        );
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn absent_durable_directory_is_never_reloaded_as_empty() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        // Live-only assignments, as on a backend without directory support:
        // mutations dispatch into the live view, nothing is durable.
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::Incremental,
            None,
        )
        .await;
        api.dispatch(
            &chat(peer, Some("a")),
            AppStateSyncOrigin::Incremental,
            None,
        )
        .await;
        assert!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .is_some()
        );
        // The cursor advances without any directory landing.
        let backend = client.persistence_manager.backend();
        backend
            .commit_app_state_with_directory(
                "regular",
                wacore::appstate::hash::HashState {
                    version: 5,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                wacore::store::traits::AppStateCommit::Version,
                None,
                None,
            )
            .await
            .unwrap();
        let _ = api
            .prepare(
                &[],
                false,
                &wacore::appstate::hash::HashState {
                    version: 6,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .is_some(),
            "absent durable directory must not clear the live view"
        );
    }

    #[tokio::test]
    async fn delayed_publish_after_newer_prepare_does_not_consume_it() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        let backend = client.persistence_manager.backend();
        let operation = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared_a = api.prepare(&[], true, &state2).await.unwrap().unwrap();
        let attempt_a = prepared_a.attempt;
        commit_prepared(&backend, state2, prepared_a).await.unwrap();
        // A newer snapshot prepares before the delayed A publication lands.
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared_b = api
            .prepare(&[agent("b", None, false)], true, &state3)
            .await
            .unwrap()
            .unwrap();
        let attempt_b = prepared_b.attempt;
        commit_prepared(&backend, state3, prepared_b).await.unwrap();
        // Delayed A publication must not consume B's pending slot.
        api.publish_replacement(attempt_a).await;
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a",
            "delayed publication wiped the live view"
        );
        // B's own publication still lands.
        api.publish_replacement(attempt_b).await;
        assert!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .is_none()
        );
        api.end_operation().await;
        drop(operation);
    }

    #[tokio::test]
    async fn processor_uncertain_commit_reconciles_before_return() {
        use crate::store::release::tests::ProbeBackend;
        use wacore::appstate::patch_decode::{PatchList, WAPatchName};
        let (probe, _dropped) = ProbeBackend::new();
        let mut probe = probe;
        probe.fail_after_method = Some("commit_app_state_with_directory");
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::Incremental,
            None,
        )
        .await;
        api.dispatch(
            &chat(peer, Some("a")),
            AppStateSyncOrigin::Incremental,
            None,
        )
        .await;
        assert!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .is_some()
        );
        // A genesis patch with no mutations replaces the directory with an
        // empty one. Its commit lands durably, then the probe fails it.
        let mut patch = wa::SyncdPatch::default();
        patch.version.get_or_insert_default().version = Some(1);
        let list = PatchList {
            name: WAPatchName::Regular,
            has_more_patches: false,
            patches: vec![patch],
            snapshot: None,
            snapshot_ref: None,
            error: None,
        };
        let processor = client.get_app_state_processor().clone();
        let result = processor
            .process_patch_list(list, wacore::appstate::MacValidation::Disabled)
            .await;
        assert!(result.is_err());
        // No manual reconcile or prepare ran in between.
        assert!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .is_none(),
            "live view must agree with durable storage after uncertain commit"
        );
        assert!(api.agents().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn begin_operation_serializes_even_when_live_init_fails() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        // Corrupt durable bytes: initializing the live view from storage
        // fails typed, on every attempt.
        backend
            .commit_app_state_with_directory(
                "regular",
                wacore::appstate::hash::HashState {
                    version: 1,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(vec![255u8; 3]),
            )
            .await
            .unwrap();
        let api = client.chat_assignments();
        let _operation = api.begin_operation().await;
        let second =
            tokio::time::timeout(std::time::Duration::from_millis(200), api.begin_operation())
                .await;
        assert!(
            second.is_err(),
            "second operation must wait for the first even when live init failed"
        );
        drop(_operation);
        let _second =
            tokio::time::timeout(std::time::Duration::from_millis(200), api.begin_operation())
                .await
                .expect("second operation completes after the first releases");
    }

    #[cfg(feature = "sqlite-storage")]
    #[tokio::test]
    async fn restart_mid_snapshot_still_announces_removals_once() {
        use portable_atomic::AtomicU64;
        use std::sync::atomic::Ordering;
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wa_assignments_mid_snapshot_{}_{}.db",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_file(&path);
        let url = path.to_string_lossy().into_owned();
        let peer = "peer@s.whatsapp.net";
        let second = "second@s.whatsapp.net";
        let state = |version: u64| wacore::appstate::hash::HashState {
            version,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        // Client 1: seed, then page 1 of a replacement snapshot (only
        // agent a remains; peer stays assigned to a; second is explicitly
        // cleared). No finalization runs before the restart.
        {
            let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
            let client = crate::test_utils::create_test_client_with_backend(
                store as Arc<dyn wacore::store::traits::Backend>,
            )
            .await;
            let api = client.chat_assignments();
            sync(
                &client,
                vec![
                    agent("a", None, false),
                    agent("b", None, false),
                    chat(peer, Some("a")),
                    chat(second, Some("a")),
                ],
                false,
            )
            .await;
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            let backend = client.persistence_manager.backend();
            let prepared = api
                .prepare(
                    &[
                        agent("a", None, false),
                        chat(peer, Some("a")),
                        chat(second, None),
                    ],
                    true,
                    &state(2),
                )
                .await
                .unwrap()
                .unwrap();
            let attempt = prepared.attempt;
            commit_prepared(&backend, state(2), prepared).await.unwrap();
            api.publish_replacement(attempt).await;
            api.dispatch(
                &agent("a", None, false),
                AppStateSyncOrigin::FullSync,
                Some((2, 1, 3)),
            )
            .await;
            api.dispatch(
                &chat(peer, Some("a")),
                AppStateSyncOrigin::FullSync,
                Some((2, 2, 3)),
            )
            .await;
            api.dispatch(
                &chat(second, None),
                AppStateSyncOrigin::FullSync,
                Some((2, 3, 3)),
            )
            .await;
            api.flush_pending_prune().await;
            // A prepared replacement that never commits changes nothing.
            let _uncommitted = api
                .prepare(&[agent("b", None, false)], true, &state(3))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                api.load()
                    .await
                    .unwrap()
                    .entry(second)
                    .map(|entry| entry.agent.as_str()),
                Some("")
            );
            let got = recorder.0.lock().unwrap();
            assert_eq!(
                got.iter()
                    .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                    .count(),
                0,
                "premature removal before completion"
            );
            assert_eq!(
                got.iter()
                    .filter(
                        |e| matches!(&***e, Event::ChatAssignmentUpdate(c) if c.agent_id.is_none())
                    )
                    .count(),
                1,
                "explicit clear announced once at dispatch"
            );
        }
        // Client 2: cold reopen. A second replacement prepares and
        // commits before completion; an unrelated empty page follows.
        // No assignments read prewarms the live slot before finishing.
        {
            let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
            let client = crate::test_utils::create_test_client_with_backend(
                store as Arc<dyn wacore::store::traits::Backend>,
            )
            .await;
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            let api = client.chat_assignments();
            let backend = client.persistence_manager.backend();
            let prepared = api
                .prepare(
                    &[agent("a", None, false), chat(peer, Some("a"))],
                    true,
                    &state(3),
                )
                .await
                .unwrap()
                .unwrap();
            let attempt = prepared.attempt;
            commit_prepared(&backend, state(3), prepared).await.unwrap();
            api.publish_replacement(attempt).await;
            api.dispatch(
                &agent("a", None, false),
                AppStateSyncOrigin::FullSync,
                Some((3, 1, 2)),
            )
            .await;
            api.dispatch(
                &chat(peer, Some("a")),
                AppStateSyncOrigin::FullSync,
                Some((3, 2, 2)),
            )
            .await;
            let prepared = api.prepare(&[], false, &state(4)).await.unwrap().unwrap();
            commit_prepared(&backend, state(4), prepared).await.unwrap();
            finish_current(&api).await;
            let (agent_removals, chat_clears, all_full_sync) = {
                let got = recorder.0.lock().unwrap();
                (
                    got.iter()
                        .filter(|e| {
                            matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none())
                        })
                        .count(),
                    got.iter()
                        .filter(|e| {
                            matches!(&***e, Event::ChatAssignmentUpdate(c) if c.agent_id.is_none())
                        })
                        .count(),
                    got.iter().all(|e| {
                        !matches!(&**e, Event::DeviceAgentUpdate(a) if !a.sync_origin.is_full_sync())
                    }),
                )
            };
            assert_eq!(
                agent_removals, 1,
                "agent b removal announced exactly once after restart"
            );
            assert_eq!(
                chat_clears, 0,
                "restored and explicitly cleared chats announce nothing"
            );
            assert!(all_full_sync, "removal carries the full sync flag");
            finish_current(&api).await;
            let agent_removals = {
                let got = recorder.0.lock().unwrap();
                got.iter()
                    .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                    .count()
            };
            assert_eq!(agent_removals, 1, "second finish announces nothing more");
        }
        // Client 3: clean reopen after completion announces nothing.
        {
            let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
            let client = crate::test_utils::create_test_client_with_backend(
                store as Arc<dyn wacore::store::traits::Backend>,
            )
            .await;
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            finish_current(&client.chat_assignments()).await;
            assert!(recorder.0.lock().unwrap().is_empty());
        }
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(p);
        }
    }

    #[cfg(feature = "sqlite-storage")]
    #[tokio::test]
    async fn second_replacement_on_same_manager_survives_restart() {
        use portable_atomic::AtomicU64;
        use std::sync::atomic::Ordering;
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wa_assignments_second_replacement_{}_{}.db",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_file(&path);
        let url = path.to_string_lossy().into_owned();
        let peer = "peer@s.whatsapp.net";
        let state = |version: u64| wacore::appstate::hash::HashState {
            version,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        // Client 1: seed, complete replacement 1 (removing b) and finish
        // it, then start an independent replacement 2 (removing a) on the
        // SAME manager, commit only its first page, and drop everything.
        {
            let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
            let client = crate::test_utils::create_test_client_with_backend(
                store as Arc<dyn wacore::store::traits::Backend>,
            )
            .await;
            let api = client.chat_assignments();
            sync(
                &client,
                vec![
                    agent("a", None, false),
                    agent("b", None, false),
                    chat(peer, Some("a")),
                ],
                false,
            )
            .await;
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            let backend = client.persistence_manager.backend();
            // Replacement 1: only agent a remains.
            let prepared = api
                .prepare(
                    &[agent("a", None, false), chat(peer, Some("a"))],
                    true,
                    &state(2),
                )
                .await
                .unwrap()
                .unwrap();
            let attempt = prepared.attempt;
            commit_prepared(&backend, state(2), prepared).await.unwrap();
            api.publish_replacement(attempt).await;
            api.dispatch(
                &agent("a", None, false),
                AppStateSyncOrigin::FullSync,
                Some((2, 1, 2)),
            )
            .await;
            api.dispatch(
                &chat(peer, Some("a")),
                AppStateSyncOrigin::FullSync,
                Some((2, 2, 2)),
            )
            .await;
            finish_current(&api).await;
            assert_eq!(
                recorder
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                    .count(),
                1,
                "replacement 1 removal announced"
            );
            recorder.0.lock().unwrap().clear();
            // Replacement 2 on the same manager: nothing remains. Commit
            // page one only, publish, dispatch nothing, then drop.
            let prepared = api.prepare(&[], true, &state(3)).await.unwrap().unwrap();
            let attempt = prepared.attempt;
            commit_prepared(&backend, state(3), prepared).await.unwrap();
            api.publish_replacement(attempt).await;
            assert!(
                recorder.0.lock().unwrap().is_empty(),
                "no premature removals after replacement 2 page one"
            );
        }
        // Client 2: cold reopen, quiet last page, finish. Replacement 2's
        // removals (agent a and the chat assignment) announce exactly
        // once, from the comparison captured at its first replacement.
        {
            let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
            let client = crate::test_utils::create_test_client_with_backend(
                store as Arc<dyn wacore::store::traits::Backend>,
            )
            .await;
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            let api = client.chat_assignments();
            let backend = client.persistence_manager.backend();
            let prepared = api.prepare(&[], false, &state(4)).await.unwrap().unwrap();
            commit_prepared(&backend, state(4), prepared).await.unwrap();
            finish_current(&api).await;
            let got = recorder.0.lock().unwrap();
            assert_eq!(
                got.iter()
                    .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                    .count(),
                1,
                "agent a removal announced after restart"
            );
            assert_eq!(
                got.iter()
                    .filter(
                        |e| matches!(&***e, Event::ChatAssignmentUpdate(c) if c.agent_id.is_none())
                    )
                    .count(),
                1,
                "chat clear announced after restart"
            );
        }
        // Client 3: clean reopen announces nothing more.
        {
            let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
            let client = crate::test_utils::create_test_client_with_backend(
                store as Arc<dyn wacore::store::traits::Backend>,
            )
            .await;
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            finish_current(&client.chat_assignments()).await;
            assert!(recorder.0.lock().unwrap().is_empty());
        }
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(p);
        }
    }

    struct ParkStore {
        armed: std::sync::atomic::AtomicBool,
        entered: async_channel::Sender<()>,
        release: async_lock::Mutex<async_channel::Receiver<()>>,
        values: Mutex<HashMap<(String, String), Vec<u8>>>,
    }

    #[async_trait::async_trait]
    impl crate::cache_store::CacheStore for ParkStore {
        async fn get(
            &self,
            namespace: &str,
            key: &str,
        ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
            if self.armed.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = self.entered.send(()).await;
                let _ = self.release.lock().await.recv().await;
            }
            Ok(self
                .values
                .lock()
                .unwrap()
                .get(&(namespace.to_owned(), key.to_owned()))
                .cloned())
        }

        async fn set(
            &self,
            namespace: &str,
            key: &str,
            value: &[u8],
            _ttl: Option<std::time::Duration>,
        ) -> crate::cache_store::CacheResult<()> {
            self.values
                .lock()
                .unwrap()
                .insert((namespace.to_owned(), key.to_owned()), value.to_vec());
            Ok(())
        }

        async fn delete(&self, namespace: &str, key: &str) -> crate::cache_store::CacheResult<()> {
            self.values
                .lock()
                .unwrap()
                .remove(&(namespace.to_owned(), key.to_owned()));
            Ok(())
        }

        async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
            self.values
                .lock()
                .unwrap()
                .retain(|(ns, _), _| ns != namespace);
            Ok(())
        }
    }

    async fn parked_finish_client() -> (
        Arc<Client>,
        Arc<ParkStore>,
        async_channel::Sender<()>,
        async_channel::Receiver<()>,
    ) {
        let (entered, arrived) = async_channel::bounded(1);
        let (release, gate) = async_channel::bounded(1);
        let store = Arc::new(ParkStore {
            armed: std::sync::atomic::AtomicBool::new(false),
            entered,
            release: async_lock::Mutex::new(gate),
            values: Mutex::default(),
        });
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                lid_pn_cache: Some(store.clone()),
                ..Default::default()
            },
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "parked_finish",
            Arc::new(crate::test_utils::MockHttpClient),
            config,
        )
        .await;
        (client, store, release, arrived)
    }

    #[tokio::test]
    async fn cancelled_finish_retries_removals_exactly_once() {
        let (client, store, release, arrived) = parked_finish_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        let second = "second@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat(peer, Some("a")),
                chat(second, Some("a")),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let backend = client.persistence_manager.backend();
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api.prepare(&[], true, &state).await.unwrap().unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        let token = api.snapshot_attempt().await;
        store.armed.store(true, std::sync::atomic::Ordering::SeqCst);
        let finisher = {
            let client = client.clone();
            tokio::spawn(async move {
                client.chat_assignments().finish_snapshot(token).await;
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
            .await
            .unwrap()
            .unwrap();
        finisher.abort();
        let _ = release.send(()).await;
        store
            .armed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        api.finish_snapshot(token).await;
        let got = recorder.0.lock().unwrap();
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e, Event::ChatAssignmentUpdate(c) if c.agent_id.is_none()))
                .count(),
            2,
            "both chat clears announced exactly once after cancelled finish"
        );
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn stale_finish_cannot_clear_newer_pending() {
        let (client, store, release, arrived) = parked_finish_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let backend = client.persistence_manager.backend();
        let state = |version: u64| wacore::appstate::hash::HashState {
            version,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        // Snapshot removes the chat assignment; publish but do not finish.
        let prepared = api
            .prepare(&[agent("a", None, false)], true, &state(2))
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state(2), prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 1)),
        )
        .await;
        let token = api.snapshot_attempt().await;
        store.armed.store(true, std::sync::atomic::Ordering::SeqCst);
        let finisher = {
            let client = client.clone();
            tokio::spawn(async move {
                client.chat_assignments().finish_snapshot(token).await;
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
            .await
            .unwrap()
            .unwrap();
        // A newer obligation lands durably while the finisher is parked.
        let newer = Directory {
            agents: [(
                "z".to_owned(),
                Agent {
                    name: "z".to_owned(),
                    device_id: None,
                    deleted: false,
                },
            )]
            .into_iter()
            .collect(),
            chats: Default::default(),
            sequence: 9,
            pending: Some(Box::new(Directory {
                agents: Default::default(),
                chats: Default::default(),
                sequence: 9,
                pending: None,
                previous: None,
            })),
            previous: None,
        };
        backend
            .commit_app_state_with_directory(
                "regular",
                state(3),
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(serde_json::to_vec(&newer).unwrap()),
            )
            .await
            .unwrap();
        // Disarm before releasing: the scan re-resolves after
        // collecting, and a second parked get would outlast the
        // single release token.
        store
            .armed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = release.send(()).await;
        finisher.await.unwrap();
        assert!(
            api.load().await.unwrap().pending.is_some(),
            "newer pending obligation must survive the stale discharge"
        );
    }

    #[tokio::test]
    async fn cancelled_dispatch_reconciles_on_next_read() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        let second = "second@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        let backend = client.persistence_manager.backend();
        // An operation commits a two-item batch durably, dispatches only
        // the chat item, then is cancelled before the agent item and
        // before any successful completion signal.
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[chat(peer, Some("b")), agent("c", None, false)],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.dispatch(
            &chat(peer, Some("b")),
            AppStateSyncOrigin::Incremental,
            Some((2, 1, 2)),
        )
        .await;
        drop(operation);
        // The next read reconciles with committed storage on its own.
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b"
        );
        assert!(
            api.agents()
                .await
                .unwrap()
                .iter()
                .any(|agent| agent.id == "c"),
            "committed agent c visible after cancelled dispatch"
        );
        // A later unrelated mutation applies on the reconciled view.
        api.dispatch(
            &chat(second, Some("b")),
            AppStateSyncOrigin::Incremental,
            Some((3, 1, 1)),
        )
        .await;
        assert_eq!(
            api.assigned_chats("b").await.unwrap(),
            vec![peer.parse::<Jid>().unwrap(), second.parse::<Jid>().unwrap(),]
        );
    }

    #[tokio::test]
    async fn cold_first_operation_cancelled_after_commit_reconciles_on_read() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        // First-ever regular operation on a client with no live view and
        // no durable row: begin arms the slot, prepare initializes the
        // live view, the commit lands, and the operation is dropped
        // before any dispatch.
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 1,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("a", None, false), chat(peer, Some("a"))],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        let backend = client.persistence_manager.backend();
        commit_prepared(&backend, state, prepared).await.unwrap();
        drop(operation);
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a",
            "first public read reconciles the cancelled cold operation"
        );
        assert!(api.agents().await.unwrap().iter().any(|a| a.id == "a"));
    }

    #[tokio::test]
    async fn cold_operation_over_existing_row_cancelled_after_commit_reconciles_on_read() {
        let backend: Arc<dyn wacore::store::traits::Backend> =
            Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let peer = "peer@s.whatsapp.net";
        let seed = Directory {
            agents: [(
                "a".to_owned(),
                Agent {
                    name: "a".to_owned(),
                    device_id: None,
                    deleted: false,
                },
            )]
            .into_iter()
            .collect(),
            chats: [(
                peer.to_owned(),
                ChatEntry {
                    agent: "a".to_owned(),
                    sequence: 1,
                },
            )]
            .into_iter()
            .collect(),
            sequence: 1,
            pending: None,
            previous: None,
        };
        backend
            .commit_app_state_with_directory(
                "regular",
                wacore::appstate::hash::HashState {
                    version: 1,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(serde_json::to_vec(&seed).unwrap()),
            )
            .await
            .unwrap();
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        // Cold client over an existing durable row: the operation arms
        // the slot before prepare initializes the live view from that
        // row, commits a transfer, and is dropped before dispatch.
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("b", None, false), chat(peer, Some("b"))],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        drop(operation);
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b",
            "read reconciles to the committed transfer, not the seeded row"
        );
    }

    #[tokio::test]
    async fn second_operation_reconciles_first_cancelled_cold_commit() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        let backend = client.persistence_manager.backend();
        // Cold first operation commits durably and is dropped before
        // any dispatch. Its live view was initialized from no row, so
        // it has never seen a durable directory.
        let operation = api.begin_operation().await;
        // A waiter cancelled while this operation is active must not
        // disarm it.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), api.begin_operation(),)
                .await
                .is_err()
        );
        let state = wacore::appstate::hash::HashState {
            version: 1,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("a", None, false), chat(peer, Some("a"))],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        drop(operation);
        // A second, unrelated operation runs to a clean end before any
        // public read. Its begin must reconcile the first operation's
        // committed directory instead of its end disarming the marker.
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api.prepare(&[], false, &state).await.unwrap().unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.end_operation().await;
        drop(operation);
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a",
            "second operation reconciled the first cancelled cold commit"
        );
    }

    #[tokio::test]
    async fn second_operation_reconciles_partially_dispatched_commit_at_cursor() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let backend = client.persistence_manager.backend();
        // The operation commits agent c plus its chat assignment,
        // dispatches only the chat item (live version reaches the
        // cursor), and is dropped before the agent item.
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[chat(peer, Some("c")), agent("c", None, false)],
                false,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.dispatch(
            &chat(peer, Some("c")),
            AppStateSyncOrigin::Incremental,
            Some((2, 1, 2)),
        )
        .await;
        drop(operation);
        // A clean second operation before any read must still recover
        // the undispatched agent item, even though the live version
        // already equals the durable cursor.
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api.prepare(&[], false, &state).await.unwrap().unwrap();
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.end_operation().await;
        drop(operation);
        assert!(
            api.agents().await.unwrap().iter().any(|a| a.id == "c"),
            "undispatched agent c recovered by the second operation"
        );
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "c"
        );
    }

    #[tokio::test]
    async fn flush_pending_prune_persists_pruned_comparison() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let backend = client.persistence_manager.backend();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[agent("a", None, false)], true, &state)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        let mut remove_b = agent("b", None, false);
        remove_b.operation = SyncdOperation::Remove;
        remove_b.action_value = None;
        api.dispatch(&remove_b, AppStateSyncOrigin::FullSync, Some((2, 1, 1)))
            .await;
        api.flush_pending_prune().await;
        drop(operation);
        let stored: Directory =
            serde_json::from_slice(&backend.read_business_directory().await.unwrap().unwrap())
                .unwrap();
        let pending = stored.pending.expect("pruned comparison persists durably");
        assert!(
            pending.agent("a").is_some() && pending.agent("b").is_none(),
            "explicit removal pruned from the durable comparison"
        );
    }

    fn recorded_events(recorder: &Recorder) -> Vec<String> {
        recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match &**event {
                Event::DeviceAgentUpdate(update) => Some(format!(
                    "agent:{}:{}",
                    update.agent_id,
                    update.agent.is_some()
                )),
                Event::ChatAssignmentUpdate(update) => Some(format!(
                    "chat:{}:{}",
                    update.chat_jid,
                    update.agent_id.as_deref().unwrap_or("none")
                )),
                _ => None,
            })
            .collect()
    }

    /// Seed a,b,c with peer+peer2 assigned to b, then run one
    /// replacement operation to [a, peer->a]: commit, publish, and
    /// dispatch agent a, chat peer, and the explicit removal of c.
    /// Missing agent b and chat peer2 remain for finalization.
    /// Optionally arms the probe to fail the prune CAS before
    /// (`fail_before`, flag-controlled) or after landing (`fail_after`).
    struct PruneScenario {
        client: Arc<Client>,
        backend: Arc<dyn wacore::store::traits::Backend>,
        recorder: Arc<Recorder>,
        attempt: u64,
        operation: AssignmentsOperation,
        fail_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    }

    async fn prune_scenario(fail_before: bool, fail_after: bool) -> PruneScenario {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        if fail_before {
            probe.fail_before_method = Some(("replace_business_directory_if_match", flag.clone()));
        }
        if fail_after {
            probe.fail_after_method = Some("replace_business_directory_if_match");
        }
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        let peer2 = "peer2@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                agent("c", None, false),
                chat(peer, Some("b")),
                chat(peer2, Some("b")),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("a", None, false), chat(peer, Some("a"))],
                true,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        let mut remove_c = agent("c", None, false);
        remove_c.operation = SyncdOperation::Remove;
        remove_c.action_value = None;
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 3)),
        )
        .await;
        api.dispatch(
            &chat(peer, Some("a")),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 3)),
        )
        .await;
        api.dispatch(&remove_c, AppStateSyncOrigin::FullSync, Some((2, 3, 3)))
            .await;
        let _ = Ordering::SeqCst;
        PruneScenario {
            client,
            backend,
            recorder,
            attempt,
            operation,
            fail_flag: fail_before.then_some(flag),
        }
    }

    const PRUNE_DISPATCHED: [&str; 3] = [
        "agent:a:true",
        "chat:peer@s.whatsapp.net:a",
        "agent:c:false",
    ];
    const PRUNE_FINISHED: [&str; 5] = [
        "agent:a:true",
        "chat:peer@s.whatsapp.net:a",
        "agent:c:false",
        "chat:peer2@s.whatsapp.net:none",
        "agent:b:false",
    ];

    /// An explicit removal is dispatched and pruned from the live
    /// comparison, then the durable prune fails transiently. Finishing
    /// must stay retryable: reloading first would clear the attempt
    /// identity and report success with the remaining removals
    /// unannounced. Once the prune can land, the retry emits exactly
    /// the remaining removals once and never repeats the explicit one.
    #[tokio::test]
    async fn transient_prune_failure_finishes_retryable_then_emits_remaining_once() {
        use std::sync::atomic::Ordering;
        let scenario = prune_scenario(true, false).await;
        let PruneScenario {
            client,
            recorder,
            attempt,
            operation,
            fail_flag,
            ..
        } = scenario;
        let flag = fail_flag.expect("fail-before scenario carries its flag");
        let api = client.chat_assignments();
        flag.store(true, Ordering::SeqCst);
        api.flush_pending_prune().await;
        assert!(
            !api.finish_snapshot(Some(attempt)).await,
            "transient prune failure must stay retryable, not finish successfully"
        );
        assert_eq!(recorded_events(&recorder), PRUNE_DISPATCHED);
        flag.store(false, Ordering::SeqCst);
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(recorded_events(&recorder), PRUNE_FINISHED);
        api.end_operation().await;
        drop(operation);
        // Same-process recovery finish does not re-announce anything.
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(recorded_events(&recorder), PRUNE_FINISHED);
        assert!(
            !api.load().await.unwrap().pending_present_for_test(),
            "durable pending discharged"
        );
    }

    /// Production-shaped recovery: the failed operation ends, a public
    /// read reconciles, and the next operation begins -- all before
    /// the retry. Reconciliation preserves the pruned comparison and
    /// attempt identity only on proven same captured bytes, so the
    /// retry emits the remaining removals exactly once.
    #[tokio::test]
    async fn transient_prune_failure_survives_read_and_reacquired_operation() {
        use std::sync::atomic::Ordering;
        let scenario = prune_scenario(true, false).await;
        let peer = "peer@s.whatsapp.net";
        let PruneScenario {
            client,
            recorder,
            attempt,
            operation,
            fail_flag,
            ..
        } = scenario;
        let flag = fail_flag.expect("fail-before scenario carries its flag");
        let api = client.chat_assignments();
        flag.store(true, Ordering::SeqCst);
        api.flush_pending_prune().await;
        api.end_operation().await;
        drop(operation);
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
        let operation = api.begin_operation().await;
        assert_eq!(
            api.snapshot_attempt().await,
            Some(attempt),
            "attempt identity survives read and reacquired-operation reconciliation"
        );
        flag.store(false, Ordering::SeqCst);
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(recorded_events(&recorder), PRUNE_FINISHED);
        api.end_operation().await;
        drop(operation);
        assert!(
            !api.load().await.unwrap().pending_present_for_test(),
            "durable pending discharged"
        );
    }

    /// The prune succeeds in a separate flush -- as
    /// `dispatch_collection_mutations` runs it at batch end -- after
    /// re-entering the operation. That success discharges the retry
    /// owed to the earlier prune failure, so finish emits the
    /// remaining removals once and ends fully disarmed.
    #[tokio::test]
    async fn separate_successful_flush_then_finish_emits_remaining_once() {
        use std::sync::atomic::Ordering;
        let scenario = prune_scenario(true, false).await;
        let PruneScenario {
            client,
            recorder,
            attempt,
            operation,
            fail_flag,
            ..
        } = scenario;
        let flag = fail_flag.expect("fail-before scenario carries its flag");
        let api = client.chat_assignments();
        flag.store(true, Ordering::SeqCst);
        api.flush_pending_prune().await;
        api.end_operation().await;
        drop(operation);
        let operation = api.begin_operation().await;
        flag.store(false, Ordering::SeqCst);
        api.flush_pending_prune().await;
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(recorded_events(&recorder), PRUNE_FINISHED);
        api.end_operation().await;
        drop(operation);
        assert!(
            !api.operation_armed_for_test().await,
            "operation disarmed after separate-flush finish"
        );
        assert_eq!(api.snapshot_attempt().await, None);
        let slot = api.directory().lock().await;
        let live = slot.live.as_ref().expect("live view initialized");
        assert!(!live.retry_reconcile, "no retry flag remains after finish");
        assert_eq!(live.prune_state, PruneState::Clean);
        drop(slot);
        assert!(
            !api.load().await.unwrap().pending_present_for_test(),
            "durable pending discharged"
        );
    }

    /// The prune CAS lands but its acknowledgement is lost: the retry
    /// path proves the landing by comparing authoritative bytes to the
    /// exact proposed bytes, adopts them, and finish emits the
    /// remaining removals once. The discharge CAS ack is likewise lost
    /// here (always-failing-after probe), so the first finish reports
    /// retryable after emitting, and the recovery finish discharges
    /// without re-announcing.
    #[tokio::test]
    async fn prune_ack_lost_adopts_proven_bytes_and_emits_remaining_once() {
        let scenario = prune_scenario(false, true).await;
        let PruneScenario {
            client,
            backend,
            recorder,
            attempt,
            operation,
            ..
        } = scenario;
        let api = client.chat_assignments();
        api.flush_pending_prune().await;
        // The CAS landed despite the lost acknowledgement: durable
        // pending is the pruned comparison (c gone, b retained).
        let stored: Directory =
            serde_json::from_slice(&backend.read_business_directory().await.unwrap().unwrap())
                .unwrap();
        let pending = stored.pending.expect("pruned comparison landed durably");
        assert!(
            pending.agent("c").is_none() && pending.agent("b").is_some(),
            "ack-lost prune adopted only proven proposed bytes"
        );
        assert!(!api.finish_snapshot(Some(attempt)).await);
        assert_eq!(recorded_events(&recorder), PRUNE_FINISHED);
        // Recovery finish: durable pending already discharged by the
        // ack-lost CAS; nothing re-announces.
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(recorded_events(&recorder), PRUNE_FINISHED);
        let stored: Directory =
            serde_json::from_slice(&backend.read_business_directory().await.unwrap().unwrap())
                .unwrap();
        assert!(stored.pending.is_none(), "durable pending discharged");
        api.end_operation().await;
        drop(operation);
    }

    /// A malformed durable directory blob must not brick full
    /// replacements forever: incremental preparations keep failing,
    /// a full replacement recovers by overwriting the blob only when
    /// its atomic commit actually lands, and no removals are invented
    /// from the unreadable baseline.
    #[tokio::test]
    async fn malformed_directory_blob_recovers_only_on_successful_full_replacement() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("commit_app_state_with_directory", flag.clone()));
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        let garbage = b"{\"agents\":".to_vec();
        let state1 = wacore::appstate::hash::HashState {
            version: 1,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        backend
            .commit_app_state_with_directory(
                "regular",
                state1,
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(garbage.clone()),
            )
            .await
            .unwrap();
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        // Incremental preparation still needs the old directory.
        assert!(
            api.prepare(&[agent("a", None, false)], false, &state2)
                .await
                .is_err(),
            "incremental prepare propagates the unreadable row"
        );
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        // Full replacement prepares without a baseline...
        let prepared = api
            .prepare(
                &[agent("a", None, false), chat(peer, Some("a"))],
                true,
                &state2,
            )
            .await
            .unwrap()
            .unwrap();
        let _attempt = prepared.attempt;
        // ...but nothing is overwritten until its commit lands.
        flag.store(true, Ordering::SeqCst);
        assert!(
            commit_prepared(&backend, state2.clone(), prepared)
                .await
                .is_err()
        );
        assert_eq!(
            backend.read_business_directory().await.unwrap().as_deref(),
            Some(garbage.as_slice()),
            "failed commit leaves the malformed blob untouched"
        );
        flag.store(false, Ordering::SeqCst);
        let prepared = api
            .prepare(
                &[agent("a", None, false), chat(peer, Some("a"))],
                true,
                &state2,
            )
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2.clone(), prepared)
            .await
            .unwrap();
        api.publish_replacement(attempt).await;
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::Incremental,
            Some((2, 1, 2)),
        )
        .await;
        api.dispatch(
            &chat(peer, Some("a")),
            AppStateSyncOrigin::Incremental,
            Some((2, 2, 2)),
        )
        .await;
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(
            recorded_events(&recorder),
            ["agent:a:true", "chat:peer@s.whatsapp.net:a"],
            "no removals invented from the malformed baseline"
        );
        assert_eq!(
            api.agents()
                .await
                .unwrap()
                .iter()
                .map(|agent| agent.id.as_str())
                .collect::<Vec<_>>(),
            ["a"]
        );
        // Empty genesis over a fresh malformed blob also recovers.
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        backend
            .commit_app_state_with_directory(
                "regular",
                state3.clone(),
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(garbage),
            )
            .await
            .unwrap();
        let prepared = api.prepare(&[], true, &state3).await.unwrap().unwrap();
        let attempt3 = prepared.attempt;
        commit_prepared(&backend, state3, prepared).await.unwrap();
        api.publish_replacement(attempt3).await;
        assert!(api.finish_snapshot(Some(attempt3)).await);
        assert_eq!(
            recorded_events(&recorder),
            [
                "agent:a:true",
                "chat:peer@s.whatsapp.net:a",
                "chat:peer@s.whatsapp.net:none",
                "agent:a:false",
            ],
            "empty genesis emits only removals owed by the live view, none invented from the blob"
        );
        assert!(api.agents().await.unwrap().is_empty());
    }

    async fn publish_snapshot_page(
        api: &ChatAssignments<'_>,
        backend: &Arc<dyn wacore::store::traits::Backend>,
        peer: &str,
        version: u64,
        id: &str,
        dispatch_chat: bool,
    ) -> u64 {
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent(id, None, false), chat(peer, Some(id))],
                true,
                &state,
            )
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(backend, state, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        api.dispatch(
            &agent(id, None, false),
            AppStateSyncOrigin::FullSync,
            Some((version, 1, 2)),
        )
        .await;
        if dispatch_chat {
            api.dispatch(
                &chat(peer, Some(id)),
                AppStateSyncOrigin::FullSync,
                Some((version, 2, 2)),
            )
            .await;
        }
        api.end_operation().await;
        drop(operation);
        attempt
    }

    /// A superseding partial replacement must carry forward both the
    /// outstanding removals and the additions the superseded snapshot
    /// already announced (agents and chats), across restart, without
    /// re-adding removals dispatch already settled.
    #[tokio::test]
    async fn superseding_partial_replacements_carry_announced_additions() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        // Snapshot A publishes agent b; only its agent mutation dispatches.
        publish_snapshot_page(&api, &backend, peer, 2, "b", false).await;
        // Snapshot B supersedes before A finishes; only agent c dispatches.
        publish_snapshot_page(&api, &backend, peer, 3, "c", false).await;
        // Restart finishes from the durable comparison: it must still
        // carry announced addition b (and the original a).
        let restarted = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let recorder2 = Arc::new(Recorder::default());
        restarted
            .core
            .event_bus
            .subscribe_handler(recorder2.clone())
            .detach();
        let api2 = restarted.chat_assignments();
        assert!(api2.finish_snapshot(None).await);
        assert_eq!(
            recorded_events(&recorder2),
            ["agent:a:false", "agent:b:false"],
            "restart finish removes original and announced additions once"
        );
        assert_eq!(
            api2.agents()
                .await
                .unwrap()
                .iter()
                .map(|agent| agent.id.as_str())
                .collect::<Vec<_>>(),
            ["c"],
            "restarted view contains only the surviving snapshot agent"
        );
    }

    /// Same-process supersede chain A->B->C: finalization of C emits
    /// every superseded addition's removal plus the original, and the
    /// chat clear for the originally assigned chat.
    #[tokio::test]
    async fn supersede_chain_finish_emits_all_superseded_additions() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        publish_snapshot_page(&api, &backend, peer, 2, "b", true).await;
        publish_snapshot_page(&api, &backend, peer, 3, "c", true).await;
        // Final snapshot D contains only agent d, no chat assignment.
        let state4 = wacore::appstate::hash::HashState {
            version: 4,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let op_d = api.begin_operation().await;
        let prepared = api
            .prepare(&[agent("d", None, false)], true, &state4)
            .await
            .unwrap()
            .unwrap();
        let attempt_d = prepared.attempt;
        commit_prepared(&backend, state4, prepared).await.unwrap();
        api.publish_replacement(attempt_d).await;
        api.dispatch(
            &agent("d", None, false),
            AppStateSyncOrigin::FullSync,
            Some((4, 1, 1)),
        )
        .await;
        assert!(api.finish_snapshot(Some(attempt_d)).await);
        api.end_operation().await;
        drop(op_d);
        assert_eq!(
            recorded_events(&recorder),
            [
                "agent:b:true",
                "chat:peer@s.whatsapp.net:b",
                "agent:c:true",
                "chat:peer@s.whatsapp.net:c",
                "agent:d:true",
                "chat:peer@s.whatsapp.net:none",
                "agent:a:false",
                "agent:b:false",
                "agent:c:false",
            ],
            "every superseded announced addition is removed exactly once at finish"
        );
    }

    /// A newer attempt's obligation survives a stale finisher: the
    /// stale finish reports success without emitting or discharging,
    /// and the owning attempt then emits the removals.
    #[tokio::test]
    async fn stale_finisher_leaves_newer_attempt_obligation_intact() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let publish_only = |version: u64, id: &'static str| {
            let state = wacore::appstate::hash::HashState {
                version,
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            };
            let api = &api;
            let backend = backend.clone();
            async move {
                let prepared = api
                    .prepare(&[agent(id, None, false)], true, &state)
                    .await
                    .unwrap()
                    .unwrap();
                let attempt = prepared.attempt;
                commit_prepared(&backend, state, prepared).await.unwrap();
                api.publish_replacement(attempt).await;
                attempt
            }
        };
        let attempt_a = publish_only(2, "b").await;
        let attempt_b = publish_only(3, "c").await;
        assert!(api.finish_snapshot(Some(attempt_a)).await);
        assert_eq!(
            api.snapshot_attempt().await,
            Some(attempt_b),
            "stale finish does not adopt or clear the newer attempt"
        );
        assert!(
            api.load().await.unwrap().pending_present_for_test(),
            "newer obligation remains pending after stale finish"
        );
        assert!(
            recorded_events(&recorder).is_empty(),
            "stale finish emits no removals"
        );
        assert!(api.finish_snapshot(Some(attempt_b)).await);
        assert_eq!(
            recorded_events(&recorder),
            ["chat:peer@s.whatsapp.net:none", "agent:a:false"],
            "owning attempt emits the original removal and chat clear"
        );
        let _ = peer;
    }

    /// A prune failure on a nonterminal page, followed by another
    /// snapshot page that changes the directory bytes, then a clean
    /// terminal finish: the pruned explicit removal is carried across
    /// the intermediate page (and restart) without duplication, the
    /// remaining announced addition emits once, and nothing is left
    /// armed or pending.
    #[tokio::test]
    async fn prune_failure_carries_across_next_page_and_finishes_once() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("replace_business_directory_if_match", flag.clone()));
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        // Page 1 (nonterminal): b replaces a; explicit removal of a
        // dispatches, then the durable prune fails transiently.
        let op1 = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("b", None, false), chat(peer, Some("b"))],
                true,
                &state2,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.dispatch(
            &agent("b", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 3)),
        )
        .await;
        api.dispatch(
            &chat(peer, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 3)),
        )
        .await;
        let mut remove_a = agent("a", None, false);
        remove_a.operation = SyncdOperation::Remove;
        remove_a.action_value = None;
        api.dispatch(&remove_a, AppStateSyncOrigin::FullSync, Some((2, 3, 3)))
            .await;
        flag.store(true, Ordering::SeqCst);
        api.flush_pending_prune().await;
        api.end_operation().await;
        drop(op1);
        // Page 2 changes the directory bytes (c replaces b); its
        // separate successful flush discharges the prune retry owed
        // by page 1's failure via the carried lineage.
        let op2 = api.begin_operation().await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("c", None, false), chat(peer, Some("c"))],
                true,
                &state3,
            )
            .await
            .unwrap()
            .unwrap();
        let attempt2 = prepared.attempt;
        commit_prepared(&backend, state3, prepared).await.unwrap();
        api.publish_replacement(attempt2).await;
        api.dispatch(
            &agent("c", None, false),
            AppStateSyncOrigin::FullSync,
            Some((3, 1, 2)),
        )
        .await;
        api.dispatch(
            &chat(peer, Some("c")),
            AppStateSyncOrigin::FullSync,
            Some((3, 2, 2)),
        )
        .await;
        flag.store(false, Ordering::SeqCst);
        api.flush_pending_prune().await;
        assert!(api.finish_snapshot(Some(attempt2)).await);
        assert_eq!(
            recorded_events(&recorder),
            [
                "agent:b:true",
                "chat:peer@s.whatsapp.net:b",
                "agent:a:false",
                "agent:c:true",
                "chat:peer@s.whatsapp.net:c",
                "agent:b:false",
            ],
            "explicit removal once, superseded addition removed once at terminal finish"
        );
        api.end_operation().await;
        drop(op2);
        assert!(!api.operation_armed_for_test().await, "operation disarmed");
        assert_eq!(api.snapshot_attempt().await, None);
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(!live.retry_reconcile, "no retry flag remains");
        }
        assert!(
            !api.load().await.unwrap().pending_present_for_test(),
            "no stale pending remains"
        );
        // Restart stays silent: delivery was carried and discharged.
        let restarted = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let recorder2 = Arc::new(Recorder::default());
        restarted
            .core
            .event_bus
            .subscribe_handler(recorder2.clone())
            .detach();
        let api2 = restarted.chat_assignments();
        assert!(api2.finish_snapshot(None).await);
        assert!(
            recorded_events(&recorder2).is_empty(),
            "restarted finish re-announces nothing"
        );
    }

    /// A failed prune carried into a successor preparation must
    /// survive that successor rolling back: reconciliation reloads
    /// the old committed row and keeps the pruned comparison against
    /// it, so the already-delivered explicit removal is not emitted
    /// again by a later terminal finish.
    #[tokio::test]
    async fn prune_failure_survives_successor_rollback_without_reemit() {
        use std::sync::atomic::Ordering;
        let scenario = prune_scenario(true, false).await;
        let PruneScenario {
            client,
            recorder,
            attempt,
            operation,
            fail_flag,
            ..
        } = scenario;
        let flag = fail_flag.expect("fail-before scenario carries its flag");
        let api = client.chat_assignments();
        flag.store(true, Ordering::SeqCst);
        api.flush_pending_prune().await;
        assert_eq!(recorded_events(&recorder), PRUNE_DISPATCHED);
        api.end_operation().await;
        drop(operation);
        // Successor preparation changes the directory bytes and
        // carries the failed prune, but its commit never lands.
        let operation = api.begin_operation().await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let _prepared = api
            .prepare(&[agent("d", None, false)], false, &state3)
            .await
            .unwrap()
            .unwrap();
        // The error handler reconciles against the old committed row.
        api.reconcile_business_assignments().await;
        flag.store(false, Ordering::SeqCst);
        assert!(
            api.finish_snapshot(Some(attempt)).await,
            "finish after rollback completes against the committed row"
        );
        assert_eq!(
            recorded_events(&recorder),
            PRUNE_FINISHED,
            "explicit removal emitted once; remaining removals emitted once"
        );
        api.end_operation().await;
        drop(operation);
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(
            recorded_events(&recorder),
            PRUNE_FINISHED,
            "recovery finish duplicates nothing"
        );
        assert!(
            !api.load().await.unwrap().pending_present_for_test(),
            "durable pending discharged"
        );
        drop(_prepared);
    }

    /// Regression: when a carried prune's successor proposal rolled
    /// back and the flush retarget read fails, recovery must stay
    /// pending against the committed row. Treating the proposal's
    /// self-equality as commitment would discard the pruned
    /// comparison, and a later finish could re-emit the delivered
    /// explicit removal.
    #[tokio::test]
    async fn prune_retarget_read_failure_keeps_recovery_pending() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let cas_flag = Arc::new(AtomicBool::new(false));
        let read_flag = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("replace_business_directory_if_match", cas_flag.clone()));
        probe.fail_before_reads = Some(read_flag.clone());
        let backing = probe.backend.clone();
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                agent("c", None, false),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        // Replacement retains only a and explicitly removes c; the
        // prune CAS fails, leaving storage owing a,b,c while the
        // live comparison holds a,b.
        let operation = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let mut remove_c = agent("c", None, false);
        remove_c.operation = SyncdOperation::Remove;
        remove_c.action_value = None;
        let prepared = api
            .prepare(&[agent("a", None, false)], true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 2)),
        )
        .await;
        api.dispatch(&remove_c, AppStateSyncOrigin::FullSync, Some((2, 2, 2)))
            .await;
        cas_flag.store(true, Ordering::SeqCst);
        api.flush_pending_prune().await;
        assert_eq!(
            recorded_events(&recorder),
            ["agent:a:true", "agent:c:false"],
            "explicit removal dispatched before the prune failure"
        );
        let committed_row = backing
            .read_business_directory()
            .await
            .unwrap()
            .expect("committed row present");
        api.end_operation().await;
        drop(operation);
        // Successor proposal adds d but its commit never lands.
        let operation = api.begin_operation().await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared2 = api
            .prepare(&[agent("d", None, false)], false, &state3)
            .await
            .unwrap()
            .unwrap();
        let proposal = prepared2.bytes.clone();
        // Reconciliation reads fail, then the terminal flush's
        // retarget read fails too.
        read_flag.store(true, Ordering::SeqCst);
        api.reconcile_business_assignments().await;
        api.flush_pending_prune().await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert_ne!(
                live.prune_state,
                PruneState::Clean,
                "recovery stays pending when the retarget read fails"
            );
            assert!(live.retry_reconcile, "retry stays owed");
            assert_eq!(
                live.committed_bytes.as_deref(),
                Some(committed_row.as_slice()),
                "committed target unchanged by the failed read"
            );
            assert_eq!(
                live.durable_bytes.as_deref(),
                Some(proposal.as_slice()),
                "unlanded proposal capture unchanged"
            );
            let previous = live
                .directory
                .previous
                .as_ref()
                .expect("pruned comparison retained");
            assert!(
                previous.agent("a").is_some()
                    && previous.agent("b").is_some()
                    && previous.agent("c").is_none(),
                "pruned comparison still drops the delivered removal"
            );
        }
        read_flag.store(false, Ordering::SeqCst);
        cas_flag.store(false, Ordering::SeqCst);
        assert!(
            api.finish_snapshot(Some(attempt)).await,
            "finish completes once reads recover"
        );
        assert_eq!(
            recorded_events(&recorder),
            ["agent:a:true", "agent:c:false", "agent:b:false"],
            "delivered explicit removal not re-emitted; remaining removal emitted once"
        );
        api.end_operation().await;
        drop(operation);
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(
            recorded_events(&recorder),
            ["agent:a:true", "agent:c:false", "agent:b:false"],
            "recovery finish duplicates nothing"
        );
        assert!(
            !api.load().await.unwrap().pending_present_for_test(),
            "durable pending discharged"
        );
        drop(prepared2);
    }

    /// Regression: when the captures differ and storage matches
    /// neither the committed row nor the proposal (a third row
    /// landed meanwhile), the flush must stay retryable instead of
    /// rewriting the unlanded proposal and marking it committed.
    #[tokio::test]
    async fn prune_third_row_read_keeps_recovery_pending() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let cas_flag = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("replace_business_directory_if_match", cas_flag.clone()));
        let backing = probe.backend.clone();
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                agent("c", None, false),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let operation = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let mut remove_c = agent("c", None, false);
        remove_c.operation = SyncdOperation::Remove;
        remove_c.action_value = None;
        let prepared = api
            .prepare(&[agent("a", None, false)], true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 2)),
        )
        .await;
        api.dispatch(&remove_c, AppStateSyncOrigin::FullSync, Some((2, 2, 2)))
            .await;
        cas_flag.store(true, Ordering::SeqCst);
        api.flush_pending_prune().await;
        let committed_row = backing
            .read_business_directory()
            .await
            .unwrap()
            .expect("committed row present");
        api.end_operation().await;
        drop(operation);
        // Successor proposal adds d but its commit never lands; a
        // third row (another writer) occupies storage instead.
        let operation = api.begin_operation().await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared2 = api
            .prepare(&[agent("d", None, false)], false, &state3)
            .await
            .unwrap()
            .unwrap();
        let proposal = prepared2.bytes.clone();
        let third = Directory {
            agents: [(
                "z".to_owned(),
                Agent {
                    name: "z".to_owned(),
                    device_id: None,
                    deleted: false,
                },
            )]
            .into_iter()
            .collect(),
            chats: Default::default(),
            sequence: 0,
            pending: None,
            previous: None,
        };
        backend
            .commit_app_state_with_directory(
                "regular",
                wacore::appstate::hash::HashState {
                    version: 9,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(serde_json::to_vec(&third).unwrap()),
            )
            .await
            .unwrap();
        api.flush_pending_prune().await;
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert_ne!(
                live.prune_state,
                PruneState::Clean,
                "third-row read keeps recovery pending"
            );
            assert_eq!(
                live.committed_bytes.as_deref(),
                Some(committed_row.as_slice()),
                "committed target unchanged by the third row"
            );
            assert_eq!(
                live.durable_bytes.as_deref(),
                Some(proposal.as_slice()),
                "unlanded proposal capture unchanged"
            );
        }
        // Storage returns to the committed row; recovery completes
        // without re-emitting the delivered explicit removal.
        backend
            .commit_app_state_with_directory(
                "regular",
                wacore::appstate::hash::HashState {
                    version: 10,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(committed_row.clone()),
            )
            .await
            .unwrap();
        cas_flag.store(false, Ordering::SeqCst);
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(
            recorded_events(&recorder),
            ["agent:a:true", "agent:c:false", "agent:b:false"],
            "delivered explicit removal not re-emitted; remaining removal emitted once"
        );
        api.end_operation().await;
        drop(operation);
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(
            recorded_events(&recorder),
            ["agent:a:true", "agent:c:false", "agent:b:false"],
            "recovery finish duplicates nothing"
        );
        drop(prepared2);
    }

    /// A persisted clear whose dispatch never ran is not a delivery
    /// receipt: finalization must emit it once (same process after a
    /// reload, and across restart), while a successfully dispatched
    /// clear is not repeated by finalization.
    #[tokio::test]
    async fn stored_clear_without_dispatch_emits_once_on_finish() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        // Replacement clears peer; commit+publish land, dispatch cancelled.
        let op = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[agent("a", None, false), chat(peer, None)], true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        // Cancelled before dispatch: abandon the operation (no end),
        // so reacquisition reloads the durable row.
        drop(op);
        // Reacquire reloads the durable row (empty-owner entry present);
        // finish must still emit the clear exactly once.
        let op = api.begin_operation().await;
        let captured = api.snapshot_attempt().await;
        assert!(api.finish_snapshot(captured).await);
        assert_eq!(
            recorded_events(&recorder),
            ["chat:peer@s.whatsapp.net:none"],
            "undispatched stored clear emits on finish"
        );
        assert!(api.finish_snapshot(captured).await);
        assert_eq!(
            recorded_events(&recorder),
            ["chat:peer@s.whatsapp.net:none"],
            "second finish does not duplicate the clear"
        );
        api.end_operation().await;
        drop(op);
        // Across restart the discharged comparison stays discharged.
        let restarted = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let recorder2 = Arc::new(Recorder::default());
        restarted
            .core
            .event_bus
            .subscribe_handler(recorder2.clone())
            .detach();
        let api2 = restarted.chat_assignments();
        assert!(api2.finish_snapshot(None).await);
        assert!(
            recorded_events(&recorder2).is_empty(),
            "restarted finish does not re-announce the dispatched-on-finish clear"
        );
    }

    /// A public read while another task holds the operation (its
    /// page committed but not yet dispatched) must serve the ordered
    /// pre-dispatch live view, not reload the durable future state
    /// from under it. The dispatch afterwards still emits exactly once.
    #[tokio::test]
    async fn read_during_held_operation_serves_ordered_view_then_dispatch_emits_once() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("replace_business_directory_if_match", flag.clone()));
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        // Page 1: b replaces a, explicit removal of a, prune fails.
        let op1 = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("b", None, false), chat(peer, Some("b"))],
                true,
                &state2,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.dispatch(
            &agent("b", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 3)),
        )
        .await;
        api.dispatch(
            &chat(peer, Some("b")),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 3)),
        )
        .await;
        let mut remove_a = agent("a", None, false);
        remove_a.operation = SyncdOperation::Remove;
        remove_a.action_value = None;
        api.dispatch(&remove_a, AppStateSyncOrigin::FullSync, Some((2, 3, 3)))
            .await;
        flag.store(true, Ordering::SeqCst);
        api.flush_pending_prune().await;
        api.end_operation().await;
        drop(op1);
        // Page 2: d.replace commits and publishes, operation held,
        // dispatch not yet run.
        let op2 = api.begin_operation().await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("d", None, false), chat(peer, Some("d"))],
                true,
                &state3,
            )
            .await
            .unwrap()
            .unwrap();
        let attempt2 = prepared.attempt;
        commit_prepared(&backend, state3, prepared).await.unwrap();
        api.publish_replacement(attempt2).await;
        // Concurrent public read: must see the ordered pre-dispatch
        // view (post-publish reset), not durable d.
        let read_task = tokio::spawn({
            let client = client.clone();
            async move {
                let api = client.chat_assignments();
                let agents = api.agents().await.unwrap();
                let assigned = api
                    .assigned_agent(&"peer@s.whatsapp.net".parse().unwrap())
                    .await
                    .unwrap()
                    .map(|agent| agent.id);
                (
                    agents
                        .iter()
                        .map(|agent| agent.id.clone())
                        .collect::<Vec<_>>(),
                    assigned,
                )
            }
        });
        let (agents_before, assigned_before) =
            tokio::time::timeout(std::time::Duration::from_secs(5), read_task)
                .await
                .expect("concurrent read completes")
                .unwrap();
        assert!(
            agents_before.is_empty(),
            "read during held operation serves pre-dispatch view, got {agents_before:?}"
        );
        assert_eq!(assigned_before, None);
        // Dispatch now emits d exactly once.
        api.dispatch(
            &agent("d", None, false),
            AppStateSyncOrigin::FullSync,
            Some((3, 1, 2)),
        )
        .await;
        api.dispatch(
            &chat(peer, Some("d")),
            AppStateSyncOrigin::FullSync,
            Some((3, 2, 2)),
        )
        .await;
        flag.store(false, Ordering::SeqCst);
        api.flush_pending_prune().await;
        assert!(api.finish_snapshot(Some(attempt2)).await);
        assert_eq!(
            recorded_events(&recorder),
            [
                "agent:b:true",
                "chat:peer@s.whatsapp.net:b",
                "agent:a:false",
                "agent:d:true",
                "chat:peer@s.whatsapp.net:d",
                "agent:b:false",
            ],
            "d emitted once by dispatch; b removed once by finish; a not repeated"
        );
        api.end_operation().await;
        drop(op2);
    }

    /// Legacy backends drop directory bytes (trait defaults): reads
    /// see no row and rewrites never match. Pruning and discharge are
    /// skipped as unsupported -- proposed bytes are not proof -- so a
    /// terminal finish emits remaining removals immediately instead
    /// of deferring forever.
    #[tokio::test]
    async fn legacy_backend_without_directory_storage_skips_prune_and_discharge() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::Ordering;
        let (probe, _dropped) = ProbeBackend::new();
        let backing = probe.backend.clone();
        let drop_flag = probe.drop_directory.clone();
        drop_flag.store(true, Ordering::SeqCst);
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let op = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[agent("a", None, false), chat(peer, None)], true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 2)),
        )
        .await;
        api.dispatch(
            &chat(peer, None),
            AppStateSyncOrigin::FullSync,
            Some((2, 2, 2)),
        )
        .await;
        api.flush_pending_prune().await;
        assert!(
            api.finish_snapshot(Some(attempt)).await,
            "legacy backend finish must not defer on unsupported prune/discharge"
        );
        assert_eq!(
            recorded_events(&recorder),
            [
                "agent:a:true",
                "chat:peer@s.whatsapp.net:none",
                "agent:b:false",
            ],
            "explicit clear once by dispatch; omitted b removed once by finish"
        );
        {
            let slot = api.directory().lock().await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(!live.durable_seen, "no durable row was ever observed");
        }
        assert!(
            backing.read_business_directory().await.unwrap().is_none(),
            "probe discarded directory payloads instead of storing them"
        );
        api.end_operation().await;
        drop(op);
    }

    /// A previously-seen durable row that disappears, and a read
    /// error during ack-lost adoption, both stay retryable: neither
    /// is treated as unsupported storage, and recovery emits the
    /// remaining removal exactly once.
    #[tokio::test]
    async fn vanished_row_and_read_error_stay_retryable_until_recovery() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let drop_flag = Arc::new(AtomicBool::new(false));
        let read_flag = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.drop_directory = drop_flag.clone();
        probe.fail_before_method = Some(("read_business_directory", read_flag.clone()));
        probe.fail_after_method = Some("replace_business_directory_if_match");
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let op = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[agent("a", None, false)], true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 2)),
        )
        .await;
        let mut remove_b = agent("b", None, false);
        remove_b.operation = SyncdOperation::Remove;
        remove_b.action_value = None;
        api.dispatch(&remove_b, AppStateSyncOrigin::FullSync, Some((2, 2, 2)))
            .await;
        // Row vanishes after having been seen: not unsupported, retryable.
        drop_flag.store(true, Ordering::SeqCst);
        api.flush_pending_prune().await;
        assert!(
            !api.finish_snapshot(Some(attempt)).await,
            "vanished previously-seen row must stay retryable"
        );
        assert_eq!(
            recorded_events(&recorder),
            ["agent:a:true", "agent:b:false"],
            "prune retry failure emits nothing new"
        );
        drop_flag.store(false, Ordering::SeqCst);
        // Read error during ack-lost adoption: still retryable.
        read_flag.store(true, Ordering::SeqCst);
        assert!(
            !api.finish_snapshot(Some(attempt)).await,
            "read error during prune adoption must stay retryable"
        );
        assert_eq!(
            recorded_events(&recorder),
            ["agent:a:true", "agent:b:false"]
        );
        // Recovery: prune adopts by byte equality, finish emits the
        // chat clear once (first finish reports retryable on the
        // ack-lost discharge); recovery finish duplicates nothing.
        read_flag.store(false, Ordering::SeqCst);
        let _ = api.finish_snapshot(Some(attempt)).await;
        assert_eq!(
            recorded_events(&recorder),
            [
                "agent:a:true",
                "agent:b:false",
                "chat:peer@s.whatsapp.net:none"
            ],
            "remaining clear emitted exactly once after recovery"
        );
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(
            recorded_events(&recorder),
            [
                "agent:a:true",
                "agent:b:false",
                "chat:peer@s.whatsapp.net:none"
            ],
            "recovery finish does not duplicate"
        );
        api.end_operation().await;
        drop(op);
    }

    /// A PN-only baseline whose chat is omitted by a replacement
    /// must emit the clear at finish even when a LID mapping is
    /// known but no LID entry was ever stored: absence of the
    /// alternate is not delivery evidence. Covered warm and reopened.
    #[tokio::test]
    async fn pn_only_omitted_chat_emits_clear_warm_and_reopened() {
        let peer = "peer@s.whatsapp.net";
        // Warm: same-process omission finish.
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let op = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[agent("a", None, false)], true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((2, 1, 1)),
        )
        .await;
        assert!(api.finish_snapshot(Some(attempt)).await);
        assert_eq!(
            recorded_events(&recorder),
            ["agent:a:true", "chat:peer@s.whatsapp.net:none"],
            "warm omission emits the PN clear once"
        );
        api.end_operation().await;
        drop(op);
        // Reopened: fresh backend, omission committed and published
        // but never finished; a cold finish on the reopened client
        // must emit the clear exactly once.
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let op = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[agent("a", None, false)], true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        drop(op);
        let restarted = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        restarted
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let recorder2 = Arc::new(Recorder::default());
        restarted
            .core
            .event_bus
            .subscribe_handler(recorder2.clone())
            .detach();
        let api2 = restarted.chat_assignments();
        assert!(api2.finish_snapshot(None).await);
        assert!(api2.finish_snapshot(None).await);
        assert_eq!(
            recorded_events(&recorder2),
            ["chat:peer@s.whatsapp.net:none"],
            "reopened omission emits the PN clear exactly once"
        );
    }

    /// A stored-but-undispatched clear must survive an unrelated
    /// incremental page after restart: announced-addition merging
    /// never overwrites the still-owed owner with the empty entry.
    #[tokio::test]
    async fn stored_clear_survives_unrelated_page_after_reopen() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let op = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[agent("a", None, false), chat(peer, None)], true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        drop(op);
        // Reopen, run an unrelated incremental page, then finish.
        let restarted = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let recorder2 = Arc::new(Recorder::default());
        restarted
            .core
            .event_bus
            .subscribe_handler(recorder2.clone())
            .detach();
        let api2 = restarted.chat_assignments();
        let op2 = api2.begin_operation().await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api2
            .prepare(&[agent("b", None, false)], false, &state3)
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state3, prepared).await.unwrap();
        api2.dispatch(
            &agent("b", None, false),
            AppStateSyncOrigin::FullSync,
            Some((3, 1, 1)),
        )
        .await;
        assert!(api2.finish_snapshot(None).await);
        assert_eq!(
            recorded_events(&recorder2),
            ["agent:b:true", "chat:peer@s.whatsapp.net:none"],
            "owed clear survives the unrelated page and emits once at finish"
        );
        api2.end_operation().await;
        drop(op2);
    }

    /// A stale publish must not disarm the newer attempt's commit
    /// witness: only a proven owner's publish settles it.
    #[tokio::test]
    async fn stale_publish_does_not_disarm_newer_witness() {
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared_a = api
            .prepare(&[agent("b", None, false)], true, &state2)
            .await
            .unwrap()
            .unwrap();
        let attempt_a = prepared_a.attempt;
        let wacore::appstate_sync::PreparedBusinessAssignments {
            bytes,
            lease: lease_a,
            ..
        } = prepared_a;
        let lease_a = lease_a.expect("prepared lease");
        backend
            .commit_app_state_with_directory_and_lease(
                "regular",
                state2,
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(wacore::store::traits::DirectoryWrite {
                    bytes,
                    lease: Some(lease_a.clone()),
                }),
            )
            .await
            .unwrap();
        // Newer preparation replaces the slot witness; its lease
        // stays held by the prepared value.
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared_b = api
            .prepare(&[agent("c", None, false)], true, &state3)
            .await
            .unwrap()
            .unwrap();
        let attempt_b = prepared_b.attempt;
        api.publish_replacement(attempt_a).await;
        assert!(
            api.directory()
                .lock()
                .await
                .commit_in_flight
                .as_ref()
                .is_some_and(|witness| witness.is_active()),
            "stale publish must not disarm the newer witness"
        );
        api.publish_replacement(attempt_b).await;
        assert!(
            api.directory().lock().await.commit_in_flight.is_none(),
            "owning publish settles the witness"
        );
        drop(prepared_b);
        drop(lease_a);
    }

    #[tokio::test]
    async fn stale_flush_cannot_resurrect_cleared_pending() {
        let backend: Arc<dyn wacore::store::traits::Backend> =
            Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let a_client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let b_client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let a = a_client.chat_assignments();
        let b = b_client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &a_client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        assert_eq!(
            b.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
        // A captures the seeded comparison, commits its replacement,
        // publishes, and prunes agent b explicitly. A has not flushed.
        let a_operation = a.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = a
            .prepare(&[agent("a", None, false)], true, &state)
            .await
            .unwrap()
            .unwrap();
        let attempt_a = prepared.attempt;
        commit_prepared(&backend, state, prepared).await.unwrap();
        a.publish_replacement(attempt_a).await;
        let mut remove_b = agent("b", None, false);
        remove_b.operation = SyncdOperation::Remove;
        remove_b.action_value = None;
        a.dispatch(&remove_b, AppStateSyncOrigin::FullSync, Some((2, 1, 1)))
            .await;
        // B finishes its own replacement over the same seeded
        // comparison first, clearing the durable pending obligation.
        let b_operation = b.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = b
            .prepare(&[agent("a", None, false)], true, &state)
            .await
            .unwrap()
            .unwrap();
        let attempt_b = prepared.attempt;
        commit_prepared(&backend, state, prepared).await.unwrap();
        b.publish_replacement(attempt_b).await;
        b.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::FullSync,
            Some((3, 1, 1)),
        )
        .await;
        finish_current(&b).await;
        drop(b_operation);
        let stored: Directory =
            serde_json::from_slice(&backend.read_business_directory().await.unwrap().unwrap())
                .unwrap();
        assert!(
            stored.pending.is_none(),
            "B discharge cleared the obligation"
        );
        // A's stale flush must not resurrect its pruned snapshot over
        // B's row, even though A's snapshot is older than B's bytes.
        a.flush_pending_prune().await;
        drop(a_operation);
        let stored: Directory =
            serde_json::from_slice(&backend.read_business_directory().await.unwrap().unwrap())
                .unwrap();
        assert!(
            stored.pending.is_none(),
            "stale flush must not resurrect a cleared obligation"
        );
        assert!(stored.agent("a").is_some());
    }

    #[tokio::test]
    async fn publish_renumbers_multiple_clears_in_lexical_order() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let backend = client.persistence_manager.backend();
        let peers = [
            "first@s.whatsapp.net",
            "second@s.whatsapp.net",
            "third@s.whatsapp.net",
        ];
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat(peers[0], Some("a")),
                chat(peers[1], Some("a")),
                chat(peers[2], Some("a")),
            ],
            false,
        )
        .await;
        sync(
            &client,
            vec![
                chat(peers[0], None),
                chat(peers[1], None),
                chat(peers[2], None),
            ],
            false,
        )
        .await;
        let operation = api.begin_operation().await;
        let state = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api.prepare(&[], true, &state).await.unwrap().unwrap();
        let attempt = prepared.attempt;
        commit_prepared(&backend, state, prepared).await.unwrap();
        api.publish_replacement(attempt).await;
        drop(operation);
        let slot = client
            .persistence_manager
            .business_directory_slot()
            .lock()
            .await;
        let live = slot.live.as_ref().expect("live view initialized");
        let sequences: Vec<u64> = peers
            .iter()
            .map(|peer| {
                live.directory
                    .entry(peer)
                    .expect("clear carries forward")
                    .sequence
            })
            .collect();
        assert_eq!(
            sequences,
            [1, 2, 3],
            "clears renumber in lexical key order, not hash iteration order"
        );
    }

    #[tokio::test]
    async fn stale_attempt_finish_cannot_discharge_successor_pending() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        sync(&client, vec![agent("b", None, false)], true).await;
        let stale_attempt = api
            .snapshot_attempt()
            .await
            .expect("first replacement published");
        sync(&client, vec![agent("c", None, false)], true).await;
        // A finisher holding the first replacement's attempt must not
        // finalize (or discharge) the successor's pending snapshot.
        api.finish_snapshot(Some(stale_attempt)).await;
        {
            let slot = client
                .persistence_manager
                .business_directory_slot()
                .lock()
                .await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.directory.previous.is_some(),
                "successor obligation intact after stale finish"
            );
        }
        assert!(
            api.load().await.unwrap().pending.is_some(),
            "durable successor pending intact after stale finish"
        );
        let attempt = api
            .snapshot_attempt()
            .await
            .expect("successor replacement published");
        api.finish_snapshot(Some(attempt)).await;
        assert!(
            api.load().await.unwrap().pending.is_none(),
            "successor discharge clears the durable pending"
        );
    }

    #[tokio::test]
    async fn captured_none_finish_refuses_successor_publication() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        // Capture identity before any successor publication: an
        // incremental page sampled here sees no publication yet.
        let captured = api.snapshot_attempt().await;
        assert_eq!(captured, None, "no publication sampled yet");
        // Successor publishes a replacement: finalize generation is
        // now Some, with its previous view and durable pending open.
        sync(&client, vec![agent("b", None, false)], true).await;
        // The finisher holding the pre-publication capture must not
        // discharge the successor.
        api.finish_snapshot(captured).await;
        {
            let slot = client
                .persistence_manager
                .business_directory_slot()
                .lock()
                .await;
            let live = slot.live.as_ref().expect("live view initialized");
            assert!(
                live.directory.previous.is_some(),
                "successor obligation intact after captured-None finish"
            );
        }
        assert!(
            api.load().await.unwrap().pending.is_some(),
            "durable successor pending intact after captured-None finish"
        );
        // The captured identity of the successor itself discharges it.
        let attempt = api
            .snapshot_attempt()
            .await
            .expect("successor replacement published");
        api.finish_snapshot(Some(attempt)).await;
        assert!(
            api.load().await.unwrap().pending.is_none(),
            "successor discharge clears the durable pending"
        );
    }

    #[tokio::test]
    async fn captured_none_finish_preserves_cold_restart_discharge() {
        let backend: Arc<dyn wacore::store::traits::Backend> =
            Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let peer = "peer@s.whatsapp.net";
        let seed = Directory {
            agents: [(
                "a".to_owned(),
                Agent {
                    name: "a".to_owned(),
                    device_id: None,
                    deleted: false,
                },
            )]
            .into_iter()
            .collect(),
            chats: Default::default(),
            sequence: 1,
            pending: Some(Box::new(Directory {
                agents: [
                    (
                        "a".to_owned(),
                        Agent {
                            name: "a".to_owned(),
                            device_id: None,
                            deleted: false,
                        },
                    ),
                    (
                        "b".to_owned(),
                        Agent {
                            name: "b".to_owned(),
                            device_id: None,
                            deleted: false,
                        },
                    ),
                ]
                .into_iter()
                .collect(),
                chats: [(
                    peer.to_owned(),
                    ChatEntry {
                        agent: "a".to_owned(),
                        sequence: 1,
                    },
                )]
                .into_iter()
                .collect(),
                sequence: 1,
                pending: None,
                previous: None,
            })),
            previous: None,
        };
        backend
            .commit_app_state_with_directory(
                "regular",
                wacore::appstate::hash::HashState {
                    version: 2,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                wacore::store::traits::AppStateCommit::Version,
                None,
                Some(serde_json::to_vec(&seed).unwrap()),
            )
            .await
            .unwrap();
        // Cold client: live initializes from the durable row, whose
        // pending comparison carries no publication identity on
        // either side (None captured, None current).
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let captured = api.snapshot_attempt().await;
        assert_eq!(captured, None, "cold client has sampled no publication");
        api.finish_snapshot(captured).await;
        assert!(
            api.load().await.unwrap().pending.is_none(),
            "cold-restart captured-None finish discharges the durable pending"
        );
        assert_eq!(
            api.agents().await.unwrap().len(),
            1,
            "cold live view initialized from the durable row"
        );
    }

    #[tokio::test]
    async fn commit_lease_weak_wait_releases_on_last_drop() {
        let lease = wacore::appstate_sync::DirectoryCommitLease::new();
        let weak = lease.downgrade();
        assert!(weak.is_active());
        let mut waiter = tokio::spawn(async move { weak.wait().await });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut waiter)
                .await
                .is_err(),
            "waiter blocked while the lease is held"
        );
        drop(lease);
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut waiter)
            .await
            .expect("waiter released on last drop")
            .unwrap();
    }

    #[tokio::test]
    async fn cancelled_commit_in_flight_reconciles_on_read_after_landing() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut probe, _dropped) = ProbeBackend::new();
        let gate_flag = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = async_channel::bounded(4);
        let (release_tx, release_rx) = async_channel::bounded(4);
        probe.gate_method = "commit_app_state_with_directory";
        probe.gate_enabled = Some(gate_flag.clone());
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        gate_flag.store(true, Ordering::SeqCst);
        // Writer A prepares a transfer; its commit is admitted into
        // the gated backend worker and parked before landing. The
        // owner then dies, leaving the worker outstanding (the
        // detached spawn_blocking shape).
        let operation_a = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let mut prepared_a = api
            .prepare(
                &[agent("b", None, false), chat(peer, Some("b"))],
                false,
                &state2,
            )
            .await
            .unwrap()
            .unwrap();
        let lease_a = prepared_a.lease.take().expect("prepared lease");
        let commit_a = tokio::spawn({
            let backend = backend.clone();
            async move {
                backend
                    .commit_app_state_with_directory_and_lease(
                        "regular",
                        state2,
                        wacore::store::traits::AppStateCommit::Version,
                        None,
                        Some(wacore::store::traits::DirectoryWrite {
                            bytes: prepared_a.bytes,
                            lease: Some(lease_a),
                        }),
                    )
                    .await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("A commit admitted")
            .unwrap();
        drop(operation_a);
        // Writer B begins while A's worker is still parked: it must
        // wait for A's commit to resolve instead of preparing from
        // the pre-commit row (which would lose A's update when B's
        // commit lands after it). Poll the pinned attempts directly
        // so both are provably pending before any release.
        {
            let mut begin_b = Box::pin(api.begin_operation());
            assert!(
                futures::poll!(&mut begin_b).is_pending(),
                "B begin waits for A's in-flight commit"
            );
            // B's actual future drops here (cancellation); it must not
            // open the gate for the next writer.
        }
        // A same-version dispatch landing on its final position while
        // A is still parked is accepted into the live view, but must
        // not disarm A's active lease on version equality.
        api.dispatch(
            &agent("b", None, false),
            AppStateSyncOrigin::Incremental,
            Some((2, 1, 1)),
        )
        .await;
        assert!(
            api.directory()
                .lock()
                .await
                .commit_in_flight
                .as_ref()
                .is_some_and(|witness| witness.is_active()),
            "dispatch did not disarm the parked same-version lease"
        );
        let mut begin_c = Box::pin(api.begin_operation());
        assert!(
            futures::poll!(&mut begin_c).is_pending(),
            "C still blocked after B was cancelled"
        );
        // A read before landing serves the old row and keeps the
        // marker armed (no premature settle on pre-commit bytes).
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
        assert!(
            api.operation_armed_for_test().await,
            "unlanded commit keeps marker armed after read"
        );
        release_tx.send(()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), commit_a)
            .await
            .expect("A commit landed")
            .unwrap()
            .unwrap();
        let operation_b = tokio::time::timeout(std::time::Duration::from_secs(5), &mut begin_c)
            .await
            .expect("C begin completes after A lands");
        // B builds on the landed state.
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let mut prepared_b = api
            .prepare(
                &[agent("c", None, false), chat(peer, Some("c"))],
                false,
                &state3,
            )
            .await
            .unwrap()
            .unwrap();
        let lease_b = prepared_b.lease.take().expect("prepared lease");
        let commit_b = tokio::spawn({
            let backend = backend.clone();
            async move {
                backend
                    .commit_app_state_with_directory_and_lease(
                        "regular",
                        state3,
                        wacore::store::traits::AppStateCommit::Version,
                        None,
                        Some(wacore::store::traits::DirectoryWrite {
                            bytes: prepared_b.bytes,
                            lease: Some(lease_b),
                        }),
                    )
                    .await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("B commit admitted")
            .unwrap();
        release_tx.send(()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), commit_b)
            .await
            .expect("B commit landed")
            .unwrap()
            .unwrap();
        api.dispatch(
            &agent("c", None, false),
            AppStateSyncOrigin::Incremental,
            Some((3, 1, 2)),
        )
        .await;
        api.dispatch(
            &chat(peer, Some("c")),
            AppStateSyncOrigin::Incremental,
            Some((3, 2, 2)),
        )
        .await;
        api.end_operation().await;
        drop(operation_b);
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "c"
        );
        let ids: Vec<String> = api
            .agents()
            .await
            .unwrap()
            .into_iter()
            .map(|agent| agent.id)
            .collect();
        assert_eq!(
            ids,
            ["a", "b", "c"],
            "A's landed update is not lost under B"
        );
        assert!(!api.operation_armed_for_test().await);
    }

    /// A non-Regular failure surfaces through the client's error
    /// dispatch while a Regular commit is parked in its backend
    /// worker. The caller holds no assignments operation, so the
    /// failure must not reconcile: settling would clear the parked
    /// commit's lease and pending attempt and let a competing writer
    /// prepare from the pre-commit row, losing the parked update
    /// when both commits land.
    #[tokio::test]
    async fn cross_collection_assignment_failure_leaves_parked_commit_untouched() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut probe, _dropped) = ProbeBackend::new();
        let gate_flag = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = async_channel::bounded(4);
        let (release_tx, release_rx) = async_channel::bounded(4);
        probe.gate_method = "commit_app_state_with_directory";
        probe.gate_enabled = Some(gate_flag.clone());
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        gate_flag.store(true, Ordering::SeqCst);
        // Writer A prepares a replacement and parks its commit in the
        // gated worker; its operation then dies, leaving the worker
        // (and the lease it holds) outstanding.
        let operation_a = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let mut prepared_a = api
            .prepare(
                &[agent("b", None, false), chat(peer, Some("b"))],
                true,
                &state2,
            )
            .await
            .unwrap()
            .unwrap();
        let attempt_a = prepared_a.attempt;
        let lease_a = prepared_a.lease.take().expect("prepared lease");
        let commit_a = tokio::spawn({
            let backend = backend.clone();
            async move {
                backend
                    .commit_app_state_with_directory_and_lease(
                        "regular",
                        state2,
                        wacore::store::traits::AppStateCommit::Version,
                        None,
                        Some(wacore::store::traits::DirectoryWrite {
                            bytes: prepared_a.bytes,
                            lease: Some(lease_a),
                        }),
                    )
                    .await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("A commit admitted")
            .unwrap();
        drop(operation_a);
        // A plain CriticalBlock failure, with no operation held by the
        // caller, must not settle A's lease or pending attempt.
        let _failure = client
            .dispatch_committed_mutations_from_error(
                wacore::appstate_sync::AppStateProcessingError::from(StoreError::Io(
                    std::io::Error::other("synthetic critical_block failure"),
                )),
                wacore::appstate::patch_decode::WAPatchName::CriticalBlock,
                false,
                wacore::types::events::AppStateDispatchProvenance::default(),
            )
            .await;
        // Lease intact: a competing writer still waits for A to land
        // instead of preparing from the pre-commit row.
        let mut begin_b = tokio::spawn({
            let client = client.clone();
            async move { client.chat_assignments().begin_operation().await }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut begin_b)
                .await
                .is_err(),
            "competing begin still waits for parked Regular commit"
        );
        begin_b.abort();
        let _ = &mut begin_b.await;
        // Live view and armed marker untouched while parked.
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
        assert!(api.operation_armed_for_test().await);
        release_tx.send(()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), commit_a)
            .await
            .expect("A commit landed")
            .unwrap()
            .unwrap();
        // Pending attempt intact: A's publication still lands for the
        // attempt its preparation opened.
        api.publish_replacement(attempt_a).await;
        assert_eq!(
            api.snapshot_attempt().await,
            Some(attempt_a),
            "pending attempt survived the cross-collection failure"
        );
        // The competing writer now proceeds and builds on A's landed
        // replacement.
        let operation_b = api.begin_operation().await;
        let state3 = wacore::appstate::hash::HashState {
            version: 3,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let mut prepared_b = api
            .prepare(
                &[agent("c", None, false), chat(peer, Some("c"))],
                false,
                &state3,
            )
            .await
            .unwrap()
            .unwrap();
        let lease_b = prepared_b.lease.take().expect("prepared lease");
        let commit_b = tokio::spawn({
            let backend = backend.clone();
            async move {
                backend
                    .commit_app_state_with_directory_and_lease(
                        "regular",
                        state3,
                        wacore::store::traits::AppStateCommit::Version,
                        None,
                        Some(wacore::store::traits::DirectoryWrite {
                            bytes: prepared_b.bytes,
                            lease: Some(lease_b),
                        }),
                    )
                    .await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("B commit admitted")
            .unwrap();
        release_tx.send(()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), commit_b)
            .await
            .expect("B commit landed")
            .unwrap()
            .unwrap();
        api.dispatch(
            &agent("c", None, false),
            AppStateSyncOrigin::Incremental,
            Some((3, 1, 2)),
        )
        .await;
        api.dispatch(
            &chat(peer, Some("c")),
            AppStateSyncOrigin::Incremental,
            Some((3, 2, 2)),
        )
        .await;
        api.end_operation().await;
        drop(operation_b);
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "c"
        );
        let ids: Vec<String> = api
            .agents()
            .await
            .unwrap()
            .into_iter()
            .map(|agent| agent.id)
            .collect();
        assert_eq!(
            ids,
            ["b", "c"],
            "A's landed replacement is not lost under B"
        );
    }

    #[tokio::test]
    async fn never_submitted_commit_witness_expires_at_next_begin() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let backend = client.persistence_manager.backend();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        let operation = api.begin_operation().await;
        let state2 = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(
                &[agent("b", None, false), chat(peer, Some("b"))],
                false,
                &state2,
            )
            .await
            .unwrap()
            .unwrap();
        drop(operation);
        drop(prepared);
        // Never submitted: dropping the prepared write released
        // the lease at drop time, so the first read reconciles the
        // old row and settles immediately, with no wait anywhere.
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
        assert!(
            !api.operation_armed_for_test().await,
            "released lease lets the read settle the marker"
        );
        let operation =
            tokio::time::timeout(std::time::Duration::from_secs(15), api.begin_operation())
                .await
                .expect("begin completes immediately after lease release");
        let prepared = api
            .prepare(
                &[agent("b", None, false), chat(peer, Some("b"))],
                false,
                &state2,
            )
            .await
            .unwrap()
            .unwrap();
        commit_prepared(&backend, state2, prepared).await.unwrap();
        api.dispatch(
            &agent("b", None, false),
            AppStateSyncOrigin::Incremental,
            Some((2, 1, 2)),
        )
        .await;
        api.dispatch(
            &chat(peer, Some("b")),
            AppStateSyncOrigin::Incremental,
            Some((2, 2, 2)),
        )
        .await;
        api.end_operation().await;
        drop(operation);
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "b"
        );
        assert!(!api.operation_armed_for_test().await);
    }

    #[tokio::test]
    async fn prepared_pending_comparison_survives_until_dispatch() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let backend = client.persistence_manager.backend();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        let mut remove_b = agent("b", None, false);
        remove_b.operation = SyncdOperation::Remove;
        remove_b.action_value = None;
        let state = wacore::appstate::hash::HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let prepared = api
            .prepare(&[remove_b], true, &state)
            .await
            .unwrap()
            .unwrap();
        let prepared_directory: Directory = serde_json::from_slice(&prepared.bytes).unwrap();
        let pending = prepared_directory
            .pending
            .expect("prepared pending comparison");
        assert!(
            pending.agent("b").is_some(),
            "prepared pending still carries the removed agent until dispatch"
        );
        assert!(pending.agent("a").is_some());
        // Commit lands, dispatch never runs (cancelled), restart finishes.
        commit_prepared(&backend, state, prepared).await.unwrap();
        let restarted = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let recorder = Arc::new(Recorder::default());
        restarted
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let api2 = restarted.chat_assignments();
        let captured = api2.snapshot_attempt().await;
        assert_eq!(captured, None);
        assert!(api2.finish_snapshot(captured).await);
        let removals: Vec<String> = recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match &**event {
                Event::DeviceAgentUpdate(update) if update.agent.is_none() => {
                    Some(update.agent_id.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            removals,
            ["a", "b"],
            "restart announces every pruned removal exactly once"
        );
        assert!(
            api2.load().await.unwrap().pending.is_none(),
            "durable pending discharged after restart finish"
        );
    }

    #[tokio::test]
    async fn finish_init_failure_retries_from_durable_pending() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut probe, _dropped) = ProbeBackend::new();
        let fail = Arc::new(AtomicBool::new(false));
        probe.fail_before_method = Some(("read_business_directory", fail.clone()));
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let client1 = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let peer = "peer@s.whatsapp.net";
        sync(
            &client1,
            vec![
                agent("a", None, false),
                agent("b", None, false),
                chat(peer, Some("a")),
            ],
            false,
        )
        .await;
        // Open a replacement obligation without finishing it.
        sync(&client1, vec![agent("a", None, false)], true).await;
        let client2 = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let api2 = client2.chat_assignments();
        let recorder = Arc::new(Recorder::default());
        client2
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        fail.store(true, Ordering::SeqCst);
        assert!(
            !api2.finish_snapshot(None).await,
            "transient init read failure is not completion"
        );
        assert!(
            api2.operation_armed_for_test().await,
            "marker retained after failed finish"
        );
        fail.store(false, Ordering::SeqCst);
        assert!(
            api2.load().await.unwrap().pending.is_some(),
            "durable pending intact after failed finish"
        );
        assert!(
            api2.finish_snapshot(None).await,
            "retry finish discharges from the durable pending"
        );
        assert!(api2.load().await.unwrap().pending.is_none());
        let removals: Vec<String> = recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match &**event {
                Event::DeviceAgentUpdate(update) if update.agent.is_none() => {
                    Some(update.agent_id.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(removals, ["b"], "removal announced exactly once on retry");
    }

    #[tokio::test]
    async fn abandoned_operation_without_durable_row_keeps_live_view() {
        let client = crate::test_utils::create_test_client().await;
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        // Legacy memory-only semantics: dispatch populates the live view
        // with no durable directory row behind it. An abandoned armed
        // operation must not wipe that view on the next read.
        api.dispatch(
            &agent("a", None, false),
            AppStateSyncOrigin::Incremental,
            None,
        )
        .await;
        api.dispatch(
            &chat(peer, Some("a")),
            AppStateSyncOrigin::Incremental,
            None,
        )
        .await;
        let operation = api.begin_operation().await;
        drop(operation);
        assert_eq!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .unwrap()
                .id,
            "a"
        );
    }

    #[cfg(feature = "sqlite-storage")]
    #[tokio::test]
    async fn explicit_removals_not_reannounced_after_restart() {
        use portable_atomic::AtomicU64;
        use std::sync::atomic::Ordering;
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wa_assignments_explicit_prune_{}_{}.db",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_file(&path);
        let url = path.to_string_lossy().into_owned();
        let peer = "peer@s.whatsapp.net";
        let second = "second@s.whatsapp.net";
        let state = |version: u64| wacore::appstate::hash::HashState {
            version,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        {
            let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
            let client = crate::test_utils::create_test_client_with_backend(
                store as Arc<dyn wacore::store::traits::Backend>,
            )
            .await;
            let api = client.chat_assignments();
            sync(
                &client,
                vec![
                    agent("a", None, false),
                    chat(peer, Some("a")),
                    chat(second, Some("a")),
                ],
                false,
            )
            .await;
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            let backend = client.persistence_manager.backend();
            let mut remove_a = agent("a", None, false);
            remove_a.operation = SyncdOperation::Remove;
            remove_a.action_value = None;
            let prepared = api
                .prepare(
                    &[remove_a.clone(), chat(peer, None), chat(second, Some("a"))],
                    true,
                    &state(2),
                )
                .await
                .unwrap()
                .unwrap();
            let attempt = prepared.attempt;
            commit_prepared(&backend, state(2), prepared).await.unwrap();
            api.publish_replacement(attempt).await;
            api.dispatch(&remove_a, AppStateSyncOrigin::FullSync, Some((2, 1, 3)))
                .await;
            api.dispatch(
                &chat(peer, None),
                AppStateSyncOrigin::FullSync,
                Some((2, 2, 3)),
            )
            .await;
            api.dispatch(
                &chat(second, Some("a")),
                AppStateSyncOrigin::FullSync,
                Some((2, 3, 3)),
            )
            .await;
            api.flush_pending_prune().await;
            let got = recorder.0.lock().unwrap();
            assert_eq!(
                got.iter()
                    .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                    .count(),
                1,
                "explicit agent removal announced at dispatch"
            );
            assert_eq!(
                got.iter()
                    .filter(
                        |e| matches!(&***e, Event::ChatAssignmentUpdate(c) if c.agent_id.is_none())
                    )
                    .count(),
                1,
                "explicit chat clear announced at dispatch"
            );
        }
        // Cold reopen: finish must not re-announce either explicit removal.
        {
            let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
            let client = crate::test_utils::create_test_client_with_backend(
                store as Arc<dyn wacore::store::traits::Backend>,
            )
            .await;
            let recorder = Arc::new(Recorder::default());
            client
                .core
                .event_bus
                .subscribe_handler(recorder.clone())
                .detach();
            let api = client.chat_assignments();
            let backend = client.persistence_manager.backend();
            let prepared = api.prepare(&[], false, &state(3)).await.unwrap().unwrap();
            commit_prepared(&backend, state(3), prepared).await.unwrap();
            finish_current(&api).await;
            assert!(
                recorder.0.lock().unwrap().is_empty(),
                "explicit removals re-announced after restart"
            );
        }
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(p);
        }
    }

    #[tokio::test]
    async fn unrelated_regular_commits_keep_the_committed_directory() {
        let client = crate::test_utils::create_test_client().await;
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        // Regular patches that touch no assignments advance the cursor on
        // their own. Fresh loads must still resolve the directory committed
        // with its own cursor step, not a state a later commit moved past.
        let backend = client.persistence_manager.backend();
        for version in [2, 3] {
            backend
                .commit_app_state_with_directory(
                    "regular",
                    wacore::appstate::hash::HashState {
                        version,
                        bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                        ..Default::default()
                    },
                    wacore::store::traits::AppStateCommit::Version,
                    None,
                    None,
                )
                .await
                .unwrap();
            let loaded = client.chat_assignments().load().await.unwrap();
            assert_eq!(loaded.agents.len(), 1);
            assert_eq!(
                loaded.entry(peer).map(|entry| entry.agent.as_str()),
                Some("a")
            );
        }
    }

    #[tokio::test]
    async fn empty_rebuild_clears_the_directory() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat("peer@s.whatsapp.net", Some("a")),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        // Back to the never-bootstrapped cursor the empty response answers:
        // the seeded directory is committed state a genesis baseline replaces.
        client
            .persistence_manager
            .backend()
            .set_version_with_labels(
                "regular",
                wacore::appstate::hash::HashState::default(),
                None,
            )
            .await
            .unwrap();
        let server = async {
            let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let id = request.get().attrs().optional_string("id").unwrap();
            let response = crate::client::batch_result(&id, &[("regular", None)]);
            crate::test_utils::answer_iq(&client, &id, &response).await;
        };
        let (result, ()) = tokio::join!(
            client.process_app_state_sync_task(schemas::WAPatchName::Regular, true),
            server
        );
        result.unwrap();
        let api = client.chat_assignments();
        assert!(api.agents().await.unwrap().is_empty());
        assert!(api.load().await.unwrap().chats.is_empty());
        assert_eq!(
            recorder
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(
                    &***e,
                    Event::ChatAssignmentUpdate(_) | Event::DeviceAgentUpdate(_)
                ))
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn restored_on_last_page() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let batch = || {
            vec![
                agent("a", None, false),
                chat("peer@s.whatsapp.net", Some("a")),
            ]
        };
        sync(&client, batch(), false).await;
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![], true).await;
        sync(&client, batch(), false).await;
        finish_current(&client.chat_assignments()).await;
        assert_eq!(recorder.0.lock().unwrap().len(), 2);
    }
}
