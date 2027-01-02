//! In-memory implementation of the [`Backend`] trait.
//!
//! Intended for testing and as a reference implementation for FFI bridges.
//! All data lives in RAM behind a single [`async_lock::Mutex`] and is lost
//! when the struct is dropped.
use crate::types::byte_roles::{AppStateKeyId, GroupRetirementToken, IdentityKeyBytes};

use hashbrown::hash_map::{Entry, EntryRef};
use hashbrown::{Equivalent, HashMap as HbHashMap, HashSet as HbHashSet};
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::Hash;
use std::sync::Arc;
#[cfg(any(test, feature = "test-util"))]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize};
use std::sync::atomic::{AtomicI32, Ordering};

use crate::appstate::hash::HashState;
use crate::store::Device;
use crate::store::error::Result;
use crate::store::traits::*;
use crate::types::labels::{
    ChatLabel, ChatLabelsView, LabelCommit, LabelMutationOp, build_all_chat_labels_view,
    build_chat_labels_view,
};
use async_lock::Mutex;
use async_trait::async_trait;
use bytes::Bytes;
use wacore_appstate::processor::{AppStateIndexMac, AppStateMutationMAC, AppStateValueMac};
use waproto::whatsapp::ADVEncryptionType;

mod lid_pn_index;

/// Key for the sent-message store: `(chat_jid, message_id)`.
type SentMessageKey = (String, String);

/// Value stored alongside a sent message (includes timestamp for expiration).
struct SentMessageEntry {
    payload: Vec<u8>,
    timestamp: i64,
}

type PendingInboundOwnedKey = (String, String, String);

impl Hash for PendingInboundKey<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (self.chat, self.sender, self.id).hash(state);
    }
}

impl Equivalent<PendingInboundOwnedKey> for PendingInboundKey<'_> {
    fn equivalent(&self, key: &PendingInboundOwnedKey) -> bool {
        self.chat == key.0 && self.sender == key.1 && self.id == key.2
    }
}

// Only this backend can write these bytes. Conditional writes retain their
// payload revision; legacy writes replace the entire entry without a cache.
struct PendingInboundEntry {
    bytes: Vec<u8>,
    inserted_at: i64,
    revision: Option<PendingInboundRevision>,
}

impl PendingInboundEntry {
    fn bounded_revision(&self, max_bytes: usize) -> Result<PendingInboundRevision> {
        validate_pending_length(self.bytes.len(), max_bytes)?;
        Ok(self
            .revision
            .unwrap_or_else(|| PendingInboundRevision::for_bytes(&self.bytes)))
    }
}

#[derive(Default)]
struct PreKeyTable {
    runs: Option<Box<PreKeyRuns>>,
    sparse: HashMap<u32, Bytes>,
}

enum PreKeyRuns {
    Single(PreKeyRun),
    Multiple(Vec<PreKeyRun>),
}

struct PreKeyRun {
    first: u32,
    records: PreKeyRecords,
    occupied: u32,
}

enum PreKeyRecords {
    Slices(Box<[Option<Bytes>]>),
    Packed(PackedPreKeys),
}

impl PreKeyRun {
    fn index(&self, id: u32) -> Option<usize> {
        let index = id.checked_sub(self.first)? as usize;
        (index < self.len()).then_some(index)
    }

    fn len(&self) -> usize {
        match &self.records {
            PreKeyRecords::Slices(records) => records.len(),
            PreKeyRecords::Packed(records) => records.len(),
        }
    }
}

impl PreKeyTable {
    fn runs(&self) -> &[PreKeyRun] {
        match self.runs.as_deref() {
            None => &[],
            Some(PreKeyRuns::Single(run)) => std::slice::from_ref(run),
            Some(PreKeyRuns::Multiple(runs)) => runs,
        }
    }

    fn runs_mut(&mut self) -> &mut [PreKeyRun] {
        match self.runs.as_deref_mut() {
            None => &mut [],
            Some(PreKeyRuns::Single(run)) => std::slice::from_mut(run),
            Some(PreKeyRuns::Multiple(runs)) => runs,
        }
    }

    fn push_run(&mut self, run: PreKeyRun) {
        match self.runs.as_deref_mut() {
            Some(PreKeyRuns::Multiple(runs)) => runs.push(run),
            Some(root) => {
                let mut runs = Vec::with_capacity(2);
                if let PreKeyRuns::Single(first) =
                    std::mem::replace(root, PreKeyRuns::Multiple(Vec::new()))
                {
                    runs.push(first);
                }
                runs.push(run);
                *root = PreKeyRuns::Multiple(runs);
            }
            None => self.runs = Some(Box::new(PreKeyRuns::Single(run))),
        }
    }

    fn len(&self) -> usize {
        self.sparse.len()
            + self
                .runs()
                .iter()
                .map(|run| run.occupied as usize)
                .sum::<usize>()
    }

    fn is_empty(&self) -> bool {
        self.sparse.is_empty() && self.runs.is_none()
    }

    fn run_slot(&self, id: u32) -> Option<(usize, usize)> {
        if let [run] = self.runs() {
            return Some((0, run.index(id)?));
        }
        let run = self
            .runs()
            .partition_point(|run| run.first <= id)
            .checked_sub(1)?;
        Some((run, self.runs()[run].index(id)?))
    }

    #[inline]
    fn get(&self, id: u32) -> Option<Bytes> {
        if let Some((run, index)) = self.run_slot(id)
            && let Some(record) = match &self.runs()[run].records {
                PreKeyRecords::Slices(records) => records[index].clone(),
                PreKeyRecords::Packed(records) => records.get(index),
            }
        {
            return Some(record);
        }
        self.sparse.get(&id).cloned()
    }

    fn insert(&mut self, id: u32, value: Bytes) {
        if let Some((run_index, index)) = self.run_slot(id) {
            let run = &mut self.runs_mut()[run_index];
            if let PreKeyRecords::Slices(records) = &mut run.records {
                run.occupied += u32::from(records[index].replace(value).is_none());
                return;
            }
            self.remove_slot(run_index, index);
        }
        self.sparse.insert(id, value);
    }

    fn insert_packed(&mut self, keys: PackedPreKeys) {
        let empty = self.runs.is_none();
        if keys.len() < 64
            || !self.sparse.is_empty()
            || !empty
                && !self.runs().last().is_some_and(|last| {
                    keys.first
                        .checked_sub(last.first)
                        .is_some_and(|gap| gap as usize >= last.len())
                })
        {
            self.insert_batch(&keys.into_records());
            return;
        }
        let run = PreKeyRun {
            first: keys.first,
            occupied: keys.len() as u32,
            records: PreKeyRecords::Packed(keys),
        };
        if empty {
            self.sparse = HashMap::new();
            self.runs = Some(Box::new(PreKeyRuns::Single(run)));
        } else {
            self.push_run(run);
        }
    }

    fn insert_batch(&mut self, keys: &[(u32, Bytes)]) {
        if self.is_empty()
            && keys.len() >= 64
            && let Ok(occupied) = u32::try_from(keys.len())
            && keys
                .windows(2)
                .all(|pair| pair[0].0.checked_add(1) == Some(pair[1].0))
        {
            self.sparse = HashMap::new();
            self.runs = Some(Box::new(PreKeyRuns::Single(PreKeyRun {
                first: keys[0].0,
                records: PreKeyRecords::Slices(
                    keys.iter().map(|(_, bytes)| Some(bytes.clone())).collect(),
                ),
                occupied,
            })));
            return;
        }

        // A distinct batch can overwrite at most the number of existing rows.
        // Exclude ids covered by the dense run before reserving the sparse map.
        if keys.windows(2).all(|pair| pair[0].0 < pair[1].0) {
            // A slice-backed run can only be installed into an empty table.
            // Later runs are packed, so only the first run can absorb overwrites.
            let sparse_keys = match self.runs().first() {
                Some(run) if matches!(&run.records, PreKeyRecords::Slices(_)) => keys
                    .iter()
                    .filter(|(id, _)| run.index(*id).is_none())
                    .count(),
                _ => keys.len(),
            };
            self.sparse
                .reserve(sparse_keys.saturating_sub(self.sparse.len()));
        }
        for (id, record) in keys {
            self.insert(*id, record.clone());
        }
    }

    fn remove(&mut self, id: u32) {
        if let Some((run, index)) = self.run_slot(id) {
            self.remove_slot(run, index);
        }
        self.sparse.remove(&id);
    }

    fn remove_slot(&mut self, run_index: usize, index: usize) {
        let run = &mut self.runs_mut()[run_index];
        let removed = match &mut run.records {
            PreKeyRecords::Slices(records) => records[index].take().is_some(),
            PreKeyRecords::Packed(records) => records.remove(index),
        };
        run.occupied -= u32::from(removed);
        if run.occupied == 0 {
            match self.runs.as_deref_mut() {
                Some(root @ PreKeyRuns::Multiple(_)) => {
                    if let PreKeyRuns::Multiple(runs) = root {
                        runs.remove(run_index);
                        if runs.len() == 1
                            && let Some(remaining) = runs.pop()
                        {
                            *root = PreKeyRuns::Single(remaining);
                        }
                    }
                }
                _ => self.runs = None,
            }
        } else if removed
            && let PreKeyRecords::Packed(records) = &mut run.records
            && run.occupied as usize == records.len() / 8
        {
            // A packed run only loses entries, so it crosses this threshold once.
            records.compact_sparse_payload();
        }
    }

    fn max_id(&self) -> u32 {
        let dense = self.runs().last().and_then(|run| {
            let index = match &run.records {
                PreKeyRecords::Slices(records) => records.iter().rposition(Option::is_some),
                PreKeyRecords::Packed(records) => records.last_present(),
            };
            index.map(|i| run.first + i as u32)
        });
        self.sparse.keys().copied().chain(dense).max().unwrap_or(0)
    }

    fn heap_bytes(&self) -> usize {
        table_bytes(&self.sparse)
            + self.sparse.values().map(Bytes::len).sum::<usize>()
            + self.runs.as_deref().map_or(0, |runs| {
                size_of::<PreKeyRuns>()
                    + match runs {
                        PreKeyRuns::Multiple(runs) => runs.capacity() * size_of::<PreKeyRun>(),
                        PreKeyRuns::Single(_) => 0,
                    }
            })
            + self
                .runs()
                .iter()
                .map(|run| match &run.records {
                    PreKeyRecords::Slices(records) => {
                        size_of_val(records.as_ref())
                            + records.iter().flatten().map(Bytes::len).sum::<usize>()
                    }
                    PreKeyRecords::Packed(records) => records.heap_bytes(),
                })
                .sum::<usize>()
    }
}

/// Key for the mutation-MAC store: `(collection_name, index_mac)`.
///
/// These buffers never grow in place, so boxed storage avoids a capacity
/// word per buffer while preserving arbitrary byte lengths.
#[derive(Eq, Hash, PartialEq)]
struct MutationMacKey {
    collection: Box<str>,
    index_mac: Box<[u8]>,
}

/// Hashes and compares exactly like [`MutationMacKey`] to satisfy
/// [`Equivalent`]. Lookups and removals allocate no temporary key.
#[derive(Hash)]
struct MutationMacKeyRef<'a> {
    collection: &'a str,
    index_mac: &'a [u8],
}

impl Equivalent<MutationMacKey> for MutationMacKeyRef<'_> {
    fn equivalent(&self, key: &MutationMacKey) -> bool {
        self.collection == key.collection.as_ref() && self.index_mac == key.index_mac.as_ref()
    }
}

type MutationMacMap = HbHashMap<MutationMacKey, Box<[u8]>, RandomState>;

/// Key for base-key collision detection: `(address, message_id)`.
#[derive(Eq, Hash, PartialEq)]
struct BaseKeyKey {
    address: String,
    message_id: String,
}

/// Borrowed lookup key for [`BaseKeyKey`]: same field hashes, full equality
/// (the [`Equivalent`] contract), so probes pay no allocation.
#[derive(Hash)]
struct BaseKeyKeyRef<'a> {
    address: &'a str,
    message_id: &'a str,
}

impl Equivalent<BaseKeyKey> for BaseKeyKeyRef<'_> {
    fn equivalent(&self, key: &BaseKeyKey) -> bool {
        self.address == key.address && self.message_id == key.message_id
    }
}

/// Stored msg-secret value: `(secret_bytes, expires_at_secs, message_ts_secs)`.
type MsgSecretRow = (MessageSecret, i64, i64);

#[cfg(target_pointer_width = "64")]
type MsgIdStorage = wacore_binary::CompactString;
#[cfg(not(target_pointer_width = "64"))]
type MsgIdStorage = Arc<str>;

#[derive(Eq, Hash, PartialEq)]
struct MsgSecretKey {
    chat: Arc<str>,
    sender: Arc<str>,
    msg_id: MsgIdStorage,
}

#[derive(Hash)]
struct MsgSecretKeyRef<'a> {
    chat: &'a str,
    sender: &'a str,
    msg_id: &'a str,
}

impl Equivalent<MsgSecretKey> for MsgSecretKeyRef<'_> {
    fn equivalent(&self, key: &MsgSecretKey) -> bool {
        self.chat == key.chat.as_ref()
            && self.sender == key.sender.as_ref()
            && self.msg_id == AsRef::<str>::as_ref(&key.msg_id)
    }
}

type MsgSecretMap = HbHashMap<MsgSecretKey, MsgSecretRow, RandomState>;

/// One logical secret, ignoring which sender alias a row was filed under.
/// Eviction groups by this so a message's aliases are kept or dropped together.
///
/// Only `msg_id` is hashed. A stanza id already names one message across the
/// account, so mixing `chat` into the hash buys no selectivity and doubles the
/// string hashing on a path that runs over every row of the cutoff's tie
/// bucket. `chat` still decides equality, so a collision stays correct.
#[derive(Eq, PartialEq)]
struct MsgGroupKey {
    chat: Arc<str>,
    msg_id: MsgIdStorage,
}

impl Hash for MsgGroupKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.msg_id.hash(state);
    }
}

struct MsgGroupKeyRef<'a> {
    chat: &'a str,
    msg_id: &'a str,
}

impl Hash for MsgGroupKeyRef<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.msg_id.hash(state);
    }
}

impl Equivalent<MsgGroupKey> for MsgGroupKeyRef<'_> {
    fn equivalent(&self, key: &MsgGroupKey) -> bool {
        self.chat == key.chat.as_ref() && self.msg_id == AsRef::<str>::as_ref(&key.msg_id)
    }
}

/// Materialized `regular` projections behind the one lazy pointer in
/// [`InMemoryState`]: the label projection and the prepared business
/// directory. Either can exist without the other (label commits never
/// touch the directory, directory commits never touch labels), so the
/// container is dropped only when both are absent. Labels are present
/// exactly when `sync_state` is `Some`, which every operation that
/// installs label rows also sets.
#[derive(Default)]
struct InMemoryRegularProjection {
    business_directory: Option<Box<[u8]>>,
    /// Materialized `label_edit` definitions from `regular`.
    chat_labels: HashMap<String, ChatLabel>,
    /// Materialized `(label_id, chat_jid) -> action_timestamp_ms` from `regular`.
    chat_label_memberships: HashMap<(String, String), Option<i64>>,
    /// `(version, complete)` for the materialized `regular` label projection.
    sync_state: Option<(u64, bool)>,
}

impl InMemoryRegularProjection {
    fn labels_present(&self) -> bool {
        self.sync_state.is_some()
    }

    fn is_empty(&self) -> bool {
        self.business_directory.is_none()
            && !self.labels_present()
            && self.chat_labels.is_empty()
            && self.chat_label_memberships.is_empty()
    }

    /// Release label rows and their table allocations, leaving any
    /// business directory untouched.
    fn clear_labels(&mut self) {
        self.chat_labels = HashMap::new();
        self.chat_label_memberships = HashMap::new();
        self.sync_state = None;
    }
}

#[derive(Default)]
struct InMemoryMessageSecrets {
    rows: MsgSecretMap,
    // Next length at which an eviction scan can find enough expiring rows.
    rescan_at: usize,
    // Ordinary secret writes should never allocate the WASA table header.
    #[allow(clippy::box_collection)]
    wasa_roots: Option<Box<HashMap<String, WasaRootState>>>,
}

impl InMemoryMessageSecrets {
    fn active_wasa_secret(&self, bot_jid: &str, state: &WasaRootState) -> Option<MessageSecret> {
        let active = state.active.as_ref()?;
        self.rows
            .get(&MsgSecretKeyRef {
                chat: bot_jid,
                sender: &active.sender_jid,
                msg_id: &active.root_id,
            })
            .map(|(secret, _, _)| *secret)
    }
}

/// Inner state protected by the mutex.
#[derive(Default)]
struct InMemoryKyberState {
    keys: HashMap<u32, KyberPreKeyRow>,
    next_id: u32,
    migrated: bool,
    set_plan: Option<KyberSetPlan>,
    /// Whether the SQLite kyber_state row would exist. A reservation or
    /// setting migration creates it (and wrapping next_id back to zero
    /// does not remove it); storing and removing the only key does not.
    /// The mobile-init guard reads this instead of the counter value.
    state_row: bool,
}

/// Stored device row with its verified account type paired in the
/// same map entry. The public record shape stays unchanged.
struct StoredDeviceList {
    record: DeviceListRecord,
    account_type: Option<ADVEncryptionType>,
}

#[derive(Default)]
struct GroupMetadataEntry {
    blob: Option<Vec<u8>>,
    retirement_token: Option<GroupRetirementToken>,
}

#[derive(Default)]
struct InMemoryState {
    // --- Signal ---
    identities: HashMap<String, IdentityKeyBytes>,
    sessions: HashMap<String, Bytes>,
    prekeys: PreKeyTable,
    // A device holds one or two signed prekeys (the current one and the one
    // being rotated out), so a Vec scanned by id is enough. It is 24 B
    // smaller than a HashMap, which pays for `kyber` below and keeps
    // `InMemoryState` from growing.
    signed_prekeys: Vec<(u32, Vec<u8>)>,
    sender_keys: HashMap<String, Vec<u8>>,
    /// Boxed so a client that never uploads Kyber keys pays one pointer.
    kyber: Option<Box<InMemoryKyberState>>,

    // --- AppSync ---
    /// The current key, then those it replaced, most recent first.
    sync_keys: HashMap<AppStateKeyId, (AppStateSyncKey, Vec<AppStateSyncKey>)>,
    latest_sync_key_id: Option<Box<[u8]>>,
    versions: HashMap<String, HashState>,
    /// Raw value MACs indexed by [`MutationMacKey`].
    mutation_macs: MutationMacMap,
    // One lazy pointer for every materialized `regular` projection
    // (labels and business directory), so sessions with neither pay the
    // same single pointer they paid for labels alone.
    regular: Option<Box<InMemoryRegularProjection>>,

    // --- Protocol ---
    /// Unified per-device sender key tracking: group_jid -> (device_jid -> has_key)
    sender_key_devices: HashMap<String, HashMap<String, bool>>,
    lid_mappings: HashMap<String, LidPnMappingEntry>,
    /// Reverse index: phone_number -> lid
    pn_to_lid: HashMap<String, String>,
    /// `(base_key, created_at)`; the timestamp is what the retention sweep
    /// prunes on, mirroring the SQLite column. `HbHashMap` (not `std`) so
    /// probes can borrow (`BaseKeyKeyRef`) instead of allocating a key.
    base_keys: HbHashMap<BaseKeyKey, (Vec<u8>, i64), RandomState>,
    /// Keyed by `Arc<str>`, shared with each record's own `user`.
    device_lists: HashMap<Arc<str>, StoredDeviceList>,
    /// Group metadata blobs plus typed retirement-intent state in one
    /// entry per group. Entries drop when both parts are empty, and blob
    /// and intent clearing stay independent.
    group_metadata: HashMap<String, GroupMetadataEntry>,
    tc_tokens: HashMap<String, TcTokenEntry>,
    sent_messages: HashMap<SentMessageKey, SentMessageEntry>,
    /// Pending inbound durability buffer keyed by (chat, sender, id).
    pending_inbound: HbHashMap<PendingInboundOwnedKey, PendingInboundEntry, RandomState>,

    // --- MsgSecret ---
    /// `expires_at = 0` means never expire; `message_ts = 0` means the parent
    /// event time is unknown. The keepalive cleanup prunes expired rows.
    message_secrets: Option<Box<InMemoryMessageSecrets>>,

    // --- Device ---
    device: Option<Device>,
    link_preview_settings: Option<Box<StoredLinkPreviewSettings>>,
}

impl InMemoryState {
    fn drop_regular_if_empty(&mut self) {
        if self
            .regular
            .as_deref()
            .is_some_and(InMemoryRegularProjection::is_empty)
        {
            self.regular = None;
        }
    }

    /// Clear only the label projection, dropping the shared container
    /// when no business directory remains.
    fn clear_labels(&mut self) {
        if let Some(proj) = self.regular.as_deref_mut() {
            proj.clear_labels();
        }
        self.drop_regular_if_empty();
    }

    fn business_directory(&self) -> Option<&[u8]> {
        self.regular
            .as_deref()
            .and_then(|proj| proj.business_directory.as_deref())
    }

    fn set_business_directory(&mut self, data: Box<[u8]>) {
        self.regular
            .get_or_insert_with(|| Box::new(InMemoryRegularProjection::default()))
            .business_directory = Some(data);
    }

    fn put_macs(&mut self, name: &str, rows: &[AppStateMutationMAC]) {
        for row in rows {
            self.mutation_macs.insert(
                MutationMacKey {
                    collection: name.into(),
                    index_mac: row.index_mac.as_slice().into(),
                },
                row.value_mac.as_slice().into(),
            );
        }
    }

    fn mutation_mac(&self, name: &str, index_mac: &[u8]) -> Option<AppStateValueMac> {
        self.mutation_macs
            .get(&MutationMacKeyRef {
                collection: name,
                index_mac,
            })
            .map(|mac| AppStateValueMac::from_vec(mac.to_vec()))
    }

    fn commit_snapshot_locked(
        &mut self,
        name: &str,
        state: HashState,
        prev: Option<&HashState>,
        mutation_macs: &[AppStateMutationMAC],
        label_commit: Option<LabelCommit<'_>>,
    ) {
        self.mutation_macs
            .retain(|k, _| k.collection.as_ref() != name);
        self.put_macs(name, mutation_macs);
        if label_commit.is_none() && name == crate::appstate::schemas::WAPatchName::Regular.as_str()
        {
            self.clear_labels();
        } else {
            apply_in_memory_label_commit(self, name, &state, prev, label_commit);
        }
        self.versions.insert(name.to_string(), state);
    }

    fn commit_patch_locked(
        &mut self,
        name: &str,
        state: HashState,
        prev: Option<&HashState>,
        removed_index_macs: &[AppStateIndexMac],
        added: &[AppStateMutationMAC],
        label_commit: Option<LabelCommit<'_>>,
    ) {
        apply_in_memory_label_commit(self, name, &state, prev, label_commit);
        self.versions.insert(name.to_string(), state);
        self.delete_macs(name, removed_index_macs);
        self.put_macs(name, added);
    }

    fn commit_version_locked(
        &mut self,
        name: &str,
        state: HashState,
        prev: Option<&HashState>,
        label_commit: Option<LabelCommit<'_>>,
    ) {
        apply_in_memory_label_commit(self, name, &state, prev, label_commit);
        self.versions.insert(name.to_string(), state);
    }

    fn delete_macs(&mut self, name: &str, keys: &[AppStateIndexMac]) {
        for index_mac in keys {
            self.mutation_macs.remove(&MutationMacKeyRef {
                collection: name,
                index_mac: index_mac.as_slice(),
            });
        }
    }

    #[cfg(test)]
    fn msg_secrets(&self) -> &MsgSecretMap {
        &self.message_secrets.as_deref().unwrap().rows
    }
}

/// Hard cap on retained sent messages, bounding memory regardless of the
/// configured retention window. Time-based pruning is the client's keepalive
/// sweep (`delete_expired_sent_messages`, driven by
/// `CacheConfig::sent_message_ttl_secs`, the single source of truth for the
/// time window); this cap only guards against a burst between sweeps.
const MAX_SENT_MESSAGES: usize = 4096;

/// Hard cap on retained message secrets, the `msg_secrets` counterpart of
/// [`MAX_SENT_MESSAGES`] and there for the same reason: time-based pruning
/// (`delete_expired_msg_secrets`, driven by the client's keepalive sweep)
/// cannot reclaim anything inside a session, because the default `Managed`
/// policy dates every row 30-90 days out. Without a cap the map is one row per
/// message for the life of the process.
///
/// That is a footprint bug specifically on wasm32, where the allocator never
/// returns pages: the table doubles by reallocation, so the old and the new
/// table are briefly live together, and the ~1.5x spike stays committed in
/// linear memory even after the rows are dropped. A 30k-message session
/// reallocated this table to 4.56 MiB (65536 buckets x 73 B) and committed
/// ~7 MiB it never gave back.
///
/// Sized at 2x [`MAX_SENT_MESSAGES`] and 2x the client's message-secret
/// write-behind high-water mark, so a burst that fills both still fits.
const MAX_MSG_SECRETS: usize = 8192;

/// One-shot parking point for settings saves under test. The save
/// applies its write, signals `entered`, then waits for `release`, so a
/// test can cancel the caller between the storage commit and the
/// manager-side publication that follows the save returning.
#[cfg(any(test, feature = "test-util"))]
pub struct LinkPreviewSettingsSaveGate {
    pub entered: event_listener::Event,
    pub release: event_listener::Event,
}

/// In-memory implementation of the full [`Backend`] trait.
///
/// Thread-safe and runtime-agnostic (uses [`async_lock::Mutex`]).
/// All data is ephemeral — it lives only as long as this struct.
pub struct InMemoryBackend {
    #[cfg(feature = "instance-clock")]
    clock: Option<Arc<dyn crate::time::Clock>>,
    state: Mutex<InMemoryState>,
    next_device_id: AtomicI32,
    #[cfg(any(test, feature = "test-util"))]
    fail_pending_delete: AtomicU32,
    #[cfg(any(test, feature = "test-util"))]
    fail_pending_replace_after_commit: AtomicBool,
    #[cfg(any(test, feature = "test-util"))]
    skip_pending_delete_failures: AtomicU32,
    #[cfg(any(test, feature = "test-util"))]
    pending_delete_gate: std::sync::Mutex<Option<Arc<async_lock::Barrier>>>,
    #[cfg(any(test, feature = "test-util"))]
    link_preview_settings_save_gate: std::sync::Mutex<Option<Arc<LinkPreviewSettingsSaveGate>>>,
    #[cfg(any(test, feature = "test-util"))]
    link_preview_settings_load_gate: std::sync::Mutex<Option<Arc<LinkPreviewSettingsSaveGate>>>,
    /// Count of `put_sessions_batch` calls. Test hook (see `test-util`): lets a
    /// harness prove receive-path flush coalescing (N receives collapse to fewer
    /// batch writes). Gated so normal builds carry neither the field nor the
    /// per-call bookkeeping.
    #[cfg(any(test, feature = "test-util"))]
    session_batch_writes: AtomicU32,
    /// Counts of single vs batch identity writes, for the batch
    /// persistence tests in this crate. `cfg(test)` only, unlike the
    /// `test-util` hooks around it: nothing outside wacore's own tests
    /// reads them, and a retained counter in the bench harness build
    /// would cost Connected-retention bytes for no signal.
    #[cfg(test)]
    identity_single_writes: AtomicU32,
    #[cfg(test)]
    identity_batch_writes: AtomicU32,
    /// Count of `put_sender_keys_batch` calls. Test hook for sender-key lease
    /// boundaries; absent from normal builds.
    #[cfg(any(test, feature = "test-util"))]
    sender_key_batch_writes: AtomicU32,
    /// When set, `put_sessions_batch` fails. Test hook (see `test-util`): lets a
    /// harness prove the send path aborts (and never hits the wire) when the
    /// ratchet advance cannot be persisted.
    #[cfg(any(test, feature = "test-util"))]
    fail_session_writes: AtomicBool,
    /// If set, write this many session rows then fail the batch. Test hook for
    /// retrying a backend that reports an error after partial progress.
    #[cfg(any(test, feature = "test-util"))]
    fail_session_after: AtomicUsize,
    /// When set, `put_sender_keys_batch` fails. Test hook: the sender-key
    /// counterpart of `fail_session_writes` (wire gate must survive a failed
    /// flush).
    #[cfg(any(test, feature = "test-util"))]
    fail_sender_key_writes: AtomicBool,
    #[cfg(any(test, feature = "test-util"))]
    fail_sender_key_reads: AtomicBool,
    /// Test hooks parking the next `load_signed_prekey` or `get_version`
    /// on a barrier (one slot each in `TestReadGates`). The signed-prekey
    /// gate lets a harness promote a rotated key while a lookup is
    /// already in flight, which is the window a caller's re-read exists
    /// to close. The version gate lets a harness retire a connection
    /// while a batch is between its scope check and its send, which is
    /// the window the bound-send checks exist to close. Both share this
    /// one boxed slot: arming allocates, but the unarmed hooks cost the
    /// single mutex the signed-prekey hook already had, so the retained
    /// layout does not grow.
    #[cfg(any(test, feature = "test-util"))]
    read_gates: std::sync::Mutex<Option<Box<TestReadGates>>>,
}

/// Armed read gates behind `InMemoryBackend::read_gates`. Allocated only
/// when a harness arms one, so the unarmed backend carries no gate bytes
/// beyond the slot pointer inside its mutex.
#[cfg(any(test, feature = "test-util"))]
#[derive(Default)]
struct TestReadGates {
    signed_prekey: Option<Arc<async_lock::Barrier>>,
    version: Option<TestVersionGate>,
}

/// A version-read gate. `name` restricts it to one collection. `skips`
/// lets that many matching reads through first, so a harness can park a
/// later read (a page-two request construction) instead of the first
/// matching read it arms behind (page-one application).
#[cfg(any(test, feature = "test-util"))]
struct TestVersionGate {
    name: Option<String>,
    skips: usize,
    barrier: Arc<async_lock::Barrier>,
}

impl InMemoryBackend {
    fn apply_device_list(
        state: &mut InMemoryState,
        record: DeviceListRecord,
        update: DeviceAccountTypeUpdate,
    ) -> Option<DeviceRegistryChange> {
        let slot = state.device_lists.entry(Arc::clone(&record.user));
        let old = match &slot {
            std::collections::hash_map::Entry::Occupied(row) => Some(row.get()),
            std::collections::hash_map::Entry::Vacant(_) => None,
        };
        let account_type = match update {
            DeviceAccountTypeUpdate::Preserve => old.and_then(|row| row.account_type),
            DeviceAccountTypeUpdate::Store(value) => Some(value),
            DeviceAccountTypeUpdate::Clear => None,
        };
        if old.is_some_and(|old| old.record == record && old.account_type == account_type) {
            return None;
        }
        let change = DeviceRegistryChange::Stored {
            record: record.clone(),
            account_type,
        };
        slot.insert_entry(StoredDeviceList {
            record,
            account_type,
        });
        Some(change)
    }

    async fn insert_sent_message(
        &self,
        chat_jid: &str,
        message_id: &str,
        payload: &[u8],
        timestamp: i64,
    ) -> Result<()> {
        let mut s = self.state.lock().await;

        // Memory bound only: when the map hits the cap, drop the oldest entries
        // (by timestamp) down to 3/4 of it so this scan amortizes across many
        // inserts. Time-based pruning is the caller's keepalive sweep.
        //
        // Only the timestamps are collected: cloning every key to sort them
        // allocated two Strings per retained entry on each eviction (4096 keys
        // per 1024 inserts under load) while holding the state lock, which
        // showed up both as per-message churn and as a latency spike.
        // `select_nth_unstable` finds the cutoff in O(n) without ordering the
        // rest, then two passes apply it: everything strictly older goes, and
        // the cutoff's own bucket tops the removal up to the exact count. The
        // split is what keeps the policy oldest-first, since map iteration
        // order is arbitrary and a single pass could evict an entry AT the
        // cutoff while keeping one below it. The exact count matters because a
        // flood puts every entry in the same second: with one bucket for the
        // whole map, dropping all of "timestamp <= cutoff" would clear it.
        if s.sent_messages.len() >= MAX_SENT_MESSAGES {
            let target = MAX_SENT_MESSAGES * 3 / 4;
            let drop_count = s.sent_messages.len().saturating_sub(target);
            if drop_count > 0 {
                let mut ages: Vec<i64> = s.sent_messages.values().map(|e| e.timestamp).collect();
                let (_, &mut cutoff, _) = ages.select_nth_unstable(drop_count - 1);
                let mut removed = 0usize;
                s.sent_messages.retain(|_, e| {
                    if e.timestamp < cutoff {
                        removed += 1;
                        false
                    } else {
                        true
                    }
                });
                let mut remaining = drop_count.saturating_sub(removed);
                if remaining > 0 {
                    s.sent_messages.retain(|_, e| {
                        if remaining > 0 && e.timestamp == cutoff {
                            remaining -= 1;
                            false
                        } else {
                            true
                        }
                    });
                }
            }
        }

        s.sent_messages.insert(
            (chat_jid.to_string(), message_id.to_string()),
            SentMessageEntry {
                payload: payload.to_vec(),
                timestamp,
            },
        );
        Ok(())
    }

    #[cfg(feature = "instance-clock")]
    pub fn with_clock(mut self, clock: Arc<dyn crate::time::Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    fn wall_time_secs(&self) -> i64 {
        #[cfg(feature = "instance-clock")]
        if let Some(clock) = &self.clock {
            return clock.wall_time_millis() / 1000;
        }
        crate::time::now_secs()
    }

    /// Report an error after the next conditional replacement became visible.
    #[cfg(any(test, feature = "test-util"))]
    pub fn fail_next_pending_replace_after_commit(&self) {
        self.fail_pending_replace_after_commit
            .store(true, Ordering::Relaxed);
    }
    /// Inject a conditional-delete error before or after applying it.
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_fail_pending_delete(&self, after_commit: Option<bool>) {
        self.fail_pending_delete.store(
            after_commit.map_or(0, |after| if after { 2 } else { 1 }),
            Ordering::Relaxed,
        );
    }

    /// Allow a prefix of conditional deletes before injecting an error.
    #[cfg(any(test, feature = "test-util"))]
    pub fn skip_pending_delete_failures(&self, count: u32) {
        self.skip_pending_delete_failures
            .store(count, Ordering::Relaxed);
    }

    /// Fail one conditional delete, then allow the remaining batch to progress.
    #[cfg(any(test, feature = "test-util"))]
    pub fn fail_one_pending_delete(&self, prefix: u32, after_commit: bool) {
        self.skip_pending_delete_failures(prefix);
        self.fail_pending_delete
            .store(if after_commit { 5 } else { 4 }, Ordering::Relaxed);
    }

    /// Park a conditional delete after allowing the specified prefix.
    #[cfg(any(test, feature = "test-util"))]
    pub fn park_pending_delete(&self, prefix: u32, gate: Arc<async_lock::Barrier>) {
        *self
            .pending_delete_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(gate);
        self.skip_pending_delete_failures(prefix);
        self.fail_pending_delete.store(3, Ordering::Relaxed);
    }

    /// Park the next settings save after it applies, so a test can
    /// hold one writer between its storage commit and its return
    /// while another writer attempts to run.
    #[cfg(any(test, feature = "test-util"))]
    pub fn park_link_preview_settings_save(&self, gate: Arc<LinkPreviewSettingsSaveGate>) {
        *self
            .link_preview_settings_save_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(gate);
    }

    /// Park the next settings load after it reads, so a test can
    /// cancel a reload while it is still in flight.
    #[cfg(any(test, feature = "test-util"))]
    pub fn park_link_preview_settings_load(&self, gate: Arc<LinkPreviewSettingsSaveGate>) {
        *self
            .link_preview_settings_load_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(gate);
    }

    /// Create a new, empty in-memory store.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(InMemoryState::default()),
            #[cfg(feature = "instance-clock")]
            clock: None,
            #[cfg(any(test, feature = "test-util"))]
            fail_pending_delete: AtomicU32::new(0),
            #[cfg(any(test, feature = "test-util"))]
            fail_pending_replace_after_commit: AtomicBool::new(false),
            #[cfg(any(test, feature = "test-util"))]
            skip_pending_delete_failures: AtomicU32::new(0),
            #[cfg(any(test, feature = "test-util"))]
            pending_delete_gate: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "test-util"))]
            link_preview_settings_save_gate: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "test-util"))]
            link_preview_settings_load_gate: std::sync::Mutex::new(None),
            next_device_id: AtomicI32::new(1),
            #[cfg(any(test, feature = "test-util"))]
            session_batch_writes: AtomicU32::new(0),
            #[cfg(test)]
            identity_single_writes: AtomicU32::new(0),
            #[cfg(test)]
            identity_batch_writes: AtomicU32::new(0),
            #[cfg(any(test, feature = "test-util"))]
            sender_key_batch_writes: AtomicU32::new(0),
            #[cfg(any(test, feature = "test-util"))]
            fail_session_writes: AtomicBool::new(false),
            #[cfg(any(test, feature = "test-util"))]
            fail_session_after: AtomicUsize::new(usize::MAX),
            #[cfg(any(test, feature = "test-util"))]
            fail_sender_key_writes: AtomicBool::new(false),
            #[cfg(any(test, feature = "test-util"))]
            fail_sender_key_reads: AtomicBool::new(false),
            #[cfg(any(test, feature = "test-util"))]
            read_gates: std::sync::Mutex::new(None),
        }
    }

    /// Number of `put_sessions_batch` attempts since construction, including
    /// injected failures.
    #[cfg(any(test, feature = "test-util"))]
    pub fn session_batch_write_count(&self) -> u32 {
        self.session_batch_writes.load(Ordering::Relaxed)
    }

    /// Number of `put_identity` calls since construction.
    #[cfg(test)]
    pub fn identity_single_write_count(&self) -> u32 {
        self.identity_single_writes.load(Ordering::Relaxed)
    }

    /// Number of `put_identities_batch` calls since construction.
    #[cfg(test)]
    pub fn identity_batch_write_count(&self) -> u32 {
        self.identity_batch_writes.load(Ordering::Relaxed)
    }

    /// Number of `put_sender_keys_batch` attempts since construction, including
    /// injected failures.
    #[cfg(any(test, feature = "test-util"))]
    pub fn sender_key_batch_write_count(&self) -> u32 {
        self.sender_key_batch_writes.load(Ordering::Relaxed)
    }

    /// Make every subsequent `put_sessions_batch` fail (or stop failing).
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_fail_session_writes(&self, fail: bool) {
        self.fail_session_writes.store(fail, Ordering::Relaxed);
    }

    /// Write `prefix` rows from the next session batch, then return an error.
    /// Pass `None` to disable the partial-progress fault.
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_fail_session_after_prefix(&self, prefix: Option<usize>) {
        self.fail_session_after
            .store(prefix.unwrap_or(usize::MAX), Ordering::Relaxed);
    }

    /// Make every subsequent `put_sender_keys_batch` fail (or stop failing).
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_fail_sender_key_writes(&self, fail: bool) {
        self.fail_sender_key_writes.store(fail, Ordering::Relaxed);
    }

    #[cfg(any(test, feature = "test-util"))]
    /// Inject errors in backend sender-key reads; cached keys are unaffected.
    pub fn set_fail_sender_key_reads(&self, fail: bool) {
        self.fail_sender_key_reads.store(fail, Ordering::Relaxed);
    }

    #[cfg(any(test, feature = "test-util"))]
    fn take_read_gate(
        &self,
        take: impl FnOnce(&mut TestReadGates) -> Option<Arc<async_lock::Barrier>>,
    ) -> Option<Arc<async_lock::Barrier>> {
        let mut slot = self
            .read_gates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let gates = slot.as_deref_mut()?;
        let gate = take(gates);
        if gates.signed_prekey.is_none() && gates.version.is_none() {
            *slot = None;
        }
        gate
    }

    /// Park the next `load_signed_prekey` on `gate`, which it waits on twice:
    /// once to signal it has arrived, once to be released.
    #[cfg(any(test, feature = "test-util"))]
    pub fn gate_next_signed_prekey_read(&self, gate: Arc<async_lock::Barrier>) {
        let mut gates = self
            .read_gates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        gates.get_or_insert_default().signed_prekey = Some(gate);
    }

    /// Park the next `get_version` on `gate`, which it waits on twice:
    /// once to signal it has arrived, once to be released.
    #[cfg(any(test, feature = "test-util"))]
    pub fn gate_next_version_read(&self, gate: Arc<async_lock::Barrier>) {
        self.gate_version_read_after(None, 0, gate);
    }

    /// Park the version read for `name` after `skips` matching reads
    /// have passed. `None` matches every collection.
    #[cfg(any(test, feature = "test-util"))]
    pub fn gate_version_read_after(
        &self,
        name: Option<&str>,
        skips: usize,
        gate: Arc<async_lock::Barrier>,
    ) {
        let mut gates = self
            .read_gates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        gates.get_or_insert_default().version = Some(TestVersionGate {
            name: name.map(str::to_owned),
            skips,
            barrier: gate,
        });
    }

    /// Lets recovery tests remove only the state needed to trigger a key request.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn remove_sync_key_for_test(&self, key_id: &AppStateKeyId) -> bool {
        self.state.lock().await.sync_keys.remove(key_id).is_some()
    }

    /// Keeps readiness failures attributable without exposing key material.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn sync_key_count_for_test(&self) -> usize {
        self.state.lock().await.sync_keys.len()
    }
}

impl Default for InMemoryBackend {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// SignalStore
// ---------------------------------------------------------------------------

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl SignalStore for InMemoryBackend {
    async fn put_identity(&self, address: &str, key: IdentityKeyBytes) -> Result<()> {
        #[cfg(test)]
        self.identity_single_writes.fetch_add(1, Ordering::Relaxed);
        self.state
            .lock()
            .await
            .identities
            .insert(address.to_string(), key);
        Ok(())
    }

    /// One lock acquisition for the whole batch instead of one per anchor.
    async fn put_identities_batch(
        &self,
        identities: &[(Arc<str>, IdentityKeyBytes)],
    ) -> Result<()> {
        #[cfg(test)]
        self.identity_batch_writes.fetch_add(1, Ordering::Relaxed);
        let mut state = self.state.lock().await;
        for (address, key) in identities {
            state.identities.insert(address.to_string(), *key);
        }
        Ok(())
    }

    async fn load_identity(&self, address: &str) -> Result<Option<IdentityKeyBytes>> {
        Ok(self.state.lock().await.identities.get(address).copied())
    }

    async fn load_identities_batch(
        &self,
        addresses: &[Arc<str>],
    ) -> Result<Option<Vec<(Arc<str>, IdentityKeyBytes)>>> {
        let state = self.state.lock().await;
        Ok(Some(
            addresses
                .iter()
                .filter_map(|address| {
                    state
                        .identities
                        .get(address.as_ref())
                        .map(|key| (address.clone(), *key))
                })
                .collect(),
        ))
    }

    async fn delete_identity(&self, address: &str) -> Result<()> {
        self.state.lock().await.identities.remove(address);
        Ok(())
    }

    async fn get_session(&self, address: &str) -> Result<Option<Bytes>> {
        Ok(self.state.lock().await.sessions.get(address).cloned())
    }

    /// One lock acquisition for the whole fan-out instead of one per device.
    /// Returns only the addresses that exist, like the default.
    async fn get_sessions_batch(&self, addresses: &[Arc<str>]) -> Result<Vec<(Arc<str>, Bytes)>> {
        let state = self.state.lock().await;
        let mut result = Vec::with_capacity(addresses.len());
        for address in addresses {
            if let Some(session) = state.sessions.get(address.as_ref()) {
                result.push((address.clone(), session.clone()));
            }
        }
        Ok(result)
    }

    async fn put_session(&self, address: &str, session: &[u8]) -> Result<()> {
        self.state
            .lock()
            .await
            .sessions
            .insert(address.to_string(), Bytes::copy_from_slice(session));
        Ok(())
    }

    async fn put_sessions_batch(&self, sessions: &[(Arc<str>, Bytes)]) -> Result<()> {
        #[cfg(any(test, feature = "test-util"))]
        {
            self.session_batch_writes.fetch_add(1, Ordering::Relaxed);
            if self.fail_session_writes.load(Ordering::Relaxed) {
                return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                    "put_sessions_batch failing (test hook)",
                )));
            }
        }
        let mut state = self.state.lock().await;
        state.sessions.reserve(sessions.len());
        for (index, (address, session)) in sessions.iter().enumerate() {
            #[cfg(any(test, feature = "test-util"))]
            {
                if index >= self.fail_session_after.load(Ordering::Relaxed) {
                    return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                        "put_sessions_batch failed after partial progress (test hook)",
                    )));
                }
            }
            if let Some(stored) = state.sessions.get_mut(address.as_ref()) {
                *stored = session.clone();
            } else {
                state.sessions.insert(address.to_string(), session.clone());
            }
            let _ = index;
        }
        Ok(())
    }

    fn supports_atomic_kyber_retirement(&self) -> bool {
        true
    }

    async fn put_sessions_and_retire_kyber_prekeys(
        &self,
        sessions: &[(Arc<str>, Bytes)],
        consumed: &[u32],
    ) -> Result<()> {
        #[cfg(any(test, feature = "test-util"))]
        if self.fail_session_writes.load(Ordering::Relaxed)
            || self.fail_session_after.load(Ordering::Relaxed) < sessions.len()
        {
            return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                "atomic session and Kyber write failing (test hook)",
            )));
        }
        let mut state = self.state.lock().await;
        for (address, session) in sessions {
            state.sessions.insert(address.to_string(), session.clone());
        }
        if let Some(kyber) = state.kyber.as_mut() {
            for id in consumed {
                if kyber
                    .keys
                    .get(id)
                    .is_some_and(|key| key.kind == KyberKeyKind::OneTime)
                {
                    kyber.keys.remove(id);
                }
            }
        }
        Ok(())
    }

    async fn has_session(&self, address: &str) -> Result<bool> {
        Ok(self.state.lock().await.sessions.contains_key(address))
    }

    async fn has_signal_state_for_user(&self, user: &str) -> Result<bool> {
        fn matches(addr: &str, user: &str) -> bool {
            addr.strip_prefix(user)
                .is_some_and(|rest| rest.starts_with('@') || rest.starts_with(':'))
        }
        let state = self.state.lock().await;
        Ok(state.sessions.keys().any(|k| matches(k, user))
            || state.identities.keys().any(|k| matches(k, user)))
    }

    async fn delete_session(&self, address: &str) -> Result<()> {
        self.state.lock().await.sessions.remove(address);
        Ok(())
    }

    /// Merge orphaned session, identity and sender-key tracking addresses.
    async fn get_signal_addresses_for_user(&self, user: &str) -> Result<Vec<Arc<str>>> {
        let state = self.state.lock().await;
        let addresses: HbHashSet<&str, RandomState> = state
            .sessions
            .keys()
            .chain(state.identities.keys())
            .chain(
                state
                    .sender_key_devices
                    .values()
                    .flat_map(|devices| devices.keys()),
            )
            .filter(|address| {
                address
                    .strip_prefix(user)
                    .is_some_and(|rest| rest.starts_with('@') || rest.starts_with(':'))
            })
            .map(|address| address.as_str())
            .collect();
        Ok(addresses.into_iter().map(Arc::from).collect())
    }

    async fn store_prekey(
        &self,
        id: u32,
        record: &[u8],
        _uploaded: PreKeyUploadState,
    ) -> Result<()> {
        self.state
            .lock()
            .await
            .prekeys
            .insert(id, Bytes::copy_from_slice(record));
        Ok(())
    }

    async fn mark_prekeys_uploaded(&self, _ids: &[u32]) -> Result<()> {
        // The in-memory store does not track the uploaded flag (see
        // store_prekey); the contract that matters is NOT resurrecting
        // deleted rows, which a no-op trivially satisfies.
        Ok(())
    }

    async fn store_prekeys_batch(
        &self,
        keys: &[(u32, Bytes)],
        _uploaded: PreKeyUploadState,
    ) -> Result<()> {
        self.state.lock().await.prekeys.insert_batch(keys);
        Ok(())
    }

    async fn store_packed_prekeys(
        &self,
        keys: PackedPreKeys,
        _uploaded: PreKeyUploadState,
    ) -> Result<()> {
        self.state.lock().await.prekeys.insert_packed(keys);
        Ok(())
    }

    async fn load_prekey(&self, id: u32) -> Result<Option<Bytes>> {
        Ok(self.state.lock().await.prekeys.get(id))
    }

    async fn load_prekeys_batch(&self, ids: &[u32]) -> Result<Vec<(u32, Bytes)>> {
        let state = self.state.lock().await;
        let mut result = Vec::with_capacity(ids.len());
        for &id in ids {
            if let Some(entry) = state.prekeys.get(id) {
                result.push((id, entry));
            }
        }
        Ok(result)
    }

    async fn remove_prekey(&self, id: u32) -> Result<()> {
        self.state.lock().await.prekeys.remove(id);
        Ok(())
    }

    async fn get_max_prekey_id(&self) -> Result<u32> {
        Ok(self.state.lock().await.prekeys.max_id())
    }

    async fn store_signed_prekey(&self, id: u32, record: &[u8]) -> Result<()> {
        let mut state = self.state.lock().await;
        match state.signed_prekeys.iter_mut().find(|(key, _)| *key == id) {
            Some((_, stored)) => *stored = record.to_vec(),
            None => state.signed_prekeys.push((id, record.to_vec())),
        }
        Ok(())
    }

    async fn load_signed_prekey(&self, id: u32) -> Result<Option<Vec<u8>>> {
        #[cfg(any(test, feature = "test-util"))]
        if let Some(gate) = self.take_read_gate(|gates| gates.signed_prekey.take()) {
            gate.wait().await;
            gate.wait().await;
        }
        Ok(self
            .state
            .lock()
            .await
            .signed_prekeys
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, record)| record.clone()))
    }

    async fn load_all_signed_prekeys(&self) -> Result<Vec<(u32, Vec<u8>)>> {
        Ok(self.state.lock().await.signed_prekeys.clone())
    }

    async fn remove_signed_prekey(&self, id: u32) -> Result<()> {
        self.state
            .lock()
            .await
            .signed_prekeys
            .retain(|(key, _)| *key != id);
        Ok(())
    }

    async fn put_sender_key(&self, address: &str, record: &[u8]) -> Result<()> {
        #[cfg(any(test, feature = "test-util"))]
        if self.fail_sender_key_writes.load(Ordering::Relaxed) {
            return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                "put_sender_key failing (test hook)",
            )));
        }
        self.state
            .lock()
            .await
            .sender_keys
            .insert(address.to_string(), record.to_vec());
        Ok(())
    }

    async fn put_sender_keys_batch(&self, sender_keys: &[(Arc<str>, Bytes)]) -> Result<()> {
        #[cfg(any(test, feature = "test-util"))]
        {
            self.sender_key_batch_writes.fetch_add(1, Ordering::Relaxed);
            if self.fail_sender_key_writes.load(Ordering::Relaxed) {
                return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                    "put_sender_keys_batch failing (test hook)",
                )));
            }
        }
        let mut state = self.state.lock().await;
        state.sender_keys.reserve(sender_keys.len());
        for (address, record) in sender_keys {
            if let Some(stored) = state.sender_keys.get_mut(address.as_ref()) {
                stored.clear();
                stored.extend_from_slice(record);
            } else {
                state
                    .sender_keys
                    .insert(address.to_string(), record.to_vec());
            }
        }
        Ok(())
    }

    async fn get_sender_key(&self, address: &str) -> Result<Option<Vec<u8>>> {
        #[cfg(any(test, feature = "test-util"))]
        if self.fail_sender_key_reads.load(Ordering::Relaxed) {
            return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                "injected sender-key read failure",
            )));
        }
        Ok(self.state.lock().await.sender_keys.get(address).cloned())
    }

    async fn delete_sender_key(&self, address: &str) -> Result<()> {
        self.state.lock().await.sender_keys.remove(address);
        Ok(())
    }

    fn supports_kyber_prekeys(&self) -> bool {
        true
    }

    async fn store_kyber_prekeys(&self, keys: &[KyberPreKeyRow]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let conflict = |id: u32| {
            crate::store::error::StoreError::Io(std::io::Error::other(format!(
                "kyber prekey id {id} is still in use"
            )))
        };
        // Check every key, against the store and against the rest of the
        // batch, before inserting any, so a conflict stores nothing. SQLite
        // rejects the same batch through its transaction.
        let mut incoming = HashMap::<u32, &Bytes>::with_capacity(keys.len());
        for key in keys {
            if let Some(previous) = incoming.insert(key.id, &key.record)
                && previous != &key.record
            {
                return Err(conflict(key.id));
            }
        }
        let mut state = self.state.lock().await;
        let kyber = state.kyber.get_or_insert_with(Default::default);
        for key in keys {
            if let Some(existing) = kyber.keys.get(&key.id)
                && existing.record != key.record
            {
                return Err(conflict(key.id));
            }
        }
        for key in keys {
            kyber.keys.entry(key.id).or_insert_with(|| KyberPreKeyRow {
                upload_state: PreKeyUploadState::Pending,
                ..key.clone()
            });
        }
        Ok(())
    }

    async fn load_kyber_prekey(&self, id: u32) -> Result<Option<KyberPreKeyRow>> {
        let state = self.state.lock().await;
        Ok(state.kyber.as_ref().and_then(|k| k.keys.get(&id).cloned()))
    }

    async fn mark_kyber_prekeys_uploaded(&self, ids: &[u32]) -> Result<()> {
        let mut state = self.state.lock().await;
        if let Some(kyber) = state.kyber.as_mut() {
            for id in ids {
                if let Some(key) = kyber.keys.get_mut(id) {
                    key.upload_state = PreKeyUploadState::Uploaded;
                }
            }
        }
        Ok(())
    }

    async fn remove_kyber_prekeys(&self, ids: &[u32]) -> Result<()> {
        let mut state = self.state.lock().await;
        if let Some(kyber) = state.kyber.as_mut() {
            for id in ids {
                kyber.keys.remove(id);
            }
        }
        Ok(())
    }

    async fn load_latest_kyber_last_resort(
        &self,
        uploaded: PreKeyUploadState,
    ) -> Result<Option<KyberPreKeyRow>> {
        let state = self.state.lock().await;
        Ok(state.kyber.as_ref().and_then(|kyber| {
            kyber
                .keys
                .values()
                .filter(|key| key.kind == KyberKeyKind::LastResort && key.upload_state == uploaded)
                .max_by_key(|key| (key.created_at_ms, key.id))
                .cloned()
        }))
    }

    async fn reserve_kyber_prekey_ids(&self, count: u32) -> Result<u32> {
        let limit = wacore_libsignal::protocol::KYBER_PRE_KEY_ID_LIMIT;
        if count == 0 || count >= limit {
            return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                format!("invalid kyber prekey reservation size {count}"),
            )));
        }
        let mut state = self.state.lock().await;
        let kyber = state.kyber.get_or_insert_with(Default::default);
        kyber.state_row = true;
        let start = if kyber.next_id == 0 { 1 } else { kyber.next_id };
        kyber.next_id = (start + count) % limit;
        Ok(start)
    }

    async fn load_kyber_set_plan(&self) -> Result<Option<KyberSetPlan>> {
        Ok(self
            .state
            .lock()
            .await
            .kyber
            .as_ref()
            .and_then(|kyber| kyber.set_plan))
    }

    async fn set_kyber_set_plan(&self, plan: Option<KyberSetPlan>) -> Result<()> {
        let mut state = self.state.lock().await;
        match plan {
            Some(plan) => {
                // The SQLite update requires the reservation's state row
                // and creates nothing without it. Mirror that here: a
                // key-only box is not a row either.
                match state.kyber.as_mut() {
                    Some(kyber) if kyber.state_row => {
                        kyber.set_plan = Some(plan);
                        Ok(())
                    }
                    _ => Err(crate::store::error::StoreError::Io(std::io::Error::from(
                        std::io::ErrorKind::NotFound,
                    ))),
                }
            }
            None => {
                if let Some(kyber) = state.kyber.as_mut() {
                    kyber.set_plan = None;
                }
                Ok(())
            }
        }
    }

    async fn load_pq_migrated(&self) -> Result<bool> {
        let state = self.state.lock().await;
        Ok(state.kyber.as_ref().is_some_and(|kyber| kyber.migrated))
    }

    async fn set_pq_migrated(&self, migrated: bool) -> Result<()> {
        let mut state = self.state.lock().await;
        // Every classic SET clears the flag; a store that never held Kyber
        // state needs no allocation to record "not migrated".
        match state.kyber.as_mut() {
            Some(kyber) => {
                kyber.migrated = migrated;
                kyber.set_plan = None;
                if migrated {
                    kyber.state_row = true;
                }
            }
            None if migrated => {
                state.kyber = Some(Box::new(InMemoryKyberState {
                    migrated,
                    state_row: true,
                    ..Default::default()
                }));
            }
            None => {}
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// AppSyncStore
// ---------------------------------------------------------------------------

fn apply_in_memory_label_commit(
    s: &mut InMemoryState,
    name: &str,
    state: &HashState,
    prev_version: Option<&HashState>,
    commit: Option<LabelCommit<'_>>,
) {
    let Some(commit) = commit else {
        return;
    };
    if name != crate::appstate::schemas::WAPatchName::Regular.as_str() {
        return;
    }
    let fresh_genesis = prev_version.is_none_or(|prev| prev.version == 0 && prev.hash.is_zero());
    if commit.replace || fresh_genesis {
        if let Some(proj) = s.regular.as_deref_mut() {
            proj.chat_labels.clear();
            proj.chat_label_memberships.clear();
            proj.sync_state = None;
        }
    } else if s
        .regular
        .as_deref()
        .and_then(|proj| proj.sync_state.map(|(version, _)| version))
        != prev_version.map(|prev| prev.version)
    {
        s.clear_labels();
        return;
    }
    let proj = s
        .regular
        .get_or_insert_with(|| Box::new(InMemoryRegularProjection::default()));
    for op in commit.ops {
        match op {
            LabelMutationOp::UpsertLabel(label) => {
                let mut merged = label.clone();
                if merged.order_index.is_none()
                    && let Some(prev) = proj.chat_labels.get(&merged.id)
                {
                    merged.order_index = prev.order_index;
                }
                proj.chat_labels.insert(merged.id.clone(), merged);
            }
            LabelMutationOp::DeleteLabel { label_id } => {
                proj.chat_labels.remove(label_id);
                proj.chat_label_memberships
                    .retain(|(lid, _), _| lid != label_id);
            }
            LabelMutationOp::UpsertMembership(membership) => {
                proj.chat_label_memberships.insert(
                    (membership.label_id.clone(), membership.chat_jid.to_string()),
                    membership.action_timestamp_ms,
                );
            }
            LabelMutationOp::RemoveMembership { label_id, chat_jid } => {
                proj.chat_label_memberships
                    .remove(&(label_id.clone(), chat_jid.to_string()));
            }
        }
    }
    proj.sync_state = Some((
        state.version,
        state.bootstrap.is_complete() && !state.mac_trust.is_mismatch_fatal(),
    ));
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl AppSyncStore for InMemoryBackend {
    async fn read_business_directory(&self) -> Result<Option<Vec<u8>>> {
        Ok(self
            .state
            .lock()
            .await
            .business_directory()
            .map(<[u8]>::to_vec))
    }

    async fn replace_business_directory_if_match(
        &self,
        expected: &[u8],
        replacement: &[u8],
    ) -> Result<bool> {
        let mut state = self.state.lock().await;
        if state
            .business_directory()
            .is_some_and(|current| current == expected)
        {
            state.set_business_directory(replacement.into());
            Ok(true)
        } else {
            Ok(false)
        }
    }
    async fn get_sync_key(&self, key_id: &AppStateKeyId) -> Result<Option<AppStateSyncKey>> {
        let state = self.state.lock().await;
        Ok(state.sync_keys.get(key_id).map(|(key, _)| key.clone()))
    }

    async fn get_replaced_sync_keys(&self, key_id: &AppStateKeyId) -> Result<Vec<AppStateSyncKey>> {
        let state = self.state.lock().await;
        Ok(state
            .sync_keys
            .get(key_id)
            .map(|(_, replaced)| replaced.clone())
            .unwrap_or_default())
    }

    async fn set_sync_key(&self, key_id: &AppStateKeyId, key: AppStateSyncKey) -> Result<()> {
        let mut s = self.state.lock().await;
        let replaced = s
            .sync_keys
            .remove(key_id)
            .map(|(current, replaced)| key.replacing(current, replaced))
            .unwrap_or_default();
        s.sync_keys.insert(key_id.clone(), (key, replaced));
        s.latest_sync_key_id = Some(Box::from(key_id.as_slice()));
        Ok(())
    }

    async fn get_version(&self, name: &str) -> Result<Option<HashState>> {
        #[cfg(any(test, feature = "test-util"))]
        if let Some(gate) = self.take_read_gate(|gates| {
            let slot = gates
                .version
                .as_mut()
                .filter(|slot| slot.name.as_deref().is_none_or(|n| n == name))?;
            if slot.skips > 0 {
                slot.skips -= 1;
                return None;
            }
            gates.version.take().map(|slot| slot.barrier)
        }) {
            gate.wait().await;
            gate.wait().await;
        }
        Ok(self.state.lock().await.versions.get(name).cloned())
    }

    async fn delete_version(&self, name: &str) -> Result<()> {
        let mut s = self.state.lock().await;
        s.versions.remove(name);
        if name == crate::appstate::schemas::WAPatchName::Regular.as_str() {
            s.clear_labels();
        }
        Ok(())
    }

    async fn set_version(&self, name: &str, state: HashState) -> Result<()> {
        self.state
            .lock()
            .await
            .versions
            .insert(name.to_string(), state);
        Ok(())
    }

    async fn put_mutation_macs(
        &self,
        name: &str,
        _version: u64,
        mutations: &[AppStateMutationMAC],
    ) -> Result<()> {
        self.state.lock().await.put_macs(name, mutations);
        Ok(())
    }

    async fn get_mutation_mac(
        &self,
        name: &str,
        index_mac: &AppStateIndexMac,
    ) -> Result<Option<AppStateValueMac>> {
        Ok(self
            .state
            .lock()
            .await
            .mutation_mac(name, index_mac.as_slice()))
    }

    async fn get_mutation_macs(
        &self,
        name: &str,
        index_macs: &[[u8; 32]],
    ) -> Result<HashMap<[u8; 32], AppStateValueMac>> {
        if index_macs.is_empty() {
            return Ok(HashMap::new());
        }
        let state = self.state.lock().await;
        let mut found = HashMap::with_capacity(index_macs.len().min(state.mutation_macs.len()));
        for index in index_macs {
            if let Some(mac) = state.mutation_mac(name, index) {
                found.insert(*index, mac);
            }
        }
        Ok(found)
    }

    async fn delete_mutation_macs(
        &self,
        name: &str,
        index_macs: &[AppStateIndexMac],
    ) -> Result<()> {
        self.state.lock().await.delete_macs(name, index_macs);
        Ok(())
    }

    async fn commit_patch(
        &self,
        name: &str,
        state: HashState,
        removed_index_macs: &[AppStateIndexMac],
        added: &[AppStateMutationMAC],
    ) -> Result<()> {
        self.commit_patch_with_labels(name, state, removed_index_macs, added, None)
            .await
    }

    async fn clear_mutation_macs(&self, name: &str) -> Result<()> {
        self.state
            .lock()
            .await
            .mutation_macs
            .retain(|k, _| k.collection.as_ref() != name);
        Ok(())
    }

    async fn get_latest_sync_key_id(&self) -> Result<Option<AppStateKeyId>> {
        let state = self.state.lock().await;
        Ok(state.latest_sync_key_id.as_deref().map(AppStateKeyId::from))
    }

    async fn commit_patch_with_labels(
        &self,
        name: &str,
        state: HashState,
        removed_index_macs: &[AppStateIndexMac],
        added: &[AppStateMutationMAC],
        label_commit: Option<LabelCommit<'_>>,
    ) -> Result<()> {
        let mut s = self.state.lock().await;
        let prev = s.versions.get(name).cloned();
        s.commit_patch_locked(
            name,
            state,
            prev.as_ref(),
            removed_index_macs,
            added,
            label_commit,
        );
        Ok(())
    }

    async fn commit_snapshot_with_labels(
        &self,
        name: &str,
        state: HashState,
        mutation_macs: &[AppStateMutationMAC],
        label_commit: Option<LabelCommit<'_>>,
    ) -> Result<()> {
        let mut s = self.state.lock().await;
        let prev = s.versions.get(name).cloned();
        s.commit_snapshot_locked(name, state, prev.as_ref(), mutation_macs, label_commit);
        Ok(())
    }

    async fn set_version_with_labels(
        &self,
        name: &str,
        state: HashState,
        label_commit: Option<LabelCommit<'_>>,
    ) -> Result<()> {
        let mut s = self.state.lock().await;
        let prev = s.versions.get(name).cloned();
        s.commit_version_locked(name, state, prev.as_ref(), label_commit);
        Ok(())
    }

    async fn commit_app_state_with_directory(
        &self,
        name: &str,
        state: HashState,
        commit: AppStateCommit<'_>,
        label_commit: Option<LabelCommit<'_>>,
        directory: Option<Vec<u8>>,
    ) -> Result<()> {
        let mut s = self.state.lock().await;
        let prev = s.versions.get(name).cloned();
        match commit {
            AppStateCommit::Patch {
                removed_index_macs,
                added,
            } => {
                s.commit_patch_locked(
                    name,
                    state,
                    prev.as_ref(),
                    removed_index_macs,
                    added,
                    label_commit,
                );
            }
            AppStateCommit::Snapshot { mutation_macs } => {
                s.commit_snapshot_locked(name, state, prev.as_ref(), mutation_macs, label_commit);
            }
            AppStateCommit::Version => {
                s.commit_version_locked(name, state, prev.as_ref(), label_commit);
            }
        }
        if let Some(data) = directory {
            s.set_business_directory(data.into_boxed_slice());
        }
        Ok(())
    }

    async fn read_chat_labels(&self) -> Result<ChatLabelsView> {
        self.read_chat_labels_filtered(true).await
    }

    async fn read_all_chat_labels(&self) -> Result<ChatLabelsView> {
        self.read_chat_labels_filtered(false).await
    }
}

impl InMemoryBackend {
    async fn read_chat_labels_filtered(&self, custom_only: bool) -> Result<ChatLabelsView> {
        let s = self.state.lock().await;
        let Some(proj) = s.regular.as_deref().filter(|proj| proj.labels_present()) else {
            return Ok(ChatLabelsView::uninitialized());
        };
        let hash_state = s
            .versions
            .get(crate::appstate::schemas::WAPatchName::Regular.as_str());
        let raw_labels: Vec<ChatLabel> = proj.chat_labels.values().cloned().collect();
        let raw_memberships: Vec<(String, String, Option<i64>)> = proj
            .chat_label_memberships
            .iter()
            .map(|((label_id, chat_jid), ts)| (label_id.clone(), chat_jid.clone(), *ts))
            .collect();
        if custom_only {
            Ok(build_chat_labels_view(
                hash_state,
                proj.sync_state,
                raw_labels,
                raw_memberships,
            ))
        } else {
            Ok(build_all_chat_labels_view(
                hash_state,
                proj.sync_state,
                raw_labels,
                raw_memberships,
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// ProtocolStore
// ---------------------------------------------------------------------------

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl ProtocolStore for InMemoryBackend {
    #[cfg(feature = "instance-clock")]
    fn clock(&self) -> Option<&Arc<dyn crate::time::Clock>> {
        self.clock.as_ref()
    }

    // --- Per-Device Sender Key Tracking ---

    async fn get_sender_key_devices(&self, group_jid: &str) -> Result<Vec<(String, bool)>> {
        Ok(self
            .state
            .lock()
            .await
            .sender_key_devices
            .get(group_jid)
            .map(|map| map.iter().map(|(k, v)| (k.clone(), *v)).collect())
            .unwrap_or_default())
    }

    async fn set_sender_key_status(&self, group_jid: &str, entries: &[(&str, bool)]) -> Result<()> {
        let mut s = self.state.lock().await;
        let map = s
            .sender_key_devices
            .entry(group_jid.to_string())
            .or_default();
        for (device_jid, has_key) in entries {
            map.insert(device_jid.to_string(), *has_key);
        }
        Ok(())
    }

    async fn clear_sender_key_devices(&self, group_jid: &str) -> Result<()> {
        self.state.lock().await.sender_key_devices.remove(group_jid);
        Ok(())
    }

    async fn clear_all_sender_key_devices(&self) -> Result<()> {
        self.state.lock().await.sender_key_devices.clear();
        Ok(())
    }

    async fn delete_sender_key_device_rows(&self, device_jids: &[&str]) -> Result<()> {
        if device_jids.is_empty() {
            return Ok(());
        }
        let mut state = self.state.lock().await;
        for group_map in state.sender_key_devices.values_mut() {
            group_map.retain(|jid, _| !device_jids.contains(&jid.as_str()));
        }
        Ok(())
    }

    // --- LID-PN Mapping ---

    async fn get_lid_mapping(&self, lid: &str) -> Result<Option<LidPnMappingEntry>> {
        Ok(self.state.lock().await.lid_mappings.get(lid).cloned())
    }

    async fn get_pn_mapping(&self, phone: &str) -> Result<Option<LidPnMappingEntry>> {
        Ok(self.state.lock().await.pn_mapping(phone))
    }

    async fn put_lid_mappings(&self, entries: &[LidPnMappingEntry]) -> Result<LidPnDelta> {
        Ok(self.state.lock().await.put_lid_mappings(entries))
    }

    async fn get_all_lid_mappings(&self) -> Result<Vec<LidPnMappingEntry>> {
        Ok(self.state.lock().await.all_lid_mappings())
    }

    // --- Base Key Collision Detection ---

    async fn save_base_key(&self, address: &str, message_id: &str, base_key: &[u8]) -> Result<()> {
        self.state.lock().await.base_keys.insert(
            BaseKeyKey {
                address: address.to_string(),
                message_id: message_id.to_string(),
            },
            (base_key.to_vec(), self.wall_time_secs()),
        );
        Ok(())
    }

    async fn has_same_base_key(
        &self,
        address: &str,
        message_id: &str,
        current_base_key: &[u8],
    ) -> Result<bool> {
        let s = self.state.lock().await;
        let same = s
            .base_keys
            .get(&BaseKeyKeyRef {
                address,
                message_id,
            })
            .is_some_and(|(stored, _)| stored == current_base_key);
        Ok(same)
    }

    async fn delete_base_key(&self, address: &str, message_id: &str) -> Result<()> {
        self.state.lock().await.base_keys.remove(&BaseKeyKeyRef {
            address,
            message_id,
        });
        Ok(())
    }

    async fn delete_expired_base_keys(&self, cutoff_timestamp: i64) -> Result<u32> {
        let mut s = self.state.lock().await;
        let before = s.base_keys.len();
        s.base_keys
            .retain(|_, (_, created_at)| *created_at >= cutoff_timestamp);
        Ok((before - s.base_keys.len()) as u32)
    }

    // --- Device Registry ---

    fn supports_device_account_types(&self) -> bool {
        true
    }

    fn supports_signal_address_enumeration(&self) -> bool {
        true
    }

    async fn update_device_list(&self, record: DeviceListRecord) -> Result<DeviceRegistryDelta> {
        self.update_device_list_with_account_type(record, DeviceAccountTypeUpdate::Preserve)
            .await
    }

    async fn update_device_lists(
        &self,
        records: Vec<DeviceListRecord>,
    ) -> Result<DeviceRegistryDelta> {
        let updates = std::iter::repeat_n(DeviceAccountTypeUpdate::Preserve, records.len());
        let batch = device_registry_batch(records, updates);
        let mut state = self.state.lock().await;
        Ok(batch
            .into_iter()
            .filter_map(|(record, update)| Self::apply_device_list(&mut state, record, update))
            .collect::<Vec<_>>()
            .into())
    }

    async fn get_devices(&self, user: &str) -> Result<Option<DeviceListRecord>> {
        Ok(self
            .state
            .lock()
            .await
            .device_lists
            .get(user)
            .map(|stored| stored.record.clone()))
    }

    async fn get_devices_batch(&self, users: &[&str]) -> Result<Vec<DeviceListRecord>> {
        let state = self.state.lock().await;
        Ok(users
            .iter()
            .filter_map(|user| {
                state
                    .device_lists
                    .get(*user)
                    .map(|stored| stored.record.clone())
            })
            .collect())
    }

    async fn get_device_account_type(&self, user: &str) -> Result<Option<ADVEncryptionType>> {
        Ok(self
            .state
            .lock()
            .await
            .device_lists
            .get(user)
            .and_then(|stored| stored.account_type))
    }

    async fn get_device_account_types(
        &self,
        users: &[&str],
    ) -> Result<Vec<Option<ADVEncryptionType>>> {
        let state = self.state.lock().await;
        Ok(users
            .iter()
            .map(|user| {
                state
                    .device_lists
                    .get(*user)
                    .and_then(|stored| stored.account_type)
            })
            .collect())
    }

    async fn update_device_list_with_account_type(
        &self,
        record: DeviceListRecord,
        update: DeviceAccountTypeUpdate,
    ) -> Result<DeviceRegistryDelta> {
        let mut state = self.state.lock().await;
        Ok(Self::apply_device_list(&mut state, record, update)
            .into_iter()
            .collect::<Vec<_>>()
            .into())
    }

    async fn update_device_lists_with_account_types(
        &self,
        records: Vec<DeviceListRecord>,
        updates: Vec<DeviceAccountTypeUpdate>,
    ) -> Result<DeviceRegistryDelta> {
        if records.len() != updates.len() {
            return Err(crate::store::error::StoreError::Validation(format!(
                "device list and account type counts differ (records: {}, updates: {})",
                records.len(),
                updates.len()
            )));
        }
        let batch = device_registry_batch(records, updates.into_iter());
        let mut state = self.state.lock().await;
        Ok(batch
            .into_iter()
            .filter_map(|(record, update)| Self::apply_device_list(&mut state, record, update))
            .collect::<Vec<_>>()
            .into())
    }

    async fn delete_devices(&self, user: &str) -> Result<DeviceRegistryDelta> {
        let removed = self.state.lock().await.device_lists.remove(user);
        Ok(removed
            .into_iter()
            .map(|row| DeviceRegistryChange::Invalidated {
                user: row.record.user,
            })
            .collect::<Vec<_>>()
            .into())
    }

    async fn get_group_metadata(&self, group_jid: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .state
            .lock()
            .await
            .group_metadata
            .get(group_jid)
            .and_then(|entry| entry.blob.clone()))
    }

    async fn put_group_metadata(&self, group_jid: &str, blob: &[u8]) -> Result<()> {
        let mut state = self.state.lock().await;
        state
            .group_metadata
            .entry(group_jid.to_string())
            .or_default()
            .blob = Some(blob.to_vec());
        Ok(())
    }

    async fn delete_group_metadata(&self, group_jid: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        if let Some(entry) = state.group_metadata.get_mut(group_jid) {
            entry.blob = None;
            if entry.retirement_token.is_none() {
                state.group_metadata.remove(group_jid);
            }
        }
        Ok(())
    }

    async fn put_group_retirement_intent(
        &self,
        group_jid: &str,
        token: &GroupRetirementToken,
    ) -> Result<()> {
        let mut state = self.state.lock().await;
        state
            .group_metadata
            .entry(group_jid.to_string())
            .or_default()
            .retirement_token = Some(*token);
        Ok(())
    }

    async fn group_retirement_intent(
        &self,
        group_jid: &str,
    ) -> Result<Option<GroupRetirementToken>> {
        Ok(self
            .state
            .lock()
            .await
            .group_metadata
            .get(group_jid)
            .and_then(|entry| entry.retirement_token))
    }

    async fn clear_group_retirement_intent(
        &self,
        group_jid: &str,
        token: &GroupRetirementToken,
    ) -> Result<bool> {
        let mut state = self.state.lock().await;
        let Some(entry) = state.group_metadata.get_mut(group_jid) else {
            return Ok(false);
        };
        if entry.retirement_token != Some(*token) {
            return Ok(false);
        }
        entry.retirement_token = None;
        if entry.blob.is_none() {
            state.group_metadata.remove(group_jid);
        }
        Ok(true)
    }

    // --- TcToken Storage ---

    async fn get_tc_token(&self, jid: &str) -> Result<Option<TcTokenEntry>> {
        Ok(self.state.lock().await.tc_tokens.get(jid).cloned())
    }

    async fn put_tc_token(&self, jid: &str, entry: &TcTokenEntry) -> Result<()> {
        self.state
            .lock()
            .await
            .tc_tokens
            .insert(jid.to_string(), entry.clone());
        Ok(())
    }

    async fn delete_tc_token(&self, jid: &str) -> Result<()> {
        self.state.lock().await.tc_tokens.remove(jid);
        Ok(())
    }

    async fn get_all_tc_token_jids(&self) -> Result<Vec<String>> {
        Ok(self.state.lock().await.tc_tokens.keys().cloned().collect())
    }

    async fn delete_expired_tc_tokens(&self, token_cutoff: i64, sender_cutoff: i64) -> Result<u32> {
        let mut s = self.state.lock().await;
        let before = s.tc_tokens.len();
        // Keep a row while either window is still live: the received token or the
        // sender bucket. A row is dropped only when both are stale.
        s.tc_tokens.retain(|_, entry| {
            let token_live = !entry.token.is_empty() && entry.token_timestamp >= token_cutoff;
            let sender_live = entry.sender_timestamp.is_some_and(|ts| ts >= sender_cutoff);
            token_live || sender_live
        });
        Ok((before - s.tc_tokens.len()) as u32)
    }

    async fn touch_tc_token_sender_timestamp(
        &self,
        jid: &str,
        sender_timestamp: i64,
    ) -> Result<()> {
        let mut s = self.state.lock().await;
        match s.tc_tokens.get_mut(jid) {
            Some(entry) => {
                entry.sender_timestamp = Some(
                    entry
                        .sender_timestamp
                        .map_or(sender_timestamp, |e| e.max(sender_timestamp)),
                );
            }
            None => {
                s.tc_tokens.insert(
                    jid.to_string(),
                    TcTokenEntry {
                        token: crate::types::byte_roles::TcToken::default(),
                        token_timestamp: sender_timestamp,
                        sender_timestamp: Some(sender_timestamp),
                    },
                );
            }
        }
        Ok(())
    }

    async fn store_received_tc_token(
        &self,
        jid: &str,
        token: &crate::types::byte_roles::TcToken,
        token_timestamp: i64,
    ) -> Result<()> {
        let mut s = self.state.lock().await;
        match s.tc_tokens.get_mut(jid) {
            Some(entry) => {
                // Newer-wins (see the trait doc): don't let a stale write
                // clobber a fresher token.
                if entry.token.is_empty() || token_timestamp >= entry.token_timestamp {
                    entry.token = token.clone();
                    entry.token_timestamp = token_timestamp;
                    // sender_timestamp left untouched
                }
            }
            None => {
                s.tc_tokens.insert(
                    jid.to_string(),
                    TcTokenEntry {
                        token: token.clone(),
                        token_timestamp,
                        sender_timestamp: None,
                    },
                );
            }
        }
        Ok(())
    }

    // --- Sent Message Store ---

    async fn store_sent_message(
        &self,
        chat_jid: &str,
        message_id: &str,
        payload: &[u8],
    ) -> Result<()> {
        self.insert_sent_message(chat_jid, message_id, payload, self.wall_time_secs())
            .await
    }

    async fn store_scheduled_sent_message(
        &self,
        chat_jid: &str,
        message_id: &str,
        payload: &[u8],
        scheduled_at: i64,
    ) -> Result<()> {
        self.insert_sent_message(
            chat_jid,
            message_id,
            payload,
            self.wall_time_secs().max(scheduled_at),
        )
        .await
    }

    async fn get_sent_message(&self, chat_jid: &str, message_id: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .state
            .lock()
            .await
            .sent_messages
            .get(&(chat_jid.to_string(), message_id.to_string()))
            .map(|e| e.payload.clone()))
    }

    async fn take_sent_message(&self, chat_jid: &str, message_id: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .state
            .lock()
            .await
            .sent_messages
            .remove(&(chat_jid.to_string(), message_id.to_string()))
            .map(|e| e.payload))
    }

    async fn delete_expired_sent_messages(&self, cutoff_timestamp: i64) -> Result<u32> {
        let mut s = self.state.lock().await;
        let before = s.sent_messages.len();
        s.sent_messages
            .retain(|_, entry| entry.timestamp >= cutoff_timestamp);
        Ok((before - s.sent_messages.len()) as u32)
    }

    async fn store_pending_inbound(
        &self,
        chat: &str,
        sender: &str,
        id: &str,
        message: &[u8],
    ) -> Result<()> {
        let now = self.wall_time_secs();
        self.state.lock().await.pending_inbound.insert(
            (chat.to_string(), sender.to_string(), id.to_string()),
            PendingInboundEntry {
                bytes: message.to_vec(),
                inserted_at: now,
                revision: None,
            },
        );
        Ok(())
    }

    async fn get_pending_inbound(
        &self,
        chat: &str,
        sender: &str,
        id: &str,
    ) -> Result<Option<Vec<u8>>> {
        let key = PendingInboundKey { chat, sender, id };
        Ok(self
            .state
            .lock()
            .await
            .pending_inbound
            .get(&key)
            .map(|entry| entry.bytes.clone()))
    }

    async fn delete_pending_inbound(&self, chat: &str, sender: &str, id: &str) -> Result<()> {
        let key = PendingInboundKey { chat, sender, id };
        let mut state = self.state.lock().await;
        state.pending_inbound.remove(&key);
        release_pending_inbound_capacity(&mut state);
        Ok(())
    }

    async fn read_pending_inbound_bounded(
        &self,
        key: PendingInboundKey<'_>,
        max_bytes: usize,
        lease: PendingInboundLease,
    ) -> Result<Option<PendingInboundRecord>> {
        let state = self.state.lock().await;
        state
            .pending_inbound
            .get(&key)
            .map(|entry| {
                validate_pending_length(entry.bytes.len(), max_bytes)?;
                Ok(PendingInboundRecord::new(entry.bytes.clone(), lease))
            })
            .transpose()
    }

    async fn read_pending_inbound_group_bounded(
        &self,
        key: PendingInboundKey<'_>,
        max_bytes: usize,
        lease: PendingInboundLease,
    ) -> Result<Option<(String, PendingInboundRecord)>> {
        let state = self.state.lock().await;
        let mut metadata = state
            .pending_inbound
            .keys()
            .filter(|(chat, _, id)| chat == key.chat && id == key.id)
            .map(|(_, sender, _)| Some(sender.as_str()))
            .take(401);
        let Some(sender) = pending_group_sender(&mut metadata, key.sender)? else {
            return Ok(None);
        };
        let entry = state
            .pending_inbound
            .get(&PendingInboundKey {
                sender: &sender,
                ..key
            })
            .ok_or_else(|| {
                crate::store::error::StoreError::Validation(
                    "pending group row disappeared under owner".into(),
                )
            })?;
        validate_pending_length(entry.bytes.len(), max_bytes)?;
        Ok(Some((
            sender,
            PendingInboundRecord::new(entry.bytes.clone(), lease),
        )))
    }

    async fn replace_pending_inbound_if(
        &self,
        key: PendingInboundKey<'_>,
        expected: PendingInboundRevision,
        replacement: PendingInboundPayload,
        max_bytes: usize,
    ) -> Result<PendingInboundMutation> {
        validate_pending_length(replacement.bytes().len(), max_bytes)?;
        let mut state = self.state.lock().await;
        let slot = state.pending_inbound.entry_ref(&key);
        let revision = match &slot {
            EntryRef::Occupied(entry) => entry.get().bounded_revision(max_bytes)?,
            EntryRef::Vacant(_) => PendingInboundRevision::missing(),
        };
        let installed = replacement.revision();
        if revision == installed {
            return Ok(PendingInboundMutation::Applied);
        }
        if revision != expected {
            return Ok(PendingInboundMutation::Conflict);
        }
        let entry = PendingInboundEntry {
            bytes: replacement.bytes().to_vec(),
            inserted_at: self.wall_time_secs(),
            revision: Some(installed),
        };
        match slot {
            EntryRef::Occupied(mut current) => {
                current.insert(entry);
            }
            EntryRef::Vacant(vacant) => {
                vacant.insert_with_key(
                    (
                        key.chat.to_owned(),
                        key.sender.to_owned(),
                        key.id.to_owned(),
                    ),
                    entry,
                );
            }
        }
        #[cfg(any(test, feature = "test-util"))]
        if self
            .fail_pending_replace_after_commit
            .swap(false, Ordering::Relaxed)
        {
            return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                "injected post-commit pending replace failure",
            )));
        }
        Ok(PendingInboundMutation::Applied)
    }

    async fn delete_pending_inbound_if(
        &self,
        key: PendingInboundKey<'_>,
        expected: PendingInboundRevision,
        max_bytes: usize,
        _lease: PendingInboundLease,
    ) -> Result<PendingInboundMutation> {
        let mut state = self.state.lock().await;
        let slot = state.pending_inbound.entry_ref(&key);
        let revision = match &slot {
            EntryRef::Occupied(entry) => entry.get().bounded_revision(max_bytes)?,
            EntryRef::Vacant(_) => PendingInboundRevision::missing(),
        };
        if revision != expected {
            return Ok(PendingInboundMutation::Conflict);
        }
        #[cfg(any(test, feature = "test-util"))]
        let fail = {
            let injected = self.fail_pending_delete.load(Ordering::Relaxed);
            if injected != 0
                && self
                    .skip_pending_delete_failures
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |remaining| {
                        remaining.checked_sub(1)
                    })
                    .is_ok()
            {
                0
            } else if injected >= 4 {
                self.fail_pending_delete.store(0, Ordering::Relaxed);
                injected - 3
            } else {
                injected
            }
        };
        #[cfg(any(test, feature = "test-util"))]
        if fail == 3 {
            let gate = self
                .pending_delete_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some(gate) = gate {
                gate.wait().await;
                gate.wait().await;
            }
        }
        #[cfg(any(test, feature = "test-util"))]
        if fail == 1 {
            return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                "injected pending delete failure",
            )));
        }
        if let EntryRef::Occupied(entry) = slot {
            entry.remove();
        }
        release_pending_inbound_capacity(&mut state);
        #[cfg(any(test, feature = "test-util"))]
        if fail == 2 {
            return Err(crate::store::error::StoreError::Io(std::io::Error::other(
                "injected post-commit pending delete failure",
            )));
        }
        Ok(PendingInboundMutation::Applied)
    }

    async fn delete_expired_pending_inbound(&self, cutoff_timestamp: i64) -> Result<u32> {
        let mut s = self.state.lock().await;
        let before = s.pending_inbound.len();
        s.pending_inbound
            .retain(|_, entry| entry.inserted_at >= cutoff_timestamp);
        release_pending_inbound_capacity(&mut s);
        Ok((before - s.pending_inbound.len()) as u32)
    }
}

/// The pending journal is transient: once a burst drains, its table
/// capacity is idle retention. Release only burst-sized tables so the
/// steady one-row live path keeps its small allocation.
fn release_pending_inbound_capacity(state: &mut InMemoryState) {
    if state.pending_inbound.is_empty() && state.pending_inbound.capacity() > 32 {
        state.pending_inbound.shrink_to_fit();
    }
}

fn validate_pending_length(length: usize, max_bytes: usize) -> Result<()> {
    if length > max_bytes {
        return Err(crate::store::error::StoreError::Validation(format!(
            "pending inbound length {length} exceeds limit {max_bytes}"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// MsgSecretStore
// ---------------------------------------------------------------------------

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl MsgSecretStore for InMemoryBackend {
    async fn put_msg_secrets(&self, mut entries: Vec<MsgSecretEntry>) -> Result<usize> {
        use crate::store::traits::{merge_msg_secret_expiry, merge_msg_secret_message_ts};
        let stored = entries.len();
        if stored == 0 {
            return Ok(0);
        }
        // Only a batch long enough to be chunked below can have a chunk boundary
        // fall inside a message, and only then does the order matter. Sorting
        // groups a message's sender alias rows together so the boundary check
        // can see them: the client's write-behind buffer snapshots its pending
        // set from a `HashMap`, so the aliases it queued back to back reach the
        // store scattered. In place, so this costs no allocation on the one
        // path -- a history-sync seed -- that is ever long enough to reach it.
        // The gate matches the chunk size below.
        if stored > MAX_MSG_SECRETS / 8 {
            entries.sort_unstable_by(|a, b| {
                (a.chat.as_ref(), a.msg_id.as_ref()).cmp(&(b.chat.as_ref(), b.msg_id.as_ref()))
            });
        }
        let mut state = self.state.lock().await;
        let secrets = state.message_secrets.get_or_insert_with(Box::default);
        // Initial history batches are overwhelmingly new rows, so reserve
        // once. Once populated, a batch may be mostly overwrites; reserving its
        // full length then would grow the table without adding any rows.
        // Clamped to the cap: a seed batch larger than it would otherwise size
        // the table for rows this store is about to evict anyway.
        if secrets.rows.is_empty() {
            secrets.rows.reserve(stored.min(MAX_MSG_SECRETS));
        }
        // Evict between chunks rather than once at the end. A batch bigger than
        // the cap -- a history-sync seed goes straight to the backend, skipping
        // the write-behind buffer's own high-water mark -- would otherwise be
        // inserted whole, and by the time the eviction ran the table would
        // already have doubled past the bound. `retain` frees rows but not the
        // allocation, and on wasm32 that allocation is never returned, so the
        // footprint bound has to hold going up, not just coming down.
        let mut entries = entries.into_iter().peekable();
        loop {
            let mut inserted = 0usize;
            while let Some(entry) = entries.next() {
                inserted += 1;
                // The chunk boundary must not fall between a message's sender
                // alias rows. Eviction runs as soon as the chunk closes, and it
                // would see the first alias with the second not yet inserted --
                // free to drop the one it can see, after which the other lands
                // and survives alone. That is the identity-dependent decryption
                // failure the grouping in `trim_msg_secrets` exists to prevent,
                // reintroduced one level up. The sort above put a message's rows
                // next to each other, so holding the chunk open while the next
                // entry names the same message is enough.
                // Chunks are capped at a eighth of the cap: a quarter-cap burst
                // inserted after `retain` shrank the table's headroom forces two
                // doublings where trickling one row at a time forces one, so one
                // oversized batch peaked at twice the trickled table.
                let boundary_group = (inserted >= MAX_MSG_SECRETS / 8)
                    .then(|| (Arc::clone(&entry.chat), Arc::clone(&entry.msg_id)));
                let key = MsgSecretKey {
                    chat: entry.chat,
                    sender: entry.sender,
                    #[cfg(target_pointer_width = "64")]
                    msg_id: wacore_binary::CompactString::from(entry.msg_id.as_ref()),
                    #[cfg(not(target_pointer_width = "64"))]
                    msg_id: entry.msg_id,
                };
                match secrets.rows.entry(key) {
                    Entry::Occupied(mut occupied) => {
                        let (secret, expires_at, message_ts) = occupied.get_mut();
                        *secret = entry.secret;
                        *expires_at = merge_msg_secret_expiry(*expires_at, entry.expires_at);
                        *message_ts = merge_msg_secret_message_ts(*message_ts, entry.message_ts);
                    }
                    Entry::Vacant(vacant) => {
                        vacant.insert((entry.secret, entry.expires_at, entry.message_ts));
                    }
                }
                if let Some((chat, msg_id)) = boundary_group
                    && !entries
                        .peek()
                        .is_some_and(|next| next.chat == chat && next.msg_id == msg_id)
                {
                    break;
                }
            }
            if inserted == 0 {
                break;
            }
            trim_msg_secrets(&mut secrets.rows, &mut secrets.rescan_at);
        }
        Ok(stored)
    }

    async fn get_stored_msg_secret(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
    ) -> Result<Option<StoredMessageSecret>> {
        let state = self.state.lock().await;
        let Some(secrets) = state.message_secrets.as_deref() else {
            return Ok(None);
        };
        Ok(secrets
            .rows
            .get(&MsgSecretKeyRef {
                chat,
                sender,
                msg_id,
            })
            .map(|(secret, _, message_ts)| StoredMessageSecret::new(*secret, Some(*message_ts))))
    }

    async fn delete_expired_msg_secrets(&self, cutoff_timestamp: i64) -> Result<u32> {
        let mut state = self.state.lock().await;
        let Some(secrets) = state.message_secrets.as_deref_mut() else {
            return Ok(0);
        };
        let before = secrets.rows.len();
        // Keep rows with no deadline (0 = never) or a deadline still in the future.
        secrets
            .rows
            .retain(|_, (_, expires_at, _)| *expires_at == 0 || *expires_at > cutoff_timestamp);
        Ok((before - secrets.rows.len()) as u32)
    }

    fn supports_wasa_active_root(&self) -> bool {
        true
    }

    async fn get_wasa_active_root_with_secret(
        &self,
        bot_jid: &str,
    ) -> Result<Option<WasaHydratedRoot>> {
        let state = self.state.lock().await;
        let Some(secrets) = state.message_secrets.as_deref() else {
            return Ok(None);
        };
        let Some(root_state) = secrets
            .wasa_roots
            .as_deref()
            .and_then(|roots| roots.get(bot_jid))
            .cloned()
        else {
            return Ok(None);
        };
        let active_secret = secrets.active_wasa_secret(bot_jid, &root_state);
        Ok(Some(WasaHydratedRoot {
            state: root_state,
            active_secret,
        }))
    }

    async fn apply_wasa_root_update(
        &self,
        bot_jid: &str,
        update: &WasaRootUpdate,
        now: i64,
    ) -> Result<WasaApplyResult> {
        let mut state = self.state.lock().await;
        let secrets = state.message_secrets.as_deref();
        let existing = secrets
            .and_then(|secrets| secrets.wasa_roots.as_deref())
            .and_then(|roots| roots.get(bot_jid));
        let outcome = WasaRootState::apply_transition(existing, update);
        if !outcome.accepted {
            let root_state = existing.cloned().unwrap_or_default();
            let active_secret =
                secrets.and_then(|secrets| secrets.active_wasa_secret(bot_jid, &root_state));
            return Ok(WasaApplyResult {
                accepted: false,
                hydrated: WasaHydratedRoot {
                    state: root_state,
                    active_secret,
                },
            });
        }

        let secrets = state.message_secrets.get_or_insert_with(Box::default);
        for (sender, root_id) in &outcome.retire_secrets {
            secrets.rows.remove(&MsgSecretKeyRef {
                chat: bot_jid,
                sender,
                msg_id: root_id,
            });
        }
        for (sender, root_id, secret) in &outcome.upsert_secrets {
            let key = MsgSecretKey {
                chat: Arc::from(bot_jid),
                sender: Arc::from(sender.as_str()),
                msg_id: root_id.as_str().into(),
            };
            let next = secrets.rows.get(&key).map_or(now, |(_, _, existing_ts)| {
                merge_msg_secret_message_ts(*existing_ts, now)
            });
            secrets.rows.insert(key, (*secret, 0, next));
        }

        let new_state = outcome.new_state.unwrap_or_default();
        secrets
            .wasa_roots
            .get_or_insert_with(Box::default)
            .insert(bot_jid.to_owned(), new_state.clone());

        Ok(WasaApplyResult {
            accepted: true,
            hydrated: WasaHydratedRoot {
                state: new_state,
                active_secret: outcome.active_secret,
            },
        })
    }
}

// ---------------------------------------------------------------------------
// DeviceStore
// ---------------------------------------------------------------------------

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl DeviceStore for InMemoryBackend {
    async fn initialize_mobile_device(&self, device: &Device) -> Result<()> {
        device.validate_mobile_session()?;
        device
            .mobile_session
            .as_ref()
            .ok_or_else(|| {
                crate::store::error::StoreError::Validation("missing mobile binding".into())
            })?
            .validate()?;
        let mut state = self.state.lock().await;
        if state.device.is_some()
            || state.latest_sync_key_id.is_some()
            || !state.identities.is_empty()
            || !state.sessions.is_empty()
            || !state.prekeys.is_empty()
            || !state.signed_prekeys.is_empty()
            // A key-only box emptied again (stored then removed, with no
            // reservation, plan, or migration) holds no Kyber state, the
            // same answer the SQLite namespace gives for that sequence.
            || state.kyber.as_ref().is_some_and(|kyber| {
                !kyber.keys.is_empty()
                    || kyber.state_row
                    || kyber.migrated
                    || kyber.set_plan.is_some()
            })
            || !state.sender_keys.is_empty()
            || !state.sync_keys.is_empty()
            || !state.versions.is_empty()
            || state
                .regular
                .as_deref()
                .is_some_and(|proj| !proj.is_empty())
            || !state.mutation_macs.is_empty()
            || !state.sender_key_devices.is_empty()
            || !state.lid_mappings.is_empty()
            || !state.pn_to_lid.is_empty()
            || !state.base_keys.is_empty()
            || !state.device_lists.is_empty()
            || !state.group_metadata.is_empty()
            || !state.tc_tokens.is_empty()
            || !state.sent_messages.is_empty()
            || !state.pending_inbound.is_empty()
            || state.link_preview_settings.is_some()
            || state.message_secrets.as_deref().is_some_and(|secrets| {
                !secrets.rows.is_empty()
                    || secrets
                        .wasa_roots
                        .as_deref()
                        .is_some_and(|roots| !roots.is_empty())
            })
        {
            return Err(crate::store::error::StoreError::InvalidConfig(
                "mobile initialization requires an empty namespace".into(),
            ));
        }
        state.device = Some(device.clone());
        Ok(())
    }

    async fn save(&self, device: &Device) -> Result<()> {
        self.state.lock().await.device = Some(device.clone());
        Ok(())
    }

    async fn put_status_privacy(
        &self,
        action: Arc<waproto::whatsapp::sync_action_value::StatusPrivacyAction>,
    ) -> Result<Option<crate::types::events::StatusPrivacyChanged>> {
        crate::store::device::status_privacy_serde::validate_write(&action)?;
        let mut state = self.state.lock().await;
        let device = state.device.as_mut().ok_or_else(|| {
            crate::store::error::StoreError::InvalidConfig("device is not initialized".into())
        })?;
        if device.status_privacy.as_deref() == Some(action.as_ref()) {
            return Ok(None);
        }
        super::commands::apply_command_to_device(
            device,
            super::commands::DeviceCommand::SetStatusPrivacy(Arc::clone(&action)),
        );
        Ok(Some(
            crate::types::events::StatusPrivacyChanged::builder()
                .action(action)
                .build(),
        ))
    }

    async fn load(&self) -> Result<Option<Device>> {
        Ok(self.state.lock().await.device.clone())
    }

    async fn load_link_preview_settings(&self) -> Result<Option<StoredLinkPreviewSettings>> {
        let loaded = self
            .state
            .lock()
            .await
            .link_preview_settings
            .as_deref()
            .cloned();
        #[cfg(any(test, feature = "test-util"))]
        let gate = self
            .link_preview_settings_load_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        #[cfg(any(test, feature = "test-util"))]
        if let Some(gate) = gate {
            let release = gate.release.listen();
            gate.entered.notify(1);
            release.await;
        }
        Ok(loaded)
    }

    async fn save_link_preview_settings(&self, settings: &StoredLinkPreviewSettings) -> Result<()> {
        self.state.lock().await.link_preview_settings = Some(Box::new(settings.clone()));
        #[cfg(any(test, feature = "test-util"))]
        let gate = self
            .link_preview_settings_save_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        #[cfg(any(test, feature = "test-util"))]
        if let Some(gate) = gate {
            let release = gate.release.listen();
            gate.entered.notify(1);
            release.await;
        }
        Ok(())
    }

    async fn exists(&self) -> Result<bool> {
        Ok(self.state.lock().await.device.is_some())
    }

    async fn create(&self) -> Result<i32> {
        let id = self.next_device_id.fetch_add(1, Ordering::Relaxed);
        // Materialize a default Device so that `exists()` returns true after `create()`.
        let mut state = self.state.lock().await;
        if state.device.is_none() {
            #[cfg(feature = "instance-clock")]
            let device = self
                .clock
                .as_ref()
                .map_or_else(Device::new, |clock| Device::new_with_clock(clock.as_ref()));
            #[cfg(not(feature = "instance-clock"))]
            let device = Device::new();
            state.device = Some(device);
        }
        Ok(id)
    }

    /// Every byte this backend holds is process heap in this process, so unlike
    /// a file- or network-backed store it can report a real figure rather than a
    /// cap. `memory_bytes` sums each map's table allocation plus the heap its
    /// keys and values own; `pages` carries the total row count.
    ///
    /// The `Device` row counts as its flat `size_of` (its key material is
    /// fixed-size arrays) and allocator overhead is excluded, matching
    /// [`HeapSize`](crate::stats::HeapSize) semantics. Both understate.
    async fn resource_report(&self) -> crate::stats::StorageResourceReport {
        let state = self.state.lock().await;
        let mut bytes = 0usize;
        let mut rows = 0u64;

        macro_rules! account {
            ($map:expr, $payload:expr) => {{
                let map = &$map;
                bytes += table_bytes(map);
                rows += map.len() as u64;
                #[allow(clippy::redundant_closure_call)]
                for (k, v) in map.iter() {
                    bytes += $payload(k, v);
                }
            }};
        }

        account!(state.identities, |k: &String, _: &IdentityKeyBytes| k
            .capacity());
        account!(state.sessions, |k: &String, v: &Bytes| k.capacity()
            + v.len());
        // The batch encoder hands every record a slice of one shared buffer, so
        // summing the slice lengths reproduces that buffer exactly once.
        bytes += state.prekeys.heap_bytes();
        rows += state.prekeys.len() as u64;
        bytes += state.signed_prekeys.capacity() * size_of::<(u32, Vec<u8>)>();
        rows += state.signed_prekeys.len() as u64;
        for (_, record) in &state.signed_prekeys {
            bytes += record.capacity();
        }
        if let Some(kyber) = state.kyber.as_deref() {
            bytes += size_of::<InMemoryKyberState>();
            // Only an existing state row counts as a stored row; a
            // key-only box has none.
            if kyber.state_row {
                rows += 1;
            }
            account!(kyber.keys, |_: &u32, v: &KyberPreKeyRow| v.record.len());
        }
        account!(state.sender_keys, |k: &String, v: &Vec<u8>| k.capacity()
            + v.capacity());
        let key_bytes =
            |key: &AppStateSyncKey| key.key_data.capacity() + key.fingerprint.capacity();
        account!(state.sync_keys, |k: &AppStateKeyId,
                                   (key, replaced): &(
            AppStateSyncKey,
            Vec<AppStateSyncKey>
        )| k.capacity()
            + key_bytes(key)
            + replaced.capacity() * size_of::<AppStateSyncKey>()
            + replaced.iter().map(key_bytes).sum::<usize>());
        account!(state.versions, |k: &String, v: &HashState| {
            k.capacity()
                + table_bytes(&v.index_value_map)
                + v.index_value_map
                    .iter()
                    .map(|(ik, iv)| ik.capacity() + iv.capacity())
                    .sum::<usize>()
        });
        bytes += hb_table_bytes(&state.mutation_macs);
        rows += state.mutation_macs.len() as u64;
        for (k, v) in &state.mutation_macs {
            bytes += k.collection.len() + k.index_mac.len() + v.len();
        }
        if let Some(proj) = state.regular.as_deref() {
            bytes += size_of::<InMemoryRegularProjection>();
            if let Some(directory) = proj.business_directory.as_deref() {
                bytes += directory.len();
                rows += 1;
            }
            account!(proj.chat_labels, |k: &String, v: &ChatLabel| {
                k.capacity() + v.id.capacity() + v.name.capacity()
            });
            account!(
                proj.chat_label_memberships,
                |(lid, jid): &(String, String), _: &Option<i64>| lid.capacity() + jid.capacity()
            );
            if proj.sync_state.is_some() {
                rows += 1;
            }
        }
        account!(
            state.sender_key_devices,
            |k: &String, v: &HashMap<String, bool>| {
                k.capacity() + table_bytes(v) + v.keys().map(|dk| dk.capacity()).sum::<usize>()
            }
        );
        account!(state.lid_mappings, |k: &String, v: &LidPnMappingEntry| {
            k.capacity()
                + v.lid.capacity()
                + v.phone_number.capacity()
                + v.learning_source.capacity()
        });
        account!(state.pn_to_lid, |k: &String, v: &String| k.capacity()
            + v.capacity());
        bytes += hb_table_bytes(&state.base_keys);
        rows += state.base_keys.len() as u64;
        for (k, v) in &state.base_keys {
            bytes += k.address.capacity() + k.message_id.capacity() + v.0.capacity();
        }
        // The key and the record's `user` are one allocation, counted once.
        // Inline pair bytes, including the paired account type, are
        // already charged through table_bytes above.
        account!(state.device_lists, |_k: &Arc<str>, v: &StoredDeviceList| {
            v.record.user.len()
                + v.record.devices.len() * size_of::<DeviceInfo>()
                + v.record.phash.as_ref().map_or(0, |p| p.len())
        });
        account!(
            state.group_metadata,
            |k: &String, v: &GroupMetadataEntry| k.capacity()
                + v.blob.as_ref().map_or(0, Vec::capacity)
        );
        account!(state.tc_tokens, |k: &String, v: &TcTokenEntry| k.capacity()
            + v.token.capacity());
        account!(
            state.sent_messages,
            |k: &SentMessageKey, v: &SentMessageEntry| {
                k.0.capacity() + k.1.capacity() + v.payload.capacity()
            }
        );
        bytes += hb_table_bytes(&state.pending_inbound);
        rows += state.pending_inbound.len() as u64;
        for (k, v) in &state.pending_inbound {
            bytes += k.0.capacity() + k.1.capacity() + k.2.capacity() + v.bytes.capacity();
        }

        // `chat` and `sender` are deliberately one `Arc<str>` shared by every
        // row of a conversation, and `sender` often aliases `chat` outright, so
        // a per-row sum would bill one allocation once per message. Dedup those
        // two by data pointer; the set grows with distinct conversations, not
        // with rows. `msg_id` names one message, so it is counted where found.
        if let Some(secrets) = state.message_secrets.as_deref() {
            bytes += size_of::<InMemoryMessageSecrets>() + hb_table_bytes(&secrets.rows);
            rows += secrets.rows.len() as u64;
            let mut conversations: std::collections::HashSet<*const u8> =
                std::collections::HashSet::new();
            for key in secrets.rows.keys() {
                #[cfg(target_pointer_width = "64")]
                if key.msg_id.is_heap_allocated() {
                    bytes += key.msg_id.capacity();
                }
                #[cfg(not(target_pointer_width = "64"))]
                {
                    bytes += key.msg_id.len();
                }
                for shared in [&key.chat, &key.sender] {
                    if conversations.insert(shared.as_ptr()) {
                        bytes += shared.len();
                    }
                }
            }

            if let Some(roots) = secrets.wasa_roots.as_deref() {
                bytes += size_of_val(roots);
                account!(roots, |k: &String, v: &WasaRootState| k.capacity()
                    + v.active.as_ref().map_or(0, |a| a.root_id.capacity()
                        + a.sender_jid.capacity())
                    + v.history
                        .known
                        .iter()
                        .map(|(id, sender)| id.capacity() + sender.capacity())
                        .sum::<usize>()
                    + v.history
                        .retired
                        .iter()
                        .map(|id| id.capacity())
                        .sum::<usize>());
            }
        }

        if state.device.is_some() {
            bytes += size_of::<Device>();
            rows += 1;
        }
        bytes += state.latest_sync_key_id.as_ref().map_or(0, |b| b.len());

        crate::stats::StorageResourceReport {
            memory_bytes: Some(bytes as u64),
            pages: Some(rows),
            ..Default::default()
        }
    }
}

/// Drop the soonest-to-expire secrets once the map exceeds
/// [`MAX_MSG_SECRETS`], down to 3/4 of the cap so the scan amortizes across
/// many inserts (same shape as `store_sent_message`'s eviction).
///
/// Ordering by `expires_at` rather than by insertion evicts the row closest to
/// being pruned anyway, which also keeps the longer horizons: a poll/event
/// secret (90 days) outlives a text secret (30 days) of the same age.
///
/// Rows with no deadline are what `MsgSecretPolicy::Full` writes, and its
/// documented contract is unbounded retention, so they are never candidates.
/// A store holding nothing but those still grows without bound -- that is the
/// policy the caller asked for.
///
/// For the same reason the cap is measured against the evictable rows alone,
/// not the map length. Counting the never-expire rows toward it would make a
/// store that holds many of them (a backend reused across a `Full` -> `Managed`
/// switch) evict every finite row it has and still not reach the bound.
///
/// # Where the alias grouping stops
///
/// A message's sender alias rows are kept together at the cutoff, which is
/// where an arbitrary choice would otherwise be made. Rows *below* the cutoff
/// go individually. Those two rows are separate keys, so nothing merges their
/// deadlines, and a write that dated one of them differently -- a later capture
/// under another retention class -- can leave a pair straddling the cutoff and
/// split it.
///
/// That gap is deliberate. Closing it means grouping every evictable row, not
/// just the cutoff's tie bucket, and the index that needs costs about 1.0 MiB
/// of committed linear memory on wasm32 and roughly half again the eviction's
/// CPU (measured, 30k sends: 5.88 -> 6.88 MiB). Linear memory is never returned
/// there, so the fix permanently spends an eighth of what this cap is here to
/// reclaim, against a split that needs one message's aliases to be written at
/// different times under different classes. If that trade ever stops holding --
/// a producer that routinely dates aliases apart -- the group index is the
/// answer, and it belongs in the eviction, not in another guard above it.
fn trim_msg_secrets(map: &mut MsgSecretMap, rescan_at: &mut usize) {
    // Evictable rows are a subset of the map, so this O(1) test is a sound
    // early-out for the O(n) one below and keeps the common insert allocation-
    // free.
    //
    // `rescan_at` is the second guard, and it is what keeps a `Full`-policy
    // store off the O(n) path. There `map.len()` sits above the cap forever
    // while nothing is ever evictable, so the length test alone would scan the
    // whole map on every single write -- O(n) per insert, O(n^2) over a
    // session, all under the state lock.
    if map.len() <= MAX_MSG_SECRETS || map.len() < *rescan_at {
        return;
    }
    // Only the deadlines are collected: cloning every key to sort them would
    // allocate three `Arc<str>` bumps per retained row on each eviction while
    // holding the state lock. `select_nth_unstable` finds the cutoff in O(n)
    // without ordering the rest.
    let mut deadlines: Vec<i64> = map
        .values()
        .filter(|(_, expires_at, _)| *expires_at != 0)
        .map(|(_, expires_at, _)| *expires_at)
        .collect();
    if deadlines.len() <= MAX_MSG_SECRETS {
        // Nothing to evict yet. Every row added between now and the next scan
        // adds at most one evictable row, so the cap cannot be reached before
        // that many more arrive -- exact, not a heuristic.
        *rescan_at = map.len() + (MAX_MSG_SECRETS - deadlines.len()) + 1;
        return;
    }
    *rescan_at = 0;
    let drop_count = deadlines.len() - MAX_MSG_SECRETS * 3 / 4;
    let (_, &mut cutoff, _) = deadlines.select_nth_unstable(drop_count - 1);
    drop(deadlines);
    // Two passes apply the cutoff, because map iteration order is arbitrary and
    // a single pass could evict a row AT the cutoff while keeping one below it.
    // `cutoff` is never 0, so the never-expire rows stay out of both passes.
    let mut removed = 0usize;
    map.retain(|_, (_, expires_at, _)| {
        if *expires_at != 0 && *expires_at < cutoff {
            removed += 1;
            false
        } else {
            true
        }
    });
    let mut remaining = drop_count.saturating_sub(removed);
    if remaining == 0 {
        return;
    }
    // The rows sitting exactly on the cutoff. One message can own two of them:
    // history seeding and inbound bot capture persist a secret under two sender
    // aliases (`MAX_HISTORY_SECRET_SENDERS`), and those rows carry the same
    // deadline because it is derived from the same parent event. The pair
    // exists so a lookup succeeds under either identity, so dropping an
    // arbitrary subset of the bucket -- keeping one alias, losing the other --
    // would make decryption depend on which identity the later stanza happens
    // to carry. Choose whole messages instead of whole rows.
    //
    // Each group is counted in full before anything is committed to. Charging
    // the budget per visited row instead would undercount every group whose
    // partner iteration had not reached yet -- and since a message's two rows
    // hash independently, most of them -- so a 2049-row budget could remove
    // close to 4098 rows and leave the store at half the target. That is not a
    // bound being overshot, it is thousands of retainable secrets thrown away.
    let mut bucket: HbHashMap<MsgGroupKey, usize, RandomState> = HbHashMap::default();
    for (key, (_, expires_at, _)) in map.iter() {
        if *expires_at != cutoff {
            continue;
        }
        if let Some(rows) = bucket.get_mut(&MsgGroupKeyRef {
            chat: &key.chat,
            msg_id: &key.msg_id,
        }) {
            *rows += 1;
        } else {
            bucket.insert(
                MsgGroupKey {
                    chat: Arc::clone(&key.chat),
                    msg_id: key.msg_id.clone(),
                },
                1,
            );
        }
    }
    // Skipping a group that does not fit rather than stopping outright lets a
    // smaller one still use the remainder. Falling a row or two short of the
    // target is fine: the next insert re-enters through the length guard.
    bucket.retain(|_, rows| {
        if *rows > remaining {
            return false;
        }
        remaining -= *rows;
        true
    });
    map.retain(|key, (_, expires_at, _)| {
        *expires_at != cutoff
            || !bucket.contains_key(&MsgGroupKeyRef {
                chat: &key.chat,
                msg_id: &key.msg_id,
            })
    });
}

/// Bytes a hash table's single allocation occupies. hashbrown reserves a
/// power-of-two bucket count at 7/8 load and pairs every bucket with a control
/// byte, so counting `capacity()` bare slots understates a full table by about
/// a fifth, which on the prekey map is 8 KiB. `std::collections::HashMap` is a
/// hashbrown table, so both map types take the same shape.
fn slots_bytes<K, V>(capacity: usize) -> usize {
    // A map that has never been inserted into owns no allocation at all, and
    // `next_power_of_two()` rounds 0 up to 1 rather than down to nothing.
    if capacity == 0 {
        return 0;
    }
    let buckets = (capacity + capacity / 7).next_power_of_two();
    buckets * (size_of::<(K, V)>() + 1)
}

fn table_bytes<K, V, S>(map: &HashMap<K, V, S>) -> usize {
    slots_bytes::<K, V>(map.capacity())
}

fn hb_table_bytes<K, V, S>(map: &HbHashMap<K, V, S>) -> usize {
    slots_bytes::<K, V>(map.capacity())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn last_read_gate_releases_the_shared_slot() {
        for version_first in [false, true] {
            let store = InMemoryBackend::new();
            let gate = || Arc::new(async_lock::Barrier::new(1));
            store.gate_next_signed_prekey_read(gate());
            store.gate_version_read_after(Some("regular"), 1, gate());
            store.get_version("regular_high").await.unwrap();
            store.get_version("regular").await.unwrap();
            {
                let slot = store.read_gates.lock().unwrap();
                let gates = slot.as_ref().unwrap();
                assert_eq!(gates.version.as_ref().unwrap().skips, 0);
                assert!(gates.signed_prekey.is_some());
            }
            if version_first {
                store.get_version("regular").await.unwrap();
            } else {
                store.load_signed_prekey(1).await.unwrap();
            }
            {
                let slot = store.read_gates.lock().unwrap();
                let gates = slot.as_ref().unwrap();
                assert_eq!(gates.signed_prekey.is_some(), version_first);
                assert_eq!(gates.version.is_some(), !version_first);
            }
            if version_first {
                store.load_signed_prekey(1).await.unwrap();
            } else {
                store.get_version("regular").await.unwrap();
            }
            assert!(store.read_gates.lock().unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn device_account_type_preserves_on_plain_writes_and_clears_on_delete() {
        let backend = InMemoryBackend::new();
        let record = |timestamp: i64| DeviceListRecord {
            user: "15550000001".into(),
            devices: [DeviceInfo::new(0, None)].into(),
            timestamp,
            phash: None,
            raw_id: Some(1),
        };

        backend.update_device_list(record(1)).await.unwrap();
        assert_eq!(
            backend
                .get_device_account_type("15550000001")
                .await
                .unwrap(),
            None,
            "a plain legacy write stores no verified type"
        );

        backend
            .update_device_list_with_account_type(
                record(2),
                DeviceAccountTypeUpdate::Store(ADVEncryptionType::HOSTED),
            )
            .await
            .unwrap();
        assert_eq!(
            backend
                .get_device_account_type("15550000001")
                .await
                .unwrap(),
            Some(ADVEncryptionType::HOSTED)
        );

        backend.update_device_list(record(3)).await.unwrap();
        assert_eq!(
            backend
                .get_device_account_type("15550000001")
                .await
                .unwrap(),
            Some(ADVEncryptionType::HOSTED),
            "a plain rewrite must preserve the stored type"
        );

        backend
            .update_device_lists_with_account_types(
                vec![record(4)],
                vec![DeviceAccountTypeUpdate::Store(ADVEncryptionType::NON_E2EE)],
            )
            .await
            .unwrap();
        assert_eq!(
            backend
                .get_device_account_types(&["15550000001", "missing"])
                .await
                .unwrap(),
            vec![Some(ADVEncryptionType::NON_E2EE), None]
        );

        backend
            .update_device_list_with_account_type(record(5), DeviceAccountTypeUpdate::Clear)
            .await
            .unwrap();
        assert_eq!(
            backend
                .get_device_account_type("15550000001")
                .await
                .unwrap(),
            None,
            "Clear stores unknown while keeping the record"
        );
        assert_eq!(
            backend
                .get_devices("15550000001")
                .await
                .unwrap()
                .unwrap()
                .timestamp,
            5
        );

        // Ordered same-key batches must land in caller order.
        for (updates, expected) in [
            (
                vec![
                    DeviceAccountTypeUpdate::Clear,
                    DeviceAccountTypeUpdate::Store(ADVEncryptionType::HOSTED),
                ],
                Some(ADVEncryptionType::HOSTED),
            ),
            (
                vec![
                    DeviceAccountTypeUpdate::Store(ADVEncryptionType::E2EE),
                    DeviceAccountTypeUpdate::Clear,
                ],
                None,
            ),
            (
                vec![
                    DeviceAccountTypeUpdate::Store(ADVEncryptionType::NON_E2EE),
                    DeviceAccountTypeUpdate::Preserve,
                ],
                Some(ADVEncryptionType::NON_E2EE),
            ),
        ] {
            let count = updates.len();
            backend
                .update_device_lists_with_account_types(
                    (0..count).map(|index| record(10 + index as i64)).collect(),
                    updates,
                )
                .await
                .unwrap();
            assert_eq!(
                backend
                    .get_device_account_type("15550000001")
                    .await
                    .unwrap(),
                expected,
                "ordered same-key batch {expected:?}"
            );
        }

        let mismatch = backend
            .update_device_lists_with_account_types(vec![record(20)], vec![])
            .await
            .expect_err("a count mismatch must fail before writing");
        let crate::store::error::StoreError::Validation(message) = mismatch else {
            panic!("a count mismatch must fail validation");
        };
        assert!(message.contains("records: 1"), "{message}");
        assert!(message.contains("updates: 0"), "{message}");
        assert!(
            !message.contains("15550000001"),
            "the error carries counts only, never user ids: {message}"
        );
        assert_eq!(
            backend
                .get_devices("15550000001")
                .await
                .unwrap()
                .unwrap()
                .timestamp,
            11,
            "the rejected mismatch batch must not overwrite the ordered writes"
        );

        backend.delete_devices("15550000001").await.unwrap();
        assert_eq!(
            backend
                .get_device_account_type("15550000001")
                .await
                .unwrap(),
            None
        );
        assert!(backend.get_devices("15550000001").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn mobile_initializer_rejects_stale_signal_and_invalid_binding() {
        use crate::store::commands::{DeviceCommand, apply_command_to_device};
        use crate::store::{MobileSessionBinding, StoredMobilePlatform};
        let mut device = Device::new();
        let binding = MobileSessionBinding::new(
            crate::types::byte_roles::EnvironmentHash::from_bytes([1; 32]),
            device.mobile_identity_hash(),
            StoredMobilePlatform::Android,
            crate::types::byte_roles::MobileRegistrationContext::from_vec(vec![1]),
            Some(crate::types::byte_roles::MobileRegistrationCheckpoint::from_vec(vec![2])),
        )
        .unwrap();
        apply_command_to_device(&mut device, DeviceCommand::SetMobileSessionBinding(binding));
        let stale = InMemoryBackend::new();
        stale
            .put_identity("15551234567", IdentityKeyBytes::from_bytes([3; 32]))
            .await
            .unwrap();
        assert!(stale.initialize_mobile_device(&device).await.is_err());
        assert!(stale.load().await.unwrap().is_none());
        assert_eq!(
            stale.load_identity("15551234567").await.unwrap(),
            Some(IdentityKeyBytes::from_bytes([3; 32]))
        );
        let fresh = InMemoryBackend::new();
        fresh.initialize_mobile_device(&device).await.unwrap();
        assert!(fresh.initialize_mobile_device(&device).await.is_err());
        let invalid = InMemoryBackend::new();
        let binding = MobileSessionBinding::new(
            crate::types::byte_roles::EnvironmentHash::from_bytes([1; 32]),
            crate::types::byte_roles::MobileIdentityHash::from_bytes([0; 32]),
            StoredMobilePlatform::Android,
            crate::types::byte_roles::MobileRegistrationContext::from_vec(vec![1]),
            None,
        )
        .unwrap();
        apply_command_to_device(&mut device, DeviceCommand::SetMobileSessionBinding(binding));
        assert!(invalid.initialize_mobile_device(&device).await.is_err());
        assert!(invalid.load().await.unwrap().is_none());
    }

    fn is_backend<T: Backend>() {}

    #[tokio::test]
    async fn pending_bounded_group_legacy_alias_preserves_physical_cas_and_lease() {
        let store = InMemoryBackend::new();
        let chat = "120363000000000081@g.us";
        let sender = "200:75@lid";
        let key = PendingInboundKey {
            chat,
            sender,
            id: "LEGACY_ALIAS",
        };
        let logical = PendingInboundKey {
            sender: "200@lid",
            ..key
        };
        store
            .store_pending_inbound(chat, sender, key.id, b"old")
            .await
            .unwrap();
        store
            .store_pending_inbound(chat, "200:75@s.whatsapp.net", key.id, b"other")
            .await
            .unwrap();
        let owner = Arc::new(());
        let weak = Arc::downgrade(&owner);
        let (physical, record) = store
            .read_pending_inbound_group_bounded(
                logical,
                16,
                PendingInboundLease::new(owner.clone()),
            )
            .await
            .unwrap()
            .unwrap();
        drop(owner);
        assert!(
            weak.upgrade().is_some(),
            "returned record retains the owner"
        );
        assert_eq!(physical, sender);
        assert_eq!(record.bytes(), b"old");
        let stale = record.revision();
        drop(record);
        assert!(weak.upgrade().is_none());
        store
            .store_pending_inbound(chat, sender, key.id, b"new")
            .await
            .unwrap();
        assert_eq!(
            store
                .delete_pending_inbound_if(key, stale, 16, PendingInboundLease::new(Arc::new(())))
                .await
                .unwrap(),
            PendingInboundMutation::Conflict
        );
        assert!(
            store
                .read_pending_inbound_group_bounded(
                    logical,
                    2,
                    PendingInboundLease::new(Arc::new(()))
                )
                .await
                .is_err()
        );
        store
            .store_pending_inbound(chat, logical.sender, key.id, b"ambiguous")
            .await
            .unwrap();
        assert!(
            store
                .read_pending_inbound_group_bounded(
                    logical,
                    16,
                    PendingInboundLease::new(Arc::new(()))
                )
                .await
                .is_err()
        );
        assert_eq!(
            store
                .get_pending_inbound(chat, sender, key.id)
                .await
                .unwrap()
                .unwrap(),
            b"new"
        );
        store
            .delete_pending_inbound(chat, logical.sender, key.id)
            .await
            .unwrap();
        let (_, record) = store
            .read_pending_inbound_group_bounded(logical, 16, PendingInboundLease::new(Arc::new(())))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .delete_pending_inbound_if(key, record.revision(), 16, record.lease())
                .await
                .unwrap(),
            PendingInboundMutation::Applied
        );
        assert!(
            store
                .read_pending_inbound_group_bounded(
                    logical,
                    16,
                    PendingInboundLease::new(Arc::new(()))
                )
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn pending_bounded_memory_preserves_revision_and_empty_presence() {
        let backend = InMemoryBackend::new();
        let key = PendingInboundKey {
            chat: "test-chat",
            sender: "test-sender",
            id: "same-id",
        };
        let lease = || PendingInboundLease::new(Arc::new(()));
        let put =
            |bytes: &'static [u8]| PendingInboundPayload::new(Bytes::from_static(bytes), lease());
        backend
            .store_pending_inbound(key.chat, key.sender, key.id, &[])
            .await
            .unwrap();
        let empty = backend
            .read_pending_inbound_bounded(key, 16, lease())
            .await
            .unwrap()
            .unwrap();
        assert!(empty.bytes().is_empty());
        assert_ne!(empty.revision(), PendingInboundRevision::missing());
        assert_eq!(
            backend
                .delete_pending_inbound_if(key, PendingInboundRevision::missing(), 16, lease())
                .await
                .unwrap(),
            PendingInboundMutation::Conflict
        );
        let replacement = put(b"\x0a\x81\x00a");
        let installed = replacement.revision();
        assert_eq!(
            backend
                .replace_pending_inbound_if(key, empty.revision(), replacement, 16)
                .await
                .unwrap(),
            PendingInboundMutation::Applied
        );
        let original = backend
            .read_pending_inbound_bounded(key, 16, lease())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(original.bytes(), b"\x0a\x81\x00a");
        assert_eq!(original.revision(), installed);
        assert_eq!(
            backend
                .replace_pending_inbound_if(key, empty.revision(), put(b"\x0a\x81\x00a"), 16)
                .await
                .unwrap(),
            PendingInboundMutation::Applied
        );
        assert_eq!(
            backend
                .replace_pending_inbound_if(key, empty.revision(), put(b"\x0a\x01a"), 16)
                .await
                .unwrap(),
            PendingInboundMutation::Conflict
        );
        assert_eq!(
            backend
                .delete_pending_inbound_if(key, empty.revision(), 16, lease())
                .await
                .unwrap(),
            PendingInboundMutation::Conflict
        );
        assert_eq!(
            backend
                .read_pending_inbound_bounded(key, 16, lease())
                .await
                .unwrap()
                .unwrap()
                .bytes(),
            original.bytes()
        );
        assert_eq!(
            backend
                .delete_pending_inbound_if(key, original.revision(), 16, lease())
                .await
                .unwrap(),
            PendingInboundMutation::Applied
        );
        assert!(
            backend
                .read_pending_inbound_bounded(key, 16, lease())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn pending_bounded_memory_legacy_write_invalidates_cached_revision() {
        let backend = InMemoryBackend::new();
        let key = PendingInboundKey {
            chat: "test-chat",
            sender: "test-sender",
            id: "legacy-overwrite",
        };
        let lease = || PendingInboundLease::new(Arc::new(()));
        let payload = PendingInboundPayload::new(Bytes::from_static(b"old"), lease());
        let old = payload.revision();
        assert_eq!(
            backend
                .replace_pending_inbound_if(key, PendingInboundRevision::missing(), payload, 16)
                .await
                .unwrap(),
            PendingInboundMutation::Applied
        );
        assert!(
            backend
                .delete_pending_inbound_if(key, old, 2, lease())
                .await
                .is_err()
        );
        backend
            .store_pending_inbound(key.chat, key.sender, key.id, b"new")
            .await
            .unwrap();
        assert_eq!(
            backend
                .delete_pending_inbound_if(key, old, 16, lease())
                .await
                .unwrap(),
            PendingInboundMutation::Conflict
        );
        assert_eq!(
            backend
                .replace_pending_inbound_if(
                    key,
                    old,
                    PendingInboundPayload::new(Bytes::from_static(b"third"), lease()),
                    16,
                )
                .await
                .unwrap(),
            PendingInboundMutation::Conflict
        );
        let record = backend
            .read_pending_inbound_bounded(key, 16, lease())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.bytes(), b"new");
        assert_eq!(record.revision(), PendingInboundRevision::for_bytes(b"new"));
        assert_eq!(
            backend
                .delete_pending_inbound_if(key, record.revision(), 16, lease())
                .await
                .unwrap(),
            PendingInboundMutation::Applied
        );
    }

    #[tokio::test]
    async fn pending_bounded_memory_rejects_oversize_without_mutation() {
        let backend = InMemoryBackend::new();
        let key = PendingInboundKey {
            chat: "test-chat",
            sender: "test-sender",
            id: "large",
        };
        let lease = || PendingInboundLease::new(Arc::new(()));
        backend
            .store_pending_inbound(key.chat, key.sender, key.id, &[1; 32])
            .await
            .unwrap();
        assert!(
            backend
                .read_pending_inbound_bounded(key, 16, lease())
                .await
                .is_err()
        );
        assert!(
            backend
                .replace_pending_inbound_if(
                    key,
                    PendingInboundRevision::missing(),
                    PendingInboundPayload::new(Bytes::from_static(b"small"), lease()),
                    16
                )
                .await
                .is_err()
        );
        assert!(
            backend
                .delete_pending_inbound_if(key, PendingInboundRevision::missing(), 16, lease())
                .await
                .is_err()
        );
        assert_eq!(
            backend
                .get_pending_inbound(key.chat, key.sender, key.id)
                .await
                .unwrap()
                .unwrap(),
            [1; 32]
        );
        backend
            .delete_pending_inbound(key.chat, key.sender, key.id)
            .await
            .unwrap();
        assert!(
            backend
                .replace_pending_inbound_if(
                    key,
                    PendingInboundRevision::missing(),
                    PendingInboundPayload::new(Bytes::from_static(&[2; 32]), lease()),
                    16
                )
                .await
                .is_err()
        );
        assert!(
            backend
                .get_pending_inbound(key.chat, key.sender, key.id)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn in_memory_backend_implements_backend() {
        is_backend::<InMemoryBackend>();
    }

    /// The batch read returns only what exists, keyed as requested: a send's
    /// prefetch tells hits from misses by set difference.
    #[tokio::test]
    async fn get_sessions_batch_returns_only_hits() {
        let backend = InMemoryBackend::new();
        let first: Arc<str> = "15550000001:1@s.whatsapp.net".into();
        let second: Arc<str> = "15550000002:2@s.whatsapp.net".into();
        let missing: Arc<str> = "15550000003:3@s.whatsapp.net".into();
        backend
            .put_sessions_batch(&[
                (first.clone(), Bytes::from_static(b"first")),
                (second.clone(), Bytes::from_static(b"second")),
            ])
            .await
            .unwrap();

        let loaded = backend
            .get_sessions_batch(&[first.clone(), missing.clone(), second.clone()])
            .await
            .unwrap();
        assert_eq!(loaded.len(), 2, "misses are omitted, not returned empty");
        assert_eq!(loaded[0], (first, Bytes::from_static(b"first")));
        assert_eq!(loaded[1], (second, Bytes::from_static(b"second")));

        assert!(
            backend
                .get_sessions_batch(&[missing])
                .await
                .unwrap()
                .is_empty()
        );
        assert!(backend.get_sessions_batch(&[]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn put_sessions_batch_inserts_and_updates() {
        let backend = InMemoryBackend::new();
        let first: Arc<str> = "15550000001:1@s.whatsapp.net".into();
        let second: Arc<str> = "15550000002:2@s.whatsapp.net".into();

        backend
            .put_sessions_batch(&[
                (first.clone(), Bytes::from_static(b"first")),
                (second.clone(), Bytes::from_static(b"second")),
            ])
            .await
            .unwrap();
        backend
            .put_sessions_batch(&[(first.clone(), Bytes::from_static(b"updated"))])
            .await
            .unwrap();

        assert_eq!(
            backend.get_session(&first).await.unwrap().unwrap(),
            Bytes::from_static(b"updated")
        );
        assert_eq!(
            backend.get_session(&second).await.unwrap().unwrap(),
            Bytes::from_static(b"second")
        );
    }

    /// A connect-sized batch: every id must be readable back, and a later batch
    /// repeating an id must overwrite it rather than duplicate or drop it. This
    /// is what pins `store_prekeys_batch` idempotent per id across the reserve.
    #[tokio::test]
    async fn store_prekeys_batch_stores_every_key() {
        const COUNT: u32 = 812;
        let backend = InMemoryBackend::new();

        let batch: Vec<(u32, Bytes)> = (1..=COUNT)
            .map(|id| (id, Bytes::from(format!("record-{id}"))))
            .collect();
        backend
            .store_prekeys_batch(&batch, PreKeyUploadState::Pending)
            .await
            .unwrap();

        for id in 1..=COUNT {
            assert_eq!(
                backend.load_prekey(id).await.unwrap(),
                Some(Bytes::from(format!("record-{id}"))),
                "prekey {id} must survive the batch write"
            );
        }
        assert_eq!(backend.get_max_prekey_id().await.unwrap(), COUNT);

        backend
            .store_prekeys_batch(
                &[(7, Bytes::from_static(b"rewritten"))],
                PreKeyUploadState::Uploaded,
            )
            .await
            .unwrap();
        assert_eq!(
            backend.load_prekey(7).await.unwrap(),
            Some(Bytes::from_static(b"rewritten"))
        );
        assert_eq!(
            backend.state.lock().await.prekeys.len(),
            COUNT as usize,
            "re-storing an existing id must not add a row"
        );
    }

    #[tokio::test]
    async fn packed_prekeys_keep_offsets_after_remove_and_overwrite() {
        let backend = InMemoryBackend::new();
        let first = 20;
        let mut bytes = Vec::new();
        let mut ends = Vec::new();
        for index in 0..64u8 {
            bytes.extend(std::iter::repeat_n(index, usize::from(index % 3) + 1));
            ends.push(bytes.len() as u32);
        }
        backend
            .store_packed_prekeys(
                PackedPreKeys::new(first, bytes.into(), ends).unwrap(),
                PreKeyUploadState::Pending,
            )
            .await
            .unwrap();
        backend.remove_prekey(first).await.unwrap();
        backend.remove_prekey(first).await.unwrap();
        backend.remove_prekey(first + 63).await.unwrap();
        backend
            .store_prekey(first + 1, b"new", PreKeyUploadState::Pending)
            .await
            .unwrap();
        assert_eq!(backend.get_max_prekey_id().await.unwrap(), first + 62);
        assert_eq!(
            backend
                .load_prekeys_batch(&[first, first + 1, first + 2, first + 63])
                .await
                .unwrap(),
            vec![
                (first + 1, Bytes::from_static(b"new")),
                (first + 2, Bytes::from_static(&[2; 3]))
            ],
        );
        for id in first + 2..first + 63 {
            backend.remove_prekey(id).await.unwrap();
        }
        assert!(backend.state.lock().await.prekeys.runs.is_none());
        assert_eq!(backend.get_max_prekey_id().await.unwrap(), first + 1);
    }

    #[test]
    fn single_prekey_run_preserves_its_allocation_size() {
        enum OriginalRecords {
            Slices(Box<[Option<Bytes>]>),
            Packed(PackedPreKeys),
        }
        struct OriginalRun {
            first: u32,
            records: OriginalRecords,
            occupied: usize,
        }
        let original = OriginalRun {
            first: 1,
            records: OriginalRecords::Slices(Box::new([])),
            occupied: 0,
        };
        let packed = OriginalRecords::Packed(
            PackedPreKeys::new(1, Bytes::from_static(b"a"), vec![1]).unwrap(),
        );
        assert!(
            matches!(&original.records, OriginalRecords::Slices(records) if records.is_empty())
        );
        assert!(matches!(packed, OriginalRecords::Packed(records) if records.len() == 1));
        assert_eq!((original.first, original.occupied), (1, 0));
        assert_eq!(size_of::<PreKeyRuns>(), size_of::<OriginalRun>());
    }

    #[test]
    fn mostly_consumed_packed_prekey_runs_release_their_payload() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct TrackedPayload {
            data: Vec<u8>,
            dropped: Arc<AtomicBool>,
        }
        impl AsRef<[u8]> for TrackedPayload {
            fn as_ref(&self) -> &[u8] {
                &self.data
            }
        }
        impl Drop for TrackedPayload {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::SeqCst);
            }
        }

        let mut table = PreKeyTable::default();
        let bytes: Vec<_> = (0..812)
            .flat_map(|index| std::iter::repeat_n(index as u8, 70))
            .collect();
        let ends = (1..=812).map(|end| end * 70).collect();
        let dropped = Arc::new(AtomicBool::new(false));
        let tracked_bytes = Bytes::from_owner(TrackedPayload {
            data: bytes,
            dropped: Arc::clone(&dropped),
        });
        table.insert_packed(PackedPreKeys::new(1, tracked_bytes, ends).unwrap());
        let before = table.heap_bytes();
        let old_view = table.get(1).unwrap();
        for id in 1..=711 {
            table.remove(id);
        }
        assert_eq!(table.len(), 101);
        assert_eq!(table.max_id(), 812);
        assert_eq!(before - table.heap_bytes(), 711 * 70);
        assert_eq!(old_view.as_ref(), &[0; 70]);
        // While old_view is kept alive, the original payload backing remains referenced.
        assert!(!dropped.load(Ordering::SeqCst));
        drop(old_view);
        // Dropping old_view releases the original buffer completely because compaction replaced table.bytes.
        assert!(dropped.load(Ordering::SeqCst));

        assert!(table.get(711).is_none());
        for id in 712..=812 {
            assert_eq!(table.get(id).unwrap().as_ref(), &[(id - 1) as u8; 70]);
        }
        table.remove(812);
        assert_eq!(table.max_id(), 811);
    }

    #[test]
    fn packed_prekey_refills_keep_disjoint_batches_compact() {
        fn records(first: u32, value: u8) -> PackedPreKeys {
            PackedPreKeys::new(
                first,
                Bytes::from(vec![value; 70 * 800]),
                (1..=800).map(|end| end * 70).collect(),
            )
            .unwrap()
        }

        let mut packed = PreKeyTable::default();
        let mut sparse_control = PreKeyTable::default();
        for table in [&mut packed, &mut sparse_control] {
            table.insert_packed(records(1, 1));
            for id in 1..=600 {
                table.remove(id);
            }
        }
        packed.insert_packed(records(1001, 2));
        sparse_control.insert_batch(&records(1001, 2).into_records());
        assert_eq!(packed.len(), sparse_control.len());
        assert_eq!(packed.runs().len(), 2);
        assert!(packed.sparse.is_empty());
        assert!(packed.heap_bytes() < sparse_control.heap_bytes());
        for id in 1..=1801 {
            assert_eq!(packed.get(id), sparse_control.get(id));
        }
        assert_eq!(packed.max_id(), 1800);
        packed.insert_packed(records(1751, 3));
        assert_eq!(packed.get(1750).unwrap()[0], 2);
        assert_eq!(packed.get(1751).unwrap()[0], 3);
        assert_eq!(packed.max_id(), 2550);
        for id in 1001..=2550 {
            packed.remove(id);
        }
        assert_eq!(packed.runs().len(), 1);
        assert_eq!(packed.max_id(), 800);
    }

    #[test]
    fn replaying_a_slice_run_after_a_packed_refill_does_not_reserve_sparse_rows() {
        let mut table = PreKeyTable::default();
        let keys: Vec<_> = (1..=64)
            .map(|id| (id, Bytes::from_static(b"old")))
            .collect();
        table.insert_batch(&keys);
        let refill =
            PackedPreKeys::new(65, Bytes::from_static(&[1; 64]), (1..=64).collect()).unwrap();
        table.insert_packed(refill);
        assert_eq!(table.runs().len(), 2);
        table.insert_batch(&keys);
        assert_eq!(table.sparse.capacity(), 0);
        table.insert_batch(&[(65, Bytes::from_static(b"new"))]);
        assert_eq!(table.get(65).as_deref(), Some(b"new".as_slice()));
        assert_eq!(table.len(), 128);
    }

    #[tokio::test]
    async fn dense_prekeys_handle_holes_reinsertion_and_sparse_ids() {
        let backend = InMemoryBackend::new();
        let first = u32::MAX - 63;
        let batch: Vec<_> = (first..=u32::MAX)
            .map(|id| (id, Bytes::from_static(b"original")))
            .collect();
        backend
            .store_prekeys_batch(&batch, PreKeyUploadState::Pending)
            .await
            .unwrap();
        backend
            .store_prekey(1, b"sparse", PreKeyUploadState::Pending)
            .await
            .unwrap();
        backend.remove_prekey(u32::MAX).await.unwrap();
        assert_eq!(backend.get_max_prekey_id().await.unwrap(), u32::MAX - 1);
        backend
            .store_prekey(u32::MAX, b"", PreKeyUploadState::Pending)
            .await
            .unwrap();
        assert_eq!(
            backend.load_prekeys_batch(&[u32::MAX, 2, 1]).await.unwrap(),
            [(u32::MAX, Bytes::new()), (1, Bytes::from_static(b"sparse"))]
        );
        for (id, _) in batch {
            backend.remove_prekey(id).await.unwrap();
        }
        assert!(backend.state.lock().await.prekeys.runs.is_none());
        assert_eq!(backend.get_max_prekey_id().await.unwrap(), 1);
    }

    /// Reserving for the batch length must leave the table exactly the size the
    /// row count alone demands — the point of the reserve is to reach that size
    /// in one allocation, not to reach a bigger one. The control map is grown
    /// one insert at a time, which is the un-reserved shape; hashbrown sizes a
    /// table from the element count alone, so the two must agree. The second
    /// pass covers the reserve landing on an already-populated map, where
    /// reserving the full batch length on top of the existing rows would be
    /// visible as a doubled table.
    #[tokio::test]
    async fn store_prekeys_batch_reserve_does_not_over_grow_the_table() {
        const COUNT: u32 = 812;
        let backend = InMemoryBackend::new();
        let mut control: HashMap<u32, ()> = HashMap::new();

        for pass in 0..2u32 {
            let first = pass * COUNT + 1;
            let batch: Vec<(u32, Bytes)> = (first..first + COUNT)
                .map(|id| (id * 2, Bytes::from_static(b"record")))
                .collect();
            backend
                .store_prekeys_batch(&batch, PreKeyUploadState::Pending)
                .await
                .unwrap();
            for id in first..first + COUNT {
                control.insert(id * 2, ());
            }

            let state = backend.state.lock().await;
            assert_eq!(state.prekeys.len(), control.len());
            assert_eq!(
                state.prekeys.sparse.capacity(),
                control.capacity(),
                "pass {pass}: the reserved table must match an incrementally grown one"
            );
        }
    }

    /// Replaying a stored window must not grow the table by one bucket. The
    /// trait permits a batch to overwrite ids, and a table grown for rows that
    /// were only overwritten never shrinks back — so a reservation taken on the
    /// bare batch length would retain an extra table forever, which is exactly
    /// the residency this change claims not to touch.
    #[tokio::test]
    async fn replaying_a_stored_batch_does_not_grow_the_table() {
        const COUNT: u32 = 812;
        let backend = InMemoryBackend::new();
        let batch: Vec<(u32, Bytes)> = (1..=COUNT)
            .map(|id| (id, Bytes::from_static(b"record")))
            .collect();

        backend
            .store_prekeys_batch(&batch, PreKeyUploadState::Pending)
            .await
            .unwrap();
        let settled = backend.state.lock().await.prekeys.sparse.capacity();

        // Same ids twice more: every row is an overwrite, so nothing is added.
        backend
            .store_prekeys_batch(&batch, PreKeyUploadState::Uploaded)
            .await
            .unwrap();
        backend
            .store_prekeys_batch(&batch, PreKeyUploadState::Uploaded)
            .await
            .unwrap();

        let state = backend.state.lock().await;
        assert_eq!(state.prekeys.len(), COUNT as usize, "no rows were added");
        assert_eq!(
            state.prekeys.sparse.capacity(),
            settled,
            "an all-overwrite batch must not enlarge the table"
        );
    }

    /// A batch whose ids repeat stores one row per distinct id, so sizing the
    /// table from the batch length would leave it holding a table for rows that
    /// never existed. The reservation is skipped unless the batch is strictly
    /// ascending, which is what makes its ids provably distinct.
    #[tokio::test]
    async fn a_batch_of_repeated_ids_does_not_reserve_for_them() {
        const COUNT: usize = 812;
        let backend = InMemoryBackend::new();
        let batch: Vec<(u32, Bytes)> = (0..COUNT)
            .map(|i| (7, Bytes::from(format!("record-{i}"))))
            .collect();

        backend
            .store_prekeys_batch(&batch, PreKeyUploadState::Pending)
            .await
            .unwrap();

        // One row survives — the last write for id 7 — so the table must be
        // sized for one row, not for the 812 entries that were handed over.
        let mut control: HashMap<u32, ()> = HashMap::new();
        control.insert(7, ());

        let state = backend.state.lock().await;
        assert_eq!(state.prekeys.len(), 1, "last write wins per id");
        assert_eq!(
            state.prekeys.sparse.capacity(),
            control.capacity(),
            "a repeated-id batch must not size the table by its length"
        );
        drop(state);
        assert_eq!(
            backend.load_prekey(7).await.unwrap(),
            Some(Bytes::from(format!("record-{}", COUNT - 1)))
        );
    }

    #[tokio::test]
    async fn group_metadata_round_trip() {
        use crate::store::traits::ProtocolStore;
        let backend = InMemoryBackend::new();
        let jid = "120363000000000001@g.us";

        assert!(backend.get_group_metadata(jid).await.unwrap().is_none());
        backend.put_group_metadata(jid, b"blob-v1").await.unwrap();
        assert_eq!(
            backend.get_group_metadata(jid).await.unwrap().as_deref(),
            Some(&b"blob-v1"[..])
        );
        backend.put_group_metadata(jid, b"blob-v2").await.unwrap();
        assert_eq!(
            backend.get_group_metadata(jid).await.unwrap().as_deref(),
            Some(&b"blob-v2"[..])
        );
        // Delete drops the blob so the next query re-fetches in full.
        backend.delete_group_metadata(jid).await.unwrap();
        assert!(backend.get_group_metadata(jid).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn retirement_intent_is_independent_of_the_blob() {
        use crate::store::traits::ProtocolStore;

        let backend = InMemoryBackend::new();
        let jid = "120363000000000001@g.us";
        let other = "120363000000000099@g.us";

        assert_eq!(backend.group_retirement_intent(jid).await.unwrap(), None);
        backend
            .put_group_retirement_intent(jid, &GroupRetirementToken::from_bytes([7u8; 16]))
            .await
            .unwrap();
        assert_eq!(
            backend.group_retirement_intent(jid).await.unwrap(),
            Some(GroupRetirementToken::from_bytes([7u8; 16]))
        );
        assert_eq!(backend.group_retirement_intent(other).await.unwrap(), None);

        backend.put_group_metadata(jid, b"blob").await.unwrap();
        backend.delete_group_metadata(jid).await.unwrap();
        assert_eq!(
            backend.group_retirement_intent(jid).await.unwrap(),
            Some(GroupRetirementToken::from_bytes([7u8; 16])),
            "deleting the blob must not clear the intent"
        );

        assert!(
            !backend
                .clear_group_retirement_intent(jid, &GroupRetirementToken::from_bytes([9u8; 16]))
                .await
                .unwrap(),
            "a stale token must not clear a newer intent"
        );
        assert_eq!(
            backend.group_retirement_intent(jid).await.unwrap(),
            Some(GroupRetirementToken::from_bytes([7u8; 16]))
        );
        assert!(
            backend
                .clear_group_retirement_intent(jid, &GroupRetirementToken::from_bytes([7u8; 16]))
                .await
                .unwrap()
        );
        assert_eq!(backend.group_retirement_intent(jid).await.unwrap(), None);
    }

    #[tokio::test]
    async fn batch_mac_read_matches_individual_lookups_across_collections() {
        let backend = InMemoryBackend::new();
        for (name, value) in [("regular", 3), ("critical", 4)] {
            let rows = [1, 2].map(|key| AppStateMutationMAC {
                index_mac: AppStateIndexMac::from_vec(vec![key; 32]),
                value_mac: AppStateValueMac::from_vec(vec![value; key as usize]),
            });
            backend.put_mutation_macs(name, 1, &rows).await.unwrap();
        }
        let keys = [[2; 32], [1; 32], [2; 32], [9; 32]];
        for name in ["regular", "critical", "missing"] {
            let mut expected = HashMap::new();
            for key in keys {
                if let Some(value) = backend
                    .get_mutation_mac(name, &AppStateIndexMac::from_vec(key.to_vec()))
                    .await
                    .unwrap()
                {
                    expected.insert(key, value);
                }
            }
            assert_eq!(
                backend.get_mutation_macs(name, &keys).await.unwrap(),
                expected
            );
        }
        assert!(
            backend
                .get_mutation_macs("regular", &[])
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn clear_mutation_macs_wipes_only_named_collection() {
        use crate::store::traits::AppSyncStore;
        let backend = InMemoryBackend::new();
        let mac = |i: u8, v: u8| AppStateMutationMAC {
            index_mac: AppStateIndexMac::from_vec(vec![i]),
            value_mac: AppStateValueMac::from_vec(vec![v]),
        };
        backend
            .put_mutation_macs("regular", 1, &[mac(1, 10)])
            .await
            .unwrap();
        backend
            .put_mutation_macs("critical", 1, &[mac(2, 20)])
            .await
            .unwrap();

        backend.clear_mutation_macs("regular").await.unwrap();

        assert!(
            backend
                .get_mutation_mac("regular", &AppStateIndexMac::from_vec(vec![1]))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            backend
                .get_mutation_mac("critical", &AppStateIndexMac::from_vec(vec![2]))
                .await
                .unwrap(),
            Some(AppStateValueMac::from_vec(vec![20]))
        );
    }

    #[tokio::test]
    async fn mutation_macs_preserve_variable_lengths_and_isolate_collections() {
        let backend = InMemoryBackend::new();
        for len in [0, 1, 31, 32, 33, 257] {
            let index = vec![7; len];
            let value = vec![9; len + 3];
            for name in ["", "regular", "regular\0", "同步"] {
                let mutation = AppStateMutationMAC {
                    index_mac: AppStateIndexMac::from_vec(index.clone()),
                    value_mac: AppStateValueMac::from_vec(value.clone()),
                };
                backend
                    .put_mutation_macs(name, 1, &[mutation])
                    .await
                    .unwrap();
                let mut returned = backend
                    .get_mutation_mac(name, &AppStateIndexMac::from_vec(index.clone()))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(returned.as_slice(), value.as_slice());
                returned.clear();
                assert_eq!(
                    backend
                        .get_mutation_mac(name, &AppStateIndexMac::from_vec(index.clone()))
                        .await
                        .unwrap(),
                    Some(AppStateValueMac::from_vec(value.clone()))
                );
            }
            backend
                .delete_mutation_macs("regular", &[AppStateIndexMac::from_vec(index.clone())])
                .await
                .unwrap();
            assert_eq!(
                backend
                    .get_mutation_mac("regular", &AppStateIndexMac::from_vec(index.clone()),)
                    .await
                    .unwrap(),
                None
            );
            assert_eq!(
                backend
                    .get_mutation_mac("regular\0", &AppStateIndexMac::from_vec(index.clone()),)
                    .await
                    .unwrap(),
                Some(AppStateValueMac::from_vec(value))
            );
            let replacement = AppStateMutationMAC {
                index_mac: AppStateIndexMac::from_vec(index.clone()),
                value_mac: AppStateValueMac::from_vec(vec![]),
            };
            backend
                .put_mutation_macs("同步", 2, &[replacement])
                .await
                .unwrap();
            assert_eq!(
                backend
                    .get_mutation_mac("同步", &AppStateIndexMac::from_vec(index.clone()))
                    .await
                    .unwrap(),
                Some(AppStateValueMac::from_vec(vec![]))
            );
        }
        assert_eq!(backend.resource_report().await.pages, Some(18));
        backend.clear_mutation_macs("同步").await.unwrap();
        assert_eq!(backend.resource_report().await.pages, Some(12));
    }

    #[test]
    fn mutation_mac_entry_layout_is_smaller_without_capacity_words() {
        // The old entry had three growable containers (String + two Vecs). The
        // compact entry has boxed DST pointers and no spare-capacity words.
        // Compare the actual entry types, rather than assuming that a private
        // struct has the same layout as an equivalent tuple. The relational
        // budget remains valid on 32- and 64-bit targets without prescribing a
        // pointer width or relying on unspecified field ordering.
        let compact = size_of::<(MutationMacKey, Box<[u8]>)>();
        let previous = size_of::<((String, Vec<u8>), Vec<u8>)>();
        assert!(
            previous - compact >= size_of::<usize>(),
            "boxed mutation-MAC entries must retain fewer capacity fields"
        );
    }

    #[tokio::test]
    async fn mutation_mac_report_accounts_table_keys_and_payloads() {
        let backend = InMemoryBackend::new();
        let name = "regular";
        let index_mac = vec![1, 2, 3, 4, 5];
        let value_mac = vec![6, 7, 8];
        backend
            .put_mutation_macs(
                name,
                1,
                &[AppStateMutationMAC {
                    index_mac: AppStateIndexMac::from_vec(index_mac.clone()),
                    value_mac: AppStateValueMac::from_vec(value_mac.clone()),
                }],
            )
            .await
            .unwrap();

        let expected = {
            let state = backend.state.lock().await;
            let table = hb_table_bytes(&state.mutation_macs);
            let payload = state
                .mutation_macs
                .iter()
                .map(|(key, value)| key.collection.len() + key.index_mac.len() + value.len())
                .sum::<usize>();
            table + payload
        };
        let report = backend.resource_report().await;
        assert_eq!(report.pages, Some(1));
        assert_eq!(report.memory_bytes, Some(expected as u64));
    }

    #[tokio::test]
    async fn base_key_fields_and_retention_remain_independent() {
        let backend = InMemoryBackend::new();
        for (address, message_id) in [("a", "bc"), ("ab", "c"), ("", ""), ("用户", "消息")] {
            backend
                .save_base_key(address, message_id, b"key")
                .await
                .unwrap();
        }
        backend.delete_base_key("a", "bc").await.unwrap();
        assert!(!backend.has_same_base_key("a", "bc", b"key").await.unwrap());
        assert!(backend.has_same_base_key("ab", "c", b"key").await.unwrap());
        assert_eq!(backend.delete_expired_base_keys(i64::MIN).await.unwrap(), 0);
        assert_eq!(backend.resource_report().await.pages, Some(3));
        assert_eq!(backend.delete_expired_base_keys(i64::MAX).await.unwrap(), 3);
        assert_eq!(backend.resource_report().await.pages, Some(0));
    }

    #[tokio::test]
    async fn base_key_borrowed_lookups_preserve_exact_key_matching() {
        use crate::store::traits::ProtocolStore;
        let backend = InMemoryBackend::new();
        let address = "15550000001:1@s.whatsapp.net";
        let message_id = "base-key-test";

        backend
            .save_base_key(address, message_id, b"base-key")
            .await
            .unwrap();
        assert!(
            backend
                .has_same_base_key(address, message_id, b"base-key")
                .await
                .unwrap()
        );
        assert!(
            !backend
                .has_same_base_key(address, message_id, b"different")
                .await
                .unwrap()
        );
        // A near miss in either field must not compare equal.
        assert!(
            !backend
                .has_same_base_key(address, "base-key-test-2", b"base-key")
                .await
                .unwrap()
        );

        backend.delete_base_key(address, message_id).await.unwrap();
        assert!(
            !backend
                .has_same_base_key(address, message_id, b"base-key")
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn has_signal_state_for_user_matches_by_user_prefix() {
        let backend = InMemoryBackend::new();
        let user = "5511999990000";

        assert!(!backend.has_signal_state_for_user(user).await.unwrap());

        // Device 0 is keyed `user@server`.
        backend
            .put_session("5511999990000@s.whatsapp.net", b"sess")
            .await
            .unwrap();
        assert!(backend.has_signal_state_for_user(user).await.unwrap());

        // A different user that this one is a prefix of must NOT match.
        let other = InMemoryBackend::new();
        other
            .put_session("55119999900001@s.whatsapp.net", b"sess")
            .await
            .unwrap();
        assert!(!other.has_signal_state_for_user(user).await.unwrap());

        // Non-zero device is keyed `user:dev@server`; identity-only also counts.
        let dev = InMemoryBackend::new();
        dev.put_identity(
            "5511999990000:5@s.whatsapp.net",
            IdentityKeyBytes::from_bytes([7u8; 32]),
        )
        .await
        .unwrap();
        assert!(dev.has_signal_state_for_user(user).await.unwrap());
    }

    #[tokio::test]
    async fn get_sent_message_preserves_payload_and_expiry() {
        let backend = InMemoryBackend::new();
        let chat = "120363000000000001@g.us";
        backend
            .store_sent_message(chat, "READ", b"payload")
            .await
            .unwrap();
        backend
            .state
            .lock()
            .await
            .sent_messages
            .get_mut(&(chat.into(), "READ".into()))
            .unwrap()
            .timestamp = 1;
        for _ in 0..2 {
            assert_eq!(
                backend
                    .get_sent_message(chat, "READ")
                    .await
                    .unwrap()
                    .as_deref(),
                Some(b"payload".as_slice())
            );
        }
        assert!(
            backend
                .get_sent_message(chat, "MISSING")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_sent_message("120363000000000002@g.us", "READ")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(backend.delete_expired_sent_messages(2).await.unwrap(), 1);
        assert!(
            backend
                .get_sent_message(chat, "READ")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn store_sent_message_is_memory_bounded() {
        let backend = InMemoryBackend::new();
        for i in 0..(MAX_SENT_MESSAGES + 500) {
            backend
                .store_sent_message("chat@g.us", &format!("m{i}"), b"payload")
                .await
                .unwrap();
        }
        let len = backend.state.lock().await.sent_messages.len();
        assert!(
            len <= MAX_SENT_MESSAGES,
            "sent_messages must stay within the hard cap, got {len}"
        );
        // The most recently stored message is inserted after eviction, so it
        // always survives.
        let last = format!("m{}", MAX_SENT_MESSAGES + 500 - 1);
        assert!(
            backend
                .take_sent_message("chat@g.us", &last)
                .await
                .unwrap()
                .is_some(),
            "the newest message must survive count-cap eviction"
        );
    }

    /// Under a flood every entry lands in the same second, so the eviction
    /// cutoff is a timestamp shared by the whole map. Dropping everything at or
    /// below it would clear the store instead of trimming it, losing the
    /// retry/receipt payloads of messages that were just sent.
    #[tokio::test]
    async fn store_sent_message_eviction_trims_when_all_timestamps_tie() {
        let backend = InMemoryBackend::new();
        for i in 0..MAX_SENT_MESSAGES {
            backend
                .store_sent_message("chat@g.us", &format!("m{i}"), b"payload")
                .await
                .unwrap();
        }
        // Pin the tie instead of relying on the loop finishing inside one
        // second: the clock advancing mid-run would silently exercise the
        // ordinary multi-bucket path rather than the case under test.
        {
            let mut s = backend.state.lock().await;
            for entry in s.sent_messages.values_mut() {
                entry.timestamp = 1_000;
            }
        }

        // The map is at the cap, so this insert is the one that evicts.
        backend
            .store_sent_message("chat@g.us", "trigger", b"payload")
            .await
            .unwrap();

        let target = MAX_SENT_MESSAGES * 3 / 4;
        let s = backend.state.lock().await;
        assert_eq!(
            s.sent_messages.len(),
            target + 1,
            "eviction must trim to 3/4 of the cap plus the insert that triggered it"
        );
        assert!(
            s.sent_messages
                .contains_key(&("chat@g.us".to_string(), "trigger".to_string())),
            "the insert that triggered eviction must survive it"
        );
    }

    /// With distinct timestamps the cutoff bucket must not shield older
    /// entries: arbitrary map iteration order used to decide who went first.
    #[tokio::test]
    async fn store_sent_message_eviction_drops_the_oldest_first() {
        let backend = InMemoryBackend::new();
        for i in 0..MAX_SENT_MESSAGES {
            backend
                .store_sent_message("chat@g.us", &format!("m{i}"), b"payload")
                .await
                .unwrap();
        }
        // Two buckets: a minority strictly older than the rest. Every one of the
        // old bucket has to go before anything from the newer bucket does.
        let old_ids: Vec<String> = (0..16).map(|i| format!("m{i}")).collect();
        {
            let mut s = backend.state.lock().await;
            for (key, entry) in s.sent_messages.iter_mut() {
                entry.timestamp = if old_ids.contains(&key.1) { 500 } else { 1_000 };
            }
        }

        backend
            .store_sent_message("chat@g.us", "trigger", b"payload")
            .await
            .unwrap();

        let s = backend.state.lock().await;
        for id in &old_ids {
            assert!(
                !s.sent_messages
                    .contains_key(&("chat@g.us".to_string(), id.clone())),
                "entry {id} is older than the cutoff and must have been evicted"
            );
        }
    }

    #[tokio::test]
    async fn msg_secret_round_trip() {
        let backend = InMemoryBackend::new();
        let secret = MessageSecret::from_bytes([7u8; 32]);
        backend
            .put_msg_secret("12345@s.whatsapp.net", "9999@lid", "MID1", &secret)
            .await
            .unwrap();
        let got = backend
            .get_msg_secret("12345@s.whatsapp.net", "9999@lid", "MID1")
            .await
            .unwrap();
        assert_eq!(got, Some(secret));
    }

    #[tokio::test]
    async fn msg_secret_miss_returns_none() {
        let backend = InMemoryBackend::new();
        assert!(
            backend
                .get_msg_secret("12345@s.whatsapp.net", "9999@lid", "MID1")
                .await
                .unwrap()
                .is_none(),
            "absent secret must return None"
        );
    }

    #[tokio::test]
    async fn msg_secret_keyed_by_all_three_columns() {
        // Same chat+sender, different msg_id → independent entries.
        // Same chat+msg_id, different sender → independent entries.
        // Same sender+msg_id, different chat → independent entries.
        let backend = InMemoryBackend::new();
        backend
            .put_msg_secret(
                "chatA",
                "senderX",
                "M1",
                &MessageSecret::from_bytes([1u8; 32]),
            )
            .await
            .unwrap();
        backend
            .put_msg_secret(
                "chatA",
                "senderX",
                "M2",
                &MessageSecret::from_bytes([2u8; 32]),
            )
            .await
            .unwrap();
        backend
            .put_msg_secret(
                "chatA",
                "senderY",
                "M1",
                &MessageSecret::from_bytes([3u8; 32]),
            )
            .await
            .unwrap();
        backend
            .put_msg_secret(
                "chatB",
                "senderX",
                "M1",
                &MessageSecret::from_bytes([4u8; 32]),
            )
            .await
            .unwrap();

        assert_eq!(
            backend
                .get_msg_secret("chatA", "senderX", "M1")
                .await
                .unwrap()
                .unwrap(),
            MessageSecret::from_bytes([1u8; 32])
        );
        assert_eq!(
            backend
                .get_msg_secret("chatA", "senderX", "M2")
                .await
                .unwrap()
                .unwrap(),
            MessageSecret::from_bytes([2u8; 32])
        );
        assert_eq!(
            backend
                .get_msg_secret("chatA", "senderY", "M1")
                .await
                .unwrap()
                .unwrap(),
            MessageSecret::from_bytes([3u8; 32])
        );
        assert_eq!(
            backend
                .get_msg_secret("chatB", "senderX", "M1")
                .await
                .unwrap()
                .unwrap(),
            MessageSecret::from_bytes([4u8; 32])
        );
    }

    #[tokio::test]
    async fn msg_secret_batch_round_trip_and_overwrite() {
        let backend = InMemoryBackend::new();
        let stored = backend
            .put_msg_secrets(vec![
                MsgSecretEntry {
                    chat: "chat".into(),
                    sender: "sender".into(),
                    msg_id: "M1".into(),
                    secret: MessageSecret::from_bytes(
                        [1u8; crate::reporting_token::MESSAGE_SECRET_SIZE],
                    ),
                    expires_at: 0,
                    message_ts: 0,
                },
                MsgSecretEntry {
                    chat: "chat".into(),
                    sender: "sender".into(),
                    msg_id: "M2".into(),
                    secret: MessageSecret::from_bytes(
                        [2u8; crate::reporting_token::MESSAGE_SECRET_SIZE],
                    ),
                    expires_at: 0,
                    message_ts: 0,
                },
                MsgSecretEntry {
                    chat: "chat".into(),
                    sender: "sender".into(),
                    msg_id: "M1".into(),
                    secret: MessageSecret::from_bytes(
                        [9u8; crate::reporting_token::MESSAGE_SECRET_SIZE],
                    ),
                    expires_at: 0,
                    message_ts: 0,
                },
            ])
            .await
            .unwrap();

        assert_eq!(stored, 3);
        assert_eq!(
            backend
                .get_msg_secret("chat", "sender", "M1")
                .await
                .unwrap()
                .unwrap(),
            MessageSecret::from_bytes([9u8; 32])
        );
        assert_eq!(
            backend
                .get_msg_secret("chat", "sender", "M2")
                .await
                .unwrap()
                .unwrap(),
            MessageSecret::from_bytes([2u8; 32])
        );
    }

    #[tokio::test]
    async fn empty_message_secret_operations_leave_storage_uninitialized() {
        let backend = InMemoryBackend::new();
        assert_eq!(backend.put_msg_secrets(Vec::new()).await.unwrap(), 0);
        assert_eq!(backend.delete_expired_msg_secrets(100).await.unwrap(), 0);
        assert!(
            backend
                .get_stored_msg_secret("c", "s", "m")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_wasa_active_root_with_secret("1@bot")
                .await
                .unwrap()
                .is_none()
        );
        assert!(backend.state.lock().await.message_secrets.is_none());
    }

    #[tokio::test]
    async fn delete_expired_msg_secrets_removes_only_old_rows() {
        let backend = InMemoryBackend::new();
        backend
            .put_msg_secret("c", "s", "OLD", &MessageSecret::from_bytes([1u8; 32]))
            .await
            .unwrap();
        // Set a deadline already in the past to simulate an expired row.
        {
            let mut state = backend.state.lock().await;
            let entry = state
                .message_secrets
                .as_deref_mut()
                .unwrap()
                .rows
                .get_mut(&MsgSecretKeyRef {
                    chat: "c",
                    sender: "s",
                    msg_id: "OLD",
                })
                .unwrap();
            entry.1 = crate::time::now_secs() - 86_400 * 30;
        }
        // NEW keeps the default `expires_at = 0` (never), so it survives.
        backend
            .put_msg_secret("c", "s", "NEW", &MessageSecret::from_bytes([2u8; 32]))
            .await
            .unwrap();

        let cutoff = crate::time::now_secs() - 86_400 * 14;
        let removed = backend.delete_expired_msg_secrets(cutoff).await.unwrap();
        assert_eq!(removed, 1);
        assert!(
            backend
                .get_msg_secret("c", "s", "OLD")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_msg_secret("c", "s", "NEW")
                .await
                .unwrap()
                .is_some()
        );
    }

    /// The cap is a footprint bound, so what it must guarantee is that a
    /// session sending far more messages than the cap never grows the table
    /// past it -- on wasm32 the doubling realloc commits linear memory that is
    /// never returned.
    #[tokio::test]
    async fn msg_secrets_stay_bounded_and_evict_soonest_deadline_first() {
        let backend = InMemoryBackend::new();
        let chat: wacore_binary::Jid = "1@s.whatsapp.net".parse().unwrap();
        let now = crate::time::now_secs();

        // 4x the cap, each row dated further out than the last.
        let total = MAX_MSG_SECRETS * 4;
        for i in 0..total {
            backend
                .put_msg_secrets(vec![MsgSecretEntry::new(
                    &chat,
                    &chat,
                    &format!("m{i:07}"),
                    MessageSecret::from_bytes([1u8; crate::reporting_token::MESSAGE_SECRET_SIZE]),
                    now + i as i64,
                    now,
                )])
                .await
                .unwrap();
            assert!(
                backend.state.lock().await.msg_secrets().len() <= MAX_MSG_SECRETS,
                "msg_secrets exceeded the cap at insert {i}"
            );
        }

        // The survivors are the latest deadlines, i.e. the most recent sends.
        let len = backend.state.lock().await.msg_secrets().len();
        assert!(len > MAX_MSG_SECRETS * 3 / 4 - 1 && len <= MAX_MSG_SECRETS);
        assert!(
            backend
                .get_msg_secret(
                    &chat.to_string(),
                    &chat.to_string(),
                    &format!("m{:07}", total - 1)
                )
                .await
                .unwrap()
                .is_some(),
            "newest row must survive"
        );
        assert!(
            backend
                .get_msg_secret(&chat.to_string(), &chat.to_string(), "m0000000")
                .await
                .unwrap()
                .is_none(),
            "oldest deadline must be evicted first"
        );
    }

    /// A history-sync seed reaches `put_msg_secrets` as one oversized batch.
    /// Both batch and single-row writes must bound retained rows and keep the
    /// newest deadlines. HashMap capacity is not a retention invariant: growth
    /// and headroom after removal can differ between the two insertion paths.
    #[tokio::test]
    async fn oversized_msg_secret_batch_and_trickling_retain_newest_rows() {
        let chat: wacore_binary::Jid = "1@s.whatsapp.net".parse().unwrap();
        // Unique, nonzero deadlines increase with the padded message IDs, so
        // batch sorting and eviction have the same unambiguous order.
        let now = 1_700_000_000;
        let total = MAX_MSG_SECRETS * 4;
        let row = |i: usize| {
            MsgSecretEntry::new(
                &chat,
                &chat,
                &format!("m{i:07}"),
                MessageSecret::from_bytes([1u8; crate::reporting_token::MESSAGE_SECRET_SIZE]),
                now + i as i64,
                now,
            )
        };

        let batched = InMemoryBackend::new();
        batched
            .put_msg_secrets((0..total).map(row).collect())
            .await
            .unwrap();

        let trickled = InMemoryBackend::new();
        for i in 0..total {
            trickled.put_msg_secrets(vec![row(i)]).await.unwrap();
            let len = trickled.state.lock().await.msg_secrets().len();
            assert!(
                len <= MAX_MSG_SECRETS,
                "trickled secrets exceeded the cap at insert {i}"
            );
            assert!(
                len >= (i + 1).min(MAX_MSG_SECRETS * 3 / 4),
                "trickled eviction overshot the low-water target at insert {i}"
            );
        }

        for (strategy, backend) in [("batched", &batched), ("trickled", &trickled)] {
            let state = backend.state.lock().await;
            let len = state.msg_secrets().len();
            assert!(
                len <= MAX_MSG_SECRETS,
                "{strategy} secrets exceeded the cap"
            );
            assert!(
                len >= MAX_MSG_SECRETS * 3 / 4,
                "{strategy} eviction removed more than its low-water target"
            );
            let mut retained: Vec<_> = state
                .msg_secrets()
                .keys()
                .map(|key| key.msg_id.as_str())
                .collect();
            retained.sort_unstable();
            let expected: Vec<_> = (total - len..total).map(|i| format!("m{i:07}")).collect();
            assert_eq!(retained, expected, "{strategy} must retain the newest rows");
        }
    }

    /// History seeding and inbound bot capture file one secret under two sender
    /// aliases, and both rows carry the same deadline because it comes from the
    /// same parent event. Every row here shares one deadline, so the whole map
    /// is the cutoff's tie bucket -- the case where eviction picks an arbitrary
    /// subset. A surviving half-pair would make decryption depend on which
    /// identity the later stanza carries, so each message must be all or none.
    #[tokio::test]
    async fn msg_secret_eviction_keeps_a_message_s_sender_aliases_together() {
        let backend = InMemoryBackend::new();
        let chat: wacore_binary::Jid = "1@s.whatsapp.net".parse().unwrap();
        let alias_a: wacore_binary::Jid = "2@s.whatsapp.net".parse().unwrap();
        let alias_b: wacore_binary::Jid = "3@lid".parse().unwrap();
        let now = crate::time::now_secs();
        let deadline = now + 30 * 86_400;

        let total = MAX_MSG_SECRETS * 2;
        // The low-water mark right after an eviction, which is what says
        // whether the budget was overcharged. The length at the end of the run
        // is not: it lands anywhere in the oscillation between evictions.
        let mut low_water = usize::MAX;
        let mut evicted_once = false;
        let mut previous_len = 0usize;
        for i in 0..total {
            let id = format!("m{i:07}");
            // Both aliases of one message land in the same batch, exactly as
            // the history seed collector emits them.
            backend
                .put_msg_secrets(
                    [&alias_a, &alias_b]
                        .into_iter()
                        .map(|sender| {
                            MsgSecretEntry::new(
                                &chat,
                                sender,
                                &id,
                                MessageSecret::from_bytes(
                                    [1u8; crate::reporting_token::MESSAGE_SECRET_SIZE],
                                ),
                                deadline,
                                now,
                            )
                        })
                        .collect(),
                )
                .await
                .unwrap();
            let len = backend.state.lock().await.msg_secrets().len();
            assert!(
                len <= MAX_MSG_SECRETS,
                "msg_secrets exceeded the cap after message {i}"
            );
            // A drop in length is the only proof trimming actually ran.
            // Reaching the cap is not: a multi-alias batch that stopped being
            // trimmed at all would sail past it and still satisfy every other
            // assertion here.
            if len < previous_len {
                evicted_once = true;
                low_water = low_water.min(len);
            }
            previous_len = len;
        }
        assert!(evicted_once, "eviction never ran");

        let c = chat.to_string();
        let (a, b) = (alias_a.to_string(), alias_b.to_string());
        let mut pairs = 0usize;
        for i in 0..total {
            let id = format!("m{i:07}");
            let got_a = backend.get_msg_secret(&c, &a, &id).await.unwrap().is_some();
            let got_b = backend.get_msg_secret(&c, &b, &id).await.unwrap().is_some();
            assert_eq!(
                got_a, got_b,
                "message {i} kept one sender alias but not the other"
            );
            pairs += usize::from(got_a);
        }
        assert!(pairs > 0, "eviction removed every message");
        // And the budget must be charged per group, not per row visited. Every
        // group here holds two rows, so undercounting them would evict about
        // twice the intended number and leave the store near half the target.
        assert!(
            low_water >= MAX_MSG_SECRETS * 3 / 4,
            "eviction overshot: dropped to {low_water} rows, target is {}",
            MAX_MSG_SECRETS * 3 / 4
        );
    }

    /// The same alias invariant, but across the insertion chunk boundary rather
    /// than the eviction cutoff. One oversized batch is split into fixed-size
    /// chunks with an eviction after each, so a boundary landing between a
    /// message's two rows would let the first be evicted before the second is
    /// even inserted. Every row shares a deadline so eviction has to choose, and
    /// every third message carries a single alias so the pairs fall out of step
    /// with the chunk size instead of aligning to it.
    #[tokio::test]
    async fn msg_secret_chunking_does_not_split_alias_groups() {
        let backend = InMemoryBackend::new();
        let chat: wacore_binary::Jid = "1@s.whatsapp.net".parse().unwrap();
        let alias_a: wacore_binary::Jid = "2@s.whatsapp.net".parse().unwrap();
        let alias_b: wacore_binary::Jid = "3@lid".parse().unwrap();
        let now = crate::time::now_secs();
        let deadline = now + 30 * 86_400;

        let total = MAX_MSG_SECRETS * 3;
        let mut batch = Vec::new();
        for i in 0..total {
            let id = format!("m{i:07}");
            // Message 0 contributes a single row. That one-row offset puts every
            // pair on an odd boundary, so every fixed-size chunk boundary lands
            // between a message's two rows rather than between messages.
            let senders: &[&wacore_binary::Jid] = if i == 0 {
                &[&alias_a]
            } else {
                &[&alias_a, &alias_b]
            };
            for sender in senders {
                batch.push(MsgSecretEntry::new(
                    &chat,
                    sender,
                    &id,
                    MessageSecret::from_bytes([1u8; crate::reporting_token::MESSAGE_SECRET_SIZE]),
                    // Deadlines fall as the batch goes on, so the row sitting on
                    // a chunk boundary is always among the soonest to expire and
                    // is evicted by the very next trim -- deterministically,
                    // rather than depending on where the cutoff's tie bucket
                    // happens to be walked.
                    deadline - i as i64,
                    now,
                ));
            }
        }
        backend.put_msg_secrets(batch).await.unwrap();

        let c = chat.to_string();
        let (a, b) = (alias_a.to_string(), alias_b.to_string());
        let mut survivors = 0usize;
        for i in 0..total {
            if i == 0 {
                continue;
            }
            let id = format!("m{i:07}");
            let got_a = backend.get_msg_secret(&c, &a, &id).await.unwrap().is_some();
            let got_b = backend.get_msg_secret(&c, &b, &id).await.unwrap().is_some();
            assert_eq!(
                got_a, got_b,
                "message {i} kept one sender alias but not the other"
            );
            survivors += usize::from(got_a);
        }
        assert!(survivors > 0, "eviction removed every paired message");
        assert!(
            backend.state.lock().await.msg_secrets().len() <= MAX_MSG_SECRETS,
            "the oversized batch escaped the cap"
        );
    }

    /// The write-behind buffer snapshots its pending set from a `HashMap`, so
    /// the aliases the inbound capture queued back to back reach the store in
    /// arbitrary order. Worst case of that: every first alias, then every
    /// second. Chunking must still not evict one half of a message before the
    /// other half has been inserted.
    #[tokio::test]
    async fn msg_secret_chunking_groups_aliases_that_arrive_scattered() {
        let backend = InMemoryBackend::new();
        let chat: wacore_binary::Jid = "1@s.whatsapp.net".parse().unwrap();
        let alias_a: wacore_binary::Jid = "2@s.whatsapp.net".parse().unwrap();
        let alias_b: wacore_binary::Jid = "3@lid".parse().unwrap();
        let now = crate::time::now_secs();
        let deadline = now + 30 * 86_400;

        let total = MAX_MSG_SECRETS * 3;
        let row = |i: usize, sender: &wacore_binary::Jid| {
            MsgSecretEntry::new(
                &chat,
                sender,
                &format!("m{i:07}"),
                MessageSecret::from_bytes([1u8; crate::reporting_token::MESSAGE_SECRET_SIZE]),
                deadline - i as i64,
                now,
            )
        };
        let mut batch: Vec<_> = (0..total).map(|i| row(i, &alias_a)).collect();
        batch.extend((0..total).map(|i| row(i, &alias_b)));
        backend.put_msg_secrets(batch).await.unwrap();

        let c = chat.to_string();
        let (a, b) = (alias_a.to_string(), alias_b.to_string());
        let mut survivors = 0usize;
        for i in 0..total {
            let id = format!("m{i:07}");
            let got_a = backend.get_msg_secret(&c, &a, &id).await.unwrap().is_some();
            let got_b = backend.get_msg_secret(&c, &b, &id).await.unwrap().is_some();
            assert_eq!(
                got_a, got_b,
                "message {i} kept one sender alias but not the other"
            );
            survivors += usize::from(got_a);
        }
        assert!(survivors > 0, "eviction removed every message");
        assert!(
            backend.state.lock().await.msg_secrets().len() <= MAX_MSG_SECRETS,
            "the scattered batch escaped the cap"
        );
    }

    /// A backend reused across a `Full` -> `Managed` switch holds enough
    /// never-expire rows to exceed the cap on their own. Measuring the cap
    /// against the map length there would evict every finite row and still not
    /// reach the bound, so the managed secrets have to survive.
    #[tokio::test]
    async fn msg_secrets_cap_does_not_wipe_finite_rows_behind_permanent_ones() {
        let backend = InMemoryBackend::new();
        let chat: wacore_binary::Jid = "1@s.whatsapp.net".parse().unwrap();
        let c = chat.to_string();
        let now = crate::time::now_secs();
        let put = async |id: String, expires_at: i64| {
            backend
                .put_msg_secrets(vec![MsgSecretEntry::new(
                    &chat,
                    &chat,
                    &id,
                    MessageSecret::from_bytes([1u8; crate::reporting_token::MESSAGE_SECRET_SIZE]),
                    expires_at,
                    now,
                )])
                .await
                .unwrap();
        };

        // Permanent rows alone already exceed the cap.
        for i in 0..MAX_MSG_SECRETS + 1000 {
            put(format!("perm{i:07}"), 0).await;
        }
        for i in 0..100 {
            put(format!("fin{i:07}"), now + 1 + i as i64).await;
        }

        for i in 0..100 {
            assert!(
                backend
                    .get_msg_secret(&c, &c, &format!("fin{i:07}"))
                    .await
                    .unwrap()
                    .is_some(),
                "finite row {i} was evicted to make room for un-evictable rows"
            );
        }
    }

    /// `MsgSecretPolicy::Full` writes `expires_at = 0` and promises unbounded
    /// retention, so the cap must not touch those rows.
    #[tokio::test]
    async fn msg_secrets_cap_never_evicts_never_expire_rows() {
        let backend = InMemoryBackend::new();
        let chat: wacore_binary::Jid = "1@s.whatsapp.net".parse().unwrap();
        let c = chat.to_string();

        let total = MAX_MSG_SECRETS * 2;
        for i in 0..total {
            backend
                .put_msg_secrets(vec![MsgSecretEntry::new(
                    &chat,
                    &chat,
                    &format!("m{i:07}"),
                    MessageSecret::from_bytes([1u8; crate::reporting_token::MESSAGE_SECRET_SIZE]),
                    0,
                    0,
                )])
                .await
                .unwrap();
        }

        assert_eq!(backend.state.lock().await.msg_secrets().len(), total);
        assert!(
            backend
                .get_msg_secret(&c, &c, "m0000000")
                .await
                .unwrap()
                .is_some(),
            "a never-expire row is not an eviction candidate"
        );
    }

    #[tokio::test]
    async fn msg_secret_overwrite_on_same_key() {
        let backend = InMemoryBackend::new();
        backend
            .put_msg_secret("chat", "sender", "M", &MessageSecret::from_bytes([1u8; 32]))
            .await
            .unwrap();
        backend
            .put_msg_secret("chat", "sender", "M", &MessageSecret::from_bytes([9u8; 32]))
            .await
            .unwrap();
        assert_eq!(
            backend
                .get_msg_secret("chat", "sender", "M")
                .await
                .unwrap()
                .unwrap(),
            MessageSecret::from_bytes([9u8; 32]),
            "last write wins for the same composite key"
        );
    }

    #[tokio::test]
    async fn touch_tc_token_creates_placeholder_then_preserves_real_token() {
        let backend = InMemoryBackend::new();

        backend
            .touch_tc_token_sender_timestamp("u1", 1000)
            .await
            .unwrap();
        let placeholder = backend.get_tc_token("u1").await.unwrap().unwrap();
        assert!(placeholder.token.is_empty());
        assert_eq!(placeholder.sender_timestamp, Some(1000));

        // A real token stored by the notification path must survive a later touch.
        backend
            .put_tc_token(
                "u1",
                &TcTokenEntry {
                    token: crate::types::byte_roles::TcToken::from_vec(vec![7, 8, 9]),
                    token_timestamp: 2000,
                    sender_timestamp: None,
                },
            )
            .await
            .unwrap();
        backend
            .touch_tc_token_sender_timestamp("u1", 3000)
            .await
            .unwrap();

        let merged = backend.get_tc_token("u1").await.unwrap().unwrap();
        assert_eq!(
            merged.token,
            crate::types::byte_roles::TcToken::from_vec(vec![7, 8, 9]),
            "touch must not clobber the real token"
        );
        assert_eq!(merged.token_timestamp, 2000);
        assert_eq!(merged.sender_timestamp, Some(3000));
    }

    #[tokio::test]
    async fn touch_sender_timestamp_only_advances() {
        let backend = InMemoryBackend::new();
        backend
            .touch_tc_token_sender_timestamp("uadv", 5000)
            .await
            .unwrap();
        // An older touch (e.g. a stale history-sync sender epoch) must not regress.
        backend
            .touch_tc_token_sender_timestamp("uadv", 3000)
            .await
            .unwrap();
        assert_eq!(
            backend
                .get_tc_token("uadv")
                .await
                .unwrap()
                .unwrap()
                .sender_timestamp,
            Some(5000)
        );
    }

    #[tokio::test]
    async fn store_received_tc_token_preserves_sender_timestamp() {
        let backend = InMemoryBackend::new();
        // Placeholder from the issuance path.
        backend
            .touch_tc_token_sender_timestamp("u2", 5000)
            .await
            .unwrap();

        // Notification stores the real token; the sender bucket must survive.
        backend
            .store_received_tc_token(
                "u2",
                &crate::types::byte_roles::TcToken::from_vec(vec![1, 2, 3]),
                4000,
            )
            .await
            .unwrap();

        let entry = backend.get_tc_token("u2").await.unwrap().unwrap();
        assert_eq!(
            entry.token,
            crate::types::byte_roles::TcToken::from_vec(vec![1, 2, 3])
        );
        assert_eq!(entry.token_timestamp, 4000);
        assert_eq!(
            entry.sender_timestamp,
            Some(5000),
            "store_received_tc_token must not drop the sender bucket"
        );

        // No prior entry: sender_timestamp starts unset.
        backend
            .store_received_tc_token(
                "u3",
                &crate::types::byte_roles::TcToken::from_vec(vec![9]),
                4000,
            )
            .await
            .unwrap();
        let fresh = backend.get_tc_token("u3").await.unwrap().unwrap();
        assert_eq!(fresh.sender_timestamp, None);
    }

    #[tokio::test]
    async fn store_received_tc_token_is_newer_wins() {
        let backend = InMemoryBackend::new();

        // First real token at t=5000.
        backend
            .store_received_tc_token(
                "c",
                &crate::types::byte_roles::TcToken::from_vec(vec![1, 1, 1]),
                5000,
            )
            .await
            .unwrap();

        // A stale write (older timestamp) must not clobber the fresher token —
        // this is what lets concurrent history-sync chunks converge lock-free.
        backend
            .store_received_tc_token(
                "c",
                &crate::types::byte_roles::TcToken::from_vec(vec![2, 2, 2]),
                3000,
            )
            .await
            .unwrap();
        let e = backend.get_tc_token("c").await.unwrap().unwrap();
        assert_eq!(
            e.token,
            crate::types::byte_roles::TcToken::from_vec(vec![1, 1, 1]),
            "older write must not overwrite"
        );
        assert_eq!(e.token_timestamp, 5000);

        // A newer write wins.
        backend
            .store_received_tc_token(
                "c",
                &crate::types::byte_roles::TcToken::from_vec(vec![3, 3, 3]),
                7000,
            )
            .await
            .unwrap();
        let e = backend.get_tc_token("c").await.unwrap().unwrap();
        assert_eq!(
            e.token,
            crate::types::byte_roles::TcToken::from_vec(vec![3, 3, 3])
        );
        assert_eq!(e.token_timestamp, 7000);

        // A byte-less placeholder (sender epoch t=9000) never blocks a real token,
        // even when the real token's timestamp is older than the placeholder's.
        backend
            .touch_tc_token_sender_timestamp("p", 9000)
            .await
            .unwrap();
        backend
            .store_received_tc_token(
                "p",
                &crate::types::byte_roles::TcToken::from_vec(vec![4, 4, 4]),
                6000,
            )
            .await
            .unwrap();
        let e = backend.get_tc_token("p").await.unwrap().unwrap();
        assert_eq!(
            e.token,
            crate::types::byte_roles::TcToken::from_vec(vec![4, 4, 4]),
            "placeholder must accept first real token"
        );
        assert_eq!(e.token_timestamp, 6000);
        assert_eq!(e.sender_timestamp, Some(9000), "sender bucket preserved");
    }

    #[tokio::test]
    async fn prune_respects_sender_and_token_windows() {
        let backend = InMemoryBackend::new();
        // token_cutoff = 1000, sender_cutoff = 2000 (wider sender window).

        // Recent placeholder: sender bucket still live → kept.
        backend
            .touch_tc_token_sender_timestamp("recent_ph", 2500)
            .await
            .unwrap();
        // Stale placeholder: both windows passed → pruned.
        backend
            .touch_tc_token_sender_timestamp("stale_ph", 100)
            .await
            .unwrap();
        // Expired token but recent sender bucket → kept (issuance state survives).
        backend
            .put_tc_token(
                "expired_tok_live_sender",
                &TcTokenEntry {
                    token: crate::types::byte_roles::TcToken::from_vec(vec![1]),
                    token_timestamp: 1,
                    sender_timestamp: Some(2500),
                },
            )
            .await
            .unwrap();
        // Expired token, no sender state → pruned.
        backend
            .put_tc_token(
                "orphan_expired",
                &TcTokenEntry {
                    token: crate::types::byte_roles::TcToken::from_vec(vec![2]),
                    token_timestamp: 1,
                    sender_timestamp: None,
                },
            )
            .await
            .unwrap();
        // Fresh received token → kept.
        backend
            .put_tc_token(
                "fresh_tok",
                &TcTokenEntry {
                    token: crate::types::byte_roles::TcToken::from_vec(vec![3]),
                    token_timestamp: 5000,
                    sender_timestamp: None,
                },
            )
            .await
            .unwrap();

        let removed = backend.delete_expired_tc_tokens(1000, 2000).await.unwrap();
        assert_eq!(removed, 2, "only fully-stale rows are pruned");
        assert!(backend.get_tc_token("recent_ph").await.unwrap().is_some());
        assert!(backend.get_tc_token("stale_ph").await.unwrap().is_none());
        assert!(
            backend
                .get_tc_token("expired_tok_live_sender")
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            backend
                .get_tc_token("orphan_expired")
                .await
                .unwrap()
                .is_none()
        );
        assert!(backend.get_tc_token("fresh_tok").await.unwrap().is_some());
    }

    /// An empty backend holds no rows, and says so with a positive `Some(0)`:
    /// it *can* introspect and the answer is genuinely zero.
    #[tokio::test]
    async fn resource_report_of_an_empty_backend_is_a_positive_zero() {
        let report = InMemoryBackend::new().resource_report().await;
        assert_eq!(report.memory_bytes, Some(0));
        assert_eq!(report.pages, Some(0));
        // Neither direction of I/O is counted, so both stay unreported.
        assert_eq!(report.io_read_bytes, None);
        assert_eq!(report.io_write_bytes, None);
    }

    /// The reported figure is checked against an independent source: the exact
    /// payload bytes handed to the backend. A prekey batch slices one shared
    /// buffer, so the payload total is `count * record_len` and the reported
    /// total must cover it without wandering far above the table overhead that
    /// carries it (measured: 812 records report ~1% over live heap).
    #[tokio::test]
    async fn resource_report_tracks_the_bytes_actually_stored() {
        const COUNT: usize = 812;
        const RECORD_LEN: usize = 74;

        let backend = InMemoryBackend::new();
        let empty = backend.resource_report().await.memory_bytes.unwrap();

        let shared = Bytes::from(vec![7u8; COUNT * RECORD_LEN]);
        let batch: Vec<(u32, Bytes)> = (0..COUNT)
            .map(|i| {
                (
                    i as u32 + 1,
                    shared.slice(i * RECORD_LEN..(i + 1) * RECORD_LEN),
                )
            })
            .collect();
        backend
            .store_prekeys_batch(&batch, PreKeyUploadState::Pending)
            .await
            .unwrap();

        let report = backend.resource_report().await;
        assert_eq!(report.pages, Some(COUNT as u64), "every row is counted");

        let payload = (COUNT * RECORD_LEN) as u64;
        let growth = report.memory_bytes.unwrap() - empty;
        assert!(
            growth > payload,
            "reported {growth} must exceed the {payload} payload bytes it stores"
        );
        assert!(
            growth < payload * 2,
            "reported {growth} is implausibly far above the {payload} payload bytes"
        );
    }

    /// Rows of one conversation share a single `chat`/`sender` allocation, so
    /// the report must bill it once however many messages reference it. Two
    /// backends differing only in whether that `Arc` is shared isolate the
    /// dedup from table growth, which is identical on both sides.
    #[tokio::test]
    async fn shared_msg_secret_strings_are_counted_once() {
        const ROWS: usize = 40;
        const JID: &str = "12025550111@s.whatsapp.net";

        async fn report_for(chat_for: impl Fn(usize) -> Arc<str>) -> u64 {
            let backend = InMemoryBackend::new();
            let rows = (0..ROWS)
                .map(|i| MsgSecretEntry {
                    chat: chat_for(i),
                    sender: chat_for(i),
                    msg_id: format!("m{i:04}").into(),
                    secret: MessageSecret::from_bytes(
                        [9u8; crate::reporting_token::MESSAGE_SECRET_SIZE],
                    ),
                    expires_at: 0,
                    message_ts: 0,
                })
                .collect();
            backend.put_msg_secrets(rows).await.unwrap();
            backend.resource_report().await.memory_bytes.unwrap()
        }

        let one_arc: Arc<str> = JID.into();
        let shared = report_for(|_| one_arc.clone()).await;
        // Same bytes, same row count, but one allocation per row.
        let distinct = report_for(|_| Arc::from(JID)).await;

        assert!(
            distinct > shared,
            "distinct allocations ({distinct}) must cost more than one shared one ({shared})"
        );
        // Sharing saves every copy but the one the report still counts.
        let saved = (distinct - shared) as usize;
        assert_eq!(saved, (2 * ROWS - 1) * JID.len());
    }

    /// The device row is a deliberate lower bound: its flat `size_of` only, with
    /// its owned heap left unwalked. Pinned so the choice stays a decision.
    #[tokio::test]
    async fn the_device_row_counts_as_its_flat_size() {
        let backend = InMemoryBackend::new();
        let empty = backend.resource_report().await;
        backend.create().await.unwrap();
        let stored = backend.resource_report().await;

        assert_eq!(stored.pages, Some(empty.pages.unwrap() + 1));
        assert_eq!(
            stored.memory_bytes.unwrap() - empty.memory_bytes.unwrap(),
            size_of::<Device>() as u64,
        );
    }

    /// The contract the default guards: a store that cannot introspect itself
    /// reports `None`, never a fabricated `Some(0)`.
    #[tokio::test]
    async fn a_store_that_cannot_introspect_reports_none() {
        struct OpaqueStore;

        #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
        #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
        impl DeviceStore for OpaqueStore {
            async fn save(&self, _device: &Device) -> Result<()> {
                Ok(())
            }
            async fn load(&self) -> Result<Option<Device>> {
                Ok(None)
            }
            async fn exists(&self) -> Result<bool> {
                Ok(false)
            }
            async fn create(&self) -> Result<i32> {
                Ok(1)
            }
        }

        let report = OpaqueStore.resource_report().await;
        assert_eq!(report.memory_bytes, None);
        assert_eq!(report.pages, None);
        assert_eq!(report.total_bytes(), 0, "an absent figure totals as zero");
    }

    #[tokio::test]
    async fn resource_report_counts_and_clears_label_projection() {
        let backend = InMemoryBackend::new();
        let empty = backend.resource_report().await;
        assert_eq!(empty.memory_bytes, Some(0));
        assert_eq!(empty.pages, Some(0));

        let chat_jid: wacore_binary::Jid = "12025550111@s.whatsapp.net".parse().unwrap();
        let mut label = ChatLabel::new("10", "Customers");
        label.list_type = Some(5);
        let ops = [
            LabelMutationOp::UpsertLabel(label),
            LabelMutationOp::UpsertMembership(crate::types::labels::ChatLabelMembership::new(
                "10", chat_jid,
            )),
        ];
        backend
            .commit_snapshot_with_labels(
                "regular",
                HashState {
                    version: 1,
                    hash: crate::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
                    bootstrap: crate::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                &[],
                Some(LabelCommit {
                    replace: true,
                    ops: &ops,
                }),
            )
            .await
            .unwrap();

        let populated = backend.resource_report().await;
        assert!(populated.memory_bytes.unwrap() > size_of::<InMemoryRegularProjection>() as u64);
        assert!(populated.pages.unwrap() >= 4);

        backend.delete_version("regular").await.unwrap();
        let cleared = backend.resource_report().await;
        assert_eq!(cleared.pages, Some(0));
        assert!(
            populated.memory_bytes.unwrap() - cleared.memory_bytes.unwrap()
                >= size_of::<InMemoryRegularProjection>() as u64
        );
    }

    #[tokio::test]
    async fn regular_projection_labels_and_directory_clear_independently() {
        use wacore::store::traits::AppSyncStore as _;
        let backend = InMemoryBackend::new();
        let state = || HashState {
            version: 1,
            hash: crate::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
            bootstrap: crate::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };

        // Directory only: labels stay uninitialized, and clearing them
        // does not drop the container or the directory.
        backend
            .commit_app_state_with_directory(
                "regular",
                state(),
                AppStateCommit::Version,
                None,
                Some(vec![1, 2, 3]),
            )
            .await
            .unwrap();
        assert_eq!(
            backend.read_business_directory().await.unwrap().as_deref(),
            Some([1, 2, 3].as_slice())
        );
        assert!(!backend.read_chat_labels().await.unwrap().is_synced());
        backend.delete_version("regular").await.unwrap();
        assert_eq!(
            backend.read_business_directory().await.unwrap().as_deref(),
            Some([1, 2, 3].as_slice()),
            "clearing labels must not clear the directory"
        );
        assert!(backend.state.lock().await.regular.is_some());

        // Labels only on top: the directory survives a label commit, and
        // clearing labels afterwards still leaves it in place.
        let label = ChatLabel::new("10", "Customers");
        let ops = [LabelMutationOp::UpsertLabel(label)];
        backend
            .commit_snapshot_with_labels(
                "regular",
                state(),
                &[],
                Some(LabelCommit {
                    replace: true,
                    ops: &ops,
                }),
            )
            .await
            .unwrap();
        assert!(backend.read_chat_labels().await.unwrap().is_synced());
        assert_eq!(
            backend.read_business_directory().await.unwrap().as_deref(),
            Some([1, 2, 3].as_slice())
        );
        let with_both = backend.resource_report().await;
        assert!(with_both.pages.unwrap() >= 3);

        backend.delete_version("regular").await.unwrap();
        assert!(!backend.read_chat_labels().await.unwrap().is_synced());
        assert_eq!(
            backend.read_business_directory().await.unwrap().as_deref(),
            Some([1, 2, 3].as_slice()),
            "deleting the regular version clears labels, not the directory"
        );

        // CAS on the grouped directory still compares exact bytes.
        assert!(
            !backend
                .replace_business_directory_if_match(&[9], &[7])
                .await
                .unwrap()
        );
        assert!(
            backend
                .replace_business_directory_if_match(&[1, 2, 3], &[7])
                .await
                .unwrap()
        );
        assert_eq!(
            backend.read_business_directory().await.unwrap().as_deref(),
            Some([7].as_slice())
        );
    }

    #[tokio::test]
    async fn empty_regular_projection_is_not_retained() {
        let backend = InMemoryBackend::new();
        assert_eq!(backend.resource_report().await.memory_bytes, Some(0));
        backend
            .commit_snapshot_with_labels(
                "regular",
                HashState {
                    version: 1,
                    hash: crate::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
                    bootstrap: crate::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                &[],
                None,
            )
            .await
            .unwrap();
        // A snapshot commit without a label commit clears labels. With no
        // directory either, the shared container must drop again.
        assert!(backend.state.lock().await.regular.is_none());
    }

    fn kyber_row(id: u32, kind: KyberKeyKind, created_at_ms: i64) -> KyberPreKeyRow {
        KyberPreKeyRow {
            id,
            record: Bytes::from(vec![id as u8; 4]),
            kind,
            upload_state: PreKeyUploadState::Uploaded,
            created_at_ms,
        }
    }

    #[tokio::test]
    async fn empty_kyber_batch_keeps_the_namespace_empty() {
        let backend = InMemoryBackend::new();
        backend.store_kyber_prekeys(&[]).await.unwrap();
        assert!(backend.state.lock().await.kyber.is_none());
    }

    #[tokio::test]
    async fn kyber_prekeys_store_mark_and_remove() {
        let store = InMemoryBackend::new();
        assert!(store.supports_kyber_prekeys());
        store
            .store_kyber_prekeys(&[
                kyber_row(1, KyberKeyKind::OneTime, 10),
                kyber_row(2, KyberKeyKind::OneTime, 10),
            ])
            .await
            .unwrap();
        // A fresh row is stored as not uploaded until the server accepts it.
        assert_eq!(
            store
                .load_kyber_prekey(1)
                .await
                .unwrap()
                .unwrap()
                .upload_state,
            PreKeyUploadState::Pending
        );
        // Storing the same record again is a no-op; a different record under a
        // live id is refused and leaves the batch unstored.
        store
            .store_kyber_prekeys(&[kyber_row(1, KyberKeyKind::OneTime, 10)])
            .await
            .unwrap();
        let conflict = KyberPreKeyRow {
            record: Bytes::from_static(b"other"),
            ..kyber_row(2, KyberKeyKind::OneTime, 10)
        };
        assert!(
            store
                .store_kyber_prekeys(&[kyber_row(3, KyberKeyKind::OneTime, 10), conflict])
                .await
                .is_err()
        );
        assert!(store.load_kyber_prekey(3).await.unwrap().is_none());

        store.mark_kyber_prekeys_uploaded(&[1]).await.unwrap();
        assert_eq!(
            store
                .load_kyber_prekey(1)
                .await
                .unwrap()
                .unwrap()
                .upload_state,
            PreKeyUploadState::Uploaded
        );
        assert_eq!(
            store
                .load_kyber_prekey(2)
                .await
                .unwrap()
                .unwrap()
                .upload_state,
            PreKeyUploadState::Pending
        );
        store.remove_kyber_prekeys(&[1, 2]).await.unwrap();
        assert!(store.load_kyber_prekey(1).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn the_latest_uploaded_last_resort_key_wins_by_creation_time() {
        let store = InMemoryBackend::new();
        assert!(
            store
                .load_latest_kyber_last_resort(PreKeyUploadState::Uploaded)
                .await
                .unwrap()
                .is_none()
        );
        store
            .store_kyber_prekeys(&[
                kyber_row(900, KyberKeyKind::LastResort, 10),
                kyber_row(5, KyberKeyKind::LastResort, 20),
                kyber_row(7, KyberKeyKind::LastResort, 30),
                kyber_row(8, KyberKeyKind::OneTime, 40),
            ])
            .await
            .unwrap();
        // Ids wrap, so the newer key 5 beats the older key 900. Key 7 was
        // never accepted by the server and must not be advertised.
        store
            .mark_kyber_prekeys_uploaded(&[900, 5, 8])
            .await
            .unwrap();
        let latest = store
            .load_latest_kyber_last_resort(PreKeyUploadState::Uploaded)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.id, 5);
        let pending = store
            .load_latest_kyber_last_resort(PreKeyUploadState::Pending)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending.id, 7);
    }

    #[tokio::test]
    async fn kyber_id_reservations_start_at_one_and_wrap_below_the_limit() {
        let store = InMemoryBackend::new();
        let limit = wacore_libsignal::protocol::KYBER_PRE_KEY_ID_LIMIT;
        assert_eq!(store.reserve_kyber_prekey_ids(10).await.unwrap(), 1);
        assert_eq!(store.reserve_kyber_prekey_ids(5).await.unwrap(), 11);
        assert!(store.reserve_kyber_prekey_ids(0).await.is_err());
        assert!(store.reserve_kyber_prekey_ids(limit).await.is_err());
        let rest = limit - 16;
        assert_eq!(store.reserve_kyber_prekey_ids(rest).await.unwrap(), 16);
        // 16 + (limit - 16) wraps to 0, which is never a valid id.
        assert_eq!(store.reserve_kyber_prekey_ids(1).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn the_pq_migration_flag_round_trips() {
        let store = InMemoryBackend::new();
        assert!(!store.load_pq_migrated().await.unwrap());
        store.set_pq_migrated(true).await.unwrap();
        assert!(store.load_pq_migrated().await.unwrap());
        store.set_pq_migrated(false).await.unwrap();
        assert!(!store.load_pq_migrated().await.unwrap());
    }

    #[tokio::test]
    async fn wasa_active_root_merge_and_mobile_guard_in_memory() {
        let backend = InMemoryBackend::new();
        assert!(backend.supports_wasa_active_root());
        let bot = "1807055946647697@bot";
        let sender = "100000010@lid";

        // Unrelated prompt msg_secret for the same bot must never be deleted by WASA reconciliation.
        backend
            .put_msg_secrets(vec![MsgSecretEntry::new(
                &bot.parse().unwrap(),
                &sender.parse().unwrap(),
                "PROMPT-MSG-1",
                MessageSecret::from_bytes([0x99; 32]),
                1_900_000_000,
                100,
            )])
            .await
            .unwrap();

        let live_200 = WasaRootUpdate::Live {
            root_id: "live-200".into(),
            sender_jid: sender.into(),
            secret: MessageSecret::from_bytes([0x11; 32]),
            live_ts: 200,
        };
        let res = backend
            .apply_wasa_root_update(bot, &live_200, 200)
            .await
            .unwrap();
        assert!(res.accepted);
        assert_eq!(
            res.hydrated
                .state
                .active
                .as_ref()
                .map(|a| a.root_id.as_str()),
            Some("live-200")
        );

        // Older and equal live resends must be rejected.
        for ts in [100, 200] {
            let stale_live = WasaRootUpdate::Live {
                root_id: format!("live-{ts}"),
                sender_jid: sender.into(),
                secret: MessageSecret::from_bytes([0x12; 32]),
                live_ts: ts,
            };
            let res = backend
                .apply_wasa_root_update(bot, &stale_live, ts)
                .await
                .unwrap();
            assert!(!res.accepted);
            assert_eq!(
                res.hydrated
                    .state
                    .active
                    .as_ref()
                    .map(|a| a.root_id.as_str()),
                Some("live-200")
            );
        }

        // AppState selects only explicit ACTIVE, chooses first on equal epoch (>),
        // preserves inactive roots still listed, and retains live_ts.
        let app_5 = WasaRootUpdate::AppState {
            revision: WasaAppStateRevision::complete(5),
            sender_jid: sender.into(),
            entries: vec![
                WasaAppStateRootEntry {
                    id: "".into(),
                    secret: MessageSecret::from_bytes([0x01; 32]),
                    epoch: 99,
                    is_active: true,
                },
                WasaAppStateRootEntry {
                    id: "app-unspec".into(),
                    secret: MessageSecret::from_bytes([0x02; 32]),
                    epoch: 99,
                    is_active: false,
                },
                WasaAppStateRootEntry {
                    id: "app-5-first".into(),
                    secret: MessageSecret::from_bytes([0x21; 32]),
                    epoch: 5,
                    is_active: true,
                },
                WasaAppStateRootEntry {
                    id: "app-5-second".into(),
                    secret: MessageSecret::from_bytes([0x22; 32]),
                    epoch: 5,
                    is_active: true,
                },
                WasaAppStateRootEntry {
                    id: "app-inactive-kept".into(),
                    secret: MessageSecret::from_bytes([0x23; 32]),
                    epoch: 4,
                    is_active: false,
                },
            ],
        };
        let res = backend
            .apply_wasa_root_update(bot, &app_5, 500)
            .await
            .unwrap();
        assert!(res.accepted);
        assert_eq!(
            res.hydrated
                .state
                .active
                .as_ref()
                .map(|a| a.root_id.as_str()),
            Some("app-5-first")
        );
        assert_eq!(res.hydrated.state.epoch, Some(99));
        assert_eq!(res.hydrated.state.live_ts, Some(200));
        assert!(
            backend
                .get_msg_secret(bot, sender, "app-inactive-kept")
                .await
                .unwrap()
                .is_some()
        );

        // Older AppState epoch=3 must be rejected.
        let app_3 = WasaRootUpdate::AppState {
            revision: WasaAppStateRevision::complete(6),
            sender_jid: sender.into(),
            entries: vec![WasaAppStateRootEntry {
                id: "app-3".into(),
                secret: MessageSecret::from_bytes([0x30; 32]),
                epoch: 3,
                is_active: true,
            }],
        };
        let res = backend
            .apply_wasa_root_update(bot, &app_3, 501)
            .await
            .unwrap();
        assert!(!res.accepted);

        // Active -> Revoked (all inactive) retains ordering state and retires omitted IDs.
        let revoke = WasaRootUpdate::AppState {
            revision: WasaAppStateRevision::complete(7),
            sender_jid: sender.into(),
            entries: vec![WasaAppStateRootEntry {
                id: "app-5-first".into(),
                secret: MessageSecret::from_bytes([0x21; 32]),
                epoch: 100,
                is_active: false,
            }],
        };
        let res = backend
            .apply_wasa_root_update(bot, &revoke, 600)
            .await
            .unwrap();
        assert!(res.accepted);
        assert_eq!(res.hydrated.state.active, None);
        assert_eq!(res.hydrated.state.epoch, Some(100));
        assert_eq!(res.hydrated.state.live_ts, Some(200));
        // Omitted WASA IDs were retired, while unrelated prompt secret remains intact!
        assert!(
            backend
                .get_msg_secret(bot, sender, "app-5-second")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_msg_secret(bot, sender, "app-inactive-kept")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_msg_secret(bot, sender, "PROMPT-MSG-1")
                .await
                .unwrap()
                .is_some()
        );

        // Replaying old live (ts=150 <= 200) or old AppState (epoch=5 < 6) or known-inactive
        // root cannot restore revoked selection.
        let replay_live = WasaRootUpdate::Live {
            root_id: "live-old".into(),
            sender_jid: sender.into(),
            secret: MessageSecret::from_bytes([0x40; 32]),
            live_ts: 150,
        };
        assert!(
            !backend
                .apply_wasa_root_update(bot, &replay_live, 601)
                .await
                .unwrap()
                .accepted
        );
        let replay_known_inactive = WasaRootUpdate::Live {
            root_id: "app-5-first".into(),
            sender_jid: sender.into(),
            secret: MessageSecret::from_bytes([0x21; 32]),
            live_ts: 999,
        };
        assert!(
            !backend
                .apply_wasa_root_update(bot, &replay_known_inactive, 602)
                .await
                .unwrap()
                .accepted
        );

        // Valid new rotation succeeds.
        let valid_new = WasaRootUpdate::Live {
            root_id: "live-300".into(),
            sender_jid: sender.into(),
            secret: MessageSecret::from_bytes([0x55; 32]),
            live_ts: 300,
        };
        let res = backend
            .apply_wasa_root_update(bot, &valid_new, 700)
            .await
            .unwrap();
        assert!(res.accepted);
        assert_eq!(
            res.hydrated
                .state
                .active
                .as_ref()
                .map(|a| a.root_id.as_str()),
            Some("live-300")
        );

        // Mobile init must reject non-empty wasa_active_roots.
        use crate::store::commands::{DeviceCommand, apply_command_to_device};
        use crate::store::{MobileSessionBinding, StoredMobilePlatform};
        let mut device = Device::new();
        let binding = MobileSessionBinding::new(
            crate::types::byte_roles::EnvironmentHash::from_bytes([1; 32]),
            device.mobile_identity_hash(),
            StoredMobilePlatform::Android,
            crate::types::byte_roles::MobileRegistrationContext::from_vec(vec![1]),
            Some(crate::types::byte_roles::MobileRegistrationCheckpoint::from_vec(vec![2])),
        )
        .unwrap();
        apply_command_to_device(&mut device, DeviceCommand::SetMobileSessionBinding(binding));
        assert!(backend.initialize_mobile_device(&device).await.is_err());

        {
            let mut state = backend.state.lock().await;
            state.message_secrets = None;
        }
        backend.initialize_mobile_device(&device).await.unwrap();
    }

    /// A Kyber box that only ever held keys, all since removed, is an
    /// empty namespace for mobile init; a remaining key or a reserved
    /// counter is not.
    #[tokio::test]
    async fn mobile_init_treats_an_emptied_kyber_key_box_as_empty() {
        use crate::store::commands::{DeviceCommand, apply_command_to_device};
        use crate::store::{MobileSessionBinding, StoredMobilePlatform};

        let mut device = Device::new();
        let binding = MobileSessionBinding::new(
            crate::types::byte_roles::EnvironmentHash::from_bytes([1; 32]),
            device.mobile_identity_hash(),
            StoredMobilePlatform::Android,
            crate::types::byte_roles::MobileRegistrationContext::from_vec(vec![1]),
            Some(crate::types::byte_roles::MobileRegistrationCheckpoint::from_vec(vec![2])),
        )
        .unwrap();
        apply_command_to_device(&mut device, DeviceCommand::SetMobileSessionBinding(binding));

        let backend = InMemoryBackend::new();
        let row = KyberPreKeyRow {
            id: 7,
            record: Bytes::from_static(b"kyber-row"),
            kind: KyberKeyKind::OneTime,
            upload_state: PreKeyUploadState::Pending,
            created_at_ms: 1,
        };
        backend.store_kyber_prekeys(&[row]).await.unwrap();
        assert!(backend.initialize_mobile_device(&device).await.is_err());
        backend.remove_kyber_prekeys(&[7]).await.unwrap();
        backend.initialize_mobile_device(&device).await.unwrap();

        let reserved = InMemoryBackend::new();
        reserved.reserve_kyber_prekey_ids(2).await.unwrap();
        assert!(reserved.initialize_mobile_device(&device).await.is_err());

        // A reservation that wraps the counter back to zero still created
        // the state row, matching the SQLite namespace answer.
        let wrapped = InMemoryBackend::new();
        wrapped
            .reserve_kyber_prekey_ids(wacore_libsignal::protocol::KYBER_PRE_KEY_ID_LIMIT - 1)
            .await
            .unwrap();
        assert!(wrapped.initialize_mobile_device(&device).await.is_err());

        // Setting migration on and back off leaves the state row behind.
        let migrated = InMemoryBackend::new();
        migrated.set_pq_migrated(true).await.unwrap();
        migrated.set_pq_migrated(false).await.unwrap();
        assert!(migrated.initialize_mobile_device(&device).await.is_err());
    }

    #[tokio::test]
    async fn read_all_chat_labels_returns_predefined_and_favorites_while_read_chat_labels_stays_custom_only()
     {
        use waproto::whatsapp::sync_action_value::label_edit_action::ListType;

        let backend = InMemoryBackend::new();
        let chat_a: wacore_binary::Jid = "12025550111@s.whatsapp.net".parse().unwrap();
        let chat_b: wacore_binary::Jid = "12025550112@s.whatsapp.net".parse().unwrap();

        let custom = ChatLabel::custom("10", "Customers");
        let mut predefined = ChatLabel::new("1", "New Customer");
        predefined.predefined_id = Some(1);
        predefined.list_type = Some(ListType::PREDEFINED as i32);
        let mut favorites = ChatLabel::new("3", "Favorites");
        favorites.list_type = Some(ListType::FAVORITES as i32);

        let ops = [
            LabelMutationOp::UpsertLabel(custom),
            LabelMutationOp::UpsertLabel(predefined),
            LabelMutationOp::UpsertLabel(favorites),
            LabelMutationOp::UpsertMembership(crate::types::labels::ChatLabelMembership::new(
                "10",
                chat_a.clone(),
            )),
            LabelMutationOp::UpsertMembership(crate::types::labels::ChatLabelMembership::new(
                "1",
                chat_a.clone(),
            )),
            LabelMutationOp::UpsertMembership(crate::types::labels::ChatLabelMembership::new(
                "3",
                chat_b.clone(),
            )),
        ];
        backend
            .commit_snapshot_with_labels(
                "regular",
                HashState {
                    version: 1,
                    hash: crate::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
                    bootstrap: crate::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                &[],
                Some(LabelCommit {
                    replace: true,
                    ops: &ops,
                }),
            )
            .await
            .unwrap();

        let custom_view = backend.read_chat_labels().await.unwrap();
        assert_eq!(custom_view.verified_version(), Some(1));
        assert_eq!(
            custom_view
                .labels
                .iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>(),
            vec!["10"]
        );
        assert_eq!(custom_view.memberships.len(), 1);
        assert_eq!(custom_view.memberships[0].label_id, "10");

        let all_view = backend.read_all_chat_labels().await.unwrap();
        assert_eq!(all_view.verified_version(), Some(1));
        assert_eq!(
            all_view
                .labels
                .iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>(),
            vec!["1", "3", "10"]
        );
        assert_eq!(
            all_view.labels[0].list_type_enum(),
            Some(ListType::PREDEFINED)
        );
        assert_eq!(
            all_view.labels[1].list_type_enum(),
            Some(ListType::FAVORITES)
        );
        assert_eq!(all_view.memberships.len(), 3);
        assert_eq!(
            all_view.chats_for_label("1").collect::<Vec<_>>(),
            vec![&chat_a]
        );
        assert_eq!(
            all_view.chats_for_label("3").collect::<Vec<_>>(),
            vec![&chat_b]
        );
    }
}
