//! Device registry cache: LID-first storage, bidirectional lookup.
use super::Client;
use super::device_topology::{DeviceRegistryMutationGuard, PairedRosterPrecedence};
use super::member_index::MemberIndex;
use log::{debug, info, warn};
use portable_atomic::AtomicU64;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use wacore_binary::{Jid, JidExt as _, Server};
mod roster_candidate;
pub(crate) use roster_candidate::DeviceRegistryProbe;
#[cfg(test)]
mod roster_memo_tests;
#[cfg(test)]
mod roster_race_tests;
#[cfg(test)]
mod roster_verdict_tests;
use roster_candidate::{ResolvedRoster, RosterCandidate, RosterClassifier};
pub(crate) struct DeviceRegistryProbePlan {
    pub(crate) needs_verdict: bool,
    candidates: Vec<RosterCandidate>,
    lookups: Vec<Option<UserLookupKeys>>,
}

#[derive(Default)]
struct LidGroupAudience<'a> {
    lids: HashMap<&'a str, bool>,
    unpinned_phones: HashSet<&'a str>,
}

const SIGNAL_NAMESPACE_COUNT: usize = 4;
/// Typed classification for backend errors in logs. Backend source
/// text can carry arbitrary application strings, so only the variant
/// and, for I/O, the OS kind are formatted.
#[inline(never)]
pub(crate) fn store_error_classification(error: &wacore::store::error::StoreError) -> String {
    use wacore::store::error::StoreError;
    match error {
        StoreError::Io(inner) => format!("io ({:?})", inner.kind()),
        StoreError::Serialization(_) => "serialization".to_string(),
        StoreError::Validation(_) => "validation".to_string(),
        StoreError::InvalidMessageSecret(_) => "invalid stored secret".to_string(),
        StoreError::Connection(_) => "connection".to_string(),
        StoreError::Database(_) => "database".to_string(),
        StoreError::RetriesExhausted { .. } => "database contention".to_string(),
        StoreError::Migration(_) => "migration".to_string(),
        StoreError::InvalidConfig(_) => "invalid config".to_string(),
        StoreError::DeviceNotFound(_) => "device not found".to_string(),
        _ => "store error".to_string(),
    }
}

/// Append devices whose IDs are not already present. Backend
/// metadata wins on shared IDs because callers pass the backend
/// devices as the base list.
pub(crate) fn merge_cleanup_devices(
    devices: &mut Vec<wacore::store::traits::DeviceInfo>,
    extras: &[wacore::store::traits::DeviceInfo],
) {
    // Companion lists are tiny; a linear scan replaces the ID set.
    // `devices` grows as extras land, so first occurrence still wins.
    for device in extras {
        if !devices
            .iter()
            .any(|known| known.device_id() == device.device_id())
        {
            devices.push(*device);
        }
    }
}

/// Cleanup-only union of a backend record and the cached record it
/// replaced. The backend record stays authoritative for projection.
/// Cache-only companions ride along solely so retirement also covers
/// ids that only ever reached the cache.
pub(crate) fn union_cleanup_record(
    backend_record: &wacore::store::traits::DeviceListRecord,
    cached_record: &wacore::store::traits::DeviceListRecord,
) -> wacore::store::traits::DeviceListRecord {
    let mut devices = backend_record.devices.to_vec();
    merge_cleanup_devices(&mut devices, &cached_record.devices);
    wacore::store::traits::DeviceListRecord {
        user: backend_record.user.clone(),
        devices: devices.into_boxed_slice(),
        timestamp: backend_record.timestamp,
        phash: backend_record.phash.clone(),
        raw_id: backend_record.raw_id,
    }
}

pub(crate) fn same_device_record(
    left: &wacore::store::traits::DeviceListRecord,
    right: &wacore::store::traits::DeviceListRecord,
) -> bool {
    left.user == right.user
        && left.devices == right.devices
        && left.timestamp == right.timestamp
        && left.phash == right.phash
        && left.raw_id == right.raw_id
}

fn same_optional_device_record(
    left: Option<&wacore::store::traits::DeviceListRecord>,
    right: Option<&wacore::store::traits::DeviceListRecord>,
) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => same_device_record(left, right),
        (None, None) => true,
        _ => false,
    }
}

/// Host callbacks may reenter migration or flush Signal state. Run them
/// after the durable move releases maintenance and both guards.
struct MigrationCachePublish {
    canonical_user: Arc<str>,
    lid: String,
    pn: String,
}

/// Signed evidence outranks wall time. Compare timestamps only within
/// the same domain and prefer the canonical row on ties.
fn migration_canonical_wins(
    canonical: &wacore::store::traits::DeviceListRecord,
    pn: &wacore::store::traits::DeviceListRecord,
) -> bool {
    match (
        crate::usync::signed_timestamp_bound(canonical),
        crate::usync::signed_timestamp_bound(pn),
    ) {
        (Some(canonical_bound), Some(pn_bound)) => canonical_bound >= pn_bound,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => canonical.timestamp >= pn.timestamp,
    }
}

fn newest_paired_roster<'a>(
    candidates: impl IntoIterator<Item = &'a wacore::store::traits::DeviceListRecord>,
) -> Option<&'a wacore::store::traits::DeviceListRecord> {
    candidates.into_iter().reduce(|preferred, alternate| {
        if migration_canonical_wins(preferred, alternate) {
            preferred
        } else {
            alternate
        }
    })
}

/// Outcome of one batched durable-row selection over owned rows.
/// `selected[position]` indexes `rows` for the durable row chosen
/// for that record, when one exists under any alias.
pub(crate) struct DurableRowSelection {
    rows: Vec<wacore::store::traits::DeviceListRecord>,
    selected: Vec<Option<usize>>,
}

impl DurableRowSelection {
    pub(crate) fn get(&self, position: usize) -> Option<&wacore::store::traits::DeviceListRecord> {
        self.selected
            .get(position)
            .copied()
            .flatten()
            .map(|index| &self.rows[index])
    }

    pub(crate) fn rows(&self) -> &[wacore::store::traits::DeviceListRecord] {
        &self.rows
    }
}

struct DurableSourceSelection {
    cleanup_record: Option<wacore::store::traits::DeviceListRecord>,
    cached_devices: Option<Vec<wacore::store::traits::DeviceInfo>>,
    stale_alias_key: Option<Arc<str>>,
    selected: bool,
}

#[derive(Clone, Copy)]
enum RegistryReadKind {
    /// First row in key order. `checked` propagates a read error
    /// instead of falling through to the next alias: a patch caller
    /// must not edit (or acknowledge) against a base it could not
    /// prove, and a failed canonical read does not make the alias
    /// row authoritative.
    Single {
        include_empty: bool,
        checked: bool,
    },
    Batch,
}

#[derive(Clone, Copy)]
enum PairedRosterRead {
    AllRecords,
    UsableRoster,
}

struct VisiblePairedRoster {
    record: Option<wacore::store::traits::DeviceListRecord>,
    read: Result<(), wacore::store::error::StoreError>,
    certain: bool,
}

enum GuardedWriteBasis<'a, 'm> {
    Unobserved,
    Selected {
        prior: Option<wacore::store::traits::DeviceListRecord>,
        retirement: Option<CompanionRetirement<'a, 'm>>,
    },
}

struct CompanionRetirement<'a, 'm> {
    lookup: &'a UserLookupKeys,
    maintenance: &'a super::SignalMaintenance<'m>,
    device: u16,
}

enum NotificationSignal<'m> {
    Unchanged,
    Maintained(super::SignalMaintenance<'m>),
    Remove {
        maintenance: super::SignalMaintenance<'m>,
        device: u16,
    },
}

impl<'m> NotificationSignal<'m> {
    fn retirement<'a>(&'a self, lookup: &'a UserLookupKeys) -> Option<CompanionRetirement<'a, 'm>> {
        match self {
            Self::Remove {
                maintenance,
                device,
            } => Some(CompanionRetirement {
                lookup,
                maintenance,
                device: *device,
            }),
            Self::Unchanged | Self::Maintained(_) => None,
        }
    }

    fn generation(&self) -> Option<(u64, u64)> {
        match self {
            Self::Unchanged => None,
            Self::Maintained(maintenance) | Self::Remove { maintenance, .. } => {
                Some(maintenance.generation())
            }
        }
    }
}

impl Client {
    /// Order the durable read itself with publication, not only its cache fill:
    /// a cache-first writer can publish topology before its durable write ACK.
    /// DB fallback fills only the in-process cache, so this read cannot start a
    /// host write that outlives cancellation or calls back into another read.
    async fn read_device_registry_rows(
        &self,
        keys: &[&str],
        kind: RegistryReadKind,
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
    ) -> Result<Vec<Arc<wacore::store::traits::DeviceListRecord>>, wacore::store::error::StoreError>
    {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(guard) = publication {
            return self
                .read_device_registry_rows_guarded(keys, kind, guard, true)
                .await;
        }
        let guard = self.device_topology.lock_registry().await;
        self.read_device_registry_rows_guarded(keys, kind, &guard, true)
            .await
    }

    /// Select durable rows under Registry and optionally promote the local tier.
    /// Never call a host cache's set callback from a read under this guard.
    async fn read_device_registry_rows_guarded(
        &self,
        keys: &[&str],
        kind: RegistryReadKind,
        guard: &DeviceRegistryMutationGuard<'_>,
        fill: bool,
    ) -> Result<Vec<Arc<wacore::store::traits::DeviceListRecord>>, wacore::store::error::StoreError>
    {
        let backend = self.persistence_manager.backend();
        let rows = match kind {
            RegistryReadKind::Batch => backend.get_devices_batch(keys).await?,
            RegistryReadKind::Single {
                include_empty,
                checked,
            } => {
                let mut selected = Vec::new();
                for key in keys {
                    match backend.get_devices(key).await {
                        Ok(Some(record)) if include_empty || !record.devices.is_empty() => {
                            selected.push(record);
                            break;
                        }
                        Ok(_) => {}
                        Err(error) if checked => return Err(error),
                        Err(error) => warn!(
                            "device registry DB lookup failed for {}: {}",
                            wacore_binary::jid::ObservedJid::from(*key),
                            store_error_classification(&error)
                        ),
                    }
                }
                selected
            }
        };
        let include_empty = matches!(
            kind,
            RegistryReadKind::Single {
                include_empty: true,
                ..
            }
        );
        let records: Vec<_> = rows
            .into_iter()
            .filter(|record| include_empty || !record.devices.is_empty())
            .map(Arc::new)
            .collect();
        if fill {
            for record in &records {
                self.device_registry_cache
                    .promote_guarded(guard, Arc::clone(&record.user), Arc::clone(record))
                    .await;
            }
        }
        Ok(records)
    }
}

struct GroupSenderProjection {
    phone: Jid,
    lid: Jid,
}

impl GroupSenderProjection {
    fn capture(
        device: &crate::store::Device,
        info: &wacore::client::context::GroupRoutingInfo,
        sender: &Jid,
    ) -> Option<Self> {
        let (phone, lid) = device.pn.as_ref().zip(device.lid.as_ref())?;
        if sender != phone
            && (sender != lid
                || !info
                    .participants
                    .iter()
                    .any(|jid| jid.is_same_chat_as(phone)))
        {
            return None;
        }
        Some(Self {
            phone: phone.clone(),
            lid: lid.clone(),
        })
    }

    fn matches_sender(&self, sender: &Jid) -> bool {
        sender == &self.phone || sender == &self.lid
    }
}

struct GroupDeviceResolution {
    devices: wacore::send::ResolvedGroupDevices,
    complete: bool,
    sender_revision: u64,
    sender_projection: Option<GroupSenderProjection>,
    aliases: Vec<RosterAlias>,
}

/// Per-group device-list snapshot for `resolve_group_devices_memoized`.
/// Its metadata, topology and published sender binding remain bound.
pub(crate) struct GroupDevicesMemo {
    /// Weak identity of the producing GroupRoutingInfo: pointer equality is ABA-safe
    /// because the Weak keeps the allocation alive, while the heavy data
    /// (participants, maps) is freed as soon as the metadata cache drops its
    /// Arc — the memo retains a struct-sized header, not the whole GroupRoutingInfo.
    pub(crate) group_info: std::sync::Weak<wacore::client::context::GroupRoutingInfo>,
    generation: AtomicU64,
    /// Member identifiers in BOTH namespaces (participant users, their mapped
    /// counterparts, resolved device users): the scoped-invalidation check
    /// tests the topology log's touched users against this set.
    pub(crate) members: MemberIndex,
    pub(crate) devices: Arc<wacore::send::ResolvedGroupDevices>,
    sender_revision: u64,
    sender_projection: Option<Box<GroupSenderProjection>>,
    aliases: Box<[RosterAlias]>,
}

impl wacore::stats::HeapSize for GroupDevicesMemo {
    fn heap_bytes(&self) -> usize {
        // The Weak keeps only the GroupRoutingInfo allocation header alive; the memo
        // does not retain its payload.
        self.members.heap_bytes()
            + self.devices.heap_bytes()
            + self.sender_projection.as_deref().map_or(0, |sender| {
                size_of::<GroupSenderProjection>()
                    + sender.phone.heap_bytes()
                    + sender.lid.heap_bytes()
            })
            + size_of_val(self.aliases.as_ref())
            + self
                .aliases
                .iter()
                .map(wacore::stats::HeapSize::heap_bytes)
                .sum::<usize>()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DmRecipientRoster {
    MappingAware,
    NativePhone,
}

pub(crate) struct RosterAlias {
    pn: wacore_binary::CompactString,
    lid: wacore_binary::CompactString,
    record: Arc<wacore::store::traits::DeviceListRecord>,
}

impl wacore::stats::HeapSize for RosterAlias {
    fn heap_bytes(&self) -> usize {
        [&self.pn, &self.lid]
            .into_iter()
            .filter(|user| user.is_heap_allocated())
            .map(|user| user.capacity())
            .sum::<usize>()
            + 2 * size_of::<usize>()
            + size_of_val(self.record.as_ref())
            + self.record.heap_bytes()
    }
}

enum RosterReadAuthority {
    Native,
    Alias(RosterAlias),
    Uncertain,
}

/// Per-recipient DM fan-out snapshot for mapping-aware routes.
/// Valid while the sending identity is unchanged AND the device-topology
/// generation is unchanged (or every change since it provably missed
/// [`members`](Self::members)).
pub(crate) struct DmDevicesMemo {
    generation: AtomicU64,
    /// The sending identity the fan-out was built for. It decides self-DM
    /// detection, which device is excluded as the sender, and the PN->LID
    /// realignment of our own devices, so a re-pair or a first-time-known
    /// own LID must miss instead of reusing a set built for another identity.
    pub(crate) own_pn: Jid,
    pub(crate) own_lid: Option<Jid>,
    /// Every identifier a relevant topology change could be logged under, in
    /// BOTH namespaces (recipient, self, and every resolved device user, each
    /// with its mapped counterpart): the scoped-invalidation check tests the
    /// topology log's touched users against this set.
    pub(crate) members: MemberIndex,
    pub(crate) devices: Arc<wacore::send::ResolvedDmDevices>,
    alias: Option<Box<RosterAlias>>,
}

impl wacore::stats::HeapSize for DmDevicesMemo {
    fn heap_bytes(&self) -> usize {
        self.own_pn.heap_bytes()
            + self.own_lid.as_ref().map_or(0, |lid| lid.heap_bytes())
            + self.members.heap_bytes()
            + self.devices.heap_bytes()
            + self
                .alias
                .as_deref()
                .map_or(0, |alias| size_of::<RosterAlias>() + alias.heap_bytes())
    }
}

/// Result of resolving a user identifier to lookup keys.
/// This makes the LID/PN relationship explicit instead of using magic indices.
#[derive(Debug, Clone)]
pub(crate) enum UserLookupKeys {
    /// User is a LID with known phone number mapping.
    /// Keys: [LID, PN]
    LidWithPn {
        lid: wacore_binary::CompactString,
        pn: wacore_binary::CompactString,
    },
    /// User is a phone number with known LID mapping.
    /// Keys: [LID, PN]
    PnWithLid {
        lid: wacore_binary::CompactString,
        pn: wacore_binary::CompactString,
    },
    /// Unknown user - no LID-PN mapping exists.
    /// Could be either a LID or PN, we don't know.
    Unknown {
        user: wacore_binary::CompactString,
    },
    PnOnly {
        user: wacore_binary::CompactString,
    },
    LidOnly {
        user: wacore_binary::CompactString,
    },
}

impl UserLookupKeys {
    /// Returns all keys to try for lookups, in preference order.
    pub(crate) fn all_keys(&self) -> impl Iterator<Item = &str> {
        let (first, second) = match self {
            Self::LidWithPn { lid, pn } | Self::PnWithLid { lid, pn } => {
                (lid.as_str(), Some(pn.as_str()))
            }
            Self::Unknown { user } | Self::PnOnly { user } | Self::LidOnly { user } => {
                (user.as_str(), None)
            }
        };
        std::iter::once(first).chain(second)
    }

    fn visible_roster_keys<'a>(
        &'a self,
        jid: &'a Jid,
        sender: Option<&'a crate::usync::GroupSenderRoster>,
    ) -> impl Iterator<Item = &'a str> {
        self.all_keys()
            .filter(move |key| sender.is_none_or(|sender| !sender.reserves_peer_key(jid, key)))
    }

    /// Returns the canonical (preferred) key for storage.
    fn canonical_key(&self) -> &str {
        match self {
            Self::LidWithPn { lid, .. } | Self::PnWithLid { lid, .. } => lid,
            Self::Unknown { user } | Self::PnOnly { user } | Self::LidOnly { user } => user,
        }
    }

    /// Signal namespaces that may hold sessions for this identity.
    fn signal_namespaces(&self) -> [(&str, Server); SIGNAL_NAMESPACE_COUNT] {
        match self {
            Self::LidWithPn { lid, pn } | Self::PnWithLid { lid, pn } => [
                (pn, Server::Pn),
                (lid, Server::Lid),
                (pn, Server::Hosted),
                (lid, Server::HostedLid),
            ],
            Self::Unknown { user } => [
                (user, Server::Pn),
                (user, Server::Lid),
                (user, Server::Hosted),
                (user, Server::HostedLid),
            ],
            Self::PnOnly { user } => [
                (user, Server::Pn),
                (user, Server::Hosted),
                (user, Server::Pn),
                (user, Server::Hosted),
            ],
            Self::LidOnly { user } => [
                (user, Server::Lid),
                (user, Server::HostedLid),
                (user, Server::Lid),
                (user, Server::HostedLid),
            ],
        }
    }

    pub(crate) fn includes_account(&self, user: &Jid) -> bool {
        self.signal_namespaces()[..self.signal_namespace_count()]
            .iter()
            .any(|&(key, server)| {
                key == user.user.as_str() && server.user_server() == user.server.user_server()
            })
    }

    fn signal_namespace_count(&self) -> usize {
        if matches!(self, Self::PnOnly { .. } | Self::LidOnly { .. }) {
            2
        } else {
            SIGNAL_NAMESPACE_COUNT
        }
    }
}

/// Alias pair and account-type resolution for one guarded write,
/// captured under the mapping guard so publication cannot drift to
/// a remapped canonical key mid-write.
struct GuardedWriteResolution {
    canonical_key: Arc<str>,
    original_user: Arc<str>,
    lookup: UserLookupKeys,
    update: wacore::store::traits::DeviceAccountTypeUpdate,
}

impl Client {
    pub(crate) async fn canonical_device_record_key(
        &self,
        user: &str,
    ) -> wacore_binary::CompactString {
        self.resolve_lookup_keys(user).await.canonical_key().into()
    }

    /// Resolve a user identifier to its canonical storage key (LID preferred).
    ///
    /// This is a convenience wrapper around `resolve_lookup_keys().canonical_key()`.
    #[cfg(test)]
    pub(crate) async fn resolve_to_canonical_key(&self, user: &str) -> String {
        self.resolve_lookup_keys(user)
            .await
            .canonical_key()
            .to_string()
    }

    /// Resolve a group's full (LID-converted) device list, memoized per group.
    ///
    /// A memo binds the routing snapshot, device topology and published
    /// sender. Paired roster reads can depend on either sender address.
    /// On a warm repeat send this turns the per-member cache fan-out
    /// (2 lookups per participant) into one memo hit.
    pub(crate) async fn resolve_group_devices_memoized(
        &self,
        group: &Jid,
        group_info: &Arc<wacore::client::context::GroupRoutingInfo>,
        own_sending_jid: &Jid,
    ) -> Result<Arc<wacore::send::ResolvedGroupDevices>, crate::usync::DeviceSyncError> {
        use crate::client::GroupDevicesMemoOutcome as Outcome;
        // Store-backed registry or mapping caches can be written by OTHER
        // processes (e.g. shared Redis across pods), which this process's
        // topology tracker cannot observe; the memo's freshness contract
        // doesn't hold there, so it is disabled and every send resolves.
        if !self.device_memos_enabled {
            self.device_memo_counters
                .record_group_devices(Outcome::Bypassed);
            return Ok(Arc::new(
                self.resolve_group_devices_uncached(
                    group_info,
                    own_sending_jid,
                    crate::cache::Freshness::CachePreferred,
                )
                .await?,
            ));
        }
        // Sample after waiting for the memo and before any registry reads.
        let mut generation;

        // Each exit records the term that decided it, on the branch that
        // decided it, rather than classifying into a value and dispatching on
        // it twice — the counter is meant to be free on the hit path, and a
        // second dispatch is not free.
        if let Some(memo) = self.group_devices_memo.get(group).await {
            use std::sync::atomic::Ordering;
            let memo_generation = memo.generation.load(Ordering::Acquire);
            generation = self.device_topology.current();
            if !std::ptr::eq(memo.group_info.as_ptr(), Arc::as_ptr(group_info)) {
                self.device_memo_counters
                    .record_group_devices(Outcome::MissGroupInfo);
            } else if memo.sender_revision != self.persistence_manager.group_sender_revision()
                || memo
                    .sender_projection
                    .as_deref()
                    .is_some_and(|sender| !sender.matches_sender(own_sending_jid))
            {
                self.device_memo_counters
                    .record_group_devices(Outcome::MissTopology);
            } else {
                let aliases_current = if memo.aliases.is_empty() {
                    true
                } else {
                    let mut proof =
                        self.alias_rosters_are_current(&memo.aliases, Some(memo_generation));
                    let current = self
                        .race_group_sender_retirement(memo.sender_revision, proof.as_mut())
                        .await?;
                    generation = self.device_topology.current();
                    current
                        && memo.sender_revision == self.persistence_manager.group_sender_revision()
                };
                if aliases_current && memo_generation == generation {
                    self.device_memo_counters.record_group_devices(Outcome::Hit);
                    return Ok(Arc::clone(&memo.devices));
                }
                if aliases_current
                    && self
                        .device_topology
                        .unchanged_for(memo_generation, &memo.members)
                {
                    self.device_memo_counters
                        .record_group_devices(Outcome::Restamp);
                    memo.generation.fetch_max(generation, Ordering::AcqRel);
                    return Ok(Arc::clone(&memo.devices));
                }
                self.device_memo_counters
                    .record_group_devices(Outcome::MissTopology);
            }
        } else {
            generation = self.device_topology.current();
            self.device_memo_counters
                .record_group_devices(Outcome::MissAbsent);
        }

        let GroupDeviceResolution {
            devices,
            complete,
            sender_revision,
            sender_projection,
            aliases,
        } = self
            .resolve_group_devices_checked(
                group_info,
                own_sending_jid,
                crate::cache::Freshness::CachePreferred,
            )
            .await?;
        if !complete {
            return Ok(Arc::new(devices));
        }
        if !aliases.is_empty() {
            let mut proof = self.alias_rosters_are_current(&aliases, None);
            if !self
                .race_group_sender_retirement(sender_revision, proof.as_mut())
                .await?
            {
                return Ok(Arc::new(devices));
            }
        }

        // Member identifiers in both namespaces, so the scoped-invalidation
        // check can match however a write was keyed: writes record every
        // resolved lookup alias (see DeviceRegistryCache::insert callers), and
        // this set carries each member's group-facing identity (participant
        // user + mapped counterpart) plus the namespace the resolved device
        // JIDs ended up in.
        let mut members =
            MemberIndex::builder(group_info.participants.len() * 2 + devices.devices().len() + 2);
        for participant in &group_info.participants {
            members.insert(&participant.user);
            if participant.is_lid()
                && let Some(pn) = group_info.phone_jid_for_lid_user(&participant.user)
            {
                members.insert(&pn.user);
            } else if let Some(lid) = group_info.lid_user_for_phone_user(&participant.user) {
                members.insert(lid);
            }
        }
        members.insert(&own_sending_jid.user);
        if let Some(sender) = &sender_projection {
            members.insert(&sender.phone.user);
            members.insert(&sender.lid.user);
        }
        if devices.devices().len() / 2 >= group_info.participants.len().max(1) {
            for devices_for_user in devices
                .devices()
                .chunk_by(|left, right| left.user == right.user)
            {
                members.insert(&devices_for_user[0].user);
            }
        } else {
            for device in devices.devices() {
                members.insert(&device.user);
            }
        }
        for alias in &aliases {
            members.insert(&alias.pn);
            members.insert(&alias.lid);
        }
        let members = members.build();

        let devices = Arc::new(devices);
        let memo = Arc::new(GroupDevicesMemo {
            group_info: Arc::downgrade(group_info),
            generation: AtomicU64::new(generation),
            members,
            devices: Arc::clone(&devices),
            sender_revision,
            sender_projection: sender_projection.map(Box::new),
            aliases: aliases.into_boxed_slice(),
        });
        self.group_devices_memo.insert(group.clone(), memo).await;
        if sender_revision != self.persistence_manager.group_sender_revision() {
            return Err(crate::usync::DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        Ok(devices)
    }

    #[inline(never)]
    pub(crate) async fn race_group_sender_retirement<T>(
        &self,
        revision: u64,
        mut operation: crate::PinnedFuture<'_, Result<T, crate::usync::DeviceSyncError>>,
    ) -> Result<T, crate::usync::DeviceSyncError> {
        use std::task::Poll;

        let mut retired = std::pin::pin!(async {
            loop {
                let changed = self.persistence_manager.save_notification().listen();
                if self.persistence_manager.group_sender_revision() != revision {
                    return;
                }
                changed.await;
            }
        });
        let result = std::future::poll_fn(|cx| {
            if retired.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(
                    crate::usync::DeviceSyncErrorKind::StaleDeviceResponse.into()
                ));
            }
            operation.as_mut().poll(cx)
        })
        .await?;
        if self.persistence_manager.group_sender_revision() != revision {
            return Err(crate::usync::DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        Ok(result)
    }

    /// An alias proof also depends on the source roster. A local topology
    /// stamp cannot observe a durable update made by another client.
    #[inline(never)]
    fn alias_rosters_are_current<'a>(
        &'a self,
        aliases: &'a [RosterAlias],
        memo_generation: Option<u64>,
    ) -> wacore::runtime::BoxFuture<'a, Result<bool, crate::usync::DeviceSyncError>> {
        Box::pin(async move {
            let scope = crate::usync::ColdFetchScope::capture(self);
            let read = async {
                let keys: Vec<&str> = aliases
                    .iter()
                    .flat_map(|alias| [alias.lid.as_str(), alias.pn.as_str()])
                    .collect();
                let Ok(rows) = self
                    .persistence_manager
                    .backend_ref()
                    .get_devices_batch(&keys)
                    .await
                else {
                    return Ok::<_, crate::usync::DeviceSyncError>(false);
                };
                if memo_generation.is_some() {
                    // Check ownership after the roster read so a write
                    // during that read cannot leave an old pair usable.
                    let pairs: Vec<_> = aliases
                        .iter()
                        .map(|alias| (alias.pn.as_str(), alias.lid.as_str()))
                        .collect();
                    if !self
                        .current_pairs(&pairs)
                        .await
                        .into_iter()
                        .all(|verdict| verdict == crate::client::PairVerdict::Current)
                    {
                        return Ok(false);
                    }
                }
                let rows: HashMap<_, _> = rows.iter().map(|row| (row.user.as_ref(), row)).collect();
                let stale: Vec<_> = aliases
                    .iter()
                    .filter_map(|alias| {
                        let preferred = rows
                            .get(alias.lid.as_str())
                            .filter(|row| !row.devices.is_empty())
                            .or_else(|| {
                                rows.get(alias.pn.as_str())
                                    .filter(|row| !row.devices.is_empty())
                            })
                            .copied();
                        preferred
                            .is_none_or(|row| !same_device_record(&alias.record, row))
                            .then_some((alias, preferred))
                    })
                    .collect();
                if let Some(memo_generation) = memo_generation
                    && !stale.is_empty()
                {
                    let guard = self.device_topology.lock_registry().await;
                    // A cache-first publication after the memo may still
                    // be visible even if its durable write failed.
                    if !self
                        .device_topology
                        .unchanged_for(memo_generation, &MemberIndex::from_users(keys))
                    {
                        return Ok(false);
                    }
                    for (alias, replacement) in &stale {
                        let key = alias.record.user.as_ref();
                        if replacement.is_none_or(|row| row.user.as_ref() != key)
                            && let Some(cached) = self.device_registry_cache.get(key).await
                            && same_device_record(&alias.record, &cached)
                        {
                            self.device_registry_cache.invalidate(&guard, key).await;
                        }
                        // The replacement can have an older native cache
                        // entry even though the memo used another key.
                        if let Some(row) = replacement {
                            self.device_registry_cache
                                .promote_guarded(
                                    &guard,
                                    Arc::clone(&row.user),
                                    Arc::new((*row).clone()),
                                )
                                .await;
                            self.device_registry_cache
                                .record_invalidation(&guard, &row.user);
                        }
                    }
                }
                Ok(stale.is_empty())
            };
            let current = crate::usync::race_scope_shutdown(&scope, read).await??;
            scope.ensure_current(self)?;
            Ok(current)
        })
    }

    /// The memo's recompute body: derive the resolve set from `group_info`
    /// (participants + LID normalization, appending self when the server
    /// snapshot omitted it — mirroring `ensure_self_in_group`, so keying the
    /// memo off the pre-ensure Arc stays equivalent) and resolve it.
    pub(crate) async fn resolve_group_devices_uncached(
        &self,
        group_info: &wacore::client::context::GroupRoutingInfo,
        own_sending_jid: &Jid,
        freshness: crate::cache::Freshness,
    ) -> Result<wacore::send::ResolvedGroupDevices, crate::usync::DeviceSyncError> {
        self.resolve_group_devices_checked(group_info, own_sending_jid, freshness)
            .await
            .map(|resolved| resolved.devices)
    }

    /// As [`Self::resolve_group_devices_uncached`], plus whether every member
    /// resolved. A partial view must not be memoized: a member rejected on a
    /// transient failure writes nothing to the topology, so a memo would keep
    /// it out of the fanout until an unrelated change.
    #[inline(never)]
    fn resolve_group_devices_checked<'a>(
        &'a self,
        group_info: &'a wacore::client::context::GroupRoutingInfo,
        own_sending_jid: &'a Jid,
        freshness: crate::cache::Freshness,
    ) -> wacore::runtime::BoxFuture<'a, Result<GroupDeviceResolution, crate::usync::DeviceSyncError>>
    {
        Box::pin(async move {
            let is_lid_mode =
                group_info.addressing_mode == wacore::types::message::AddressingMode::Lid;
            let (sender_revision, sender_projection) = {
                let published = self.persistence_manager.lock_published_snapshot();
                let revision = self.persistence_manager.group_sender_revision();
                if !is_lid_mode
                    && let Some(phone) = &published.device().pn
                    && phone != own_sending_jid
                {
                    return Err(crate::usync::DeviceSyncErrorKind::StaleDeviceResponse.into());
                }
                let projection = if is_lid_mode {
                    GroupSenderProjection::capture(published.device(), group_info, own_sending_jid)
                } else {
                    None
                };
                (revision, projection)
            };
            let resolve = async move {
                let (wire_sender, own_phone) = match &sender_projection {
                    Some(sender) => (&sender.lid, Some(&sender.phone)),
                    None => (own_sending_jid, None),
                };
                let (jids_to_resolve, mut lid_audience) =
                    LidGroupAudience::plan(group_info, wire_sender, own_phone, is_lid_mode);

                let (mut devices, mut complete, aliases) = match freshness {
                    crate::cache::Freshness::CachePreferred => {
                        self.get_group_user_devices_with_routing(jids_to_resolve, group_info)
                            .await?
                    }
                    crate::cache::Freshness::Refresh => {
                        let result = self
                            .refresh_group_user_devices_checked(jids_to_resolve, Some(group_info))
                            .await?;
                        (result.devices, result.certain, Vec::new())
                    }
                };
                if is_lid_mode {
                    let (converted, certain, _) = self
                        .phone_devices_into_current_group_lids(group_info, devices)
                        .await?;
                    devices = converted;
                    complete &= certain;
                }
                let (devices, certain) = self
                    .normalize_group_devices_for_addressing_mode(
                        devices,
                        is_lid_mode,
                        lid_audience.as_mut(),
                    )
                    .await?;
                drop(lid_audience);
                if sender_revision != self.persistence_manager.group_sender_revision() {
                    return Err(crate::usync::DeviceSyncErrorKind::StaleDeviceResponse.into());
                }
                Ok(GroupDeviceResolution {
                    devices,
                    complete: complete && certain,
                    sender_revision,
                    sender_projection,
                    aliases,
                })
            };
            // A peer-only device batch can still belong to the old sender.
            let mut resolve = std::pin::pin!(resolve);
            self.race_group_sender_retirement(sender_revision, resolve.as_mut())
                .await
        })
    }

    /// WA Web's pre-send guard on the group fan-out
    /// (`filterIncorrectlyAddressedDevices` in `WAWebSendGroupMsgJob`,
    /// applied in `WAWebEncryptAndSendGroupMsg`): a device resolved in the
    /// wrong namespace for the group's addressing mode is first normalized
    /// through the contact alternate (`toAddressingModeFactory`), and any
    /// device that still does not match the mode is dropped. Emitting one
    /// gets the whole stanza nacked 421 (`StaleGroupAddressingMode`), and
    /// because the mismatch lives in the roster or the mapping cache, a
    /// metadata refresh alone never clears it: the same device is resolved
    /// again on every resend. The group-map conversion above handles pairs
    /// the group query itself carried while they are current; this pass
    /// covers the rest through the global LID↔PN cache, converting only
    /// while the reciprocal pair is still current and dropping what
    /// remains unconvertible, superseded reciprocal pairs included. A named
    /// LID without a usable wire device stops the send before distribution.
    ///
    /// A converted member also records its verified roster address as a
    /// frozen Signal address (the LID behind a PN wire device): carrying it
    /// on the resolved set keeps a mapping remap that lands between this
    /// verification and session planning from rebinding the member to a
    /// newer account; the wire device is unchanged. Devices that already
    /// match the mode carry no entry and keep planning's per-device lookup,
    /// so the common path allocates no frozen slice at all.
    async fn normalize_group_devices_for_addressing_mode(
        &self,
        devices: Vec<Jid>,
        is_lid_mode: bool,
        lid_audience: Option<&mut LidGroupAudience<'_>>,
    ) -> Result<(wacore::send::ResolvedGroupDevices, bool), crate::usync::DeviceSyncError> {
        let (conversions, certain) = self
            .current_addressing_conversions(&devices, is_lid_mode)
            .await?;
        LidGroupAudience::normalize(devices, is_lid_mode, lid_audience, &conversions, certain)
    }

    #[cfg(test)]
    pub(crate) async fn resolve_dm_devices_memoized(
        &self,
        to: &Jid,
        recipient_bare: &Jid,
        own_jid: &Jid,
        own_lid: Option<&Jid>,
        freshness: crate::cache::Freshness,
    ) -> Result<Arc<wacore::send::ResolvedDmDevices>, crate::usync::DeviceSyncError> {
        self.resolve_dm_devices_with_roster(
            to,
            recipient_bare,
            own_jid,
            own_lid,
            freshness,
            DmRecipientRoster::MappingAware,
        )
        .await
    }

    /// Resolve the DM fan-out for the recipient and our own companions.
    ///
    /// The set is a pure function of the recipient's and our own registry
    /// records, the LID-PN mappings those lookups resolve through, and the
    /// sending identity. The first three are exactly what the device topology
    /// tracks, and the last is stored in the entry, so the memo is valid while
    /// BOTH hold: an unchanged `device_topology` generation (or one whose
    /// every change provably missed the entry's member set) and a matching
    /// sending identity. On a warm repeat DM this turns two registry lookups,
    /// the list rebuild and the phash into one memo hit.
    ///
    /// `recipient_bare` is the resolved wire jid AND the memo key, so the
    /// account's 1:1-LID-migration state is folded into the key: a migration
    /// flip lands on a different entry instead of needing its own
    /// invalidation.
    #[inline(never)]
    pub(crate) async fn resolve_dm_devices_with_roster(
        &self,
        to: &Jid,
        recipient_bare: &Jid,
        own_jid: &Jid,
        own_lid: Option<&Jid>,
        freshness: crate::cache::Freshness,
        recipient_roster: DmRecipientRoster,
    ) -> Result<Arc<wacore::send::ResolvedDmDevices>, crate::usync::DeviceSyncError> {
        // Refresh asks for the server's truth, so a memo hit would serve
        // exactly what the caller asked to bypass. Store-backed registry or
        // mapping caches can be written by OTHER processes (e.g. a shared
        // Redis across pods), which this process's topology tracker cannot
        // observe, so the memo's freshness contract does not hold there.
        let memoize = freshness == crate::cache::Freshness::CachePreferred
            && self.device_memos_enabled
            && matches!(recipient_roster, DmRecipientRoster::MappingAware);

        if memoize
            && let Some(memo) = self.dm_devices_memo.get(recipient_bare).await
            && memo.own_pn == *own_jid
            && memo.own_lid.as_ref() == own_lid
            && match memo.alias.as_deref() {
                Some(alias) => {
                    self.alias_rosters_are_current(
                        std::slice::from_ref(alias),
                        Some(memo.generation.load(std::sync::atomic::Ordering::Acquire)),
                    )
                    .await?
                }
                None => true,
            }
        {
            // Re-read after the awaits above: a device-list update can land
            // while the memo is being loaded, and validating the hit against
            // the pre-await snapshot could serve the pre-write fan-out.
            use std::sync::atomic::Ordering;
            let memo_generation = memo.generation.load(Ordering::Acquire);
            let observed = self.device_topology.current();
            if memo_generation == observed {
                // Refcount bump: the snapshot is immutable, so a hit shares
                // it (and its warm phash) instead of rebuilding.
                return Ok(Arc::clone(&memo.devices));
            }
            // Stale stamp: when every change since it only touched users
            // outside this fan-out, re-stamp instead of recomputing, so write
            // storms on unrelated chats don't tank the hit rate. Any doubt
            // (log overflow, member touched) falls through to the recompute.
            if self
                .device_topology
                .unchanged_for(memo_generation, &memo.members)
            {
                memo.generation.fetch_max(observed, Ordering::AcqRel);
                return Ok(Arc::clone(&memo.devices));
            }
        }

        // The old memo's proof can publish a durable replacement. Sample
        // after that repair and before recomputing from the roster.
        let generation = memoize.then(|| self.device_topology.current());
        let (devices, authority) = self
            .resolve_dm_devices_uncached(
                to,
                recipient_bare,
                own_jid,
                own_lid,
                freshness,
                recipient_roster,
            )
            .await?;
        let resolved = Arc::new(wacore::send::ResolvedDmDevices::new(
            devices, own_jid, own_lid,
        ));
        // A partial resolution (registry miss whose network warm-up also
        // failed) falls back to the bare recipient jid or silently drops our
        // companions. Memoizing it would turn one failed warm-up into a
        // permanently degraded chat, so only a complete one is stored.
        if let Some(generation) = generation
            && match &authority {
                RosterReadAuthority::Native => true,
                RosterReadAuthority::Alias(alias) => {
                    self.alias_rosters_are_current(std::slice::from_ref(alias), None)
                        .await?
                }
                RosterReadAuthority::Uncertain => false,
            }
        {
            let alias = match authority {
                RosterReadAuthority::Alias(alias) => Some(Box::new(alias)),
                _ => None,
            };
            let members = self
                .dm_memo_members(to, recipient_bare, own_jid, own_lid, alias.as_deref())
                .await;
            self.dm_devices_memo
                .insert(
                    recipient_bare.clone(),
                    Arc::new(DmDevicesMemo {
                        generation: AtomicU64::new(generation),
                        own_pn: own_jid.clone(),
                        own_lid: own_lid.cloned(),
                        members,
                        devices: Arc::clone(&resolved),
                        alias,
                    }),
                )
                .await;
        }
        Ok(resolved)
    }

    /// The DM memo's recompute body: all known recipient devices plus our own
    /// companions. WAWebSendUserMsgJob reads the local device table only on
    /// the send path; WAWebDBDeviceListFanout excludes hosted devices.
    ///
    /// Only complete fan-out has authority to enter the memo. Carry any
    /// recipient alias used to resolve it so each reuse can revalidate ownership.
    #[inline(never)]
    fn resolve_dm_devices_uncached<'a>(
        &'a self,
        to: &'a Jid,
        recipient_bare: &'a Jid,
        own_jid: &'a Jid,
        own_lid: Option<&'a Jid>,
        freshness: crate::cache::Freshness,
        recipient_roster: DmRecipientRoster,
    ) -> wacore::runtime::BoxFuture<
        'a,
        Result<(Vec<Jid>, RosterReadAuthority), crate::usync::DeviceSyncError>,
    > {
        Box::pin(async move {
            #[cfg(test)]
            self.dm_devices_memo_recomputes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

            let fresh_native = match (freshness, recipient_roster) {
                (crate::cache::Freshness::Refresh, DmRecipientRoster::MappingAware) => {
                    self.refresh_user_devices(vec![
                        recipient_bare.to_non_ad(),
                        own_jid.to_non_ad(),
                    ])
                    .await?;
                    None
                }
                (crate::cache::Freshness::Refresh, DmRecipientRoster::NativePhone) => Some(
                    self.refresh_dm_native_phone_roster(recipient_bare, own_jid)
                        .await?,
                ),
                _ => None,
            };

            // Local registry first; network warm only on miss.
            let (mut recipient_cached, mut authority) = match recipient_roster {
                DmRecipientRoster::MappingAware => {
                    self.read_registry_roster(recipient_bare).await?
                }
                DmRecipientRoster::NativePhone => {
                    let devices = if fresh_native.is_some() {
                        fresh_native
                    } else {
                        let scope = crate::usync::ColdFetchScope::capture(self);
                        let devices = crate::usync::race_scope_shutdown(
                            &scope,
                            self.get_native_devices_from_registry(recipient_bare),
                        )
                        .await?;
                        scope.ensure_current(self)?;
                        devices
                    };
                    (devices, RosterReadAuthority::Native)
                }
            };
            if recipient_cached.is_none()
                && matches!(recipient_roster, DmRecipientRoster::MappingAware)
            {
                // A bare-JID fallback can drop companion devices.
                (recipient_cached, authority) =
                    self.warm_and_read_dm_roster(to, recipient_bare).await?;
            }
            if recipient_cached.is_none()
                && recipient_bare.server.is_lid_family()
                && to.server.is_pn_family()
            {
                let scope = crate::usync::ColdFetchScope::capture(self);
                recipient_cached = crate::usync::race_scope_shutdown(&scope, async {
                    let devices = self.get_devices_from_registry(to).await?;
                    if devices
                        .iter()
                        .all(|device| device.server.is_pn_family() && device.user == to.user)
                        && self.pair_verdict(&to.user, &recipient_bare.user).await
                            == crate::client::PairVerdict::Current
                    {
                        // The accepted pair still has its roster keyed by PN.
                        return Some(
                            devices
                                .into_iter()
                                .map(|device| {
                                    recipient_bare
                                        .with_device_hosting(device.device, device.is_hosted())
                                })
                                .collect(),
                        );
                    }
                    None
                })
                .await?;
                scope.ensure_current(self)?;
                if recipient_cached.is_some() {
                    authority = RosterReadAuthority::Uncertain;
                }
            }

            let is_self_dm = crate::send::is_self_dm_recipient(recipient_bare, own_jid, own_lid);

            // Skip own lookup only with recipient list in hand; on miss
            // the PN-keyed own roster prevents a bare-JID fallback.
            let own_lookup_skipped = is_self_dm && recipient_cached.is_some();
            let (own_cached, own_certain) = if own_lookup_skipped {
                (None, true)
            } else {
                let (mut cached, mut own_authority) = self.read_registry_roster(own_jid).await?;
                if cached.is_none() {
                    (cached, own_authority) =
                        self.warm_and_read_dm_roster(own_jid, own_jid).await?;
                }
                (cached, matches!(own_authority, RosterReadAuthority::Native))
            };

            if !own_certain
                || recipient_cached.is_none()
                || (!own_lookup_skipped && own_cached.is_none())
            {
                authority = RosterReadAuthority::Uncertain;
            }

            // Build device list. In 1:1 user DMs, hosted devices (:99@hosted / :99@hosted.lid)
            // are included in the fanout for WhatsApp Business Coexistence (WA Web:
            // WAWebSendUserMsgJob setting chatWidSetToIncludeHostedInFanoutOneToOneChatOnly
            // and WAWebDBDeviceListFanout).
            let mut all_dm_jids = match recipient_cached {
                Some(devices) => devices,
                // No record at all, so use the bare JID and let the server fan out
                None => vec![recipient_bare.clone()],
            };

            if let Some(mut own_devices) = own_cached {
                all_dm_jids.append(&mut own_devices);
            }

            // own_cached is keyed by the bot's PN, so own devices come back
            // PN-addressed (either Server::Pn or Server::Hosted). The server rejects
            // a stanza that mixes PN and LID participants, so align own devices to LID
            // for a LID recipient (whatsmeow switches ownID to LID before fanout;
            // Server::Pn becomes Server::Lid, Server::Hosted becomes Server::HostedLid).
            if recipient_bare.server.is_lid_family() {
                let lid =
                    own_lid.ok_or(crate::usync::DeviceSyncErrorKind::MissingOwnLidForLidDm)?;
                for j in all_dm_jids.iter_mut() {
                    // Preserve the original sender address until the DM partition excludes it.
                    if j.server.is_pn_family()
                        && j.device != own_jid.device
                        && j.is_same_user_as(own_jid)
                    {
                        *j = lid.with_device_hosting(j.device, j.is_hosted());
                    }
                }
            }

            // Same-namespace dedup only (see `is_self_dm_recipient`).
            wacore::types::jid::sort_dedup_by_device(&mut all_dm_jids);

            Ok((all_dm_jids, authority))
        })
    }

    #[inline(never)]
    async fn warm_and_read_dm_roster(
        &self,
        requested: &Jid,
        registry_jid: &Jid,
    ) -> Result<(Option<Vec<Jid>>, RosterReadAuthority), crate::usync::DeviceSyncError> {
        let _ = self
            .get_user_devices(std::slice::from_ref(requested))
            .await
            .inspect_err(|error| {
                warn!(
                    "device-list warmup for {} failed: {error:#}",
                    requested.observe()
                );
            });
        self.read_registry_roster(registry_jid).await
    }

    /// Every identifier a topology change relevant to this fan-out could be
    /// logged under. Registry writes record all lookup aliases of the user
    /// they touch and mapping writes record both sides, so covering both
    /// namespaces of every identity involved is what makes the scoped
    /// revalidation sound. Over-inclusion only costs a recompute; the set
    /// missing an identifier is what would serve stale.
    #[inline(never)]
    async fn dm_memo_members(
        &self,
        to: &Jid,
        recipient_bare: &Jid,
        own_jid: &Jid,
        own_lid: Option<&Jid>,
        alias: Option<&RosterAlias>,
    ) -> MemberIndex {
        // Device JIDs inherit the recipient or sender's user. Indexing
        // those accounts covers every device without a per-device scan.
        let subjects = [
            Some(to.user.as_str()),
            Some(recipient_bare.user.as_str()),
            Some(own_jid.user.as_str()),
            own_lid.map(|lid| lid.user.as_str()),
        ];
        let mut members = MemberIndex::builder(subjects.len() * 3 + 2);
        for (position, subject) in subjects.iter().copied().enumerate() {
            let Some(user) = subject else {
                continue;
            };
            if subjects[..position].contains(&subject) {
                continue;
            }
            members.insert(user);
            // Probe BOTH directions instead of trusting the jid's namespace:
            // a hosted or unmapped identity can be keyed either way, and a
            // mapping missed here is a change we could not prove unrelated.
            if let Some(pn) = self.lid_pn_cache.get_phone_number_compact(user).await {
                members.insert(pn.as_str());
            }
            if let Some(lid) = self.lid_pn_cache.get_current_lid(user).await {
                members.insert(&lid);
            }
        }
        if let Some(alias) = alias {
            members.insert(&alias.pn);
            members.insert(&alias.lid);
        }
        members.build()
    }

    /// Own both alias keys while publication releases its guards for host code.
    pub(crate) async fn device_registry_lookup_keys(&self, user: &Jid) -> Vec<String> {
        self.resolve_lookup_keys_for_jid(user)
            .await
            .all_keys()
            .map(str::to_owned)
            .collect()
    }

    /// The published pairing owns the local roster; directory aliases cannot rebind it.
    pub(crate) fn paired_device_registry_keys(
        &self,
        user: &str,
        server: Option<Server>,
    ) -> Option<UserLookupKeys> {
        let published = self.persistence_manager.lock_published_snapshot();
        let device = published.device();
        let (pn, lid) = device.pn.as_ref().zip(device.lid.as_ref())?;
        if user == pn.user.as_str() && server.is_none_or(Server::is_pn_family) {
            return Some(UserLookupKeys::PnWithLid {
                lid: lid.user.clone(),
                pn: pn.user.clone(),
            });
        }
        if user == lid.user.as_str() && server.is_none_or(Server::is_lid_family) {
            return Some(UserLookupKeys::LidWithPn {
                lid: lid.user.clone(),
                pn: pn.user.clone(),
            });
        }
        None
    }

    fn registry_lookup_is_paired(&self, lookup: &UserLookupKeys) -> bool {
        self.paired_device_registry_keys(lookup.canonical_key(), None)
            .is_some_and(|paired| paired.all_keys().eq(lookup.all_keys()))
    }

    fn select_registry_row<'a>(
        &self,
        lookup: &UserLookupKeys,
        rows: &'a [wacore::store::traits::DeviceListRecord],
    ) -> Option<&'a wacore::store::traits::DeviceListRecord> {
        let mut ordered = lookup
            .all_keys()
            .filter_map(|key| rows.iter().find(|record| record.user.as_ref() == key));
        if self.registry_lookup_is_paired(lookup) {
            newest_paired_roster(ordered)
        } else {
            ordered.next()
        }
    }

    pub(crate) fn prefer_durable_registry_record(
        &self,
        visible: &wacore::store::traits::DeviceListRecord,
        durable: &wacore::store::traits::DeviceListRecord,
    ) -> bool {
        self.paired_device_registry_keys(&visible.user, None)
            .is_none()
            || !migration_canonical_wins(visible, durable)
    }

    /// A paired live roster may still be ahead of its write ACK. Consult both
    /// native keys without installing a durable row over a newer cache entry.
    async fn load_visible_paired_roster(
        &self,
        lookup: &UserLookupKeys,
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
        read_kind: PairedRosterRead,
    ) -> VisiblePairedRoster {
        let keys: Vec<_> = lookup.all_keys().collect();
        let custom = self.device_registry_cache.is_custom();
        // Local cache and durable publication evidence belong to the same
        // read. Host cache callbacks still run outside the registry guard.
        let host_observed =
            (publication.is_none() && custom).then(|| self.device_topology.current());
        let _local_guard = if publication.is_none() && !custom {
            Some(self.device_topology.lock_registry().await)
        } else {
            None
        };
        let mut cached = Vec::new();
        if publication.is_none() || !custom {
            for &key in &keys {
                if let Some(record) = self.device_registry_cache.get(key).await {
                    cached.push(record);
                }
            }
        }
        let _host_guard = if let Some(observed) = host_observed {
            let guard = self.device_topology.lock_registry().await;
            if self.device_topology.current() != observed
                && !self
                    .device_topology
                    .unchanged_for(observed, &MemberIndex::from_users(keys.iter().copied()))
            {
                cached.clear();
            }
            Some(guard)
        } else {
            None
        };
        let durable = self
            .persistence_manager
            .backend_ref()
            .get_devices_batch(&keys)
            .await;
        let stored = durable.as_deref().unwrap_or_default();
        let mut certain = durable.is_ok();
        let ordered = keys.into_iter().flat_map(|key| {
            let saved = stored.iter().find(|row| row.user.as_ref() == key);
            let cached = cached.iter().find(|row| row.user.as_ref() == key);
            let precedence = cached.map_or(PairedRosterPrecedence::DurableFirst, |row| {
                self.device_topology
                    .paired_roster_precedence(row, durable.as_deref().ok())
            });
            let rows = match precedence {
                PairedRosterPrecedence::DurableFirst => [saved, cached.map(Arc::as_ref)],
                PairedRosterPrecedence::PendingFirst => {
                    // Durable writes can displace this proposal without a
                    // topology notification, so it cannot enter a send memo.
                    certain = false;
                    [cached.map(Arc::as_ref), saved]
                }
                PairedRosterPrecedence::IgnoreCached => {
                    certain = false;
                    [saved, None]
                }
            };
            rows.into_iter().flatten().filter(move |record| {
                matches!(read_kind, PairedRosterRead::AllRecords) || !record.devices.is_empty()
            })
        });
        let record = newest_paired_roster(ordered).cloned();
        VisiblePairedRoster {
            record,
            read: durable.map(|_| ()),
            certain,
        }
    }

    pub(crate) async fn load_durable_paired_roster(
        &self,
        lookup: &UserLookupKeys,
    ) -> Result<Option<wacore::store::traits::DeviceListRecord>, wacore::store::error::StoreError>
    {
        let keys: Vec<_> = lookup.all_keys().collect();
        let rows = self
            .persistence_manager
            .backend_ref()
            .get_devices_batch(&keys)
            .await?;
        Ok(newest_paired_roster(
            lookup
                .all_keys()
                .filter_map(|key| rows.iter().find(|record| record.user.as_ref() == key)),
        )
        .cloned())
    }

    /// Resolve a user identifier to its lookup keys with type information.
    ///
    /// Returns a `UserLookupKeys` enum that explicitly represents:
    /// - `LidWithPn`: User is a LID with known phone number mapping
    /// - `PnWithLid`: User is a phone number with known LID mapping
    /// - `Unknown`: No LID-PN mapping exists (could be either type)
    pub(crate) async fn resolve_lookup_keys(&self, user: &str) -> UserLookupKeys {
        if let Some(keys) = self.paired_device_registry_keys(user, None) {
            return keys;
        }
        // Check if user is a LID (has a phone number mapping). The `user`-derived
        // key is built inline via CompactString (LID/PN are short), avoiding a
        // heap String per member on every group send.
        if let Some(pn) = self.lid_pn_cache.get_phone_number_compact(user).await
            && self
                .paired_device_registry_keys(&pn, Some(Server::Pn))
                .is_none()
        {
            return UserLookupKeys::LidWithPn {
                lid: user.into(),
                pn,
            };
        }

        // Check if user is a PN (has a LID mapping)
        if let Some(lid) = self.lid_pn_cache.get_current_lid(user).await
            && self
                .paired_device_registry_keys(&lid, Some(Server::Lid))
                .is_none()
        {
            return UserLookupKeys::PnWithLid {
                lid,
                pn: user.into(),
            };
        }

        // Unknown user - no mapping exists
        UserLookupKeys::Unknown { user: user.into() }
    }

    /// Server-aware variant of `resolve_lookup_keys` for callers holding a
    /// full `Jid`: a LID user can only key the lid->pn direction and a PN
    /// user only pn->lid, so the known namespace removes the blind second
    /// probe (one `lid_pn_cache` lookup per member instead of two, on every
    /// group send). Other namespaces keep the two-probe fallback.
    pub(crate) async fn resolve_lookup_keys_for_jid(&self, jid: &Jid) -> UserLookupKeys {
        if let Some(keys) = self.paired_device_registry_keys(&jid.user, Some(jid.server)) {
            return keys;
        }
        if jid.server.is_lid_family()
            && let Some(pn) = self.lid_pn_cache.get_phone_number_compact(&jid.user).await
            && self
                .paired_device_registry_keys(&pn, Some(Server::Pn))
                .is_none()
        {
            return UserLookupKeys::LidWithPn {
                lid: jid.user.as_str().into(),
                pn,
            };
        }
        if jid.server.is_pn_family()
            && let Some(lid) = self.lid_pn_cache.get_current_lid(&jid.user).await
            && self
                .paired_device_registry_keys(&lid, Some(Server::Lid))
                .is_none()
        {
            return UserLookupKeys::PnWithLid {
                lid,
                pn: jid.user.as_str().into(),
            };
        }
        if matches!(jid.server.user_server(), Server::Lid | Server::Pn) {
            return UserLookupKeys::Unknown {
                user: jid.user.as_str().into(),
            };
        }
        self.resolve_lookup_keys(&jid.user).await
    }

    pub(crate) async fn resolve_device_cleanup_keys(&self, jid: &Jid) -> UserLookupKeys {
        let lookup = self.resolve_lookup_keys_for_jid(jid).await;
        match (lookup, jid.server.user_server()) {
            (UserLookupKeys::Unknown { user }, Server::Pn) => UserLookupKeys::PnOnly { user },
            (UserLookupKeys::Unknown { user }, Server::Lid) => UserLookupKeys::LidOnly { user },
            (lookup, _) => lookup,
        }
    }

    /// Indices in `0..total` not present in the strictly increasing
    /// `failed` list, in one linear pass.
    fn successful_positions(
        total: usize,
        failed: &[usize],
    ) -> impl Iterator<Item = usize> + use<'_> {
        debug_assert!(
            failed.windows(2).all(|pair| pair[0] < pair[1]),
            "failed positions must be strictly increasing"
        );
        debug_assert!(
            failed.last().is_none_or(|&last| last < total),
            "failed positions must stay below total"
        );
        let mut failed = failed.iter().copied().peekable();
        (0..total).filter(move |index| failed.next_if_eq(index).is_none())
    }

    /// Which of `chunk` the reply's devices resolve. Direct hits match
    /// on digit string plus address family (`user_server()`, so hosted
    /// forms count as their family), with no mapping read. Only misses
    /// consult the learned PN/LID mapping, and only in the exact
    /// direction of the queued user's namespace, so identical digits
    /// in an unrelated namespace never retire.
    pub(crate) async fn chunk_resolved_users(
        &self,
        chunk: &[Jid],
        devices: &[Jid],
    ) -> HashSet<Jid> {
        let present: HashSet<(&str, Server)> = devices
            .iter()
            .map(|device| (device.user.as_str(), device.server.user_server()))
            .collect();
        let mut resolved = HashSet::new();
        let mut misses: Vec<&Jid> = Vec::new();
        for user in chunk {
            if present.contains(&(user.user.as_str(), user.server.user_server())) {
                resolved.insert(user.clone());
            } else {
                misses.push(user);
            }
        }
        // Alias reads await the mapping cache per miss. Polling a
        // bounded batch together overlaps store-backed reads, where
        // each host get waits independently, without spawning tasks
        // or holding new locks; local reads complete on their first
        // poll either way. Batch results keep miss order, and the
        // caller still rechecks its scope after this returns, since
        // resolution awaited mapping reads.
        const ALIAS_BATCH: usize = 64;
        for batch in misses.chunks(ALIAS_BATCH) {
            let aliases = futures::future::join_all(batch.iter().map(|user| async move {
                match user.server.user_server() {
                    Server::Pn => self
                        .lid_pn_cache
                        .get_current_lid(&user.user)
                        .await
                        .map(|lid| Jid::lid(lid.as_str())),
                    Server::Lid => self
                        .lid_pn_cache
                        .get_phone_number(&user.user)
                        .await
                        .map(|pn| Jid::pn(pn.as_str())),
                    _ => None,
                }
            }))
            .await;
            for (user, alias) in batch.iter().zip(aliases) {
                if let Some(alias) = alias
                    && present.contains(&(alias.user.as_str(), alias.server.user_server()))
                {
                    resolved.insert((*user).clone());
                }
            }
        }
        resolved
    }

    /// Check presence under the same current PN/LID keys used by registry reads.
    pub(crate) async fn device_list_contains_user(&self, devices: &[Jid], user: &Jid) -> bool {
        let lookup = self.resolve_lookup_keys_for_jid(user).await;
        lookup
            .all_keys()
            .any(|key| devices.iter().any(|device| device.user.as_str() == key))
    }

    /// Return the current account alias while the caller holds the mapping guard.
    pub(crate) async fn device_list_identity_alias(&self, user: &Jid) -> Option<Jid> {
        match self.resolve_lookup_keys_for_jid(user).await {
            UserLookupKeys::LidWithPn { pn, .. } => Some(Jid::pn(pn)),
            UserLookupKeys::PnWithLid { lid, .. } => Some(Jid::lid(lid)),
            UserLookupKeys::Unknown { .. }
            | UserLookupKeys::PnOnly { .. }
            | UserLookupKeys::LidOnly { .. } => None,
        }
    }

    /// Recover cleanup-only history after its registry row was invalidated.
    /// This set of device IDs is never published as the current fanout.
    #[cold]
    #[inline(never)]
    pub(crate) async fn recover_device_cleanup_record(
        &self,
        user: &Jid,
    ) -> Result<wacore::store::traits::DeviceListRecord, crate::usync::DeviceSyncError> {
        let lookup = self.resolve_lookup_keys_for_jid(user).await;
        self.recover_device_cleanup_record_with_lookup(user, &lookup)
            .await
    }

    async fn recover_device_cleanup_record_with_lookup(
        &self,
        user: &Jid,
        lookup: &UserLookupKeys,
    ) -> Result<wacore::store::traits::DeviceListRecord, crate::usync::DeviceSyncError> {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        let backend = self.persistence_manager.backend();
        let mut ids = HashSet::new();
        for key in lookup.all_keys() {
            for address in self
                .signal_cache
                .signal_addresses_for_user(key, backend.as_ref())
                .await?
            {
                // Signal stores append the protocol device suffix; sender-key
                // tracking stores the wire JID without it.
                // Fail closed on corrupt/unsupported state: silently omitting a
                // row would accept new trust without proving complete cleanup.
                // Group refresh may skip this user and still apply valid peers.
                let wire_address = address.strip_suffix(".0").unwrap_or(&address);
                let wire_address = wacore::types::jid::scoped_session_base_name(wire_address)
                    .unwrap_or(wire_address);
                let jid: Jid = wire_address
                    .parse()
                    .map_err(|_| crate::usync::DeviceSyncErrorKind::InvalidStoredSignalAddress)?;
                // Jid's fast parser deliberately treats an overflowing device
                // as device 0. Cleanup cannot silently drop that stored suffix.
                if !wire_address
                    .split_once('@')
                    .and_then(|(local, _)| local.rsplit_once(':'))
                    .is_none_or(|(_, device)| device.parse::<u16>().ok() == Some(jid.device))
                {
                    return Err(crate::usync::DeviceSyncErrorKind::InvalidStoredSignalDevice.into());
                }
                if jid.user == key && jid.device != 0 {
                    ids.insert(jid.device);
                }
            }
        }
        Ok(DeviceListRecord {
            user: Arc::from(user.user.as_str()),
            devices: ids
                .into_iter()
                .map(|id| DeviceInfo::new(id, None))
                .collect(),
            timestamp: self.runtime.wall_time_secs(),
            phash: None,
            raw_id: None,
        })
    }

    /// Merge orphan companions recovered from Signal state into a
    /// cleanup-only record. Callers invoke this only for real type
    /// transitions, so ordinary lookups never scan Signal addresses.
    pub(crate) async fn merge_cleanup_orphans(
        &self,
        user: &Jid,
        record: &mut wacore::store::traits::DeviceListRecord,
    ) -> Result<(), crate::usync::DeviceSyncError> {
        let lookup = self.resolve_lookup_keys_for_jid(user).await;
        self.merge_cleanup_orphans_with_lookup(user, &lookup, record)
            .await
    }

    async fn merge_cleanup_orphans_with_lookup(
        &self,
        user: &Jid,
        lookup: &UserLookupKeys,
        record: &mut wacore::store::traits::DeviceListRecord,
    ) -> Result<(), crate::usync::DeviceSyncError> {
        let backend = self.persistence_manager.backend();
        if backend.supports_device_account_types() && !backend.supports_signal_address_enumeration()
        {
            return Err(wacore::store::error::StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "typed device storage requires signal address enumeration for orphan cleanup",
            ))
            .into());
        }
        let orphans = self
            .recover_device_cleanup_record_with_lookup(user, lookup)
            .await?;
        let mut devices = std::mem::take(&mut record.devices).into_vec();
        merge_cleanup_devices(&mut devices, &orphans.devices);
        record.devices = devices.into_boxed_slice();
        Ok(())
    }

    /// Replace earlier cached aliases with the identities covered by a network result.
    #[inline(never)]
    pub(crate) async fn remove_superseded_cached_devices(
        &self,
        cached: &mut Vec<Jid>,
        fetched: &[Jid],
    ) {
        use std::borrow::Cow;

        fn account_key(device: &Jid) -> (Cow<'_, wacore_binary::CompactString>, Server, u16) {
            (
                Cow::Borrowed(&device.user),
                device.server.user_server(),
                device.integrator,
            )
        }

        if cached.is_empty() || fetched.is_empty() {
            return;
        }
        // A response may teach a mapping after the caller's initial cache read.
        // Resolve each fetched identity once against one published mapping view.
        let _mapping_guard = self.lid_pn_cache.lock_mutation().await;
        // Device keys borrow the fetched slice. Only aliases need owned strings.
        let mut refreshed = HashSet::new();
        for device in fetched {
            if !refreshed.insert(account_key(device)) {
                continue;
            }
            let account = device.to_user_jid();
            if matches!(account.server, Server::Pn | Server::Lid)
                && let Some(alias) = self.device_list_identity_alias(&account).await
                // Only a reciprocal pair prunes across namespaces: a
                // stale reverse mapping can name another account.
                && self
                    .device_list_identity_alias(&alias)
                    .await
                    .is_some_and(|back| back == account)
            {
                refreshed.insert((Cow::Owned(alias.user), alias.server, alias.integrator));
            }
        }
        cached.retain(|device| !refreshed.contains(&account_key(device)));
    }

    /// Owned-key variant of `resolve_lookup_keys`. Test-only: production callers
    /// use the borrowed `resolve_lookup_keys(..).all_keys()` to avoid the churn.
    #[cfg(test)]
    pub(crate) async fn get_lookup_keys(&self, user: &str) -> Vec<String> {
        self.resolve_lookup_keys(user)
            .await
            .all_keys()
            .map(String::from)
            .collect()
    }

    /// WA Web: `isFromKnownDevice(author)` — local check only, no network.
    pub(crate) async fn is_from_known_device(&self, sender: &Jid) -> bool {
        self.has_device_for_jid(sender, sender.device).await
    }

    /// `has_device` for a caller holding the full `Jid`: the namespace picks
    /// the single `lid_pn_cache` probe (see `resolve_lookup_keys_for_jid`).
    /// Runs on every successful group decrypt and every retry receipt.
    pub(crate) async fn has_device_for_jid(&self, jid: &Jid, device_id: u16) -> bool {
        if device_id == 0 {
            return true;
        }
        let lookup = self.resolve_lookup_keys_for_jid(jid).await;
        self.has_device_in(&lookup, device_id).await
    }

    /// Check if a device exists for a user.
    /// Returns true for device_id 0 (primary device always exists).
    ///
    /// Every production caller holds a `Jid` and goes through
    /// `has_device_for_jid`; this bare-user form remains for the tests that
    /// probe a user under both of its namespaces.
    #[cfg(test)]
    pub(crate) async fn has_device(&self, user: &str, device_id: u16) -> bool {
        if device_id == 0 {
            return true;
        }

        // Borrowed keys avoid allocating the owned lookup variants on this hot path.
        let lookup = self.resolve_lookup_keys(user).await;
        self.has_device_in(&lookup, device_id).await
    }

    /// Check every current alias and serialize durable fallback with publication ACKs.
    async fn has_device_in(&self, lookup: &UserLookupKeys, device_id: u16) -> bool {
        for key in lookup.all_keys() {
            if let Some(record) = self.device_registry_cache.get(key).await {
                return record.devices.iter().any(|d| d.device_id() == device_id);
            }
        }

        let keys: Vec<_> = lookup.all_keys().collect();
        match self
            .read_device_registry_rows(
                &keys,
                RegistryReadKind::Single {
                    include_empty: true,
                    checked: false,
                },
                None,
            )
            .await
        {
            Ok(records) => records.first().is_some_and(|record| {
                record
                    .devices
                    .iter()
                    .any(|device| device.device_id() == device_id)
            }),
            Err(error) => {
                warn!("Failed to check device registry: {error}");
                false
            }
        }
    }

    /// Update the device list for a user.
    /// Stores under LID when mapping is known, otherwise under PN.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.update_device_list",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub(crate) async fn update_device_list(
        &self,
        record: wacore::store::traits::DeviceListRecord,
    ) -> Result<(), wacore::store::error::StoreError> {
        let guard = self.device_topology.lock_registry().await;
        self.update_device_list_guarded(record, &guard).await
    }

    pub(crate) fn dispatch_device_registry_delta(
        &self,
        delta: wacore::store::traits::DeviceRegistryDelta,
    ) {
        use wacore::types::events::{DeviceRegistryChanged, Event};

        let changes = delta.into_changes();
        if !changes.is_empty() {
            self.core.event_bus.dispatch(Event::DeviceRegistryChanged(
                DeviceRegistryChanged::builder().changes(changes).build(),
            ));
        }
    }

    /// Evict every lookup alias of a row whose cache write failed.
    /// `skip_original` is set when the canonical flip cleanup already
    /// evicted the original key physically, so it is not deleted twice.
    /// Returns whether every eviction this call attempted was confirmed
    /// by the cache store.
    async fn evict_lookup_aliases(
        &self,
        lookup: &UserLookupKeys,
        original_user: &Arc<str>,
        skip_original: bool,
    ) -> bool {
        let mut confirmed = true;
        for key in lookup.all_keys() {
            if skip_original && key == original_user.as_ref() {
                continue;
            }
            if self.device_registry_cache.try_evict(key).await.is_err() {
                confirmed = false;
            }
        }
        confirmed
    }

    pub(crate) async fn update_device_list_guarded(
        &self,
        record: wacore::store::traits::DeviceListRecord,
        guard: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<(), wacore::store::error::StoreError> {
        self.update_device_list_guarded_with_account_type(
            record,
            wacore::store::traits::DeviceAccountTypeUpdate::Preserve,
            guard,
        )
        .await
    }

    /// Typed variant of [`Self::update_device_list_guarded`]. Cache
    /// publication keeps the existing cache-first order, including
    /// after a failed durable write. Callers that read stored types
    /// for decisions re-read the backend row under the registry guard
    /// and use it when it differs, so a published-but-uncommitted row
    /// never supplies a type from another epoch. On a canonical flip with Preserve on a
    /// supporting backend, an existing source row carries its stored
    /// type to the canonical row, or clears it when that row carried
    /// none. With no source row, Preserve keeps the canonical type.
    pub(crate) async fn update_device_list_guarded_with_account_type(
        &self,
        record: wacore::store::traits::DeviceListRecord,
        update: wacore::store::traits::DeviceAccountTypeUpdate,
        guard: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<(), wacore::store::error::StoreError> {
        self.update_device_list_guarded_inner(record, update, guard, false)
            .await
    }

    /// Checked variant for notification writes: a failed flip
    /// deletion surfaces as an error so callers withhold their
    /// acknowledgement and a replay can finish the deletion.
    #[cfg(test)]
    pub(crate) async fn update_device_list_guarded_with_account_type_checked(
        &self,
        record: wacore::store::traits::DeviceListRecord,
        update: wacore::store::traits::DeviceAccountTypeUpdate,
        guard: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<(), wacore::store::error::StoreError> {
        self.update_device_list_guarded_inner(record, update, guard, true)
            .await
    }

    async fn update_device_list_guarded_inner(
        &self,
        record: wacore::store::traits::DeviceListRecord,
        update: wacore::store::traits::DeviceAccountTypeUpdate,
        guard: &DeviceRegistryMutationGuard<'_>,
        checked_flip_delete: bool,
    ) -> Result<(), wacore::store::error::StoreError> {
        self.update_device_list_guarded_inner_with_lookup(
            record,
            update,
            guard,
            checked_flip_delete,
            None,
            GuardedWriteBasis::Unobserved,
        )
        .await
    }

    async fn update_device_list_guarded_inner_with_lookup(
        &self,
        mut record: wacore::store::traits::DeviceListRecord,
        update: wacore::store::traits::DeviceAccountTypeUpdate,
        guard: &DeviceRegistryMutationGuard<'_>,
        checked_flip_delete: bool,
        given_lookup: Option<&UserLookupKeys>,
        basis: GuardedWriteBasis<'_, '_>,
    ) -> Result<(), wacore::store::error::StoreError> {
        let resolved = self
            .resolve_guarded_write_with_lookup(&mut record, update, given_lookup)
            .await?;
        // Preserve cache-first publication while surfacing a failed cache
        // write for durable reconciliation.
        let paired_basis = if !self.device_registry_cache.is_custom()
            && self.registry_lookup_is_paired(&resolved.lookup)
        {
            let keys: Vec<_> = resolved.lookup.all_keys().collect();
            match self
                .persistence_manager
                .backend_ref()
                .get_devices_batch(&keys)
                .await
            {
                Ok(rows) => {
                    if let GuardedWriteBasis::Selected { prior, .. } = &basis
                        && !same_optional_device_record(
                            prior.as_ref(),
                            self.select_registry_row(&resolved.lookup, &rows),
                        )
                    {
                        return Err(wacore::store::error::StoreError::Validation(
                            "paired roster publication base changed".into(),
                        ));
                    }
                    Some(rows.into_boxed_slice())
                }
                Err(error) if matches!(basis, GuardedWriteBasis::Selected { .. }) => {
                    return Err(error);
                }
                Err(_) => None,
            }
        } else {
            None
        };
        if let GuardedWriteBasis::Selected {
            retirement: Some(retirement),
            ..
        } = basis
        {
            self.retire_notification_companion(retirement).await?;
        }
        let cached = Arc::new(record.clone());
        let paired_write = paired_basis.as_ref().map(|_| Arc::downgrade(&cached));
        let cache_result = self
            .device_registry_cache
            .try_insert(
                guard,
                Arc::clone(&resolved.canonical_key),
                cached,
                resolved
                    .lookup
                    .all_keys()
                    .chain(std::iter::once(&*resolved.original_user)),
            )
            .await;
        if cache_result.is_ok()
            && let Some((roster, basis)) = paired_write.as_ref().zip(paired_basis)
        {
            self.device_topology
                .mark_paired_roster_write(guard, roster.clone(), basis);
        }
        let write_result = self
            .persist_guarded_write_backend(
                record,
                &resolved,
                guard,
                checked_flip_delete,
                cache_result.is_ok(),
            )
            .await;
        if cache_result.is_ok()
            && write_result.is_ok()
            && let Some(roster) = &paired_write
        {
            self.device_topology
                .confirm_paired_roster_write(guard, roster);
        }
        if let Err(cache_error) = cache_result {
            let evicted = self
                .evict_lookup_aliases(&resolved.lookup, &resolved.original_user, false)
                .await;
            if resolved.canonical_key == resolved.original_user || write_result.is_err() {
                self.device_topology.record_registry(
                    guard,
                    resolved
                        .lookup
                        .all_keys()
                        .chain(std::iter::once(&*resolved.original_user)),
                );
            }
            write_result?;
            if !evicted {
                return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                    cache_error,
                )));
            }
            return Ok(());
        }
        write_result
    }

    /// Resolve the exact alias pair and account-type carry for one
    /// guarded write, under the caller's mapping and registry guards
    /// so the chosen canonical key cannot shift mid-write.
    /// `given_lookup` carries keys resolved before the mapping guard
    /// was taken: resolving here would await a custom mapping cache
    /// (host code) under Mapping and Registry, where a callback
    /// reentering a mapping learn stalls on those same guards.
    async fn resolve_guarded_write_with_lookup(
        &self,
        record: &mut wacore::store::traits::DeviceListRecord,
        update: wacore::store::traits::DeviceAccountTypeUpdate,
        given_lookup: Option<&UserLookupKeys>,
    ) -> Result<GuardedWriteResolution, wacore::store::error::StoreError> {
        use wacore::store::traits::DeviceAccountTypeUpdate;

        let original_user = Arc::clone(&record.user);
        let lookup = match given_lookup {
            Some(lookup) => lookup.clone(),
            None => self.resolve_lookup_keys(&original_user).await,
        };
        // One allocation for the canonical name: the record carries it and
        // the cache is keyed by it, and both hold the same `Arc`.
        let canonical_key: Arc<str> = Arc::from(lookup.canonical_key());
        record.user = Arc::clone(&canonical_key);

        let backend = self.persistence_manager.backend();
        let update = if *canonical_key != *original_user
            && update == DeviceAccountTypeUpdate::Preserve
            && backend.supports_device_account_types()
        {
            match backend.get_devices(&original_user).await? {
                Some(_) => match backend.get_device_account_type(&original_user).await? {
                    Some(value) => DeviceAccountTypeUpdate::Store(value),
                    None => DeviceAccountTypeUpdate::Clear,
                },
                None => DeviceAccountTypeUpdate::Preserve,
            }
        } else {
            update
        };
        Ok(GuardedWriteResolution {
            canonical_key,
            original_user,
            lookup,
            update,
        })
    }

    /// Durable half of a guarded write: the backend record write and,
    /// on a canonical flip, the stale alias deletion. With
    /// `cache_published`, the caller already published the cache row
    /// and the alias invalidations run around the delete here. Without
    /// it, only the backend delete runs, under the registry guard,
    /// and the caller invalidates the alias cache outside the guards
    /// afterwards.
    async fn persist_guarded_write_backend(
        &self,
        record: wacore::store::traits::DeviceListRecord,
        resolved: &GuardedWriteResolution,
        guard: &DeviceRegistryMutationGuard<'_>,
        checked_flip_delete: bool,
        cache_published: bool,
    ) -> Result<(), wacore::store::error::StoreError> {
        use wacore::store::traits::DeviceAccountTypeUpdate;

        let backend = self.persistence_manager.backend();
        let canonical_key = &resolved.canonical_key;
        let original_user = &resolved.original_user;
        let write_result = match resolved.update {
            DeviceAccountTypeUpdate::Preserve => backend.update_device_list(record).await,
            other => {
                backend
                    .update_device_list_with_account_type(record, other)
                    .await
            }
        };
        self.dispatch_device_registry_delta(write_result?);

        if *canonical_key != *original_user {
            if cache_published {
                // Invalidate before + after delete so a concurrent reader that
                // resurrects the cache from the about-to-be-deleted DB row still
                // gets cleared. Run the second invalidate unconditionally: even
                // if delete fails, the cache may have been repopulated with data
                // that no longer reflects our intent.
                self.device_registry_cache
                    .invalidate(guard, original_user)
                    .await;
            }
            let delete_result = backend
                .delete_devices(original_user)
                .await
                .map(|delta| self.dispatch_device_registry_delta(delta));
            if cache_published {
                self.device_registry_cache
                    .invalidate(guard, original_user)
                    .await;
            } else {
                self.device_topology.record_registry(
                    guard,
                    resolved
                        .lookup
                        .all_keys()
                        .chain(std::iter::once(original_user.as_ref())),
                );
            }
            if let Err(e) = delete_result {
                if checked_flip_delete {
                    return Err(e);
                }
                warn!(
                    "Failed to delete stale device row under {} after canonical flip: {e}",
                    wacore_binary::jid::ObservedJid::from(original_user)
                );
            }
            debug!(
                "Device registry: stored under LID {} (resolved from {})",
                wacore_binary::jid::ObservedJid::from(canonical_key),
                wacore_binary::jid::ObservedJid::from(original_user)
            );
        }

        Ok(())
    }

    /// Batched variant of [`update_device_list`]. Cache is populated
    /// synchronously per record (cheap in-process inserts); the backend write
    /// collapses into a single transaction. Used by usync after fetching
    /// device lists for many users at once, where the per-row commit
    /// dominated wall-clock time on large groups.
    #[cfg(test)]
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.update_device_lists", level = "debug", skip_all, fields(count = records.len()), err(Debug)))]
    pub(crate) async fn update_device_lists(
        &self,
        records: Vec<wacore::store::traits::DeviceListRecord>,
    ) -> Result<(), wacore::store::error::StoreError> {
        let guard = self.device_topology.lock_registry().await;
        self.update_device_lists_guarded(records, &guard).await
    }

    /// Publish an accepted batch under one Registry guard and retain ordering through the storage ACK.
    #[cfg(any(test, feature = "bench-harness"))]
    pub(crate) async fn update_device_lists_guarded(
        &self,
        records: Vec<wacore::store::traits::DeviceListRecord>,
        guard: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<(), wacore::store::error::StoreError> {
        match self
            .update_device_lists_guarded_scoped(records, &[], None, guard, None)
            .await?
        {
            super::device_topology::DeviceListBatchPublishOutcome::Published => Ok(()),
            super::device_topology::DeviceListBatchPublishOutcome::CacheFailedAfterDurable(
                error,
                _,
            ) => Err(error),
        }
    }

    #[cfg(test)]
    pub(crate) async fn update_device_lists_guarded_with_account_types(
        &self,
        records: Vec<wacore::store::traits::DeviceListRecord>,
        updates: Vec<wacore::store::traits::DeviceAccountTypeUpdate>,
        guard: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<(), wacore::store::error::StoreError> {
        match self
            .update_device_lists_guarded_scoped(records, &[], Some(updates), guard, None)
            .await?
        {
            super::device_topology::DeviceListBatchPublishOutcome::Published => Ok(()),
            super::device_topology::DeviceListBatchPublishOutcome::CacheFailedAfterDurable(
                error,
                _,
            ) => Err(error),
        }
    }

    /// Evict every alias of each failed cache row and record those
    /// aliases in topology once. The original key is retried here
    /// even on the durable-success path, where canonical-flip cleanup
    /// already invalidated it: that cleanup discards cache-store
    /// errors, so only this tracked eviction can confirm no alias
    /// still shadows the durable row. Returns whether every eviction
    /// was confirmed, so the durable-success caller can tell a caller
    /// that may trust the durable row on later reads from one that
    /// must still fail.
    async fn reconcile_failed_cache_positions(
        &self,
        lookups: &[(UserLookupKeys, Arc<str>)],
        failed_positions: &[usize],
        guard: &DeviceRegistryMutationGuard<'_>,
    ) -> bool {
        if failed_positions.is_empty() {
            return true;
        }
        let mut all_evicted = true;
        for position in failed_positions {
            let (lookup, original_user) = &lookups[*position];
            if !self
                .evict_lookup_aliases(lookup, original_user, false)
                .await
            {
                all_evicted = false;
            }
        }
        self.device_topology.record_registry(
            guard,
            failed_positions
                .iter()
                .flat_map(|position| lookups[*position].0.all_keys()),
        );
        all_evicted
    }

    /// A scoped refresh can retire while a host cache insert is pending.
    /// Reconcile the optimistic cache before returning when retirement
    /// comes before the durable dispatch. Once dispatched, the write
    /// runs to its acknowledgement so committed rows can finish cleanup.
    pub(crate) async fn update_device_lists_guarded_scoped(
        &self,
        records: Vec<wacore::store::traits::DeviceListRecord>,
        subjects: &[Option<&Jid>],
        mut updates: Option<Vec<wacore::store::traits::DeviceAccountTypeUpdate>>,
        guard: &DeviceRegistryMutationGuard<'_>,
        scope: Option<&crate::usync::DeviceRefreshScope>,
    ) -> Result<
        super::device_topology::DeviceListBatchPublishOutcome,
        wacore::store::error::StoreError,
    > {
        use wacore::store::traits::DeviceAccountTypeUpdate;
        if let Some(updates) = &updates
            && updates.len() != records.len()
        {
            return Err(wacore::store::error::StoreError::Validation(format!(
                "device list and account type counts differ (records: {}, updates: {})",
                records.len(),
                updates.len()
            )));
        }
        // Test-only fault hook (see `Client::fail_next_device_list_write`):
        // fail before touching cache or backend so the caller observes a
        // write that never happened.
        #[cfg(test)]
        if self
            .fail_next_device_list_write
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(wacore::store::error::StoreError::Validation(
                "injected device-list write failure".into(),
            ));
        }

        if records.is_empty() {
            return Ok(super::device_topology::DeviceListBatchPublishOutcome::Published);
        }

        let mut prepared = Vec::with_capacity(records.len());
        let mut cache_rows = Vec::with_capacity(records.len());
        let mut lookups = Vec::with_capacity(records.len());
        let mut flipped_preserve = Vec::new();

        let mut subjects = subjects.iter().flatten();
        debug_assert!(
            subjects.clone().count() == records.len() || subjects.clone().next().is_none()
        );
        for (position, mut record) in records.into_iter().enumerate() {
            let original_user = Arc::clone(&record.user);
            let subject = subjects.next().copied();
            let sender_pair = scope
                .zip(subject)
                .and_then(|(scope, subject)| scope.sender_registry_pair(subject));
            let lookup = match sender_pair {
                Some((lid, pn)) => UserLookupKeys::PnWithLid {
                    lid: lid.into(),
                    pn: pn.into(),
                },
                None => match subject
                    .filter(|subject| subject.user.as_str() == original_user.as_ref())
                {
                    Some(subject) => self.resolve_lookup_keys_for_jid(subject).await,
                    None => self.resolve_lookup_keys(&original_user).await,
                },
            };
            if sender_pair.is_none()
                && let Some(scope) = scope
                && lookup
                    .all_keys()
                    .any(|key| scope.reserves_sender_registry_key(key))
            {
                return Err(wacore::store::error::StoreError::Validation(
                    "device roster overlaps the captured sender's registry keys".into(),
                ));
            }
            let canonical_key: Arc<str> = Arc::from(lookup.canonical_key());
            record.user = Arc::clone(&canonical_key);
            if canonical_key != original_user
                && updates
                    .as_ref()
                    .is_none_or(|list| list[position] == DeviceAccountTypeUpdate::Preserve)
            {
                flipped_preserve.push((position, Arc::clone(&original_user)));
            }

            cache_rows.push((Arc::clone(&canonical_key), Arc::new(record.clone())));
            lookups.push((lookup, original_user));
            prepared.push(record);
        }

        let backend = self.persistence_manager.backend();
        if backend.supports_device_account_types() && !flipped_preserve.is_empty() {
            let originals: Vec<&str> = flipped_preserve
                .iter()
                .map(|(_, user)| user.as_ref())
                .collect();
            let carried = backend.get_device_account_types(&originals).await?;
            if carried.len() != flipped_preserve.len() {
                return Err(wacore::store::error::StoreError::Validation(
                    "device account type read returned the wrong count".into(),
                ));
            }
            let existing = backend.get_devices_batch(&originals).await?;
            let existing_users: HashSet<&str> =
                existing.iter().map(|record| record.user.as_ref()).collect();
            for ((position, original), carried_type) in flipped_preserve.iter().zip(carried) {
                if existing_users.contains(original.as_ref()) {
                    let list = updates.get_or_insert_with(|| {
                        vec![DeviceAccountTypeUpdate::Preserve; prepared.len()]
                    });
                    list[*position] = match carried_type {
                        Some(value) => DeviceAccountTypeUpdate::Store(value),
                        None => DeviceAccountTypeUpdate::Clear,
                    };
                }
            }
        }

        // The lookups above awaited mapping reads. A scoped refresh
        // that retired during them must not publish anything.
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return Err(wacore::store::error::StoreError::Validation(
                "device refresh scope retired before publish".into(),
            ));
        }

        let (failed_positions, cache_error) = self
            .device_registry_cache
            .try_insert_batch(cache_rows)
            .await;
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            let all_positions: Vec<_> = (0..lookups.len()).collect();
            self.reconcile_failed_cache_positions(&lookups, &all_positions, guard)
                .await;
            return Err(wacore::store::error::StoreError::Validation(
                "device refresh scope retired before durable write".into(),
            ));
        }
        // Record successful rows before the durable write, as before.
        // Failed rows record later, after their eviction below, so a
        // memo stamped at the early bump cannot restamp a stale failed
        // entry afterwards. All-failed batches defer the bump entirely.
        if failed_positions.len() < lookups.len() {
            self.device_topology.record_registry(
                guard,
                Self::successful_positions(lookups.len(), &failed_positions)
                    .flat_map(|index| lookups[index].0.all_keys()),
            );
        }

        // The backend may have committed a prefix before failing, and
        // this layer cannot tell which prefix landed, so canonical-flip
        // durable deletions must not run. Reconcile every batch
        // position, not only the cache-failed rows: an uncommitted
        // row's optimistic cache publish would otherwise shadow the
        // old durable roster and a retry could no longer derive its
        // removal plan from the previous record. Evicting a committed
        // row is safe because the next read repopulates it from the
        // durable roster. Return the original error.
        let write_result = match updates {
            Some(updates)
                if updates
                    .iter()
                    .any(|update| *update != DeviceAccountTypeUpdate::Preserve) =>
            {
                backend
                    .update_device_lists_with_account_types(prepared, updates)
                    .await
            }
            _ => backend.update_device_lists(prepared).await,
        };
        match write_result {
            Ok(delta) => self.dispatch_device_registry_delta(delta),
            Err(error) => {
                let error = match error {
                    wacore::store::error::StoreError::PartialDeviceRegistryWrite {
                        committed,
                        source,
                    } => {
                        self.dispatch_device_registry_delta(committed);
                        *source
                    }
                    error => error,
                };
                let all_positions: Vec<usize> = (0..lookups.len()).collect();
                self.reconcile_failed_cache_positions(&lookups, &all_positions, guard)
                    .await;
                return Err(error);
            }
        }

        // Canonical-flip cleanup is rare and per-row; keep the original
        // pattern (invalidate cache + best-effort delete + re-invalidate)
        // rather than batching deletes. On error we log and continue so a
        // single bad row doesn't drop the rest of the batch. It runs on
        // every durable success, including when another row's cache
        // write failed, so a successful flip is never skipped.
        for (lookup, original_user) in &lookups {
            if lookup.canonical_key() == original_user.as_ref() {
                continue;
            }
            self.device_registry_cache
                .invalidate(guard, original_user)
                .await;
            if scope.is_some_and(|scope| {
                scope.reserves_sender_registry_key(original_user) && !scope.is_live(self)
            }) {
                continue;
            }
            if let Err(e) = backend
                .delete_devices(original_user)
                .await
                .map(|delta| self.dispatch_device_registry_delta(delta))
            {
                warn!(
                    "Failed to delete stale device row under {} after canonical flip: {e}",
                    wacore_binary::jid::ObservedJid::from(&original_user)
                );
            }
            self.device_registry_cache
                .invalidate(guard, original_user)
                .await;
        }

        if let Some(error) = cache_error {
            // Durable rows landed but some cache writes did not. Evict
            // every alias of each failed row (a duplicate whose later
            // write succeeded is ambiguous) so no stale alias entry
            // shadows the durable row, record the failed aliases once,
            // then report the failure together with whether every
            // eviction was confirmed.
            let aliases_evicted = self
                .reconcile_failed_cache_positions(&lookups, &failed_positions, guard)
                .await;
            return Ok(
                super::device_topology::DeviceListBatchPublishOutcome::CacheFailedAfterDurable(
                    wacore::store::error::StoreError::Io(std::io::Error::other(error)),
                    aliases_evicted,
                ),
            );
        }

        Ok(super::device_topology::DeviceListBatchPublishOutcome::Published)
    }

    /// Spawn the local identity-change reaction off the current path so it runs
    /// after any held session lock is released (the reaction acquires its own
    /// locks and must not deadlock against an in-flight decrypt/encrypt batch).
    ///
    /// Triggered from both the inbound decrypt path and the outbound
    /// session-establishment paths when `save_identity` reports
    /// [`IdentityChange::ReplacedExisting`](wacore::libsignal::protocol::IdentityChange),
    /// mirroring WA Web `saveIdentity` -> `handleNewIdentity`. Gating
    /// (primary-device, skip-self) lives in [`handle_local_identity_change`].
    ///
    /// [`handle_local_identity_change`]: crate::handlers::notification::handle_local_identity_change
    pub(crate) fn react_to_local_identity_change(
        &self,
        sender: &Jid,
        change: wacore::libsignal::protocol::IdentityChange,
    ) {
        let Some(client) = self.self_weak.get().and_then(|w| w.upgrade()) else {
            return;
        };
        let sender = sender.clone();
        self.runtime
            .spawn(Box::pin(async move {
                crate::handlers::notification::handle_local_identity_change(
                    &client,
                    sender,
                    change.keys(),
                )
                .await;
            }))
            .detach();
    }

    /// Invalidate cached device data for a specific user.
    ///
    /// Removes all device registry cache entries (all LID/PN aliases) so the
    /// next lookup falls through to the database or network.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.invalidate_device_cache",
            level = "debug",
            skip_all
        )
    )]
    pub(crate) async fn invalidate_device_cache(&self, user: &str) {
        let guard = self.device_topology.lock_registry().await;
        self.invalidate_device_cache_guarded(user, &guard).await;
    }

    /// Preserve best-effort invalidation for callers that cannot return storage errors.
    pub(crate) async fn invalidate_device_cache_guarded(
        &self,
        user: &str,
        guard: &DeviceRegistryMutationGuard<'_>,
    ) {
        let _ = self.try_invalidate_device_cache_guarded(user, guard).await;
    }

    fn note_cache_invalidation_error(
        failure: &mut Option<wacore::store::error::StoreError>,
        observed: wacore_binary::jid::ObservedJid<'_>,
        attempt: &'static str,
        error: crate::cache_store::CacheError,
    ) {
        // The backend error stays out of the log. Host cache
        // implementations can echo the key they failed on, and that
        // key carries a phone number or LID. The attempt label is
        // the safe diagnostic, and the error still propagates to the
        // caller through `failure` below.
        warn!("Failed to invalidate device registry cache for {observed} on the {attempt} attempt");
        failure.get_or_insert_with(|| {
            wacore::store::error::StoreError::Io(std::io::Error::other(error))
        });
    }

    /// Identity replacement must abort if any stale persistent alias survives.
    pub(crate) async fn try_invalidate_device_cache_guarded(
        &self,
        user: &str,
        guard: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<(), wacore::store::error::StoreError> {
        let lookup = self.resolve_lookup_keys(user).await;
        self.try_invalidate_device_cache_for_lookup_guarded(user, &lookup, guard)
            .await
    }

    pub(crate) async fn try_invalidate_device_cache_for_lookup_guarded(
        &self,
        user: &str,
        lookup: &UserLookupKeys,
        guard: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<(), wacore::store::error::StoreError> {
        let mut failure = None;

        // Writers invalidate before refetching, so no remembered verdict
        // for this account may survive into that refetch. Cache-only
        // removal here: this path already holds the registry guard, and
        // the cache invalidations below record the topology touch.
        for key in lookup.all_keys() {
            self.forget_group_identity_miss(&Jid::pn(key));
            self.forget_group_identity_miss(&Jid::lid(key));
        }

        for key in lookup.all_keys() {
            let mut recorded = false;
            if let Err(e) = self.device_registry_cache.try_invalidate(guard, key).await {
                Self::note_cache_invalidation_error(
                    &mut failure,
                    wacore_binary::jid::ObservedJid::from(key),
                    "first",
                    e,
                );
            } else {
                recorded = true;
            }
            // Also delete from DB so get_devices_from_registry doesn't
            // fall back to stale persisted data — forces a network re-fetch
            let deleted = match self.persistence_manager.backend().delete_devices(key).await {
                Ok(delta) => {
                    self.dispatch_device_registry_delta(delta);
                    true
                }
                Err(e) => {
                    warn!(
                        "Failed to delete device registry from DB for {}",
                        wacore_binary::jid::ObservedJid::from(key)
                    );
                    failure.get_or_insert(e);
                    false
                }
            };
            // Invalidate again after the delete: a concurrent reader that read
            // the doomed DB row can promote() it back between the first
            // invalidate and the delete commit (same guard as the canonical
            // flip path in update_device_list).
            if let Err(e) = self.device_registry_cache.try_invalidate(guard, key).await {
                Self::note_cache_invalidation_error(
                    &mut failure,
                    wacore_binary::jid::ObservedJid::from(key),
                    "second",
                    e,
                );
            } else {
                recorded = true;
            }
            // The durable row is gone but neither cache attempt
            // confirmed: advance topology once, here, so memos cannot
            // ride the retained stale entry past a real mutation.
            if deleted && !recorded {
                self.device_registry_cache.record_invalidation(guard, key);
            }
        }

        debug!(
            "Invalidated device cache for user: {}",
            wacore_binary::jid::ObservedJid::from(user)
        );
        failure.map_or(Ok(()), Err)
    }

    /// One batched durable-row selection shared by final planning
    /// and projected passes. Rows are fetched in at most two batch
    /// reads: positions whose own key has no durable row resolve
    /// their aliases once and join a second batch. Selection picks
    /// the loaded row's key first, then alias preference order, or
    /// the canonical key first when `prefer_canonical` is set.
    pub(crate) async fn select_durable_rows(
        &self,
        records: &[Option<&wacore::store::traits::DeviceListRecord>],
        prefer_canonical: bool,
    ) -> Result<DurableRowSelection, wacore::store::error::StoreError> {
        self.select_durable_rows_inner(records, prefer_canonical, None)
            .await
    }

    /// `first_lookup` carries the caller's already-resolved keys for
    /// position zero. A notification resolved only its forward
    /// direction, so re-resolving from the loaded projection can miss
    /// the reverse key and lose the durable source row.
    async fn select_durable_rows_inner(
        &self,
        records: &[Option<&wacore::store::traits::DeviceListRecord>],
        prefer_canonical: bool,
        first_lookup: Option<&UserLookupKeys>,
    ) -> Result<DurableRowSelection, wacore::store::error::StoreError> {
        let backend = self.persistence_manager.backend();
        let mut selection = DurableRowSelection {
            rows: Vec::new(),
            selected: vec![None; records.len()],
        };
        let supports_account_types = backend.supports_device_account_types();
        let paired: Vec<_> = records
            .iter()
            .enumerate()
            .filter_map(|(position, record)| {
                let record = record.as_ref()?;
                self.paired_device_registry_keys(&record.user, None)
                    .map(|keys| (position, keys))
            })
            .collect();
        if !supports_account_types && paired.is_empty() {
            return Ok(selection);
        }
        // Resolved keys by record position: dense indices, so slots
        // replace a position-keyed hash map. Sized lazily on first
        // insert so a batch with nothing to resolve allocates none.
        let mut lookups: Vec<Option<UserLookupKeys>> = Vec::new();
        if prefer_canonical && supports_account_types {
            for (position, slot) in records.iter().enumerate() {
                if let Some(existing) = slot {
                    let lookup = match (position, first_lookup) {
                        (0, Some(given)) => given.clone(),
                        _ => self.resolve_lookup_keys(&existing.user).await,
                    };
                    if lookups.is_empty() {
                        lookups.resize_with(records.len(), || None);
                    }
                    lookups[position] = Some(lookup);
                }
            }
        }
        let keys: Vec<&str> = if !supports_account_types {
            paired
                .iter()
                .flat_map(|(_, keys)| keys.all_keys())
                .collect()
        } else if prefer_canonical {
            // Union the resolved keys with each loaded record's own
            // key, so a one-direction lookup still fetches both rows.
            let mut keys: Vec<&str> = Vec::new();
            for key in lookups
                .iter()
                .flatten()
                .flat_map(|lookup| lookup.all_keys())
                .chain(records.iter().flatten().map(|record| record.user.as_ref()))
            {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            keys
        } else {
            records
                .iter()
                .flatten()
                .map(|record| record.user.as_ref())
                .chain(paired.iter().flat_map(|(_, keys)| keys.all_keys()))
                .collect()
        };
        if keys.is_empty() {
            return Ok(selection);
        }
        selection.rows = backend.get_devices_batch(&keys).await?;
        if !prefer_canonical && supports_account_types {
            let missing: Vec<usize> = {
                let present: HashSet<&str> =
                    selection.rows.iter().map(|row| row.user.as_ref()).collect();
                records
                    .iter()
                    .enumerate()
                    .filter_map(|(position, slot)| {
                        slot.as_ref()
                            .filter(|existing| !present.contains(existing.user.as_ref()))
                            .map(|_| position)
                    })
                    .collect()
            };
            if !missing.is_empty() {
                let mut missing_lookups: Vec<(usize, UserLookupKeys)> = Vec::new();
                for position in missing {
                    let existing = records[position].expect("missing slot");
                    let lookup = self.resolve_lookup_keys(&existing.user).await;
                    missing_lookups.push((position, lookup));
                }
                let alias_keys: Vec<&str> = missing_lookups
                    .iter()
                    .flat_map(|(_, lookup)| lookup.all_keys())
                    .collect();
                let alias_rows = backend.get_devices_batch(&alias_keys).await?;
                selection.rows.extend(alias_rows);
                if lookups.is_empty() {
                    lookups.resize_with(records.len(), || None);
                }
                for (position, lookup) in missing_lookups {
                    lookups[position] = Some(lookup);
                }
            }
        }
        let by_user: HashMap<&str, usize> = selection
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| (row.user.as_ref(), index))
            .collect();
        let mut paired_positions = paired.into_iter().peekable();
        for (position, slot) in records.iter().enumerate() {
            if let Some((_, keys)) = paired_positions.next_if(|(index, _)| *index == position) {
                let rows = keys
                    .all_keys()
                    .filter_map(|key| by_user.get(key).map(|index| &selection.rows[*index]));
                selection.selected[position] = newest_paired_roster(rows)
                    .and_then(|record| by_user.get(record.user.as_ref()).copied());
                continue;
            }
            if !supports_account_types {
                continue;
            }
            let Some(existing) = slot else {
                continue;
            };
            let own = by_user.get(existing.user.as_ref()).copied();
            selection.selected[position] = if prefer_canonical {
                lookups
                    .get(position)
                    .and_then(Option::as_ref)
                    .and_then(|lookup| by_user.get(lookup.canonical_key()).copied())
                    .or(own)
                    .or_else(|| {
                        lookups
                            .get(position)
                            .and_then(Option::as_ref)
                            .and_then(|lookup| {
                                lookup.all_keys().find_map(|key| by_user.get(key).copied())
                            })
                    })
            } else {
                own.or_else(|| {
                    lookups
                        .get(position)
                        .and_then(Option::as_ref)
                        .and_then(|lookup| {
                            lookup.all_keys().find_map(|key| by_user.get(key).copied())
                        })
                })
            };
        }
        Ok(selection)
    }

    /// Resolve the durable source row for one loaded record.
    /// Canonical preference lets a completed flip win over a stale
    /// warm projection. The owed stale deletion is derived from the
    /// canonical destination, never the destination itself.
    async fn select_durable_source_with_lookup(
        &self,
        record: &mut wacore::store::traits::DeviceListRecord,
        lookup: &UserLookupKeys,
        want_cleanup: bool,
    ) -> Result<DurableSourceSelection, wacore::store::error::StoreError> {
        let lookup = lookup.clone();
        let canonical: Arc<str> = Arc::from(lookup.canonical_key());
        let records: [Option<&wacore::store::traits::DeviceListRecord>; 1] = [Some(record)];
        let core = self
            .select_durable_rows_inner(&records, true, Some(&lookup))
            .await?;
        let mut selection = DurableSourceSelection {
            cleanup_record: None,
            cached_devices: None,
            stale_alias_key: None,
            selected: false,
        };
        if let Some(backend_record) = core.get(0) {
            selection.selected = true;
            if want_cleanup
                && (!same_device_record(record, backend_record) || core.rows().len() > 1)
            {
                selection.cached_devices = Some(record.devices.to_vec());
                let mut cleanup = union_cleanup_record(backend_record, record);
                if core.rows().len() > 1 {
                    let mut devices = std::mem::take(&mut cleanup.devices).into_vec();
                    for alias in core.rows() {
                        if alias.user != backend_record.user {
                            merge_cleanup_devices(&mut devices, &alias.devices);
                        }
                    }
                    cleanup.devices = devices.into_boxed_slice();
                }
                selection.cleanup_record = Some(cleanup);
            }
            selection.stale_alias_key = core
                .rows()
                .iter()
                .find(|row| row.user != backend_record.user && row.user != canonical)
                .map(|row| row.user.clone());
            if !same_device_record(record, backend_record) {
                *record = backend_record.clone();
            }
        }
        Ok(selection)
    }

    /// The exact alias row a completed canonical flip still owes
    /// deletion for, independent of account-type support. Only the
    /// non-canonical key from the caller's lookup qualifies, and
    /// only while a durable row still exists under it, so a replay
    /// after a failed flip delete converges without touching the
    /// canonical row.
    async fn outstanding_alias_key(
        &self,
        lookup: &UserLookupKeys,
    ) -> Result<Option<Arc<str>>, wacore::store::error::StoreError> {
        let backend = self.persistence_manager.backend();
        let canonical = lookup.canonical_key();
        for key in lookup.all_keys() {
            if key != canonical && backend.get_devices(key).await?.is_some() {
                return Ok(Some(Arc::from(key)));
            }
        }
        Ok(None)
    }

    /// Whether two alias resolutions name the same canonical key
    /// and the same lookup key set, in order.
    /// Replace loaded records with their durable counterparts where
    /// one exists, using the same batched alias selection as final
    /// planning. Projected passes (staging and replan) share this so
    /// they never project against cache-only metadata. Records with
    /// no durable row anywhere keep their loaded value.
    pub(crate) async fn select_durable_records(
        &self,
        records: &mut [Option<wacore::store::traits::DeviceListRecord>],
    ) -> Result<(), crate::usync::DeviceSyncError> {
        let refs: Vec<Option<&wacore::store::traits::DeviceListRecord>> =
            records.iter().map(Option::as_ref).collect();
        let selection = self.select_durable_rows(&refs, false).await?;
        for (position, slot) in records.iter_mut().enumerate() {
            if let (Some(existing), Some(backend_record)) = (slot.as_ref(), selection.get(position))
                && self.prefer_durable_registry_record(existing, backend_record)
                && !same_device_record(existing, backend_record)
            {
                *slot = Some(backend_record.clone());
            }
        }
        Ok(())
    }

    /// Phased guarded publication shared by the Add, Remove and Update
    /// notification paths. Callers resolve the alias pair before
    /// taking maintenance or either guard and revalidate it against
    /// the topology after acquiring them, so it stays stable through
    /// cleanup without any host mapping lookup under the guards.
    /// Cache publication then runs with neither guard held,
    /// because a custom cache host callback may reenter mapping
    /// learns and registry migrations, which take Mapping then
    /// Registry. The caller's maintenance scope is released at the
    /// same point on the custom path, after the durable commit: a
    /// callback awaiting a mapping learn or a signal flush needs the
    /// permits maintenance holds during a drain. Reacquiring in that
    /// order and revalidating the alias snapshot plus the topology
    /// touch count proves no remap or competing writer landed
    /// during the unlocked window. On
    /// revalidation failure the cache is repaired from durable state
    /// outside the guards and the caller withholds acknowledgement
    /// so the replay converges. The durable write and stale alias
    /// deletion then run under reacquired guards with the exact
    /// resolved pair. Returns false on any failure.
    #[allow(clippy::too_many_arguments)]
    async fn publish_record_phased<'m>(
        &self,
        record: wacore::store::traits::DeviceListRecord,
        update: wacore::store::traits::DeviceAccountTypeUpdate,
        stale_alias_key: Option<Arc<str>>,
        user: &str,
        notification_lookup: &UserLookupKeys,
        base_snapshot: Option<wacore::store::traits::DeviceListRecord>,
        mapping_guard: crate::lid_pn_cache::LidPnMutationGuard<'_>,
        guard: DeviceRegistryMutationGuard<'_>,
        given_lookup: Option<&UserLookupKeys>,
        signal: NotificationSignal<'m>,
    ) -> bool {
        if !self.device_registry_cache.is_custom() {
            // Local fast path: in-process cache effects are
            // callback-free, so the whole publication stays
            // serialized under the caller's guards.
            let _mapping_hold = mapping_guard;
            let original_before = Arc::clone(&record.user);
            if let Err(error) = self
                .update_device_list_guarded_inner_with_lookup(
                    record,
                    update,
                    &guard,
                    true,
                    given_lookup,
                    GuardedWriteBasis::Selected {
                        prior: base_snapshot,
                        retirement: signal.retirement(notification_lookup),
                    },
                )
                .await
            {
                warn!(
                    "guarded device write failed for {}: {}",
                    wacore_binary::jid::ObservedJid::from(user),
                    store_error_classification(&error)
                );
                return false;
            }
            // The inner write touches only the selected row's own
            // resolution. With a forward-only PN->LID mapping, a PN
            // notification writing a LID-only row cannot see the PN
            // alias from the LID row, so carry the notification's
            // resolved keys into the touch set as the custom phased
            // path does; otherwise PN-addressed memos keep stale
            // fanout.
            self.device_topology
                .record_registry(&guard, notification_lookup.all_keys());
            if let Some(key) = &stale_alias_key
                && key.as_ref() != original_before.as_ref()
            {
                let backend = self.persistence_manager.backend();
                match backend.delete_devices(key).await {
                    Ok(delta) => {
                        self.dispatch_device_registry_delta(delta);
                        self.device_registry_cache.invalidate(&guard, key).await;
                        return true;
                    }
                    Err(error) => {
                        warn!(
                            "guarded device write stale alias deletion failed for {}: {}",
                            wacore_binary::jid::ObservedJid::from(user),
                            store_error_classification(&error)
                        );
                        return false;
                    }
                }
            }
            return true;
        }
        self.publish_record_custom_phased(
            record,
            update,
            stale_alias_key,
            user,
            notification_lookup,
            base_snapshot,
            mapping_guard,
            guard,
            given_lookup,
            signal,
        )
        .await
    }

    /// Custom-cache publication. The durable commit runs under
    /// reacquired Mapping then Registry with no cache effects, so
    /// host callbacks never run under either guard. Cache
    /// confirmation happens afterwards outside both guards and,
    /// when the caller passed its maintenance scope, after releasing
    /// it too. The release comes only after the durable commit, so
    /// retirement and publication keep their maintenance-before-
    /// Mapping-before-Registry ordering, and a connection or
    /// semaphore change during the callbacks still withholds the
    /// acknowledgement. Confirmation always writes the freshest
    /// durable row, invalidating instead of reinserting when a
    /// newer writer landed during the confirmation window.
    #[allow(clippy::too_many_arguments)]
    async fn publish_record_custom_phased<'m>(
        &self,
        mut record: wacore::store::traits::DeviceListRecord,
        update: wacore::store::traits::DeviceAccountTypeUpdate,
        stale_alias_key: Option<Arc<str>>,
        user: &str,
        notification_lookup: &UserLookupKeys,
        base_snapshot: Option<wacore::store::traits::DeviceListRecord>,
        mapping_guard: crate::lid_pn_cache::LidPnMutationGuard<'_>,
        guard: DeviceRegistryMutationGuard<'_>,
        given_lookup: Option<&UserLookupKeys>,
        signal: NotificationSignal<'m>,
    ) -> bool {
        let resolved = match self
            .resolve_guarded_write_with_lookup(&mut record, update, given_lookup)
            .await
        {
            Ok(resolved) => resolved,
            Err(error) => {
                warn!(
                    "guarded device write resolution failed for {}: {}",
                    wacore_binary::jid::ObservedJid::from(user),
                    store_error_classification(&error)
                );
                return false;
            }
        };
        // Touch and revalidation sets carry both the notification's
        // resolved aliases and the selected row's aliases, including
        // forward-only notifications whose PN alias the selected
        // LID row's own resolution cannot see.
        let mut alias_keys: Vec<String> = Vec::new();
        for key in resolved
            .lookup
            .all_keys()
            .chain(notification_lookup.all_keys())
        {
            if !alias_keys.iter().any(|seen| seen == key) {
                alias_keys.push(key.to_string());
            }
        }
        let members = MemberIndex::from_users(alias_keys.iter().map(String::as_str));
        let gen_snapshot = self.device_topology.current();
        drop(mapping_guard);
        drop(guard);

        let mapping_guard = self.lid_pn_cache.lock_mutation().await;
        let guard = self.device_topology.lock_registry().await;
        // With keys resolved before the guards, re-resolving here
        // would await host code under them; the topology touch
        // check below is what proves no remap landed meanwhile.
        let alias_after = match given_lookup {
            Some(lookup) => lookup.clone(),
            None => self.resolve_lookup_keys(user).await,
        };
        let alias_ok = alias_after.canonical_key() == resolved.canonical_key.as_ref()
            && alias_keys
                .iter()
                .all(|key| alias_after.all_keys().any(|after| after == key.as_str()));
        let backend = self.persistence_manager.backend();
        let durable_now = match backend
            .get_devices_batch(&alias_keys.iter().map(String::as_str).collect::<Vec<_>>())
            .await
        {
            Ok(rows) => self
                .select_registry_row(&alias_after, &rows)
                .or_else(|| rows.first())
                .cloned(),
            Err(error) => {
                warn!("guarded device write revalidation failed: {error}");
                return false;
            }
        };
        let base_intact = same_optional_device_record(base_snapshot.as_ref(), durable_now.as_ref());
        let untouched = self
            .device_topology
            .touch_count_since(gen_snapshot, &members)
            .is_some_and(|count| count == 0);
        if !alias_ok || !base_intact || !untouched {
            // Nothing has been published yet in durable-first order,
            // so aborting needs no cache repair.
            return false;
        }
        if let Some(retirement) = signal.retirement(notification_lookup)
            && let Err(error) = self.retire_notification_companion(retirement).await
        {
            warn!(
                "guarded device retirement failed for {}: {}",
                wacore_binary::jid::ObservedJid::from(user),
                store_error_classification(&error)
            );
            return false;
        }
        // Record the durable publication boundary before the backend
        // await, covering cancellation and post-commit errors
        // conservatively. A competing writer that snapshot after our
        // cache touch must see this bump on revalidation, even when
        // the canonical key did not change.
        self.device_topology
            .record_registry(&guard, alias_keys.iter().map(String::as_str));
        if let Err(error) = self
            .persist_guarded_write_backend(record, &resolved, &guard, true, false)
            .await
        {
            warn!(
                "guarded device write failed for {}: {}",
                wacore_binary::jid::ObservedJid::from(user),
                store_error_classification(&error)
            );
            // The failed proposal is deliberately not cached: guarded
            // retries skip the custom cache get and re-derive from the
            // durable row, so storing it could only become a stale
            // roster hit after a newer writer confirmed. The write
            // outcome is still uncertain, though. A flip may have
            // committed the canonical row before the stale alias
            // delete failed, so the topology touch alone cannot be
            // trusted to hide the old cached rows under either alias.
            // Evict every involved alias outside both guards and after
            // releasing maintenance, where host callbacks may reenter
            // mapping and registry work or await the drain permits.
            // A failed host delete suppresses the key inside
            // `invalidate_published` until the retry lands a
            // confirmed replacement. Record the touch so memos
            // recompute, then withhold acknowledgement.
            drop(mapping_guard);
            drop(guard);
            drop(signal);
            self.device_topology
                .record(alias_keys.iter().map(String::as_str));
            for key in &alias_keys {
                self.device_registry_cache.invalidate_published(key).await;
            }
            if let Some(key) = &stale_alias_key
                && !alias_keys.iter().any(|seen| seen == key.as_ref())
            {
                self.device_registry_cache.invalidate_published(key).await;
            }
            return false;
        }
        let mut stale_deleted = true;
        if let Some(key) = &stale_alias_key
            && key.as_ref() != resolved.original_user.as_ref()
        {
            match backend.delete_devices(key).await {
                Ok(delta) => {
                    self.dispatch_device_registry_delta(delta);
                    self.device_topology.record_registry(&guard, [key.as_ref()]);
                }
                Err(error) => {
                    warn!(
                        "guarded device write stale alias deletion failed for {}: {}",
                        wacore_binary::jid::ObservedJid::from(user),
                        store_error_classification(&error)
                    );
                    stale_deleted = false;
                }
            }
        }
        drop(mapping_guard);
        drop(guard);
        let maintenance_generation = signal.generation();
        drop(signal);

        // Cache confirmation. Sample the generation and read the
        // durable row under Registry, so a cache-first writer (which
        // publishes its cache row and commits under the same guard)
        // is either fully included in the read or fully after the
        // sample. Registry is released before the host set, which
        // must never invoke custom callbacks under the guard; the
        // revalidation below then catches any writer that landed in
        // the unlocked window. Always write the freshest durable row
        // read, then verify no newer writer bumped during the
        // load-plus-insert window. If one did, invalidate instead of
        // leaving our snapshot in front.
        let (gen_confirm, confirm_watermark, confirm_read) = {
            let confirm_guard = self.device_topology.lock_registry().await;
            let generation = self.device_topology.current();
            // Suppression evidence from before the snapshot read:
            // the confirmation below may only clear suppressions
            // this snapshot already accounts for.
            let watermark = crate::cache_store::suppression_watermark();
            let row = backend.get_devices(&resolved.canonical_key).await;
            drop(confirm_guard);
            (generation, watermark, row)
        };
        match confirm_read {
            Ok(Some(row)) => {
                let key = Arc::clone(&row.user);
                self.device_registry_cache
                    .insert_published_with_watermark(
                        key.clone(),
                        Arc::new(row),
                        [key.as_ref()],
                        confirm_watermark,
                    )
                    .await;
            }
            Ok(None) => {
                self.device_registry_cache
                    .invalidate_published_with_watermark(&resolved.canonical_key, confirm_watermark)
                    .await;
            }
            Err(error) => {
                warn!(
                    "guarded device write cache confirmation read failed for {}: {}",
                    wacore_binary::jid::ObservedJid::from(user),
                    store_error_classification(&error)
                );
                self.device_registry_cache
                    .invalidate_published(&resolved.canonical_key)
                    .await;
            }
        }
        // Count 1 is our own confirmation insert. A missing history
        // (the log floor passed the sample while the host set
        // waited) cannot prove no newer writer landed, so it
        // invalidates too.
        if self
            .device_topology
            .touch_count_since(gen_confirm, &members)
            .is_none_or(|count| count > 1)
        {
            self.device_registry_cache
                .invalidate_published(&resolved.canonical_key)
                .await;
        }
        if *resolved.canonical_key != *resolved.original_user {
            self.device_registry_cache
                .invalidate_published(&resolved.original_user)
                .await;
        }
        if let Some(key) = &stale_alias_key
            && key.as_ref() != resolved.original_user.as_ref()
        {
            self.device_registry_cache.invalidate_published(key).await;
        }
        stale_deleted
            && maintenance_generation.is_none_or(|(connection, semaphore)| {
                self.connection_generation
                    .load(std::sync::atomic::Ordering::Acquire)
                    == connection
                    && self
                        .message_semaphore_generation
                        .load(std::sync::atomic::Ordering::SeqCst)
                        == semaphore
            })
    }

    /// Patch device registry after a device add notification.
    ///
    /// Matches WA Web's `handleDeviceAddNotification()` in `AdvDeviceNotificationApi`:
    /// 1. Decode `key-index-list` signed bytes → `ADVKeyIndexList`
    /// 2. Filter existing devices by `valid_indexes` (prune stale devices)
    /// 3. Add the new device
    /// 4. Replace the full device record
    ///
    /// Missing or unverifiable signed bytes never authorize a device addition.
    ///
    /// New devices need no explicit cache invalidation: `resolve_skdm_targets`
    /// queries the registry on each send and `device_has_key()` returns `None`
    /// for unseen device IDs, dropping them into `needs_skdm` automatically.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.session.patch_device_add", level = "debug", skip_all)
    )]
    pub(crate) async fn patch_device_add(
        &self,
        user: &str,
        device: &wacore::stanza::devices::DeviceElement,
        key_index_info: Option<&wacore::stanza::devices::KeyIndexInfo>,
    ) -> bool {
        self.patch_device_add_inner(user, device, key_index_info)
            .await
    }

    // Keep the notification dispatcher from embedding the maintenance scope's
    // complete state and cancellation/drop paths in its add/remove branches.
    #[inline(never)]
    /// Serialize companion admission with account maintenance before modifying durable device topology.
    fn patch_device_add_inner<'a>(
        &'a self,
        user: &'a str,
        device: &'a wacore::stanza::devices::DeviceElement,
        key_index_info: Option<&'a wacore::stanza::devices::KeyIndexInfo>,
    ) -> wacore::runtime::BoxFuture<'a, bool> {
        Box::pin(async move {
            // The notification carries the id as a `u32`; a registry device id is
            // a `u16`, as it is on the wire, so anything wider names a device that
            // cannot exist rather than one to add.
            let Ok(device_id) = u16::try_from(device.device_id()) else {
                warn!(
                    "patch_device_add: device_id {} exceeds u16 — ignoring",
                    device.device_id()
                );
                return true;
            };
            let is_hosted = wacore_binary::JidExt::is_hosted(&device.jid);

            // Device notifications run off the socket read loop. Enter before
            // the registry and persist retirement before publishing a new raw_id.
            let Some(client) = self.self_weak.get().and_then(|weak| weak.upgrade()) else {
                warn!("patch_device_add: client ownership unavailable");
                return false;
            };
            // Resolve both alias pairs before maintenance and both
            // guards: resolution awaits a custom mapping cache (host
            // code), and a callback reentering a mapping learn needs
            // the drain permits and Mapping this operation then
            // holds. Maintenance still precedes Mapping, and the
            // topology check after acquiring them proves no remap
            // landed between resolution and the guards; on doubt,
            // drop everything and resolve again. The resolved pairs
            // stay stable through cleanup and publication, so the
            // alias cannot change mid-operation.
            let (lookup, device_lookup, mapping_guard, guard, maintenance) = loop {
                let generation = self.device_topology.current();
                let lookup = self.resolve_lookup_keys(user).await;
                let device_lookup = self.resolve_lookup_keys_for_jid(&device.jid).await;
                let maintenance = match client.begin_signal_maintenance().await {
                    Ok(maintenance) => maintenance,
                    Err(error) => {
                        warn!("patch_device_add: cannot enter Signal maintenance: {error}");
                        return false;
                    }
                };
                let mapping_guard = self.lid_pn_cache.lock_mutation().await;
                let guard = self.device_topology.lock_registry().await;
                let members = MemberIndex::from_users(
                    lookup
                        .all_keys()
                        .chain(device_lookup.all_keys())
                        .chain(std::iter::once(user)),
                );
                if self.device_topology.unchanged_for(generation, &members) {
                    break (lookup, device_lookup, mapping_guard, guard, maintenance);
                }
                drop(guard);
                drop(mapping_guard);
                drop(maintenance);
            };

            let mut record = match self.load_device_record_in(&lookup, Some(&guard)).await {
                Ok(Some(record)) => record,
                Ok(None) => return true,
                Err(error) => {
                    warn!(
                        "patch_device_add: stored record read failed for {}: {}",
                        wacore_binary::jid::ObservedJid::from(user),
                        store_error_classification(&error)
                    );
                    return false;
                }
            };

            let signed_bytes = key_index_info.and_then(|ki| ki.signed_bytes.as_deref());

            let Some(bytes) = signed_bytes else {
                return true;
            };
            let Ok(Some(identity)) = self.cached_adv_account_identity(&device.jid).await else {
                return true;
            };
            let mut account_type_update = wacore::store::traits::DeviceAccountTypeUpdate::Preserve;
            let stale_alias_key: Option<Arc<str>>;
            let base_snapshot: Option<wacore::store::traits::DeviceListRecord>;

            if let Some(verified) = wacore::adv::verify_key_index_list_typed(bytes, &identity) {
                let decoded = verified.decoded();
                // Web ordering for device adds: the notification ts
                // must not predate the stored record, and the signed
                // details timestamp must equal it. A stale or
                // mismatched Add is acknowledged without applying or
                // retiring anything, so a delayed older notification
                // cannot roll back a newer account type. The signed
                // timestamp inside the verified bytes is the ordering
                // authority for the transition itself; the local
                // record timestamp only bounds the notification ts.
                let node_ts = key_index_info.map(|info| info.timestamp);
                let signed_ts = i64::try_from(decoded.timestamp).ok();
                // Equality first: the signed time must match the
                // notification ts before anything is compared. The
                // ordering bound against the durable row is checked
                // after selection below, because the loaded record
                // may be a stale cache lead or an uncommitted cache
                // row ahead of the durable source.
                let mismatched = match (node_ts, signed_ts) {
                    (Some(node), Some(signed)) => signed != node,
                    _ => true,
                };
                if mismatched {
                    return true;
                }
                let backend = self.persistence_manager.backend();
                let supports_types = backend.supports_device_account_types();
                let mut stored_type = None;
                let mut cleanup_record: Option<wacore::store::traits::DeviceListRecord> = None;
                let mut cached_devices: Option<Vec<wacore::store::traits::DeviceInfo>> = None;
                let ordering_bound: Option<i64> = if supports_types {
                    let selection = match self
                        .select_durable_source_with_lookup(&mut record, &lookup, true)
                        .await
                    {
                        Ok(selection) => selection,
                        Err(error) => {
                            warn!(
                                "patch_device_add: stored record read failed for {}: {}",
                                wacore_binary::jid::ObservedJid::from(user),
                                store_error_classification(&error)
                            );
                            return false;
                        }
                    };
                    cleanup_record = selection.cleanup_record;
                    cached_devices = selection.cached_devices;
                    if selection.selected {
                        match backend.get_device_account_type(&record.user).await {
                            Ok(value) => stored_type = value,
                            Err(error) => {
                                warn!(
                                    "patch_device_add: stored account type read failed for {}: {}",
                                    wacore_binary::jid::ObservedJid::from(user),
                                    store_error_classification(&error)
                                );
                                return false;
                            }
                        }
                    }
                    stale_alias_key = selection.stale_alias_key;
                    base_snapshot = selection.selected.then(|| record.clone());
                    // Only a row stamped by a signed write bounds this
                    // Add. Legacy wall-clock rows carry no marker, even
                    // when they hold a verified raw_id.
                    if selection.selected {
                        crate::usync::signed_timestamp_bound(&record)
                    } else {
                        None
                    }
                    // No backend row under either alias. Keep the
                    // loaded record with unknown stored type, so a
                    // cache-only record still patches exactly as
                    // before and never clears on type alone.
                } else {
                    // Legacy adapters skip durable selection above, so
                    // a replay after a committed flip would never
                    // derive the owed alias deletion. Detect it from
                    // the notification keys instead, and project from
                    // the selected durable roster (canonical first,
                    // then alias) so ordering and patching both use
                    // the durable row rather than a warm cache lead.
                    let stale = match self.outstanding_alias_key(&lookup).await {
                        Ok(key) => key,
                        Err(error) => {
                            warn!(
                                "patch_device_add: stored alias read failed for {}: {}",
                                wacore_binary::jid::ObservedJid::from(user),
                                store_error_classification(&error)
                            );
                            return false;
                        }
                    };
                    let batch_keys: Vec<&str> = lookup.all_keys().collect();
                    let rows = match backend.get_devices_batch(&batch_keys).await {
                        Ok(rows) => rows,
                        Err(error) => {
                            warn!(
                                "patch_device_add: stored record read failed for {}: {}",
                                wacore_binary::jid::ObservedJid::from(user),
                                store_error_classification(&error)
                            );
                            return false;
                        }
                    };
                    let selected_row = self.select_registry_row(&lookup, &rows).cloned();
                    if let Some(row) = &selected_row {
                        record = row.clone();
                    }
                    let bound = selected_row
                        .as_ref()
                        .and_then(crate::usync::signed_timestamp_bound);
                    stale_alias_key = stale;
                    base_snapshot = selected_row;
                    bound
                };
                if let (Some(node), Some(bound)) = (node_ts, ordering_bound)
                    && node < bound
                {
                    return true;
                }
                // Accepted Adds stamp the record with the signed
                // time, so the stored timestamp becomes the durable
                // ordering authority for later notifications. This
                // runs after durable selection, which may have
                // replaced the loaded record with the stored row.
                if let Some(signed) = signed_ts {
                    record.timestamp = signed;
                    record.phash = Some(crate::usync::mark_signed_phash(record.phash.as_deref()));
                }
                if supports_types {
                    account_type_update = wacore::store::traits::DeviceAccountTypeUpdate::Store(
                        wacore::adv::effective_adv_account_type(verified.account_type()),
                    );
                }
                // Clear tracking before pruning, including an ID re-added by
                // this same notification with a different key index.
                let raw_changed = record.raw_id.is_some_and(|raw_id| raw_id != decoded.raw_id);
                let account_type_changed = supports_types
                    && wacore::adv::notification_adv_account_type_changed(
                        stored_type,
                        verified.account_type(),
                    );
                let identity_changed = raw_changed || account_type_changed;
                let mut cleanup_owned = cleanup_record;
                if account_type_changed {
                    let mut base = cleanup_owned.take().unwrap_or_else(|| record.clone());
                    if let Err(error) = self
                        .merge_cleanup_orphans_with_lookup(&device.jid, &device_lookup, &mut base)
                        .await
                    {
                        warn!(
                            "patch_device_add: cleanup recovery failed for {}: {error:#}",
                            wacore_binary::jid::ObservedJid::from(user)
                        );
                        return false;
                    }
                    cleanup_owned = Some(base);
                }
                let cleanup_source = cleanup_owned.as_ref().unwrap_or(&record);
                // One batched row deletion for the whole retirement:
                // per-device calls multiply backend round trips under
                // the mapping and registry guards for no ordering gain.
                let retire_ids: Vec<u16> = cleanup_source
                    .devices
                    .iter()
                    .filter(|previous| {
                        // A shared ID keeps backend metadata for
                        // projection, but a revoked cached index still
                        // retires the mark.
                        // Reverse scan: last cached row for an ID
                        // wins, as the map collect did.
                        let cached_requires = !identity_changed
                            && cached_devices
                                .as_ref()
                                .and_then(|cached| {
                                    cached
                                        .iter()
                                        .rev()
                                        .find(|device| device.device_id() == previous.device_id())
                                })
                                .is_some_and(|device| {
                                    !wacore::adv::is_key_index_valid(device.key_index(), decoded)
                                });
                        previous.device_id() != 0
                            && (identity_changed
                                || cached_requires
                                || !wacore::adv::is_key_index_valid(previous.key_index(), decoded))
                    })
                    .map(|previous| previous.device_id())
                    .collect();
                if !retire_ids.is_empty()
                    && let Err(error) = self
                        .delete_sender_key_rows_for_device_inner(&lookup, &retire_ids)
                        .await
                {
                    warn!(
                        "patch_device_add: sender-key cleanup failed for {}: {error}",
                        wacore_binary::jid::ObservedJid::from(user)
                    );
                    return false;
                }
                // Check raw_id mismatch (identity change). A verified
                // account-type change against a coherent stored type
                // retires companion sessions below while keeping the
                // filtered rebuild.
                if let Some(stored_raw_id) = record.raw_id
                    && stored_raw_id != decoded.raw_id
                {
                    info!(
                        "raw_id mismatch for user {}: stored={stored_raw_id}, received={}. Resetting companion devices.",
                        wacore_binary::jid::ObservedJid::from(user),
                        decoded.raw_id
                    );
                    if let Err(error) = maintenance
                        .clear_device_record_for_lookup(user, &lookup, cleanup_source)
                        .await
                    {
                        warn!("patch_device_add: cannot persist session retirement: {error}");
                        return false;
                    }
                    record.edit_devices(|devices| devices.retain(|device| device.device_id() == 0));
                } else {
                    if account_type_changed
                        && let Err(error) = maintenance
                            .clear_device_record_for_lookup(user, &lookup, cleanup_source)
                            .await
                    {
                        warn!("patch_device_add: cannot persist session retirement: {error}");
                        return false;
                    }
                    // Filter stale devices by valid_indexes. A raw_id reset already
                    // removed every companion while preserving primary metadata.
                    record.edit_devices(|devices| {
                        wacore::adv::retain_devices_by_key_index(devices, decoded)
                    });
                }
                record.raw_id = Some(decoded.raw_id);

                // Only trust notification metadata when its key index is accepted.
                if device.key_index.is_some_and(|index| {
                    decoded.valid_indexes.contains(&index)
                        || index > decoded.current_index
                            && record.devices.iter().any(|previous| {
                                previous.device_id() == device_id
                                    && previous.key_index() == Some(index)
                            })
                }) {
                    self.append_or_refresh_device(
                        &mut record,
                        device_id,
                        device.key_index,
                        is_hosted,
                    );
                }
            } else {
                warn!("patch_device_add: invalid key-index-list signature");
                return true;
            }

            // WA Web `AdvDeviceNotificationApi.handleDeviceAddNotification` re-adds the
            // primary (device 0) to the rebuilt list unconditionally. Preserve an
            // existing primary and its metadata across a raw_id reset; restore a
            // neutral entry only when the input record did not contain one.
            //
            // The primary's key_index is never read (`filter_devices_by_key_index` keeps
            // device 0 regardless and `is_key_index_valid` is not applied to it), so store
            // `None` to match how device 0 is recorded everywhere else. Hosting belongs
            // to each device-list entry, so the companion notification cannot classify
            // the primary.
            if !record.devices.iter().any(|d| d.device_id() == 0) {
                record.edit_devices(|devices| {
                    devices.push(wacore::store::traits::DeviceInfo::new(0, None))
                });
            }

            if let Err(error) = maintenance.ensure_current() {
                warn!("patch_device_add: retired processing scope: {error}");
                return false;
            }
            self.publish_record_phased(
                record,
                account_type_update,
                stale_alias_key,
                user,
                &lookup,
                base_snapshot,
                mapping_guard,
                guard,
                Some(&lookup),
                NotificationSignal::Maintained(maintenance),
            )
            .await
        })
    }

    /// Append a new device or refresh the addressing metadata of an existing one.
    fn append_or_refresh_device(
        &self,
        record: &mut wacore::store::traits::DeviceListRecord,
        device_id: u16,
        key_index: Option<u32>,
        is_hosted: bool,
    ) {
        record.edit_devices(|devices| {
            match devices
                .iter_mut()
                .find(|device| device.device_id() == device_id)
            {
                Some(device) => *device = device.with_hosting(is_hosted),
                None => devices.push(
                    wacore::store::traits::DeviceInfo::new(device_id, key_index)
                        .with_hosting(is_hosted),
                ),
            }
        });
    }

    /// Fixture cleanup; production retirement uses its owned maintenance scope.
    #[cfg(test)]
    pub(crate) async fn delete_sessions_for_devices(&self, user: &str, device_ids: &[u16]) {
        self.delete_sessions_for_devices_unflushed(user, device_ids)
            .await;
        self.flush_signal_cache_batch_safe_logged("delete_sessions_for_devices", None)
            .await;
    }

    /// Stage removals for a caller that owns its durability/processing scope.
    pub(crate) async fn delete_sessions_for_devices_unflushed(
        &self,
        user: &str,
        device_ids: &[u16],
    ) {
        let lookup = self.resolve_lookup_keys(user).await;
        self.delete_sessions_for_lookup_unflushed(&lookup, device_ids)
            .await;
    }

    pub(crate) async fn delete_sessions_for_lookup_unflushed(
        &self,
        lookup: &UserLookupKeys,
        device_ids: &[u16],
    ) {
        for (key, server) in lookup
            .signal_namespaces()
            .into_iter()
            .take(lookup.signal_namespace_count())
        {
            for &device_id in device_ids {
                let mut jid = Jid::new(key, server);
                jid.device = device_id;
                let addr = wacore::types::jid::JidExt::to_protocol_address(&jid);
                let scoped = wacore::types::jid::scoped_session_addresses(&addr);
                for addr in std::iter::once(addr).chain(scoped) {
                    self.signal_cache.delete_session(&addr).await;
                    self.signal_cache.delete_identity(&addr).await;
                }
            }
        }
    }

    /// Clear device record on raw_id mismatch (identity change).
    ///
    /// Matches WA Web's `clearDeviceRecord()` in `IdentityUpdateDeviceTableApi`:
    /// - Deletes Signal sessions for non-primary devices (stale identity)
    /// - Invalidates sender key device cache so SKDM will be redistributed
    ///
    /// The companion-device session wipe is intentionally not per-device locked
    /// (matches WA Web's single-threaded model). A concurrent encrypt to one of
    /// those companions can re-store a session right after the wipe, but that is
    /// self-healing: the next send re-establishes it via `process_prekey_bundle`.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.session.clear_device_record", level = "debug", skip_all)
    )]
    pub(crate) async fn clear_device_record(
        &self,
        user: &str,
        lookup: &UserLookupKeys,
        record: &wacore::store::traits::DeviceListRecord,
    ) {
        let _identity_change = self.signal_cache.identity_continuity.changing([user]);
        self.clear_device_record_for_lookup_unflushed(lookup, record)
            .await;
        self.flush_signal_cache_batch_safe_logged("delete_sessions_for_devices", None)
            .await;
    }

    /// Drop a peer's companion sessions and device list after its primary
    /// identity changed, so the next send runs a fresh usync.
    ///
    /// The registry is keyed by bare user, so a peer whose digits equal our own
    /// PN or LID reaches our row. That row is never read or deleted here. The
    /// peer's remaining roster may then be missing or partial, so its stored
    /// Signal addresses supply companion IDs too.
    pub(crate) async fn clear_peer_device_record(&self, peer: &Jid) {
        let mut lookup = self.resolve_device_cleanup_keys(peer).await;
        let resolved_keys = lookup.all_keys().count();
        // A retired LID can still name a phone that now belongs to another LID.
        let phone_moved = if let UserLookupKeys::LidWithPn { lid, pn } = &lookup {
            let current = self.lid_pn_cache.get_current_lid(pn).await;
            current.is_some_and(|current| current != *lid)
        } else {
            false
        };
        // Digits alone, or a stale mapping, can also resolve to our own account.
        let device = self.persistence_manager.get_device_snapshot();
        let names_us = [&device.pn, &device.lid]
            .into_iter()
            .flatten()
            .any(|own| lookup.includes_account(own));
        if phone_moved || names_us {
            let user = peer.user.clone();
            lookup = match peer.server.user_server() {
                Server::Pn => UserLookupKeys::PnOnly { user },
                Server::Lid => UserLookupKeys::LidOnly { user },
                _ => return,
            };
        }
        let registry = self.peer_registry_lookup(&lookup);
        let usable_keys = registry.as_ref().map_or(0, |keys| keys.all_keys().count());
        let mut record = None;
        if let Some(registry) = &registry {
            match self.load_device_record_in(registry, None).await {
                Ok(found) => record = found,
                Err(error) => warn!("clear_peer_device_record: DB lookup failed: {error}"),
            }
        }
        if usable_keys < resolved_keys {
            match self
                .recover_device_cleanup_record_with_lookup(peer, &lookup)
                .await
            {
                Ok(mut scanned) => {
                    if let Some(roster) = &record {
                        let mut devices = std::mem::take(&mut scanned.devices).into_vec();
                        merge_cleanup_devices(&mut devices, &roster.devices);
                        scanned.devices = devices.into_boxed_slice();
                    }
                    record = Some(scanned);
                }
                Err(error) => warn!("clear_peer_device_record: address scan failed: {error:#}"),
            }
        }
        if let Some(record) = record {
            self.clear_device_record(&peer.user, &lookup, &record).await;
        }
        let Some(registry) = registry else {
            return;
        };
        let guard = self.device_topology.lock_registry().await;
        // Best effort: the callee logs each failed key.
        let _ = self
            .try_invalidate_device_cache_for_lookup_guarded(&peer.user, &registry, &guard)
            .await;
    }

    /// `lookup` without the registry keys that belong to our own account.
    fn peer_registry_lookup(&self, lookup: &UserLookupKeys) -> Option<UserLookupKeys> {
        let device = self.persistence_manager.get_device_snapshot();
        let is_own = |key: &str| {
            [&device.pn, &device.lid]
                .into_iter()
                .flatten()
                .any(|own| own.user == key)
        };
        match lookup {
            UserLookupKeys::LidWithPn { lid, pn } | UserLookupKeys::PnWithLid { lid, pn } => {
                match (is_own(lid), is_own(pn)) {
                    (false, false) => Some(lookup.clone()),
                    (true, false) => Some(UserLookupKeys::PnOnly { user: pn.clone() }),
                    (false, true) => Some(UserLookupKeys::LidOnly { user: lid.clone() }),
                    (true, true) => None,
                }
            }
            UserLookupKeys::Unknown { user }
            | UserLookupKeys::PnOnly { user }
            | UserLookupKeys::LidOnly { user } => (!is_own(user)).then(|| lookup.clone()),
        }
    }

    pub(crate) async fn clear_device_record_unflushed(
        &self,
        user: &str,
        record: &wacore::store::traits::DeviceListRecord,
    ) {
        let non_primary_ids: Vec<u16> = record
            .devices
            .iter()
            .map(|d| d.device_id())
            .filter(|id| *id != 0)
            .collect();
        info!(
            "Clearing device record for user {}: removing {} non-primary device(s) due to raw_id change",
            wacore_binary::jid::ObservedJid::from(user),
            non_primary_ids.len()
        );

        self.delete_sessions_for_devices_unflushed(user, &non_primary_ids)
            .await;

        // WA Web's `WAWebUpdateLocalSignalSession` only calls `markForgetSenderKey`
        // on retry receipts, per-group/per-device. A global SKDM wipe here would
        // empty the tracker often enough to feed the no-distribution path.
    }

    /// Lookup-carrying retirement for guarded callers that resolved
    /// aliases before taking Mapping, so retirement never resolves
    /// under the guards.
    pub(crate) async fn clear_device_record_for_lookup_unflushed(
        &self,
        lookup: &UserLookupKeys,
        record: &wacore::store::traits::DeviceListRecord,
    ) {
        let non_primary_ids: Vec<u16> = record
            .devices
            .iter()
            .map(|d| d.device_id())
            .filter(|id| *id != 0)
            .collect();
        info!(
            "Clearing device record for user {}: removing {} non-primary device(s) due to raw_id change",
            wacore_binary::jid::ObservedJid::from(record.user.as_ref()),
            non_primary_ids.len()
        );

        self.delete_sessions_for_lookup_unflushed(lookup, &non_primary_ids)
            .await;

        // WA Web's `WAWebUpdateLocalSignalSession` only calls `markForgetSenderKey`
        // on retry receipts, per-group/per-device. A global SKDM wipe here would
        // empty the tracker often enough to feed the no-distribution path.
    }

    /// Remove a device from the registry after a device remove notification.
    ///
    /// Matches WA Web's `bulkApplyDeviceUpdate` cleanup for removed devices
    /// (`UpdateDeviceTableApi`): deletes Signal sessions for the device,
    /// then invalidates the sender key device cache so SKDM will be
    /// redistributed on the next group send.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.patch_device_remove", level = "debug", skip_all, fields(device_id = device_id)))]
    pub(crate) async fn patch_device_remove(&self, user: &str, device_id: u32) -> bool {
        self.patch_device_remove_inner(user, device_id).await
    }

    #[inline(never)]
    /// Retire companion state under maintenance while retaining primary device zero and publication ordering.
    fn patch_device_remove_inner<'a>(
        &'a self,
        user: &'a str,
        device_id: u32,
    ) -> wacore::runtime::BoxFuture<'a, bool> {
        Box::pin(async move {
            // WA Web's remove path re-adds the primary unconditionally, mirroring its
            // add path: device 0 is never dropped. Without this guard a remove for the
            // primary would both delete its sender-key rows and persist a record with no
            // device 0, which then suppresses the usync re-fetch forever (the symmetric
            // failure to the add path fixed above).
            if device_id == 0 {
                return true;
            }
            // A registry device id is a `u16`, as it is on the wire and as the
            // JID-keyed structures (Signal sessions, sender_key_devices) store it,
            // so a wider id names no device the registry could be holding. This
            // used to remove it from the record and then skip the session cleanup;
            // there is now nothing to remove.
            let Ok(device_id) = u16::try_from(device_id) else {
                warn!("patch_device_remove: device_id {device_id} > u16::MAX — nothing to remove");
                return true;
            };
            let Some(client) = self.self_weak.get().and_then(|weak| weak.upgrade()) else {
                warn!("patch_device_remove: client ownership unavailable");
                return false;
            };
            // Resolve the alias pair before maintenance and both
            // guards: resolution awaits a custom mapping cache
            // (host code), and a callback reentering a mapping learn
            // needs the drain permits and Mapping this operation
            // then holds. Maintenance still precedes Mapping, and
            // the topology check after acquiring them proves no
            // remap landed between resolution and the guards; on
            // doubt, drop everything and resolve again.
            let (lookup, mapping_guard, guard, maintenance) = loop {
                let generation = self.device_topology.current();
                let lookup = self.resolve_lookup_keys(user).await;
                let maintenance = match client.begin_signal_maintenance().await {
                    Ok(maintenance) => maintenance,
                    Err(error) => {
                        warn!("patch_device_remove: cannot enter Signal maintenance: {error}");
                        return false;
                    }
                };
                let mapping_guard = self.lid_pn_cache.lock_mutation().await;
                let guard = self.device_topology.lock_registry().await;
                let members =
                    MemberIndex::from_users(lookup.all_keys().chain(std::iter::once(user)));
                if self.device_topology.unchanged_for(generation, &members) {
                    break (lookup, mapping_guard, guard, maintenance);
                }
                drop(guard);
                drop(mapping_guard);
                drop(maintenance);
            };
            let loaded = match self.load_device_record_in(&lookup, Some(&guard)).await {
                Ok(record) => record,
                Err(error) => {
                    warn!(
                        "patch_device_remove: stored record read failed for {}: {}",
                        wacore_binary::jid::ObservedJid::from(user),
                        store_error_classification(&error)
                    );
                    return false;
                }
            };
            if let Some(mut record) = loaded {
                // Edit the durable canonical roster, not whichever
                // alias row happened to be warm: a stale PN row left
                // by a failed flip delete must not replace the
                // verified canonical roster or, through the flip
                // carry, its account type. The cleanup union still
                // names companions only the stale row held, so their
                // sessions and sender-key marks retire too.
                let (base_snapshot, stale_alias_key, cleanup_record) = match self
                    .durable_patch_base_with_lookup(&mut record, &lookup, true)
                    .await
                {
                    Ok(base) => base,
                    Err(error) => {
                        warn!(
                            "patch_device_remove: stored record read failed for {}: {}",
                            wacore_binary::jid::ObservedJid::from(user),
                            store_error_classification(&error)
                        );
                        return false;
                    }
                };
                let present = record
                    .devices
                    .iter()
                    .chain(
                        cleanup_record
                            .iter()
                            .flat_map(|cleanup| cleanup.devices.iter()),
                    )
                    .any(|device| device.device_id() == device_id);
                // A redelivery after the canonical edit landed but
                // the stale-alias delete failed finds the device
                // already absent; the owed alias deletion must still
                // finish instead of acknowledging over the old row.
                if present || stale_alias_key.is_some() {
                    record.edit_devices(|devices| devices.retain(|d| d.device_id() != device_id));
                    return self
                        .publish_record_phased(
                            record,
                            wacore::store::traits::DeviceAccountTypeUpdate::Preserve,
                            stale_alias_key,
                            user,
                            &lookup,
                            base_snapshot,
                            mapping_guard,
                            guard,
                            Some(&lookup),
                            NotificationSignal::Remove {
                                maintenance,
                                device: device_id,
                            },
                        )
                        .await;
                }
            }
            true
        })
    }

    #[inline(never)]
    async fn retire_notification_companion(
        &self,
        retirement: CompanionRetirement<'_, '_>,
    ) -> Result<(), wacore::store::error::StoreError> {
        let CompanionRetirement {
            lookup,
            maintenance,
            device,
        } = retirement;
        // A failed roster recheck leaves the old roster visible. Retire its
        // companion only after the publisher has validated its write basis.
        maintenance
            .ensure_current()
            .map_err(|error| wacore::store::error::StoreError::Io(std::io::Error::other(error)))?;
        self.delete_sender_key_rows_for_lookup(lookup, device)
            .await?;
        self.delete_sessions_for_lookup_unflushed(lookup, &[device])
            .await;
        maintenance
            .flush()
            .await
            .map_err(|error| wacore::store::error::StoreError::Io(std::io::Error::other(error)))
    }

    /// Delete `sender_key_devices` rows whose `device_jid` matches the given
    /// (user, device_id) under every standard and hosted Signal namespace.
    /// Both aliases are resolved by `resolve_lookup_keys`. The in-memory cache
    /// is also evicted for groups that indexed the removed JID — necessary
    /// because a future re-add of the same device_id would otherwise hit
    /// a stale `has_key=true` entry and skip SKDM.
    ///
    /// Cache eviction runs only after the DB delete succeeds; on failure the
    /// error is propagated so the caller can leave both DB and cache in their
    /// pre-call state rather than half-applying the cleanup.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.delete_sender_key_rows", level = "debug", skip_all, fields(device_id = device_id), err(Debug)))]
    pub(crate) async fn delete_sender_key_rows_for_device(
        &self,
        user: &str,
        device_id: u16,
    ) -> Result<(), wacore::store::error::StoreError> {
        self.delete_sender_key_rows_for_devices(user, &[device_id])
            .await
    }

    pub(crate) async fn delete_sender_key_rows_for_devices(
        &self,
        user: &str,
        device_ids: &[u16],
    ) -> Result<(), wacore::store::error::StoreError> {
        let lookup = self.resolve_lookup_keys(user).await;
        self.delete_sender_key_rows_for_device_inner(&lookup, device_ids)
            .await
    }

    pub(crate) async fn delete_sender_key_rows_for_lookup(
        &self,
        lookup: &UserLookupKeys,
        device_id: u16,
    ) -> Result<(), wacore::store::error::StoreError> {
        self.delete_sender_key_rows_for_device_inner(lookup, &[device_id])
            .await
    }

    // Notifications and USync share this cold cleanup state machine instead
    // of embedding its namespace construction and cache polling in each caller.
    #[inline(never)]
    fn delete_sender_key_rows_for_device_inner<'a>(
        &'a self,
        lookup: &'a UserLookupKeys,
        device_ids: &'a [u16],
    ) -> wacore::runtime::BoxFuture<'a, Result<(), wacore::store::error::StoreError>> {
        Box::pin(async move {
            let namespaces = lookup.signal_namespaces();
            let mut candidates = String::new();
            let mut ranges = Vec::with_capacity(namespaces.len() * device_ids.len());
            for &device_id in device_ids {
                for (key, server) in &namespaces[..lookup.signal_namespace_count()] {
                    let start = candidates.len();
                    wacore_binary::push_jid_to_string(key, *server, 0, device_id, &mut candidates);
                    ranges.push((start, candidates.len()));
                }
            }
            let refs: Vec<&str> = ranges
                .iter()
                .map(|&(start, end)| &candidates[start..end])
                .collect();
            self.persistence_manager
                .delete_sender_key_device_rows(&refs)
                .await?;

            for key in lookup.all_keys() {
                for &device_id in device_ids {
                    self.sender_key_device_cache
                        .invalidate_entries_for_device(key, device_id)
                        .await;
                }
            }
            Ok(())
        })
    }

    /// Durable editing base for a device patch: replace the loaded
    /// record with the canonical durable row when one exists (a warm
    /// alias row must not supply the roster or, through the flip
    /// carry, the account type), and derive the stale alias deletion
    /// and the revalidation snapshot phased publication compares
    /// against. Legacy adapters skip durable selection, so their
    /// base is read directly, canonical first.
    async fn durable_patch_base_with_lookup(
        &self,
        record: &mut wacore::store::traits::DeviceListRecord,
        lookup: &UserLookupKeys,
        want_cleanup: bool,
    ) -> Result<
        (
            Option<wacore::store::traits::DeviceListRecord>,
            Option<Arc<str>>,
            Option<wacore::store::traits::DeviceListRecord>,
        ),
        wacore::store::error::StoreError,
    > {
        let mut selection = self
            .select_durable_source_with_lookup(record, lookup, want_cleanup)
            .await?;
        let supports_types = self
            .persistence_manager
            .backend_ref()
            .supports_device_account_types();
        if selection.stale_alias_key.is_none() && !supports_types {
            // Legacy adapters derive no stale alias from durable
            // selection. Detect the owed deletion directly so a
            // replay after a failed flip delete still converges.
            selection.stale_alias_key = self.outstanding_alias_key(lookup).await?;
        }
        let base_snapshot = if supports_types {
            selection.selected.then(|| record.clone())
        } else {
            let batch_keys: Vec<&str> = lookup.all_keys().collect();
            let backend = self.persistence_manager.backend();
            let rows = backend.get_devices_batch(&batch_keys).await?;
            let selected_row = self.select_registry_row(lookup, &rows).cloned();
            if want_cleanup && selection.cleanup_record.is_none() {
                // Legacy selection derives no cleanup union, so the
                // roster the caller loaded (which may be the cached
                // one a failed cache-first write left ahead of
                // storage) is the only record of companions storage
                // no longer names. Keep it as the cleanup union or
                // a Remove for such a device acknowledges without
                // retiring it.
                selection.cleanup_record = Some(record.clone());
            }
            if let Some(row) = &selected_row {
                *record = row.clone();
            }
            selected_row
        };
        Ok((
            base_snapshot,
            selection.stale_alias_key,
            selection.cleanup_record,
        ))
    }

    /// Update key_index for a device in the registry.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.session.patch_device_update", level = "debug", skip_all)
    )]
    pub(crate) async fn patch_device_update(
        &self,
        user: &str,
        device: &wacore::stanza::devices::DeviceElement,
    ) -> bool {
        let Ok(device_id) = u16::try_from(device.device_id()) else {
            return true;
        };
        // Resolve the alias pair before Mapping and Registry for
        // the same reason as the Add and Remove paths: resolution
        // awaits a custom mapping cache (host code) whose callback
        // may reenter a mapping learn that needs Mapping. The
        // topology check after acquiring the guards proves no
        // remap landed meanwhile; on doubt, resolve again.
        let (lookup, mapping_guard, guard) = loop {
            let generation = self.device_topology.current();
            let lookup = self.resolve_lookup_keys(user).await;
            let mapping_guard = self.lid_pn_cache.lock_mutation().await;
            let guard = self.device_topology.lock_registry().await;
            let members = MemberIndex::from_users(lookup.all_keys().chain(std::iter::once(user)));
            if self.device_topology.unchanged_for(generation, &members) {
                break (lookup, mapping_guard, guard);
            }
            drop(guard);
            drop(mapping_guard);
        };

        let loaded = match self.load_device_record_in(&lookup, Some(&guard)).await {
            Ok(record) => record,
            Err(error) => {
                warn!(
                    "patch_device_update: stored record read failed for {}: {}",
                    wacore_binary::jid::ObservedJid::from(user),
                    store_error_classification(&error)
                );
                return false;
            }
        };
        if let Some(mut record) = loaded {
            // Resolve the durable source under the same stabilized
            // mapping, so a replay after a failed flip carries the
            // original row's type and alias cleanup instead of
            // publishing from the warm cache row's key.
            let (base_snapshot, stale_alias_key, _) = match self
                .durable_patch_base_with_lookup(&mut record, &lookup, false)
                .await
            {
                Ok(base) => base,
                Err(error) => {
                    warn!(
                        "patch_device_update: stored record read failed for {}: {}",
                        wacore_binary::jid::ObservedJid::from(user),
                        store_error_classification(&error)
                    );
                    return false;
                }
            };
            let mut updated = false;
            record.edit_devices(|devices| {
                if let Some(d) = devices.iter_mut().find(|d| d.device_id() == device_id) {
                    *d = wacore::store::traits::DeviceInfo::new(device_id, device.key_index)
                        .with_hosting(d.is_hosted());
                    updated = true;
                }
            });
            if updated
                && !self
                    .publish_record_phased(
                        record,
                        wacore::store::traits::DeviceAccountTypeUpdate::Preserve,
                        stale_alias_key,
                        user,
                        &lookup,
                        base_snapshot,
                        mapping_guard,
                        guard,
                        Some(&lookup),
                        NotificationSignal::Unchanged,
                    )
                    .await
            {
                return false;
            }
        }
        true
    }

    /// Load a `DeviceListRecord` from cache or DB for patching.
    pub(crate) async fn load_device_record(
        &self,
        user: &str,
    ) -> Option<wacore::store::traits::DeviceListRecord> {
        let lookup = self.resolve_lookup_keys(user).await;
        match self.load_device_record_in(&lookup, None).await {
            Ok(record) => record,
            Err(error) => {
                warn!("load_device_record: DB lookup failed: {error}");
                None
            }
        }
    }

    /// `load_device_record` for a caller holding the full `Jid`, so the known
    /// namespace costs one `lid_pn_cache` probe instead of two per user of a
    /// device-list response.
    pub(crate) async fn load_device_record_for_jid(
        &self,
        jid: &Jid,
    ) -> Option<wacore::store::traits::DeviceListRecord> {
        let lookup = self.resolve_lookup_keys_for_jid(jid).await;
        match self.load_device_record_in(&lookup, None).await {
            Ok(record) => record,
            Err(error) => {
                warn!("load_device_record: DB lookup failed: {error}");
                None
            }
        }
    }

    /// Prefer the current alias cache rows, then load a durable row under the supplied publication scope.
    async fn load_device_record_in(
        &self,
        lookup: &UserLookupKeys,
        patch: Option<&DeviceRegistryMutationGuard<'_>>,
    ) -> Result<Option<wacore::store::traits::DeviceListRecord>, wacore::store::error::StoreError>
    {
        if self.registry_lookup_is_paired(lookup) {
            let visible = self
                .load_visible_paired_roster(lookup, patch, PairedRosterRead::AllRecords)
                .await;
            if visible.record.is_none() {
                visible.read?;
            }
            return Ok(visible.record);
        }
        // Guarded loads run under Mapping and Registry. A custom
        // cache get awaits host code there, which may reenter a
        // mapping learn and stall on those same guards. Skip the
        // host get on this path and read the durable row instead;
        // unguarded loads keep the cache-first fast path.
        let skip_cache_get = patch.is_some() && self.device_registry_cache.is_custom();
        if !skip_cache_get {
            for key in lookup.all_keys() {
                if let Some(record) = self.device_registry_cache.get(key).await {
                    // Cold load-modify-persist path: callers mutate the owned record.
                    return Ok(Some((*record).clone()));
                }
            }
        }

        let keys: Vec<_> = lookup.all_keys().collect();
        let kind = RegistryReadKind::Single {
            include_empty: true,
            checked: patch.is_some(),
        };
        let result = if let Some(guard) = patch {
            self.read_device_registry_rows_guarded(&keys, kind, guard, false)
                .await
        } else {
            self.read_device_registry_rows(&keys, kind, None).await
        };
        match result {
            Ok(records) => Ok(records.first().map(|record| (**record).clone())),
            Err(error) => Err(error),
        }
    }

    /// Backend rows for `keys`, each promoted into the registry cache and
    /// keyed by the user its row is stored under. One backend call for the
    /// whole set: the per-key form is a serialized write-queue round trip
    /// each, which for a cold 256-member group was ~22 ms of SQLite before a
    /// single device was resolved. An empty row is never a valid device set
    /// (WA Web always keeps device 0), so it is neither promoted nor
    /// returned and callers read its absence as a miss.
    async fn fetch_registry_rows(
        &self,
        keys: &[&str],
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
    ) -> HashMap<Arc<str>, Arc<wacore::store::traits::DeviceListRecord>> {
        match self.fetch_registry_rows_checked(keys, publication).await {
            Ok(rows) => rows,
            Err(e) => {
                warn!(
                    "device registry: batched DB lookup failed for {} keys: {e}",
                    keys.len()
                );
                HashMap::new()
            }
        }
    }

    /// Batch durable registry misses without hiding storage failures from authoritative publication.
    async fn fetch_registry_rows_checked(
        &self,
        keys: &[&str],
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
    ) -> Result<
        HashMap<Arc<str>, Arc<wacore::store::traits::DeviceListRecord>>,
        wacore::store::error::StoreError,
    > {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = self
            .read_device_registry_rows(keys, RegistryReadKind::Batch, publication)
            .await?;
        Ok(rows
            .into_iter()
            .map(|record| (Arc::clone(&record.user), record))
            .collect())
    }

    /// Owned registry records for `users`, positionally, from the cache or
    /// one batched backend read for every user the cache does not hold.
    /// The batched sibling of [`load_device_record_for_jid`], for a usync
    /// response that carries one record per member.
    pub(crate) async fn load_device_records_batch(
        &self,
        users: &[&Jid],
    ) -> Vec<Option<wacore::store::traits::DeviceListRecord>> {
        self.load_device_records_batch_projected(users, &HashMap::new())
            .await
    }

    /// Select exactly the cache/backend tiers that would be visible after
    /// accepting these aliases, without publishing the aliases themselves.
    pub(crate) async fn load_device_records_batch_projected(
        &self,
        users: &[&Jid],
        proposed: &HashMap<Jid, Jid>,
    ) -> Vec<Option<wacore::store::traits::DeviceListRecord>> {
        let (records, _canonicals, status) = self
            .load_device_records_projected_inner(users, proposed, None, false)
            .await;
        if let Err(e) = status {
            warn!("device registry: projected DB lookup failed: {e}");
        }
        records
    }

    /// Admission must distinguish an absent record from an unavailable backend.
    pub(crate) async fn load_device_records_batch_projected_checked(
        &self,
        users: &[&Jid],
        proposed: &HashMap<Jid, Jid>,
        publication: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<
        Vec<Option<wacore::store::traits::DeviceListRecord>>,
        wacore::store::error::StoreError,
    > {
        let (records, _canonicals, status) = self
            .load_device_records_projected_inner(users, proposed, Some(publication), false)
            .await;
        status?;
        Ok(records)
    }

    /// Load positional records under an existing publication guard and preserve backend errors.
    /// Also returns each position's canonical account key from the
    /// lookup the batch already resolved, so batch planning can key
    /// per-account evidence by canonical account without resolving
    /// aliases a second time.
    pub(crate) async fn load_device_records_batch_checked(
        &self,
        users: &[&Jid],
        publication: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<
        (
            Vec<Option<wacore::store::traits::DeviceListRecord>>,
            Vec<wacore_binary::CompactString>,
        ),
        wacore::store::error::StoreError,
    > {
        let (records, canonicals, status) = self
            .load_device_records_projected_inner(users, &HashMap::new(), Some(publication), true)
            .await;
        status?;
        Ok((records, canonicals))
    }

    /// Resolve prospective aliases without publishing them, retaining per-user cache preference and batch errors.
    async fn load_device_records_projected_inner(
        &self,
        users: &[&Jid],
        proposed: &HashMap<Jid, Jid>,
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
        want_canonicals: bool,
    ) -> (
        Vec<Option<wacore::store::traits::DeviceListRecord>>,
        Vec<wacore_binary::CompactString>,
        Result<(), wacore::store::error::StoreError>,
    ) {
        let mut out: Vec<Option<wacore::store::traits::DeviceListRecord>> =
            Vec::with_capacity(users.len());
        let mut canonicals: Vec<wacore_binary::CompactString> =
            Vec::with_capacity(if want_canonicals { users.len() } else { 0 });
        let mut pending = Vec::new();
        let mut paired_read = Ok(());
        for (index, jid) in users.iter().enumerate() {
            let paired = self.paired_device_registry_keys(&jid.user, Some(jid.server));
            let needs_paired_selection = paired.is_some();
            let lookup = if let Some(keys) = paired {
                keys
            } else {
                let proposed_alias = proposed.get(&jid.with_device(0)).filter(|alias| {
                    self.paired_device_registry_keys(&alias.user, Some(alias.server))
                        .is_none()
                });
                match proposed_alias {
                    Some(alias) if jid.server == Server::Pn => UserLookupKeys::PnWithLid {
                        lid: alias.user.clone(),
                        pn: jid.user.clone(),
                    },
                    Some(alias) if jid.server == Server::Lid => UserLookupKeys::LidWithPn {
                        lid: jid.user.clone(),
                        pn: alias.user.clone(),
                    },
                    _ => self.resolve_lookup_keys_for_jid(jid).await,
                }
            };
            if want_canonicals {
                canonicals.push(lookup.canonical_key().into());
            }
            if needs_paired_selection {
                let visible = self
                    .load_visible_paired_roster(&lookup, publication, PairedRosterRead::AllRecords)
                    .await;
                if paired_read.is_ok() {
                    paired_read = visible.read;
                }
                out.push(visible.record);
                continue;
            }
            let mut cached = None;
            for key in lookup.all_keys() {
                if let Some(record) = self.device_registry_cache.get(key).await {
                    // Cold load-modify-persist path: callers mutate the owned record.
                    cached = Some((*record).clone());
                    break;
                }
            }
            if cached.is_none() {
                pending.push((index, lookup));
            }
            out.push(cached);
        }
        if pending.is_empty() {
            return (out, canonicals, paired_read);
        }
        let keys: Vec<&str> = pending
            .iter()
            .flat_map(|(_, lookup)| lookup.all_keys())
            .collect();
        let rows = match self.fetch_registry_rows_checked(&keys, publication).await {
            Ok(rows) => rows,
            Err(e) => return (out, canonicals, Err(e)),
        };
        for (index, lookup) in &pending {
            if let Some(record) = lookup.all_keys().find_map(|key| rows.get(key)) {
                out[*index] = Some((**record).clone());
            }
        }
        (out, canonicals, paired_read)
    }

    /// Registry devices for many users at once: the cache is probed per
    /// user, then ONE backend read covers every user it could not answer.
    /// Returns the resolved device JIDs and the users still unresolved (no
    /// usable record anywhere), in that order. Same invariants as
    /// [`get_devices_from_registry`]: an empty record is a miss, and a
    /// backend row is promoted into the cache.
    pub(crate) async fn get_devices_from_registry_batch(
        &self,
        jids: Vec<Jid>,
    ) -> (Vec<Jid>, Vec<Jid>) {
        self.get_devices_from_registry_batch_inner(&jids, None)
            .await
    }

    /// Borrowed-subject form of [`Self::get_devices_from_registry_batch`]:
    /// resolved subjects are not cloned, so a caller that must preserve
    /// its normalized input list across the probe pays nothing for it on
    /// the warm path.
    #[cfg(test)]
    pub(crate) async fn get_devices_from_registry_batch_ref(
        &self,
        jids: &[Jid],
    ) -> (Vec<Jid>, Vec<Jid>) {
        self.get_devices_from_registry_batch_inner(jids, None).await
    }

    /// Resolve cached device sets first and batch the remaining durable lookups under publication ordering.
    async fn get_devices_from_registry_batch_inner(
        &self,
        jids: &[Jid],
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
    ) -> (Vec<Jid>, Vec<Jid>) {
        let (devices, missing, _) = self
            .get_devices_from_registry_batch_with_certainty(jids, publication)
            .await;
        (devices, missing)
    }

    pub(crate) async fn get_devices_from_registry_batch_with_certainty(
        &self,
        jids: &[Jid],
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
    ) -> (Vec<Jid>, Vec<Jid>, bool) {
        self.get_group_registry_rosters(jids, None, publication, None)
            .await
    }

    pub(crate) async fn get_group_registry_rosters(
        &self,
        jids: &[Jid],
        routing: Option<&wacore::client::context::GroupRoutingInfo>,
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
        sender: Option<&crate::usync::GroupSenderRoster>,
    ) -> (Vec<Jid>, Vec<Jid>, bool) {
        let plan = self
            .plan_device_registry_probe(jids, routing, publication, sender)
            .await;
        let probe = self.resolve_device_registry_probe(jids, plan, sender).await;
        self.complete_device_registry_probe_with_aliases(probe, publication, None, sender)
            .await
    }

    pub(crate) async fn plan_device_registry_probe(
        &self,
        jids: &[Jid],
        routing: Option<&wacore::client::context::GroupRoutingInfo>,
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
        sender: Option<&crate::usync::GroupSenderRoster>,
    ) -> DeviceRegistryProbePlan {
        // Keep alias reads for mappings subject to expiry, eviction, or an external store.
        let can_skip_alias_lookup = self.lid_pn_cache.is_unbounded_local();
        let mut candidates: Vec<RosterCandidate> = Vec::with_capacity(jids.len());
        let mut needs_verdict = false;
        let mut lookups: Vec<Option<UserLookupKeys>> = Vec::with_capacity(jids.len());
        let own = self.persistence_manager.get_device_snapshot();
        let paired = own.pn.as_ref().zip(own.lid.as_ref());
        for jid in jids {
            if paired.is_some_and(|(pn, lid)| jid.is_same_chat_as(pn) || jid.is_same_chat_as(lid))
                && let Some(keys) = self.paired_device_registry_keys(&jid.user, Some(jid.server))
            {
                let visible = self
                    .load_visible_paired_roster(&keys, publication, PairedRosterRead::UsableRoster)
                    .await;
                match visible.record {
                    Some(record) if !record.devices.is_empty() => {
                        let devices = Self::reconstruct_device_jids(jid, &record);
                        let candidate = if visible.certain {
                            RosterCandidate::Ready(devices)
                        } else {
                            RosterCandidate::Uncertain(devices)
                        };
                        candidates.push(candidate);
                        lookups.push(None);
                    }
                    _ => {
                        candidates.push(RosterCandidate::Missing);
                        lookups.push(Some(keys));
                    }
                }
                continue;
            }

            // For a LID query, its own key is always first, even with a PN alias.
            let lid_first = can_skip_alias_lookup && jid.server == Server::Lid;
            if lid_first
                && sender.is_none_or(|sender| !sender.reserves_peer_key(jid, &jid.user))
                && let Some(record) = self.device_registry_cache.get(&jid.user).await
                && !record.devices.is_empty()
            {
                candidates.push(RosterCandidate::Ready(Self::reconstruct_device_jids(
                    jid, &record,
                )));
                lookups.push(None);
                continue;
            }

            let mut lookup = self.resolve_lookup_keys_for_jid(jid).await;
            if matches!(lookup, UserLookupKeys::Unknown { .. })
                && jid.server.is_lid_family()
                && let Some(phone) =
                    routing.and_then(|group| group.phone_jid_for_lid_user(&jid.user))
            {
                lookup = UserLookupKeys::LidWithPn {
                    lid: jid.user.clone(),
                    pn: phone.user.clone(),
                };
            }
            let candidate = self
                .classify_cached_roster(jid, &lookup, lid_first, sender)
                .await;
            lookups.push(match candidate {
                RosterCandidate::Ready(_)
                | RosterCandidate::Uncertain(_)
                | RosterCandidate::Alias {
                    fallback: Some(_), ..
                } => None,
                _ => Some(lookup),
            });
            needs_verdict |= matches!(candidate, RosterCandidate::Alias { .. });
            candidates.push(candidate);
        }
        DeviceRegistryProbePlan {
            candidates,
            lookups,
            needs_verdict,
        }
    }

    pub(crate) async fn resolve_device_registry_probe(
        &self,
        jids: &[Jid],
        plan: DeviceRegistryProbePlan,
        sender: Option<&crate::usync::GroupSenderRoster>,
    ) -> DeviceRegistryProbe {
        let DeviceRegistryProbePlan {
            candidates,
            lookups,
            ..
        } = plan;
        let resolved = self.resolve_roster_candidates(candidates).await;
        let mut certain = true;
        let mut aliases = Vec::new();
        let mut devices = Vec::with_capacity(jids.len() * 2);
        let mut pending: Vec<(Jid, UserLookupKeys)> = Vec::new();
        for ((jid, lookup), result) in jids.iter().zip(lookups).zip(resolved) {
            let roster = match result {
                ResolvedRoster::Native(roster) => roster,
                ResolvedRoster::VerifiedAlias(devices, alias) => {
                    aliases.push(alias);
                    Some(devices)
                }
                ResolvedRoster::Uncertain(mut roster) => {
                    certain = false;
                    if roster.is_none()
                        && sender.is_none_or(|sender| !sender.reserves_peer_key(jid, &jid.user))
                        && let Some(record) = self.device_registry_cache.get(&jid.user).await
                        && !record.devices.is_empty()
                    {
                        roster = Some(Self::reconstruct_device_jids(jid, &record));
                    }
                    roster
                }
            };
            match roster {
                Some(roster) => devices.extend(roster),
                None => pending.push((
                    jid.clone(),
                    lookup.expect("unresolved probe slot keeps its lookup"),
                )),
            }
        }
        DeviceRegistryProbe {
            devices,
            pending,
            certain,
            aliases,
        }
    }

    pub(crate) async fn complete_device_registry_probe_with_aliases(
        &self,
        probe: DeviceRegistryProbe,
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
        mut evidence: Option<&mut Vec<RosterAlias>>,
        sender: Option<&crate::usync::GroupSenderRoster>,
    ) -> (Vec<Jid>, Vec<Jid>, bool) {
        let DeviceRegistryProbe {
            devices,
            pending,
            mut certain,
            aliases,
        } = probe;
        if let Some(evidence) = evidence.as_deref_mut() {
            evidence.extend(aliases);
        } else {
            certain &= aliases.is_empty();
        }
        if pending.is_empty() {
            return (devices, Vec::new(), certain);
        }
        self.complete_registry_misses(devices, pending, certain, publication, evidence, sender)
            .await
    }

    #[inline(never)]
    fn complete_registry_misses<'a>(
        &'a self,
        mut devices: Vec<Jid>,
        pending: Vec<(Jid, UserLookupKeys)>,
        certain: bool,
        publication: Option<&'a DeviceRegistryMutationGuard<'_>>,
        mut evidence: Option<&'a mut Vec<RosterAlias>>,
        sender: Option<&'a crate::usync::GroupSenderRoster>,
    ) -> wacore::runtime::BoxFuture<'a, (Vec<Jid>, Vec<Jid>, bool)> {
        Box::pin(async move {
            let keys: Vec<&str> = pending
                .iter()
                .flat_map(|(jid, lookup)| lookup.visible_roster_keys(jid, sender))
                .collect();
            let rows = self.fetch_registry_rows(&keys, publication).await;
            let candidates: Vec<RosterCandidate> = pending
                .iter()
                .map(|(jid, lookup)| {
                    let mut classifier = RosterClassifier::default();
                    for key in lookup.visible_roster_keys(jid, sender) {
                        if let Some(candidate) =
                            classifier.push(lookup, jid, key, rows.get(key).cloned())
                        {
                            return candidate;
                        }
                    }
                    classifier.finish()
                })
                .collect();
            let resolved = self.resolve_roster_candidates(candidates).await;
            let mut certain = certain;
            let mut missing = Vec::new();
            for ((jid, _), result) in pending.into_iter().zip(resolved) {
                let roster = match result {
                    ResolvedRoster::Native(roster) => roster,
                    ResolvedRoster::VerifiedAlias(devices, alias) => {
                        if let Some(evidence) = evidence.as_deref_mut() {
                            evidence.push(alias);
                        } else {
                            certain = false;
                        }
                        Some(devices)
                    }
                    ResolvedRoster::Uncertain(roster) => {
                        certain = false;
                        roster
                    }
                };
                match roster {
                    Some(roster) => devices.extend(roster),
                    None => missing.push(jid),
                }
            }
            (devices, missing, certain)
        })
    }

    /// Reconstruct `Vec<Jid>` from a `DeviceListRecord`, using the query JID's
    /// user part and addressing family while honoring each device's hosted bit.
    /// This keeps PN/LID selection independent from the registry's storage key.
    #[inline(never)]
    fn reconstruct_device_jids(
        query_jid: &Jid,
        record: &wacore::store::traits::DeviceListRecord,
    ) -> Vec<Jid> {
        Self::device_jids(query_jid, record).collect()
    }

    fn device_jids<'a>(
        query_jid: &Jid,
        record: &'a wacore::store::traits::DeviceListRecord,
    ) -> impl ExactSizeIterator<Item = Jid> + use<'a> {
        let base = query_jid.to_non_ad();
        // No range check: a registry device id is a `u16`, the width the JID
        // itself carries, so the conversion this used to guard cannot fail.
        record
            .devices
            .iter()
            .map(move |device| base.with_device_hosting(device.device_id(), device.is_hosted()))
    }

    /// Migrate device registry entries from PN key to LID key.
    #[cfg(test)]
    pub(crate) async fn migrate_device_registry_on_lid_discovery(
        &self,
        pn: &str,
        lid: &str,
    ) -> bool {
        self.migrate_device_registry_on_lid_discovery_in_hook_scoped(
            pn,
            lid,
            crate::client::HookContext::OutsideHook,
            None,
        )
        .await
    }

    /// Preserve one pair's registry work as pending until its move
    /// confirms. The transition is pair-checked, so a superseded pair
    /// whose persisted LID no longer matches gains no pending status,
    /// and it touches only the in-process persisted marker, so no
    /// host callback runs under the brief mapping guard.
    async fn mark_pair_registry_pending(&self, pn: &str, lid: &str) {
        let guard = self.lid_pn_cache.lock_mutation().await;
        self.lid_pn_cache
            .transition_persisted_pair_state_guarded(
                &guard,
                pn,
                lid,
                crate::lid_pn_cache::PersistedPairState::Persisted,
                crate::lid_pn_cache::PersistedPairState::RegistryPending,
            )
            .await;
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.migrate_device_registry",
            level = "debug",
            skip_all
        )
    )]
    pub(crate) async fn migrate_device_registry_on_lid_discovery_in_hook_scoped(
        &self,
        pn: &str,
        lid: &str,
        hook: crate::client::HookContext,
        scope: Option<&crate::send::ColdLidScope>,
    ) -> bool {
        // The currency check and the pending preservation run before
        // maintenance and Mapping, for two reasons. The check awaits
        // the custom mapping cache, and a callback reentering a
        // mapping learn needs Mapping and, for its own migration,
        // the drain permits maintenance holds. And preserving
        // pending work ahead of maintenance means a refusal there
        // (a connection change while waiting for permits, a failed
        // inbound commit) leaves the pair retryable instead of
        // marked complete with its roster unmoved. Maintenance
        // still precedes Mapping, as in the notification paths: a
        // type-changing migration flushes companion session
        // retirement, and that flush must not wait on drain permits
        // held by a task waiting for Mapping. The topology check
        // after acquiring Mapping proves no remap landed between
        // the currency check and the guard; on doubt, drop
        // everything and check again.
        let Some(client) = self.self_weak.get().and_then(|weak| weak.upgrade()) else {
            warn!("migrate_device_registry: client ownership unavailable");
            return false;
        };
        let (mapping_guard, maintenance) = loop {
            let generation = self.device_topology.current();
            match self.discovery_pair_is_current(pn, lid).await {
                Ok(true) => {}
                // A superseded pair will never become current again, so
                // there is nothing left to retry for it. It also gains
                // no pending status, since the pair-checked transition
                // below only ever touches this exact pair.
                Ok(false) => return true,
                Err(error) => {
                    warn!(
                        "Skipping registry discovery migration after ownership lookup failure: {error:#}"
                    );
                    self.mark_pair_registry_pending(pn, lid).await;
                    return false;
                }
            }
            if !self.cold_lid_scope_valid(scope) {
                self.mark_pair_registry_pending(pn, lid).await;
                return false;
            }
            self.mark_pair_registry_pending(pn, lid).await;
            let maintenance = match client.begin_signal_maintenance_for_migration(hook).await {
                Ok(maintenance) => maintenance,
                Err(error) => {
                    warn!("migrate_device_registry: cannot enter Signal maintenance: {error}");
                    return false;
                }
            };
            let mapping_guard = self.lid_pn_cache.lock_mutation().await;
            if !self.cold_lid_scope_valid(scope) {
                return false;
            }
            let members = MemberIndex::from_users([pn, lid]);
            if self.device_topology.unchanged_for(generation, &members) {
                break (mapping_guard, maintenance);
            }
            drop(mapping_guard);
            drop(maintenance);
        };
        let (outcome, deferred) = self
            .migrate_device_registry_guarded(pn, lid, mapping_guard, maintenance, scope)
            .await;
        if let Some(plan) = &deferred {
            self.publish_migration_cache(plan).await;
        }
        let mapping_guard = self.lid_pn_cache.lock_mutation().await;
        let (from, to) = if outcome {
            (
                crate::lid_pn_cache::PersistedPairState::RegistryPending,
                crate::lid_pn_cache::PersistedPairState::Persisted,
            )
        } else {
            (
                crate::lid_pn_cache::PersistedPairState::Persisted,
                crate::lid_pn_cache::PersistedPairState::RegistryPending,
            )
        };
        self.lid_pn_cache
            .transition_persisted_pair_state_guarded(&mapping_guard, pn, lid, from, to)
            .await;
        outcome
    }

    async fn migrate_device_registry_guarded(
        &self,
        pn: &str,
        lid: &str,
        _mapping_guard: crate::lid_pn_cache::LidPnMutationGuard<'_>,
        maintenance: super::SignalMaintenance<'_>,
        scope: Option<&crate::send::ColdLidScope>,
    ) -> (bool, Option<MigrationCachePublish>) {
        let guard = self.device_topology.lock_registry().await;
        if !self.cold_lid_scope_valid(scope) {
            return (false, None);
        }
        let backend = self.persistence_manager.backend();

        match backend.get_devices(pn).await {
            Ok(Some(mut record)) => {
                info!(
                    "Migrating device registry entry from PN {} to LID {} ({} devices)",
                    wacore_binary::jid::ObservedJid::from(pn),
                    wacore_binary::jid::ObservedJid::from(lid),
                    record.devices.len()
                );

                // A verified LID response can publish before this detached
                // migration obtains the registry guard. Do not revive an older
                // PN snapshot over that newer record; prefer canonical on ties.
                // Only the durable canonical row can win here. A
                // cache-only LID projection carries no durable type,
                // so pairing it with a preserved LID type would strand
                // a mismatched roster and type together for good.
                let canonical = match backend.get_devices(lid).await {
                    Ok(current) => current,
                    Err(error) => {
                        warn!(
                            "Failed to check canonical device registry during migration: {error}"
                        );
                        return (false, None);
                    }
                };
                let mut canonical_won = false;
                if let Some(current) = &canonical
                    && !current.devices.is_empty()
                    && (record.devices.is_empty() || migration_canonical_wins(current, &record))
                {
                    if backend.supports_device_account_types() {
                        let pn_type = match backend.get_device_account_type(pn).await {
                            Ok(value) => value,
                            Err(error) => {
                                warn!(
                                    "Failed to read PN account type during migration: {}",
                                    store_error_classification(&error)
                                );
                                return (false, None);
                            }
                        };
                        let lid_type = match backend.get_device_account_type(lid).await {
                            Ok(value) => value,
                            Err(error) => {
                                warn!(
                                    "Failed to read LID account type during migration: {}",
                                    store_error_classification(&error)
                                );
                                return (false, None);
                            }
                        };
                        if pn_type.is_some() && lid_type.is_some() && pn_type != lid_type {
                            let lookup = UserLookupKeys::PnOnly { user: pn.into() };
                            if let Err(error) = self
                                .merge_cleanup_orphans_with_lookup(
                                    &Jid::pn(pn),
                                    &lookup,
                                    &mut record,
                                )
                                .await
                            {
                                warn!(
                                    "Failed to enumerate PN companion orphans during migration: {error}"
                                );
                                return (false, None);
                            }
                            if !self.cold_lid_scope_valid(scope) {
                                return (false, None);
                            }
                            let companions: Vec<u16> = record
                                .devices
                                .iter()
                                .map(|device| device.device_id())
                                .filter(|id| *id != 0)
                                .collect();
                            for device_id in &companions {
                                if let Err(error) = self
                                    .delete_sender_key_rows_for_lookup(&lookup, *device_id)
                                    .await
                                {
                                    warn!(
                                        "Failed to retire PN companion marks during migration: {}",
                                        store_error_classification(&error)
                                    );
                                    return (false, None);
                                }
                            }
                            self.delete_sessions_for_lookup_unflushed(&lookup, &companions)
                                .await;
                            if let Err(error) = maintenance.flush().await {
                                warn!(
                                    "Failed to persist PN companion retirement during migration: {error}"
                                );
                                return (false, None);
                            }
                        }
                    }
                    record = current.clone();
                    canonical_won = true;
                }
                record.user = Arc::from(lid);

                // The winning row carries its own epoch type. A PN win
                // stores the PN type, or clears when PN carried none.
                // A canonical win preserves the type already stored
                // under LID.
                let pn_type = if canonical_won || !backend.supports_device_account_types() {
                    None
                } else {
                    match backend.get_device_account_type(pn).await {
                        Ok(value) => Some(value),
                        Err(error) => {
                            warn!(
                                "Failed to read PN account type during migration: {}",
                                store_error_classification(&error)
                            );
                            return (false, None);
                        }
                    }
                };
                let update = match pn_type {
                    None => wacore::store::traits::DeviceAccountTypeUpdate::Preserve,
                    Some(Some(value)) => {
                        wacore::store::traits::DeviceAccountTypeUpdate::Store(value)
                    }
                    Some(None) => wacore::store::traits::DeviceAccountTypeUpdate::Clear,
                };
                // A PN win carrying a different type than the LID row
                // it replaces is an account-type change for the
                // canonical account: companions only the LID roster
                // held retire before the new type commits, or their
                // sessions and sender-key marks outlive the epoch
                // that authorized them. Failure leaves the move
                // pending for the next discovery retry.
                if let Some(winning_type) = pn_type
                    && let Some(current) = &canonical
                    && !current.devices.is_empty()
                {
                    match backend.get_device_account_type(lid).await {
                        Ok(Some(stored_type)) if Some(stored_type) != winning_type => {
                            let lookup = UserLookupKeys::PnWithLid {
                                lid: lid.into(),
                                pn: pn.into(),
                            };
                            // Orphaned LID companions the roster no
                            // longer names still hold sessions and
                            // marks from the old epoch; enumerate
                            // Signal state so they retire too.
                            let mut cleanup_record = current.clone();
                            if let Err(error) = self
                                .merge_cleanup_orphans_with_lookup(
                                    &Jid::lid(lid),
                                    &lookup,
                                    &mut cleanup_record,
                                )
                                .await
                            {
                                warn!(
                                    "Failed to enumerate LID companion orphans during migration: {error}"
                                );
                                return (false, None);
                            }
                            let companions: Vec<u16> = cleanup_record
                                .devices
                                .iter()
                                .map(|device| device.device_id())
                                .filter(|device_id| *device_id != 0)
                                .collect();
                            for device_id in &companions {
                                if let Err(error) = self
                                    .delete_sender_key_rows_for_lookup(&lookup, *device_id)
                                    .await
                                {
                                    warn!(
                                        "Failed to retire LID companion marks during migration: {}",
                                        store_error_classification(&error)
                                    );
                                    return (false, None);
                                }
                            }
                            self.delete_sessions_for_lookup_unflushed(&lookup, &companions)
                                .await;
                            if let Err(error) = maintenance.flush().await {
                                warn!(
                                    "Failed to persist LID companion retirement during migration: {error}"
                                );
                                return (false, None);
                            }
                        }
                        Ok(_) => {}
                        Err(error) => {
                            warn!(
                                "Failed to read LID account type during migration: {}",
                                store_error_classification(&error)
                            );
                            return (false, None);
                        }
                    }
                }

                // Preserve routes through the plain writer, as in
                // the guarded writer: adapters without typed storage
                // reject the typed call before writing, which would
                // strand the PN row on every retry.
                if !self.cold_lid_scope_valid(scope) {
                    return (false, None);
                }
                let write_result = match update {
                    wacore::store::traits::DeviceAccountTypeUpdate::Preserve => {
                        backend.update_device_list(record.clone()).await
                    }
                    other => {
                        backend
                            .update_device_list_with_account_type(record.clone(), other)
                            .await
                    }
                };
                let write_result =
                    write_result.map(|delta| self.dispatch_device_registry_delta(delta));
                if write_result.is_err() || !self.cold_lid_scope_valid(scope) {
                    if let Err(e) = &write_result {
                        warn!("Failed to migrate device registry to LID: {}", e);
                    }
                    if self.device_registry_cache.is_custom() {
                        return (
                            false,
                            Some(MigrationCachePublish {
                                canonical_user: Arc::clone(&record.user),
                                lid: lid.to_owned(),
                                pn: pn.to_owned(),
                            }),
                        );
                    }
                    self.device_registry_cache
                        .invalidate_batch(&guard, &[pn, lid])
                        .await;
                    return (false, None);
                }

                if self.device_registry_cache.is_custom() {
                    // The durable move is committed. Record the
                    // publication boundary under Registry and finish
                    // the PN row delete here, then defer every cache
                    // effect to the caller. The custom set and delete
                    // callbacks run only after maintenance and both
                    // guards are released, because a host callback may
                    // await drain permits for a signal flush or
                    // Mapping for a mapping learn.
                    self.device_topology.record_registry(&guard, [lid, pn]);
                    if !self.cold_lid_scope_valid(scope) {
                        return (
                            false,
                            Some(MigrationCachePublish {
                                canonical_user: Arc::clone(&record.user),
                                lid: lid.to_owned(),
                                pn: pn.to_owned(),
                            }),
                        );
                    }
                    let delete_failed = if let Err(e) = backend
                        .delete_devices(pn)
                        .await
                        .map(|delta| self.dispatch_device_registry_delta(delta))
                    {
                        warn!("Failed to delete PN-keyed device row during LID migration: {e}");
                        true
                    } else {
                        false
                    };
                    return (
                        !delete_failed,
                        Some(MigrationCachePublish {
                            canonical_user: Arc::clone(&record.user),
                            lid: lid.to_owned(),
                            pn: pn.to_owned(),
                        }),
                    );
                }

                if self
                    .device_registry_cache
                    .try_insert(
                        &guard,
                        Arc::clone(&record.user),
                        Arc::new(record),
                        [lid, pn],
                    )
                    .await
                    .is_err()
                {
                    // The durable LID row landed but its cache write
                    // did not: evict the stale canonical entry so it
                    // cannot shadow the committed roster, and record
                    // both aliases once.
                    let _ = self.device_registry_cache.try_evict(lid).await;
                    self.device_topology.record_registry(&guard, [lid, pn]);
                }

                // Drop the PN-keyed row in both cache and DB. Invalidate
                // twice (before + after delete) so a concurrent reader can't
                // resurrect the cache from the DB row between the two calls.
                // Always run the second invalidate; even if delete fails, the
                // cache may carry resurrected data that shouldn't stick.
                self.device_registry_cache.invalidate(&guard, pn).await;
                if !self.cold_lid_scope_valid(scope) {
                    return (false, None);
                }
                let delete_failed = if let Err(e) = backend
                    .delete_devices(pn)
                    .await
                    .map(|delta| self.dispatch_device_registry_delta(delta))
                {
                    warn!("Failed to delete PN-keyed device row during LID migration: {e}");
                    true
                } else {
                    false
                };
                self.device_registry_cache.invalidate(&guard, pn).await;
                if delete_failed {
                    return (false, None);
                }
            }
            Ok(None) => {}
            Err(e) => {
                warn!("Failed to check for PN device registry entry: {}", e);
                return (false, None);
            }
        }
        (true, None)
    }

    /// Deferred cache effects for a custom-cache migration. Runs with
    /// maintenance and both guards released, after the durable move
    /// committed under them. Mirrors the confirmation phase of
    /// [`Self::publish_record_custom_phased`]: sample evidence and
    /// read the freshest durable row under a short Registry hold,
    /// write it outside the guards, then invalidate instead of
    /// leaving the snapshot in front when a competing writer bumped
    /// either alias during the callbacks.
    async fn publish_migration_cache(&self, plan: &MigrationCachePublish) {
        let backend = self.persistence_manager.backend();
        let members = MemberIndex::from_users([plan.lid.as_str(), plan.pn.as_str()]);
        let (generation, watermark, row) = {
            let guard = self.device_topology.lock_registry().await;
            let generation = self.device_topology.current();
            let watermark = crate::cache_store::suppression_watermark();
            let row = backend.get_devices(&plan.lid).await;
            drop(guard);
            (generation, watermark, row)
        };
        match row {
            Ok(Some(row)) => {
                self.device_registry_cache
                    .insert_published_with_watermark(
                        Arc::clone(&plan.canonical_user),
                        Arc::new(row),
                        [plan.lid.as_str(), plan.pn.as_str()],
                        watermark,
                    )
                    .await;
            }
            Ok(None) => {
                self.device_registry_cache
                    .invalidate_published_with_watermark(&plan.lid, watermark)
                    .await;
            }
            Err(error) => {
                warn!(
                    "device registry migration cache confirmation read failed for {}: {}",
                    wacore_binary::jid::ObservedJid::from(plan.lid.as_str()),
                    store_error_classification(&error)
                );
                self.device_registry_cache
                    .invalidate_published(&plan.lid)
                    .await;
            }
        }
        if self
            .device_topology
            .touch_count_since(generation, &members)
            .is_none_or(|count| count > 1)
        {
            self.device_registry_cache
                .invalidate_published(&plan.canonical_user)
                .await;
        }
        self.device_registry_cache
            .invalidate_published(&plan.pn)
            .await;
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::lid_pn_cache::LearningSource;
    use crate::test_utils::{create_test_client_with_failing_http, wait_for_lock_waiter};
    use std::sync::Arc;

    #[tokio::test]
    async fn partial_device_registry_batch_emits_each_committed_row_once_across_retry() {
        use crate::store::release::tests::ProbeBackend;
        use crate::test_utils::{TestEventCollector, create_test_client_with_backend};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wacore::store::traits::{DeviceInfo, DeviceListRecord, DeviceRegistryChange};
        use wacore::types::events::Event;

        let (mut backend, _) = ProbeBackend::new();
        let limit = Arc::new(AtomicUsize::new(1));
        backend.fail_device_lists_after_limit = Some(Arc::clone(&limit));
        let client = create_test_client_with_backend(Arc::new(backend)).await;
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());
        let users = ["12025550121", "12025550122"];
        let changes = || {
            collector
                .events()
                .into_iter()
                .flat_map(|event| {
                    let Event::DeviceRegistryChanged(delta) = event.as_ref() else {
                        return Vec::new();
                    };
                    delta
                        .changes
                        .iter()
                        .filter_map(|change| match change {
                            DeviceRegistryChange::Stored { record, .. } => {
                                Some((Arc::clone(&record.user), record.timestamp))
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        for timestamp in [1, 2] {
            let records: Vec<_> = users
                .into_iter()
                .map(|user| DeviceListRecord {
                    user: user.into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp,
                    phash: None,
                    raw_id: None,
                })
                .collect();
            limit.store(1, Ordering::SeqCst);
            assert!(client.update_device_lists(records.clone()).await.is_err());
            assert_eq!(changes().last(), Some(&(users[0].into(), timestamp)));
            assert_eq!(changes().len(), (timestamp as usize * 2) - 1);
            limit.store(2, Ordering::SeqCst);
            client.update_device_lists(records).await.unwrap();
            assert_eq!(changes().last(), Some(&(users[1].into(), timestamp)));
            assert_eq!(changes().len(), timestamp as usize * 2);
        }
    }

    pub(super) async fn create_test_client() -> Arc<Client> {
        create_test_client_with_failing_http("device_registry").await
    }

    async fn setup_lid_pn(client: &Arc<Client>, lid: &str, pn: &str) {
        use crate::lid_pn_cache::LidPnEntry;
        let entry = LidPnEntry::new(lid.to_string(), pn.to_string(), LearningSource::Usync);
        client.lid_pn_cache.add(&entry).await;
    }

    pub(super) async fn setup_device_record(client: &Arc<Client>, user: &str, device_ids: &[u16]) {
        let record = wacore::store::traits::DeviceListRecord {
            user: user.into(),
            devices: device_ids
                .iter()
                .map(|&id| wacore::store::traits::DeviceInfo::new(id, None))
                .collect(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client
            .device_registry_cache
            .raw_insert_for_tests(user.into(), Arc::new(record))
            .await;
    }

    #[test]
    fn successful_positions_partitions_sorted_failure_runs() {
        let collect = |total: usize, failed: &[usize]| -> Vec<usize> {
            Client::successful_positions(total, failed).collect()
        };
        assert_eq!(collect(0, &[]), Vec::<usize>::new());
        assert_eq!(collect(4, &[]), vec![0, 1, 2, 3]);
        assert_eq!(collect(4, &[0, 1, 2, 3]), Vec::<usize>::new());
        assert_eq!(collect(6, &[0, 2, 4]), vec![1, 3, 5]);
        assert_eq!(collect(6, &[1, 3, 5]), vec![0, 2, 4]);
        assert_eq!(collect(7, &[2, 3, 4]), vec![0, 1, 5, 6]);
        assert_eq!(collect(5, &[4]), vec![0, 1, 2, 3]);
        assert_eq!(collect(5, &[0]), vec![1, 2, 3, 4]);
    }

    /// In-memory custom registry store with controllable callback completion.
    pub(super) struct ParkableRegistryStore {
        rows: std::sync::Mutex<HashMap<(String, String), Vec<u8>>>,
        pub(super) armed: std::sync::atomic::AtomicBool,
        pub(super) park_get: std::sync::atomic::AtomicBool,
        fail_set: std::sync::atomic::AtomicBool,
        pub(super) fail_delete: std::sync::atomic::AtomicBool,
        entered: async_channel::Sender<usize>,
        release: async_channel::Receiver<()>,
    }

    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl wacore::store::cache::CacheStore for ParkableRegistryStore {
        async fn get(
            &self,
            namespace: &str,
            key: &str,
        ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
            let row = self
                .rows
                .lock()
                .unwrap()
                .get(&(namespace.into(), key.into()))
                .cloned();
            if row.is_some() && self.park_get.load(std::sync::atomic::Ordering::Acquire) {
                self.entered.send(1).await.unwrap();
                self.release.recv().await.unwrap();
            }
            Ok(row)
        }

        async fn set(
            &self,
            namespace: &str,
            key: &str,
            value: &[u8],
            _: Option<std::time::Duration>,
        ) -> crate::cache_store::CacheResult<()> {
            if self.fail_set.load(std::sync::atomic::Ordering::Acquire) {
                return Err(std::io::Error::other("synthetic cache set failure").into());
            }
            if self.armed.load(std::sync::atomic::Ordering::Acquire) {
                self.entered.send(1).await.unwrap();
                self.release.recv().await.unwrap();
            }
            self.rows
                .lock()
                .unwrap()
                .insert((namespace.into(), key.into()), value.to_vec());
            Ok(())
        }

        async fn delete(&self, namespace: &str, key: &str) -> crate::cache_store::CacheResult<()> {
            if self.fail_delete.load(std::sync::atomic::Ordering::Acquire) {
                return Err(std::io::Error::other("synthetic cache delete failure").into());
            }
            self.rows
                .lock()
                .unwrap()
                .remove(&(namespace.into(), key.into()));
            Ok(())
        }

        async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
            self.rows
                .lock()
                .unwrap()
                .retain(|(stored, _), _| stored != namespace);
            Ok(())
        }
    }

    pub(super) fn parkable_store() -> (
        Arc<ParkableRegistryStore>,
        async_channel::Receiver<usize>,
        async_channel::Sender<()>,
    ) {
        let (entered, entered_rx) = async_channel::unbounded();
        let (release_tx, release_rx) = async_channel::unbounded();
        (
            Arc::new(ParkableRegistryStore {
                rows: std::sync::Mutex::new(HashMap::new()),
                armed: std::sync::atomic::AtomicBool::new(false),
                park_get: std::sync::atomic::AtomicBool::new(false),
                fail_set: std::sync::atomic::AtomicBool::new(false),
                fail_delete: std::sync::atomic::AtomicBool::new(false),
                entered,
                release: release_rx,
            }),
            entered_rx,
            release_tx,
        )
    }

    pub(super) async fn custom_cache_client(
        backend: Arc<dyn wacore::store::traits::Backend>,
        store: Arc<ParkableRegistryStore>,
    ) -> Arc<Client> {
        use crate::cache_config::{CacheConfig, CacheStores};
        let config = CacheConfig::default().with_cache_stores(CacheStores {
            device_registry_cache: Some(store),
            ..Default::default()
        });
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_runtime_and_config(
                backend,
                Arc::new(crate::runtime_impl::TokioRuntime),
                config,
            )
            .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client
    }

    #[tokio::test]
    async fn registry_batch_prefers_lid_and_uses_pn_when_lid_has_no_devices() {
        let client = create_test_client().await;
        let lid = "100000000000007";
        let pn = "15550103177";
        setup_lid_pn(&client, lid, pn).await;
        setup_device_record(&client, pn, &[0, 7]).await;

        for (lid_devices, expected) in [(&[0, 3][..], 3), (&[][..], 7)] {
            setup_device_record(&client, lid, lid_devices).await;
            let (devices, missing) = client
                .get_devices_from_registry_batch(vec![Jid::lid(lid)])
                .await;
            assert!(missing.is_empty());
            assert_eq!(
                devices,
                [Jid::lid_device(lid, 0), Jid::lid_device(lid, expected)]
            );
        }
    }

    #[tokio::test]
    async fn server_aware_probe_resolves_both_namespaces() {
        let client = create_test_client().await;
        let pn = "5511999990000";
        let lid = "100000000000001";
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
            .await
            .expect("mapping should persist");
        setup_device_record(&client, pn, &[0, 7]).await;

        let via_pn = client
            .get_devices_from_registry(&Jid::pn(pn))
            .await
            .expect("PN jid must resolve via pn->lid probe");
        assert_eq!(via_pn.len(), 2);
        let via_lid = client
            .get_devices_from_registry(&Jid::lid(lid))
            .await
            .expect("LID jid must resolve via lid->pn probe");
        assert_eq!(via_lid.len(), 2);

        // Unmapped PN still resolves through its own key.
        let bare = "5511888880000";
        setup_device_record(&client, bare, &[0]).await;
        assert!(
            client
                .get_devices_from_registry(&Jid::pn(bare))
                .await
                .is_some(),
            "unmapped PN must resolve via its own record"
        );
    }

    #[tokio::test]
    async fn supersession_allocations_stay_flat_for_more_devices_of_the_same_accounts() {
        use futures::FutureExt as _;

        let client = create_test_client().await;
        // Force the heap-backed representation that a normal LID can use on 32-bit targets.
        let digits = "1".repeat(size_of::<String>() + 1);
        let lid = Jid::lid(digits.as_str());
        let phone = Jid::pn(digits.as_str());
        let measure = |count: u16| {
            let mut cached: Vec<_> = (0..count)
                .flat_map(|id| [lid.with_device(id), phone.with_device(id)])
                .collect();
            let fetched: Vec<_> = (0..count)
                .map(|id| lid.with_device_hosting(id, id != 0))
                .collect();
            let (heap, result) = crate::test_alloc::heap_sample(|| {
                client
                    .remove_superseded_cached_devices(&mut cached, &fetched)
                    .now_or_never()
            });
            result.expect("uncontended local lookups finish in one poll");
            assert_eq!(cached.len(), usize::from(count));
            assert!(cached.iter().all(|device| device.server == Server::Pn));
            heap.allocations
        };
        measure(1);
        let single = measure(1);
        assert_eq!(measure(64), single);
    }

    #[tokio::test]
    async fn supersession_keeps_the_current_phone_when_a_lid_mapping_is_stale() {
        let client = create_test_client().await;
        let phone = Jid::pn("12025550131");
        let old = Jid::lid("100000000000131");
        let current = Jid::lid("100000000000132");
        for (time, lid) in [(1, &old), (2, &current)] {
            client
                .lid_pn_cache
                .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                    lid.user.to_string(),
                    phone.user.to_string(),
                    time,
                    LearningSource::Usync,
                ))
                .await;
        }
        assert_eq!(
            client
                .lid_pn_cache
                .get_phone_number_compact(&old.user)
                .await
                .as_ref(),
            Some(&phone.user)
        );
        let live = [
            phone.with_device(1),
            phone.with_device_hosting(2, true),
            current.with_device(3),
        ];
        let mut cached = live.to_vec();
        cached.push(old.with_device(4));
        client
            .remove_superseded_cached_devices(&mut cached, &[old.with_device_hosting(5, true)])
            .await;
        assert_eq!(cached, live);
        client
            .remove_superseded_cached_devices(&mut cached, &[current.with_device(6)])
            .await;
        assert!(cached.is_empty());
    }

    /// An unmapped PN fetch refreshes only the PN family for its digits. An
    /// unrelated LID account with the same digits keeps its cached devices.
    /// The mirror case holds for an unmapped LID fetch.
    #[tokio::test]
    async fn remove_superseded_unrelated_pn_and_lid_with_equal_digits_keep_each_other() {
        let client = create_test_client().await;
        let digits = "15550109999";
        let pn_cached = [
            Jid::pn(digits).with_device(5),
            Jid::new(digits, Server::Hosted).with_device(6),
            Jid::lid(digits).with_device(7),
            Jid::new(digits, Server::HostedLid).with_device(8),
        ];

        let mut cached = pn_cached.clone().into_iter().collect::<Vec<_>>();
        client
            .remove_superseded_cached_devices(&mut cached, &[Jid::pn(digits).with_device(0)])
            .await;
        assert_eq!(
            cached,
            [pn_cached[2].clone(), pn_cached[3].clone()],
            "a PN fetch removes PN and Hosted rows for its digits only"
        );

        let mut cached = pn_cached.into_iter().collect::<Vec<_>>();
        client
            .remove_superseded_cached_devices(&mut cached, &[Jid::lid(digits).with_device(0)])
            .await;
        assert_eq!(
            cached,
            [
                Jid::pn(digits).with_device(5),
                Jid::new(digits, Server::Hosted).with_device(6),
            ],
            "a LID fetch removes LID and HostedLid rows for its digits only"
        );
    }

    /// A hosted fetch must not borrow an alias proof from the other family.
    /// Its digits can equal a known LID or a known PN of an unrelated
    /// account. Only a mapping in its own family direction crosses over.
    #[tokio::test]
    async fn remove_superseded_hosted_does_not_cross_an_unrelated_mapping_on_equal_digits() {
        let client = create_test_client().await;
        // The LID digits below belong to an unrelated account mapped to
        // 15550107777. A Hosted device reads those digits as a phone number.
        let shared_lid_digits = "100000000000077";
        let unrelated_pn = "15550107777";
        setup_lid_pn(&client, shared_lid_digits, unrelated_pn).await;
        // The PN digits below belong to an unrelated account mapped to
        // 100000000000066. A HostedLid device reads those digits as a LID.
        let shared_pn_digits = "15550106666";
        let unrelated_lid = "100000000000066";
        setup_lid_pn(&client, unrelated_lid, shared_pn_digits).await;

        let mut cached = [
            Jid::pn(shared_lid_digits).with_device(5),
            Jid::new(shared_lid_digits, Server::Hosted).with_device(6),
            Jid::lid(shared_lid_digits).with_device(7),
            Jid::new(shared_lid_digits, Server::HostedLid).with_device(8),
            Jid::pn(unrelated_pn).with_device(9),
            Jid::new(unrelated_pn, Server::Hosted).with_device(10),
        ]
        .into_iter()
        .collect::<Vec<_>>();
        client
            .remove_superseded_cached_devices(
                &mut cached,
                &[Jid::new(shared_lid_digits, Server::Hosted).with_device(2)],
            )
            .await;
        assert_eq!(
            cached,
            [
                Jid::lid(shared_lid_digits).with_device(7),
                Jid::new(shared_lid_digits, Server::HostedLid).with_device(8),
                Jid::pn(unrelated_pn).with_device(9),
                Jid::new(unrelated_pn, Server::Hosted).with_device(10),
            ],
            "a Hosted fetch crosses only a PN to LID proof for its own digits"
        );

        let mut cached = [
            Jid::lid(shared_pn_digits).with_device(5),
            Jid::new(shared_pn_digits, Server::HostedLid).with_device(6),
            Jid::pn(shared_pn_digits).with_device(7),
            Jid::new(shared_pn_digits, Server::Hosted).with_device(8),
            Jid::lid(unrelated_lid).with_device(9),
            Jid::new(unrelated_lid, Server::HostedLid).with_device(10),
        ]
        .into_iter()
        .collect::<Vec<_>>();
        client
            .remove_superseded_cached_devices(
                &mut cached,
                &[Jid::new(shared_pn_digits, Server::HostedLid).with_device(2)],
            )
            .await;
        assert_eq!(
            cached,
            [
                Jid::pn(shared_pn_digits).with_device(7),
                Jid::new(shared_pn_digits, Server::Hosted).with_device(8),
                Jid::lid(unrelated_lid).with_device(9),
                Jid::new(unrelated_lid, Server::HostedLid).with_device(10),
            ],
            "a HostedLid fetch crosses only a LID to PN proof for its own digits"
        );
    }

    /// A remapped PN keeps a stale reverse row for its old LID. Absorbing
    /// that old LID must prune only the old LID family. It must not prune
    /// the PN family through the stale reverse row, because the PN now
    /// resolves to a different LID. The reciprocal pair control prunes
    /// both families as before.
    #[tokio::test]
    async fn remove_superseded_stale_reverse_row_keeps_current_pn_family() {
        let client = create_test_client().await;
        let pn_digits = "15550108881";
        let pn = Jid::pn(pn_digits);
        let new_lid = Jid::lid("100000000000881");
        let old_lid = Jid::lid("100000000000882");
        setup_lid_pn(&client, &old_lid.user, pn_digits).await;
        setup_lid_pn(&client, &new_lid.user, pn_digits).await;
        assert_eq!(
            client.device_list_identity_alias(&pn).await,
            Some(new_lid.clone())
        );
        assert_eq!(
            client.device_list_identity_alias(&old_lid).await,
            Some(pn.clone())
        );

        let mut cached = [
            pn.with_device(5),
            Jid::new(pn_digits, Server::Hosted).with_device(6),
            old_lid.with_device(7),
            old_lid.with_device_hosting(8, true),
            new_lid.with_device(9),
            new_lid.with_device_hosting(10, true),
        ]
        .into_iter()
        .collect::<Vec<_>>();
        client
            .remove_superseded_cached_devices(&mut cached, &[old_lid.with_device(0)])
            .await;
        assert_eq!(
            cached,
            [
                pn.with_device(5),
                Jid::new(pn_digits, Server::Hosted).with_device(6),
                new_lid.with_device(9),
                new_lid.with_device_hosting(10, true),
            ],
            "absorbing the stale LID prunes only its own family"
        );

        let control_pn_digits = "15550108882";
        let control_pn = Jid::pn(control_pn_digits);
        let control_lid = Jid::lid("100000000000883");
        setup_lid_pn(&client, &control_lid.user, control_pn_digits).await;
        let mut cached = [
            control_pn.with_device(5),
            Jid::new(control_pn_digits, Server::Hosted).with_device(6),
            control_lid.with_device(7),
            control_lid.with_device_hosting(8, true),
            pn.with_device(3),
        ]
        .into_iter()
        .collect::<Vec<_>>();
        client
            .remove_superseded_cached_devices(&mut cached, &[control_lid.with_device(0)])
            .await;
        assert_eq!(
            cached,
            [pn.with_device(3)],
            "a reciprocal LID fetch still prunes the PN family"
        );

        let mut cached = [
            control_pn.with_device(5),
            Jid::new(control_pn_digits, Server::Hosted).with_device(6),
            control_lid.with_device(7),
            control_lid.with_device_hosting(8, true),
            pn.with_device(3),
        ]
        .into_iter()
        .collect::<Vec<_>>();
        client
            .remove_superseded_cached_devices(&mut cached, &[control_pn.with_device(0)])
            .await;
        assert_eq!(
            cached,
            [pn.with_device(3)],
            "a reciprocal PN fetch still prunes the LID family"
        );
    }

    /// Issue #2388: a LID-mode group whose roster still carries a PN-addressed
    /// participant (never migrated, or a stale roster snapshot) resolves that
    /// member's devices in the PN namespace. The group map cannot convert
    /// them without a LID↔PN pair, so they used to ride the fan-out under
    /// `addressing_mode="lid"` and the server nacked every send with 421,
    /// however fresh the group query was. WA Web drops such devices
    /// (`filterIncorrectlyAddressedDevices` in `WAWebSendGroupMsgJob`).
    #[tokio::test]
    async fn lid_group_resolve_excludes_unconvertible_pn_devices() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let own_lid = Jid::lid("100000000000009");
        let member_lid = Jid::lid("100000000000010");
        let legacy_pn = Jid::pn("15550103099");
        setup_device_record(&client, &own_lid.user, &[0]).await;
        setup_device_record(&client, &member_lid.user, &[0, 3]).await;
        setup_device_record(&client, &legacy_pn.user, &[0, 2]).await;

        let info = GroupRoutingInfo::new(
            vec![own_lid.clone(), member_lid.clone(), legacy_pn.clone()],
            AddressingMode::Lid,
        );
        let devices = client
            .resolve_group_devices_uncached(
                &info,
                &own_lid,
                crate::cache::Freshness::CachePreferred,
            )
            .await
            .expect("resolve should succeed")
            .devices()
            .to_vec();

        assert!(
            devices.iter().all(|d| d.server.is_lid_family()),
            "LID-mode fan-out must carry only LID-family devices, got {devices:?}"
        );
        assert_eq!(
            device_ids_of(&devices, &member_lid.user),
            vec![0, 3],
            "mapped LID member keeps every device"
        );
        assert!(
            devices.iter().all(|d| d.user != legacy_pn.user),
            "unconvertible PN member must be dropped, not emitted PN-addressed"
        );
    }

    /// Same roster shape, but the PN member's LID is known to the global
    /// mapping cache (just not in the group's own map): WA Web normalizes
    /// through its contact alternate (`toAddressingModeFactory`) before
    /// filtering, so the member keeps its devices under the LID identity.
    #[tokio::test]
    async fn lid_group_resolve_converts_pn_devices_via_global_mapping() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let own_lid = Jid::lid("100000000000019");
        let legacy_lid_user = "100000000000020";
        let legacy_pn = Jid::pn("15550103198");
        setup_lid_pn(&client, legacy_lid_user, &legacy_pn.user).await;
        setup_device_record(&client, &own_lid.user, &[0]).await;
        setup_device_record(&client, &legacy_pn.user, &[0, 4]).await;

        let info = GroupRoutingInfo::new(
            vec![own_lid.clone(), legacy_pn.clone()],
            AddressingMode::Lid,
        );
        let devices = client
            .resolve_group_devices_uncached(
                &info,
                &own_lid,
                crate::cache::Freshness::CachePreferred,
            )
            .await
            .expect("resolve should succeed")
            .devices()
            .to_vec();

        assert!(
            devices.iter().all(|d| d.server.is_lid_family()),
            "converted fan-out must stay LID-family, got {devices:?}"
        );
        assert_eq!(
            device_ids_of(&devices, legacy_lid_user),
            vec![0, 4],
            "globally mapped PN member converts to its LID devices"
        );
    }

    /// Symmetric guard for PN-mode groups: a stray LID-addressed participant
    /// must not ride a PN fan-out either.
    #[tokio::test]
    async fn pn_group_resolve_excludes_unconvertible_lid_devices() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let own_pn = Jid::pn("15550103201");
        let member_pn = Jid::pn("15550103202");
        let stray_lid = Jid::lid("100000000000030");
        setup_device_record(&client, &own_pn.user, &[0, 2]).await;
        setup_device_record(&client, &member_pn.user, &[0, 6]).await;
        setup_device_record(&client, &stray_lid.user, &[0, 1]).await;

        let info = GroupRoutingInfo::new(
            vec![member_pn.clone(), stray_lid.clone()],
            AddressingMode::Pn,
        );
        let devices = client
            .resolve_group_devices_uncached(&info, &own_pn, crate::cache::Freshness::CachePreferred)
            .await
            .expect("resolve should succeed")
            .devices()
            .to_vec();

        assert!(
            devices.iter().all(|d| !d.server.is_lid_family()),
            "PN-mode fan-out must carry no LID-family devices, got {devices:?}"
        );
        assert_eq!(device_ids_of(&devices, &member_pn.user), vec![0, 6]);
        assert_eq!(device_ids_of(&devices, &own_pn.user), vec![0, 2]);
        assert!(devices.iter().all(|d| d.user != stray_lid.user));
    }

    /// A PN-mode roster member behind a stale reverse row must not convert:
    /// its phone number now belongs to a newer LID, so converting would
    /// re-derive that newer account for this member's devices. A reciprocal
    /// pair still converts and keeps its devices.
    #[tokio::test]
    async fn pn_group_resolve_drops_devices_behind_a_stale_reverse_mapping() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let own_pn = Jid::pn("15550103211");
        let reciprocal_lid_user = "100000000000040";
        let reciprocal_pn = Jid::pn("15550103212");
        let stale_lid_user = "100000000000041";
        let remapped_lid_user = "100000000000042";
        let stale_pn = Jid::pn("15550103213");
        setup_lid_pn(&client, reciprocal_lid_user, &reciprocal_pn.user).await;
        setup_lid_pn(&client, stale_lid_user, &stale_pn.user).await;
        setup_lid_pn(&client, remapped_lid_user, &stale_pn.user).await;
        setup_device_record(&client, &own_pn.user, &[0]).await;
        setup_device_record(&client, reciprocal_lid_user, &[0, 6]).await;
        setup_device_record(&client, stale_lid_user, &[0, 1]).await;

        let info = GroupRoutingInfo::new(
            vec![
                own_pn.clone(),
                Jid::lid(reciprocal_lid_user),
                Jid::lid(stale_lid_user),
            ],
            AddressingMode::Pn,
        );
        let devices = client
            .resolve_group_devices_uncached(&info, &own_pn, crate::cache::Freshness::CachePreferred)
            .await
            .expect("resolve should succeed")
            .devices()
            .to_vec();

        assert!(
            devices.iter().all(|d| !d.server.is_lid_family()),
            "PN-mode fan-out must carry no LID-family devices, got {devices:?}"
        );
        assert_eq!(
            device_ids_of(&devices, &reciprocal_pn.user),
            vec![0, 6],
            "reciprocal LID member converts to its PN devices"
        );
        assert!(
            devices
                .iter()
                .all(|d| d.user != stale_pn.user && d.user != stale_lid_user),
            "stale reverse mapping must not convert the member to the remapped phone number"
        );
    }

    #[tokio::test]
    async fn group_devices_maintenance_reclaims_only_unowned_snapshots() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let group: Jid = "120363000000000042@g.us".parse().expect("group jid");
        let own = Jid::pn("15550100000");
        setup_device_record(&client, &own.user, &[0, 5]).await;
        let info = Arc::new(GroupRoutingInfo::new(vec![own.clone()], AddressingMode::Pn));
        let group_cache = client.get_group_cache();
        group_cache.insert(group.clone(), Arc::clone(&info)).await;
        let devices = client
            .resolve_group_devices_memoized(&group, &info, &own)
            .await
            .expect("resolve should succeed");

        group_cache.invalidate(&group).await;
        client.run_cache_maintenance().await;
        let repeat = client
            .resolve_group_devices_memoized(&group, &info, &own)
            .await
            .expect("resolve should still hit");
        assert!(Arc::ptr_eq(&devices, &repeat));

        drop(info);
        client.run_cache_maintenance().await;
        assert!(client.group_devices_memo.get(&group).await.is_none());
        assert_eq!(devices.devices().len(), repeat.devices().len());
    }

    #[tokio::test]
    async fn group_device_memo_observes_topology_write_while_lookup_waits() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let group: Jid = "120363000000000042@g.us".parse().unwrap();
        let own = Jid::pn("15550103021");
        let member = Jid::pn("15550103022");
        setup_device_record(&client, &own.user, &[0]).await;
        setup_device_record(&client, &member.user, &[0, 3]).await;
        let info = Arc::new(GroupRoutingInfo::new(
            vec![own.clone(), member.clone()],
            AddressingMode::Pn,
        ));
        client
            .resolve_group_devices_memoized(&group, &info, &own)
            .await
            .unwrap();

        let (locked, entered) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let locker = client.clone();
        let cache_key = group.clone();
        let runtime = tokio::runtime::Handle::current();
        let writer = tokio::task::spawn_blocking(move || {
            runtime.block_on(
                locker
                    .group_devices_memo
                    .upsert_with_by_ref(&cache_key, move |_| {
                        locked.send(()).unwrap();
                        wait.recv_timeout(std::time::Duration::from_secs(5))
                            .unwrap();
                        (None, ())
                    }),
            );
        });
        entered.await.unwrap();

        let mut resolve =
            std::pin::pin!(client.resolve_group_devices_memoized(&group, &info, &own));
        assert!(futures::poll!(resolve.as_mut()).is_pending());
        publish_device_record(&client, &member.user, &[0, 7]).await;
        release.send(()).unwrap();
        writer.await.unwrap();

        let fresh = resolve.await.unwrap();
        assert_eq!(device_ids_of(fresh.devices(), &member.user), vec![0, 7]);
    }

    /// Locks the three validity gates of the group-devices memo: a repeat
    /// resolve with the same GroupRoutingInfo Arc + generation is a memo hit (proved
    /// by serving a raw cache change STALE), any topology bump recomputes,
    /// and a refreshed GroupRoutingInfo (new Arc, same content) recomputes.
    #[tokio::test]
    async fn group_devices_memo_hits_and_invalidates() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let group: Jid = "120363000000000042@g.us".parse().expect("group jid");
        let user_a = "5511999990001";
        let user_b = "5511999990002";
        setup_device_record(&client, user_a, &[0, 5]).await;
        setup_device_record(&client, user_b, &[0]).await;

        let group_info = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn(user_a), Jid::pn(user_b)],
            AddressingMode::Pn,
        ));

        let first = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve should succeed");
        assert_eq!(first.devices().len(), 3, "0+5 for A, 0 for B");

        // Raw cache write WITHOUT a topology bump: the memo must keep serving
        // the snapshot (this is what proves the repeat call was a hit and not
        // a silent recompute).
        setup_device_record(&client, user_a, &[0]).await;
        let stale = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve should succeed");
        assert!(
            Arc::ptr_eq(&stale, &first),
            "same Arc + same generation must be a memo hit"
        );

        // A topology change touching a MEMBER invalidates and the recompute
        // sees the new record.
        client.device_topology.record([user_a]);
        let fresh = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve should succeed");
        assert_eq!(
            fresh.devices().len(),
            2,
            "post-bump resolve must see the raw change"
        );

        // A refreshed GroupRoutingInfo (new Arc, identical content) must recompute
        // even with an unchanged generation.
        setup_device_record(&client, user_b, &[0, 9]).await;
        let refreshed_info = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn(user_a), Jid::pn(user_b)],
            AddressingMode::Pn,
        ));
        let after_refresh = client
            .resolve_group_devices_memoized(
                &group,
                &refreshed_info,
                &refreshed_info.participants[0],
            )
            .await
            .expect("resolve should succeed");
        assert_eq!(
            after_refresh.devices().len(),
            3,
            "a new GroupRoutingInfo Arc must invalidate the memo by identity"
        );
    }

    /// Locks the scoped invalidation: changes touching only OTHER groups'
    /// users re-stamp the memo (still a hit), a member's change recomputes,
    /// and the doubt fallbacks (global event, log overflow) recompute.
    #[tokio::test]
    async fn group_devices_memo_scoped_invalidation() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let group: Jid = "120363000000000077@g.us".parse().expect("group jid");
        let user_a = "5511999990011";
        setup_device_record(&client, user_a, &[0, 5]).await;
        let group_info = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn(user_a)],
            AddressingMode::Pn,
        ));

        let first = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve");
        assert_eq!(first.devices().len(), 2);

        // Raw change (not recorded) + changes touching only a NON-member:
        // the memo must re-stamp and keep serving the snapshot.
        setup_device_record(&client, user_a, &[0]).await;
        client.device_topology.record(["5511000000001"]);
        client.device_topology.record(["5511000000002"]);
        let stale = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve");
        assert!(
            Arc::ptr_eq(&stale, &first),
            "non-member changes must re-stamp, not recompute"
        );

        // A member's change recomputes and sees the raw change.
        client.device_topology.record([user_a]);
        let fresh = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve");
        assert_eq!(fresh.devices().len(), 1, "member change must recompute");

        // Global events (mapping cache clear, warm-up) poison the fast path.
        setup_device_record(&client, user_a, &[0, 5, 9]).await;
        client.device_topology.record_global();
        let after_global = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve");
        assert_eq!(
            after_global.devices().len(),
            3,
            "global event must recompute"
        );

        // Log overflow past the memo's stamp: cannot prove cleanliness,
        // must recompute. One change wider than the whole log is the
        // cheapest way to overflow it.
        setup_device_record(&client, user_a, &[0]).await;
        let flood: Vec<String> = (0..=crate::client::device_topology::TOPOLOGY_LOG_CAPACITY)
            .map(|i| format!("5511{i:09}"))
            .collect();
        client
            .device_topology
            .record(flood.iter().map(String::as_str));
        let after_overflow = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve");
        assert_eq!(
            after_overflow.devices().len(),
            1,
            "log overflow must recompute"
        );
    }

    /// A mapping add for a member (logged under BOTH its LID and PN keys)
    /// must invalidate even when the group only knows one namespace.
    #[tokio::test]
    async fn group_devices_memo_invalidated_by_member_mapping_change() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let group: Jid = "120363000000000078@g.us".parse().expect("group jid");
        let pn = "5511999990012";
        setup_device_record(&client, pn, &[0]).await;
        let group_info = Arc::new(GroupRoutingInfo::new(vec![Jid::pn(pn)], AddressingMode::Pn));

        let first = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve");
        assert_eq!(first.devices().len(), 1);

        // Raw change, then learn a LID mapping for the member: the add logs
        // (lid, pn) and the memo's member set carries the PN, so it must
        // recompute even though the group never saw the LID.
        setup_device_record(&client, pn, &[0, 7]).await;
        client
            .add_lid_pn_mapping("100000000000077", pn, LearningSource::Usync)
            .await
            .expect("mapping");
        let fresh = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve");
        assert_eq!(
            fresh.devices().len(),
            2,
            "a member's mapping change must invalidate the memo"
        );
    }

    /// Review fix: a server group snapshot that omits self used to be
    /// rebuilt by ensure_self_in_group on every send (fresh Arc), making the
    /// memo permanently miss. Keying off the pre-ensure Arc and appending
    /// self inside the derivation keeps the identity stable.
    #[tokio::test]
    async fn memo_hits_when_self_missing_from_group_snapshot() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let group: Jid = "120363000000000080@g.us".parse().expect("group jid");
        let member = "5511999990014";
        let own = Jid::pn("5511999990015");
        setup_device_record(&client, member, &[0]).await;
        setup_device_record(&client, "5511999990015", &[0, 3]).await;

        // Self deliberately absent from the snapshot.
        let group_info = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn(member)],
            AddressingMode::Pn,
        ));

        let first = client
            .resolve_group_devices_memoized(&group, &group_info, &own)
            .await
            .expect("resolve");
        assert_eq!(
            first.devices().len(),
            3,
            "member device + own's two devices"
        );

        let second = client
            .resolve_group_devices_memoized(&group, &group_info, &own)
            .await
            .expect("resolve");
        assert!(
            Arc::ptr_eq(&first, &second),
            "a self-missing group snapshot must still produce memo hits"
        );
    }

    /// Codex P2 regression: a PN-addressed group's memo only knows the PN
    /// side of a member when the cached GroupRoutingInfo carries no LID map, but a
    /// later usync update can arrive keyed by the LID (canonical == original).
    /// The write must record every lookup alias so the memo recomputes
    /// instead of re-stamping stale.
    #[tokio::test]
    async fn lid_keyed_update_invalidates_pn_group_memo() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = create_test_client().await;
        let group: Jid = "120363000000000079@g.us".parse().expect("group jid");
        let pn = "5511999990013";
        let lid = "100000000000079";

        // Mapping known BEFORE the memo: the canonical record lives under the
        // LID, while the group only references the member by PN.
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
            .await
            .expect("mapping");
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: pn.into(),
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .expect("seed record");

        let group_info = Arc::new(GroupRoutingInfo::new(vec![Jid::pn(pn)], AddressingMode::Pn));
        let first = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve");
        assert_eq!(first.devices().len(), 1);

        // The update arrives keyed by the LID: canonical == original == LID,
        // so without the alias rule only the LID would be recorded and the
        // PN-only member set would re-stamp the stale snapshot.
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: lid.into(),
                devices: [
                    wacore::store::traits::DeviceInfo::new(0, None),
                    wacore::store::traits::DeviceInfo::new(11, None),
                ]
                .into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .expect("LID-keyed update");

        let fresh = client
            .resolve_group_devices_memoized(&group, &group_info, &group_info.participants[0])
            .await
            .expect("resolve");
        assert_eq!(
            fresh.devices().len(),
            2,
            "a LID-keyed update for a member must invalidate the PN group's memo"
        );
    }

    /// Locks the invariant that every device-topology write path bumps the
    /// generation. patch_device_add/patch_device_remove funnel their writes
    /// through update_device_list, so the funnel is what is asserted.
    #[tokio::test]
    async fn topology_mutators_bump_the_generation() {
        let client = create_test_client().await;
        let current_gen = |c: &Arc<Client>| c.device_topology.current();

        let before = current_gen(&client);
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: "5511999990003".into(),
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .expect("update_device_list");
        assert!(
            current_gen(&client) > before,
            "update_device_list must bump"
        );

        let before = current_gen(&client);
        client
            .update_device_lists(vec![wacore::store::traits::DeviceListRecord {
                user: "5511999990004".into(),
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            }])
            .await
            .expect("update_device_lists");
        assert!(
            current_gen(&client) > before,
            "update_device_lists must bump"
        );

        let before = current_gen(&client);
        client.invalidate_device_cache("5511999990003").await;
        assert!(
            current_gen(&client) > before,
            "invalidate_device_cache must bump"
        );

        let before = current_gen(&client);
        client
            .add_lid_pn_mapping("100000000000042", "5511999990004", LearningSource::Usync)
            .await
            .expect("mapping should persist");
        assert!(
            current_gen(&client) > before,
            "add_lid_pn_mapping must bump"
        );

        // Learn the real pair first, then seed a legacy PN row directly:
        // canonicalized update_device_list would already store it under LID.
        client
            .add_lid_pn_mapping("100000000000043", "5511999990005", LearningSource::Usync)
            .await
            .unwrap();
        client
            .persistence_manager
            .backend()
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: "5511999990005".into(),
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .expect("seed PN-keyed record");
        let before = current_gen(&client);
        client
            .migrate_device_registry_on_lid_discovery("5511999990005", "100000000000043")
            .await;
        assert!(
            current_gen(&client) > before,
            "migrate_device_registry_on_lid_discovery must bump"
        );
    }

    #[tokio::test]
    async fn warm_registry_hit_shares_arc_not_deep_clone() {
        let client = create_test_client().await;
        setup_device_record(&client, "15551112222", &[1, 2]).await;

        let a = client
            .device_registry_cache
            .get("15551112222")
            .await
            .expect("warm hit");
        let b = client
            .device_registry_cache
            .get("15551112222")
            .await
            .expect("warm hit");

        // A warm registry hit returns a refcount bump of the same allocation, not a deep copy.
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.devices.len(), 2);
    }

    #[tokio::test]
    async fn test_resolve_to_canonical_key_unknown_user() {
        let client = create_test_client().await;
        let result = client.resolve_to_canonical_key("15551234567").await;
        assert_eq!(result, "15551234567");
    }

    #[tokio::test]
    async fn test_resolve_to_canonical_key_with_lid_mapping() {
        let client = create_test_client().await;
        let lid = "100000000000001";
        let pn = "15551234567";

        setup_lid_pn(&client, lid, pn).await;

        // PN should resolve to LID
        let result = client.resolve_to_canonical_key(pn).await;
        assert_eq!(result, lid);

        // LID should stay as LID
        let result = client.resolve_to_canonical_key(lid).await;
        assert_eq!(result, lid);
    }

    #[tokio::test]
    async fn test_get_lookup_keys_unknown_user() {
        let client = create_test_client().await;
        let keys = client.get_lookup_keys("15551234567").await;
        assert_eq!(keys, vec!["15551234567"]);
    }

    #[tokio::test]
    async fn test_get_lookup_keys_with_lid_mapping() {
        let client = create_test_client().await;
        let lid = "100000000000001";
        let pn = "15551234567";

        setup_lid_pn(&client, lid, pn).await;

        // Looking up by PN should return [LID, PN]
        let keys = client.get_lookup_keys(pn).await;
        assert_eq!(keys, vec![lid.to_string(), pn.to_string()]);

        // Looking up by LID should return [LID, PN]
        let keys = client.get_lookup_keys(lid).await;
        assert_eq!(keys, vec![lid.to_string(), pn.to_string()]);
    }

    #[tokio::test]
    async fn test_15_digit_lid_handling() {
        let client = create_test_client().await;
        // Real example: 15-digit LID
        let lid = "100000000000001";
        let pn = "15551234567";

        assert_eq!(lid.len(), 15, "LID should be 15 digits");

        setup_lid_pn(&client, lid, pn).await;

        // 15-digit LID should be properly recognized via cache lookup
        let canonical = client.resolve_to_canonical_key(lid).await;
        assert_eq!(canonical, lid);

        let keys = client.get_lookup_keys(lid).await;
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], lid);
        assert_eq!(keys[1], pn);
    }

    #[tokio::test]
    async fn test_has_device_primary_always_exists() {
        let client = create_test_client().await;
        assert!(client.has_device("anyuser", 0).await);
    }

    #[tokio::test]
    async fn test_has_device_unknown_device() {
        let client = create_test_client().await;
        assert!(!client.has_device("15551234567", 5).await);
    }

    #[tokio::test]
    async fn test_has_device_with_cached_record() {
        let client = create_test_client().await;
        let lid = "100000000000001";
        let pn = "15551234567";

        setup_lid_pn(&client, lid, pn).await;
        setup_device_record(&client, lid, &[1]).await;

        // Device should be findable via both PN and LID (bidirectional lookup)
        assert!(client.has_device(pn, 1).await);
        assert!(client.has_device(lid, 1).await);
        // Non-existent device should return false
        assert!(!client.has_device(lid, 99).await);
    }

    /// has_device must iterate every lookup key: a record keyed under PN is found
    /// when queried by LID (the fallback key), and vice versa. Guards the
    /// borrowed-`all_keys()` iteration the churn fix preserves.
    #[tokio::test]
    async fn test_has_device_found_via_fallback_lookup_key() {
        let client = create_test_client().await;
        let lid = "100000000000009";
        let pn = "15559998888";

        setup_lid_pn(&client, lid, pn).await;
        setup_device_record(&client, pn, &[2]).await;

        assert!(
            client.has_device(lid, 2).await,
            "device keyed under PN must be found when queried by LID"
        );
        assert!(client.has_device(pn, 2).await);
        assert!(!client.has_device(lid, 77).await);
    }

    /// Test that invalidate_device_cache clears registry cache entries for
    /// all LID/PN aliases when called with either identifier.
    #[tokio::test]
    async fn test_invalidate_device_cache_uses_correct_jid_types() {
        let client = create_test_client().await;
        let lid = "100000000000001";
        let pn = "15551234567";

        setup_lid_pn(&client, lid, pn).await;
        setup_device_record(&client, lid, &[1]).await;

        assert!(client.device_registry_cache.get(lid).await.is_some());

        // Invalidate via PN — should clear LID entry too (bidirectional resolution)
        client.invalidate_device_cache(pn).await;
        assert!(
            client.device_registry_cache.get(lid).await.is_none(),
            "LID entry should be invalidated when called with PN"
        );

        // Re-insert and invalidate via LID
        setup_device_record(&client, lid, &[2]).await;

        client.invalidate_device_cache(lid).await;
        assert!(
            client.device_registry_cache.get(lid).await.is_none(),
            "LID entry should be invalidated when called with LID"
        );
    }

    /// Test that invalidate_device_cache handles unknown users (no LID-PN mapping).
    #[tokio::test]
    async fn test_invalidate_device_cache_unknown_user_invalidates_both_types() {
        let client = create_test_client().await;
        let unknown_user = "100000000000999";

        setup_device_record(&client, unknown_user, &[1]).await;

        assert!(
            client
                .device_registry_cache
                .get(unknown_user)
                .await
                .is_some()
        );

        client.invalidate_device_cache(unknown_user).await;
        assert!(
            client
                .device_registry_cache
                .get(unknown_user)
                .await
                .is_none(),
            "Unknown user entry should be invalidated"
        );
    }

    // ── Granular patch tests ──────────────────────────────────────────────

    fn make_device_element(
        device_id: u16,
        key_index: Option<u32>,
    ) -> wacore::stanza::devices::DeviceElement {
        wacore::stanza::devices::DeviceElement {
            jid: Jid {
                user: "15551234567".into(),
                server: Server::Pn,
                device: device_id,
                ..Default::default()
            },
            key_index,
            lid: None,
        }
    }

    #[tokio::test]
    async fn unsigned_device_add_cannot_mutate_the_registry() {
        let client = create_test_client().await;
        let user = "15551234567";
        setup_device_record(&client, user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &Jid::pn(user)).await;
        let device = make_device_element(7, Some(7));
        client.patch_device_add(user, &device, None).await;
        let invalid = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(vec![0xff]),
        };
        client.patch_device_add(user, &device, Some(&invalid)).await;
        assert_eq!(
            client.load_device_record(user).await.unwrap().devices.len(),
            1
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn test_patch_device_add_to_existing_cache() {
        let client = create_test_client().await;

        // Pre-populate registry cache with device 0
        setup_device_record(&client, "15551234567", &[0]).await;

        // Patch: add device 3
        let elem = make_device_element(3, Some(5));
        crate::test_utils::signed_device_add(&client, "15551234567", &elem).await;

        let updated = client
            .device_registry_cache
            .get("15551234567")
            .await
            .unwrap();
        assert_eq!(updated.devices.len(), 2);
        assert!(updated.devices.iter().any(|d| d.device_id() == 3));
        let dev3 = updated.devices.iter().find(|d| d.device_id() == 3).unwrap();
        assert_eq!(dev3.key_index(), Some(5));
    }

    #[tokio::test]
    async fn test_patch_device_add_deduplicates() {
        let client = create_test_client().await;

        setup_device_record(&client, "15551234567", &[0, 3]).await;

        // Patch: add device 3 again — should refresh its namespace, not duplicate it.
        let mut elem = make_device_element(3, None);
        elem.jid.server = Server::Hosted;
        crate::test_utils::signed_device_add(&client, "15551234567", &elem).await;

        let updated = client
            .device_registry_cache
            .get("15551234567")
            .await
            .unwrap();
        assert_eq!(
            updated
                .devices
                .iter()
                .filter(|d| d.device_id() == 3)
                .count(),
            1
        );
        assert!(updated.devices.iter().any(|d| d.device_id() == 0));
        assert!(
            updated
                .devices
                .iter()
                .any(|d| d.device_id() == 3 && d.is_hosted())
        );
        assert_eq!(updated.devices.len(), 2);
    }

    #[tokio::test]
    async fn test_patch_device_add_noop_on_miss() {
        let client = create_test_client().await;

        // No pre-populated cache — patch should be a no-op
        let elem = make_device_element(3, None);
        crate::test_utils::signed_device_add(&client, "15551234567", &elem).await;

        assert!(
            client
                .device_registry_cache
                .get("15551234567")
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn test_patch_device_remove() {
        let client = create_test_client().await;

        setup_device_record(&client, "15551234567", &[0, 3]).await;

        client.patch_device_remove("15551234567", 3).await;

        let updated = client
            .device_registry_cache
            .get("15551234567")
            .await
            .unwrap();
        assert_eq!(updated.devices.len(), 1);
        assert_eq!(updated.devices[0].device_id(), 0);
    }

    #[tokio::test]
    async fn delete_sessions_covers_standard_and_hosted_user_namespaces() {
        use wacore::libsignal::protocol::SessionRecord;

        let client = create_test_client().await;
        let lid = "100000000000001";
        let pn = "15551234567";
        setup_lid_pn(&client, lid, pn).await;

        let addresses: Vec<_> = [
            Jid::new(pn, Server::Pn).with_device(5),
            Jid::new(lid, Server::Lid).with_device(5),
            Jid::new(pn, Server::Hosted).with_device(5),
            Jid::new(lid, Server::HostedLid).with_device(5),
        ]
        .iter()
        .flat_map(|jid| {
            let ordinary = wacore::types::jid::JidExt::to_protocol_address(jid);
            let status = wacore::types::jid::status_session_address(&ordinary);
            std::iter::once(ordinary).chain(status)
        })
        .collect();

        for address in &addresses {
            client.signal_cache.put_identity(address, &[7; 32]).await;
            client
                .signal_cache
                .put_session(address, SessionRecord::new_fresh())
                .await;
        }

        client.delete_sessions_for_devices(pn, &[5]).await;

        let snapshot = client.persistence_manager.get_device_snapshot();
        for address in addresses {
            assert!(
                client
                    .signal_cache
                    .get_identity(&address, &*snapshot.backend)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                !client
                    .signal_cache
                    .has_session(&address, &*snapshot.backend)
                    .await
                    .unwrap(),
                "session was not deleted for {}",
                address.as_str()
            );
        }
    }

    #[tokio::test]
    async fn delete_sender_key_rows_covers_standard_and_hosted_user_namespaces() {
        let client = create_test_client().await;
        let lid = "100000000000001";
        let pn = "15551234567";
        setup_lid_pn(&client, lid, pn).await;

        let removed_jids = [
            Jid::new(pn, Server::Pn).with_device(5).to_string(),
            Jid::new(lid, Server::Lid).with_device(5).to_string(),
            Jid::new(pn, Server::Hosted).with_device(5).to_string(),
            Jid::new(lid, Server::HostedLid).with_device(5).to_string(),
        ];
        let retained_jid = Jid::new(pn, Server::Hosted).with_device(6).to_string();
        let mut entries: Vec<_> = removed_jids
            .iter()
            .map(|jid| (jid.as_str(), true))
            .collect();
        entries.push((retained_jid.as_str(), true));

        let group = "120363000000000001@g.us";
        client
            .persistence_manager
            .set_sender_key_status(group, &entries)
            .await
            .unwrap();

        client
            .delete_sender_key_rows_for_device(pn, 5)
            .await
            .unwrap();

        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        for removed_jid in removed_jids {
            assert!(
                rows.iter().all(|(jid, _)| jid != &removed_jid),
                "sender-key row was not deleted for {removed_jid}"
            );
        }
        assert!(rows.iter().any(|(jid, _)| jid == &retained_jid));
    }

    #[tokio::test]
    async fn test_patch_device_update_key_index() {
        let client = create_test_client().await;

        // Pre-populate registry cache
        let record = wacore::store::traits::DeviceListRecord {
            user: "15551234567".into(),
            devices: [
                wacore::store::traits::DeviceInfo::new(0, None),
                wacore::store::traits::DeviceInfo::new(3, Some(1)),
            ]
            .into(),
            timestamp: 1000,
            phash: None,
            raw_id: None,
        };
        client
            .device_registry_cache
            .raw_insert_for_tests("15551234567".into(), Arc::new(record))
            .await;

        // Patch: update device 3 key_index to 5
        let elem = make_device_element(3, Some(5));
        client.patch_device_update("15551234567", &elem).await;

        let updated = client
            .device_registry_cache
            .get("15551234567")
            .await
            .unwrap();
        let dev3 = updated.devices.iter().find(|d| d.device_id() == 3).unwrap();
        assert_eq!(dev3.key_index(), Some(5));
    }

    #[tokio::test]
    async fn test_patch_device_update_propagates_typed_failure() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        for fail_method in [
            "get_device_account_type",
            "update_device_list_with_account_type",
        ] {
            let failing = Arc::new(AtomicBool::new(true));
            let (mut probe, _dropped) = ProbeBackend::new();
            probe.fail_before_method = Some((fail_method, failing));
            let (client, _transport) =
                crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
            let pn = "15551234567";
            let lid = "100000000000123";
            setup_lid_pn(&client, lid, pn).await;
            let record = wacore::store::traits::DeviceListRecord {
                user: pn.into(),
                devices: [
                    wacore::store::traits::DeviceInfo::new(0, None),
                    wacore::store::traits::DeviceInfo::new(3, Some(1)),
                ]
                .into(),
                timestamp: 1000,
                phash: None,
                raw_id: None,
            };
            client
                .persistence_manager
                .backend()
                .update_device_list(record)
                .await
                .unwrap();

            let elem = make_device_element(3, Some(5));
            assert!(
                !client.patch_device_update(pn, &elem).await,
                "a {fail_method} failure must not report the update applied"
            );
            let durable = client
                .persistence_manager
                .backend()
                .get_devices(pn)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                durable
                    .devices
                    .iter()
                    .find(|device| device.device_id() == 3)
                    .unwrap()
                    .key_index(),
                Some(1),
                "the durable row keeps the old key index after a failed update"
            );
            client.signal_shutdown_sync();
        }
        let _ = Ordering::SeqCst;
    }

    #[tokio::test]
    async fn test_patch_device_update_replay_carries_pn_type_and_cleans_alias() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("update_device_list_with_account_type", failing.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let pn = "15551234567";
        let lid = "100000000000123";
        setup_lid_pn(&client, lid, pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: None,
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();

        let elem = make_device_element(3, Some(5));
        failing.store(true, Ordering::SeqCst);
        assert!(
            !client.patch_device_update(pn, &elem).await,
            "the pre-commit typed failure withholds acknowledgement"
        );
        failing.store(false, Ordering::SeqCst);
        assert!(client.patch_device_update(pn, &elem).await);
        assert_eq!(
            backend.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED),
            "replay must carry the original PN type to the canonical row"
        );
        assert!(
            backend.get_devices(pn).await.unwrap().is_none(),
            "replay must clean the stale PN alias row"
        );
        let record = backend.get_devices(lid).await.unwrap().unwrap();
        assert_eq!(
            record
                .devices
                .iter()
                .find(|device| device.device_id() == 3)
                .unwrap()
                .key_index(),
            Some(5)
        );
        client.signal_shutdown_sync();
    }

    /// Legacy backends skip durable selection, so an existing-device
    /// Update used to publish with no base snapshot and the custom
    /// publication revalidation rejected it against the durable row.
    #[tokio::test]
    async fn legacy_backend_custom_cache_update_publishes_existing_device() {
        use crate::store::release::tests::ProbeBackend;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let (mut probe, _dropped) = ProbeBackend::new();
        probe.force_no_device_account_types = true;
        let (store, _entered, _release) = parkable_store();
        let client = custom_cache_client(Arc::new(probe), store).await;
        let pn = "15551234567";
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list(DeviceListRecord {
                user: pn.into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(1))].into(),
                timestamp: 1000,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        let elem = make_device_element(3, Some(5));
        assert!(
            client.patch_device_update(pn, &elem).await,
            "legacy durable base must let custom publication revalidate"
        );
        let durable = backend.get_devices(pn).await.unwrap().unwrap();
        assert_eq!(
            durable
                .devices
                .iter()
                .find(|device| device.device_id() == 3)
                .unwrap()
                .key_index(),
            Some(5)
        );
        client.signal_shutdown_sync();
    }

    /// A proposal whose durable write failed must never become the
    /// roster normal lookups read; the retry converges from durable.
    #[tokio::test]
    async fn failed_custom_update_proposal_never_becomes_cache_hit() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let failing = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("update_device_list_with_account_type", failing.clone()));
        let (store, _entered, _release) = parkable_store();
        let client = custom_cache_client(Arc::new(probe), store).await;
        let pn = "15551234567";
        let lid = "100000000000123";
        // The LID flip converts Preserve into a typed write, which is
        // the call the probe fails.
        setup_lid_pn(&client, lid, pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list(DeviceListRecord {
                user: pn.into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(1))].into(),
                timestamp: 1000,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        let elem = make_device_element(3, Some(5));
        assert!(!client.patch_device_update(pn, &elem).await);
        assert!(
            client.device_registry_cache.get(pn).await.is_none(),
            "the failed proposal must not be served from the cache"
        );
        let loaded = client
            .load_device_record_for_jid(&Jid::pn(pn))
            .await
            .unwrap();
        assert_eq!(
            loaded
                .devices
                .iter()
                .find(|device| device.device_id() == 3)
                .unwrap()
                .key_index(),
            Some(1),
            "lookups must fall back to the durable row, not the proposal"
        );

        failing.store(false, Ordering::SeqCst);
        assert!(client.patch_device_update(pn, &elem).await);
        let durable = backend.get_devices(lid).await.unwrap().unwrap();
        assert_eq!(
            durable
                .devices
                .iter()
                .find(|device| device.device_id() == 3)
                .unwrap()
                .key_index(),
            Some(5)
        );
        client.signal_shutdown_sync();
    }

    /// A flip that commits at LID but fails deleting the PN row must
    /// not leave either old cached alias row readable after the
    /// error. Normal lookups fall back to the committed row, and the
    /// retry converges once the backend and host failures clear.
    #[tokio::test]
    async fn failed_flip_delete_evicts_old_alias_caches_until_retry() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        for fail_cache_delete in [false, true] {
            let failing = Arc::new(AtomicBool::new(false));
            let (mut probe, _dropped) = ProbeBackend::new();
            probe.fail_before_method = Some(("delete_devices", failing.clone()));
            let (store, _entered, _release) = parkable_store();
            let client = custom_cache_client(Arc::new(probe), store.clone()).await;
            let pn = "15551234569";
            let lid = "100000000000169";
            setup_lid_pn(&client, lid, pn).await;
            let backend = client.persistence_manager.backend();
            let old_record = |user: &str| DeviceListRecord {
                user: user.into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(1))].into(),
                timestamp: 1000,
                phash: None,
                raw_id: None,
            };
            backend.update_device_list(old_record(pn)).await.unwrap();
            for user in [pn, lid] {
                client
                    .device_registry_cache
                    .raw_insert_for_tests(user.into(), Arc::new(old_record(user)))
                    .await;
            }
            assert!(
                client.device_registry_cache.get(pn).await.is_some(),
                "setup: the old PN roster is cached"
            );
            assert!(
                client.device_registry_cache.get(lid).await.is_some(),
                "setup: the old LID roster is cached"
            );

            failing.store(true, Ordering::SeqCst);
            if fail_cache_delete {
                store.fail_delete.store(true, Ordering::Release);
            }
            let elem = make_device_element(3, Some(5));
            assert!(
                !client.patch_device_update(pn, &elem).await,
                "the failed flip delete must withhold acknowledgement (fail_cache_delete={fail_cache_delete})"
            );
            assert!(
                backend.get_devices(lid).await.unwrap().is_some(),
                "setup: the flip commits at LID before the delete fails"
            );
            assert!(
                backend.get_devices(pn).await.unwrap().is_some(),
                "setup: the stale PN row survives the failed delete"
            );
            assert!(
                client.device_registry_cache.get(pn).await.is_none(),
                "no old PN cache row may be served after the uncertain write (fail_cache_delete={fail_cache_delete})"
            );
            assert!(
                client.device_registry_cache.get(lid).await.is_none(),
                "no old LID cache row may be served after the uncertain write (fail_cache_delete={fail_cache_delete})"
            );
            for jid in [Jid::pn(pn), Jid::lid(lid)] {
                let loaded = client.load_device_record_for_jid(&jid).await.unwrap();
                assert_eq!(
                    loaded
                        .devices
                        .iter()
                        .find(|device| device.device_id() == 3)
                        .unwrap()
                        .key_index(),
                    Some(5),
                    "normal lookup for {jid} must fall back to the committed LID row (fail_cache_delete={fail_cache_delete})"
                );
            }

            failing.store(false, Ordering::SeqCst);
            store.fail_delete.store(false, Ordering::Release);
            assert!(
                client.patch_device_update(pn, &elem).await,
                "the retry must converge once both failures clear (fail_cache_delete={fail_cache_delete})"
            );
            assert!(
                backend.get_devices(pn).await.unwrap().is_none(),
                "the retry must finish the owed PN deletion"
            );
            let cached = client.device_registry_cache.get(lid).await.unwrap();
            assert_eq!(
                cached
                    .devices
                    .iter()
                    .find(|device| device.device_id() == 3)
                    .unwrap()
                    .key_index(),
                Some(5),
                "the confirmed retry row is served from cache again"
            );
            client.signal_shutdown_sync();
        }
    }

    /// When a notification's cache set and the fallback eviction both
    /// fail, the old custom entry must stop being served until a
    /// confirmed replacement lands; reads fall back to durable.
    #[tokio::test]
    async fn failed_custom_set_and_evict_suppress_old_roster_until_confirmed() {
        use std::sync::atomic::Ordering;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let (probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        let (store, _entered, _release) = parkable_store();
        let client = custom_cache_client(Arc::new(probe), store.clone()).await;
        let pn = Jid::pn("15551234567");
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        let old = DeviceListRecord {
            user: pn.user.clone().into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(9, Some(9))].into(),
            timestamp: 100,
            phash: None,
            raw_id: Some(1),
        };
        backend.update_device_list(old.clone()).await.unwrap();
        client
            .device_registry_cache
            .raw_insert_for_tests(pn.user.clone().into(), Arc::new(old))
            .await;
        assert!(
            client
                .device_registry_cache
                .get(&pn.user)
                .await
                .is_some_and(|record| record.devices.iter().any(|d| d.device_id() == 9)),
            "setup: the old roster is cached"
        );

        store.fail_set.store(true, Ordering::Release);
        store.fail_delete.store(true, Ordering::Release);
        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(200);
        details.current_index = Some(9);
        details.valid_indexes = vec![7, 9];
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 200,
            signed_bytes: Some(
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
                .into_vec(),
            ),
        };
        let elem = make_device_element(7, Some(7));
        assert!(
            client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "the durable commit landed"
        );
        assert!(
            client.device_registry_cache.get(&pn.user).await.is_none(),
            "the old roster must not be served while its entry is unconfirmed"
        );
        let loaded = client.load_device_record_for_jid(&pn).await.unwrap();
        assert!(
            loaded.devices.iter().any(|d| d.device_id() == 7),
            "durable fallback serves the committed roster"
        );

        store.fail_set.store(false, Ordering::Release);
        store.fail_delete.store(false, Ordering::Release);
        let elem9 = make_device_element(9, Some(3));
        assert!(client.patch_device_update(&pn.user, &elem9).await);
        let cached = client
            .device_registry_cache
            .get(&pn.user)
            .await
            .expect("a confirmed replacement must be served again");
        assert_eq!(
            cached
                .devices
                .iter()
                .find(|device| device.device_id() == 9)
                .unwrap()
                .key_index(),
            Some(3)
        );
        client.signal_shutdown_sync();
    }

    /// When topology history is evicted while a custom confirmation
    /// set waits, the touch count is unprovable and the confirmation
    /// row must invalidate instead of staying in front of reads.
    #[tokio::test]
    async fn custom_confirmation_invalidates_when_topology_history_evicted() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let (probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        let (store, entered_rx, release_tx) = parkable_store();
        let client = custom_cache_client(Arc::new(probe), store.clone()).await;
        let pn = Jid::pn("15551234567");
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list(DeviceListRecord {
                user: pn.user.clone().into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: 100,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();

        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(200);
        details.current_index = Some(7);
        details.valid_indexes = vec![7];
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 200,
            signed_bytes: Some(
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
                .into_vec(),
            ),
        };
        let elem = make_device_element(7, Some(7));
        store
            .armed
            .store(true, std::sync::atomic::Ordering::Release);
        let client_add = client.clone();
        let pn_user = pn.user.clone();
        let mut task = tokio::spawn(async move {
            client_add
                .patch_device_add(&pn_user, &elem, Some(&info))
                .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("Add must park inside its cache confirmation")
            .unwrap();
        // Evict every generation at or before the confirmation sample.
        client.device_topology.record_global();
        release_tx.send(()).await.unwrap();
        let applied = tokio::time::timeout(std::time::Duration::from_secs(10), &mut task)
            .await
            .expect("Add must finish after release")
            .unwrap();
        assert!(applied, "the durable commit landed before the park");
        assert!(
            client.device_registry_cache.get(&pn.user).await.is_none(),
            "unprovable touch history must invalidate the confirmation row"
        );
        let loaded = client.load_device_record_for_jid(&pn).await.unwrap();
        assert!(
            loaded.devices.iter().any(|device| device.device_id() == 7),
            "durable fallback must serve the committed roster"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn warm_pn_cache_never_deletes_completed_lid_row_on_add() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = Jid::pn("15551234567");
        let lid = Jid::lid("100000000000123");
        setup_lid_pn(&client, &lid.user, &pn.user).await;
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        let devices: [DeviceInfo; 2] = [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))];
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.user.clone().into(),
                    devices: devices.into(),
                    timestamp: 200,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: lid.user.clone().into(),
                    devices: devices.into(),
                    timestamp: 300,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();
        client
            .device_registry_cache
            .raw_insert_for_tests(
                pn.user.clone().into(),
                Arc::new(DeviceListRecord {
                    user: pn.user.clone().into(),
                    devices: devices.into(),
                    timestamp: 200,
                    phash: None,
                    raw_id: Some(1),
                }),
            )
            .await;

        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(300);
        details.current_index = Some(1);
        details.valid_indexes = vec![7];
        details.account_type = Some(Type::HOSTED);
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 300,
            signed_bytes: Some(
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
                .into_vec(),
            ),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(7),
            key_index: Some(7),
            lid: None,
        };
        assert!(client.patch_device_add(&pn.user, &elem, Some(&info)).await);
        let lid_row = backend
            .get_devices(&lid.user)
            .await
            .unwrap()
            .expect("the completed canonical LID row must survive the Add");
        assert_eq!(lid_row.raw_id, Some(1));
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert!(
            backend.get_devices(&pn.user).await.unwrap().is_none(),
            "the stale PN row is the owed deletion"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn warm_pn_cache_never_deletes_completed_lid_row_on_update() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = "15551234567";
        let lid = "100000000000123";
        setup_lid_pn(&client, lid, pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(1))].into(),
                    timestamp: 200,
                    phash: None,
                    raw_id: None,
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: lid.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(1))].into(),
                    timestamp: 300,
                    phash: None,
                    raw_id: None,
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();
        client
            .device_registry_cache
            .raw_insert_for_tests(
                pn.into(),
                Arc::new(DeviceListRecord {
                    user: pn.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(1))].into(),
                    timestamp: 200,
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;

        let elem = make_device_element(3, Some(5));
        assert!(client.patch_device_update(pn, &elem).await);
        let lid_row = backend
            .get_devices(lid)
            .await
            .unwrap()
            .expect("the completed canonical LID row must survive the Update");
        assert_eq!(
            lid_row
                .devices
                .iter()
                .find(|device| device.device_id() == 3)
                .unwrap()
                .key_index(),
            Some(5)
        );
        assert_eq!(
            backend.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert!(backend.get_devices(pn).await.unwrap().is_none());
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn test_patch_device_add_updates_registry() {
        let client = create_test_client().await;

        // Pre-populate registry cache
        setup_device_record(&client, "15551234567", &[0]).await;

        // Patch: add device 3
        let elem = make_device_element(3, Some(2));
        crate::test_utils::signed_device_add(&client, "15551234567", &elem).await;

        let updated = client
            .device_registry_cache
            .get("15551234567")
            .await
            .unwrap();
        assert_eq!(updated.devices.len(), 2);
        let dev3 = updated.devices.iter().find(|d| d.device_id() == 3).unwrap();
        assert_eq!(dev3.key_index(), Some(2));
    }

    #[tokio::test]
    async fn hosted_companion_does_not_reclassify_primary_device() {
        let client = create_test_client().await;
        setup_device_record(&client, "15551234567", &[0]).await;

        let mut elem = make_device_element(3, Some(2));
        elem.jid.server = Server::Hosted;
        crate::test_utils::signed_device_add(&client, "15551234567", &elem).await;

        let updated = client
            .device_registry_cache
            .get("15551234567")
            .await
            .unwrap();
        assert!(
            updated
                .devices
                .iter()
                .any(|device| device.device_id() == 3 && device.is_hosted())
        );
        assert!(
            updated
                .devices
                .iter()
                .any(|device| device.device_id() == 0 && !device.is_hosted())
        );
    }

    async fn make_signed_key_index_bytes(
        client: &Client,
        user: &str,
        raw_id: u32,
        current_index: u32,
        valid_indexes: Vec<u32>,
        account_type: Option<waproto::whatsapp::ADVEncryptionType>,
    ) -> wacore::types::byte_roles::SignedKeyIndexBytes {
        crate::test_utils::seed_adv_primary(client, &Jid::pn(user)).await;
        crate::test_utils::seed_adv_primary(client, &Jid::new(user, Server::Hosted)).await;
        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(raw_id);
        details.timestamp = Some(100);
        details.current_index = Some(current_index);
        details.valid_indexes = valid_indexes;
        details.account_type = account_type;
        crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(&details))
    }

    fn record_with_raw_id(
        user: &str,
        device_ids: &[u16],
        raw_id: u32,
    ) -> wacore::store::traits::DeviceListRecord {
        wacore::store::traits::DeviceListRecord {
            user: user.into(),
            devices: device_ids
                .iter()
                .map(|&id| {
                    wacore::store::traits::DeviceInfo::new(id, if id == 0 { None } else { Some(7) })
                })
                .collect(),
            timestamp: 100,
            phash: None,
            raw_id: Some(raw_id),
        }
    }

    #[tokio::test]
    async fn signed_device_add_refreshes_existing_hosting_metadata() {
        let client = create_test_client().await;
        client
            .device_registry_cache
            .raw_insert_for_tests(
                "15551234567".into(),
                Arc::new(record_with_raw_id("15551234567", &[0, 5], 1)),
            )
            .await;

        let key_index_info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(
                make_signed_key_index_bytes(&client, "15551234567", 1, 0, vec![7], None)
                    .await
                    .into_vec(),
            ),
        };
        let mut elem = make_device_element(5, Some(7));
        elem.jid.server = Server::Hosted;
        client
            .patch_device_add("15551234567", &elem, Some(&key_index_info))
            .await;

        let updated = client
            .device_registry_cache
            .get("15551234567")
            .await
            .unwrap();
        assert_eq!(updated.devices.len(), 2);
        assert!(
            updated
                .devices
                .iter()
                .any(|device| device.device_id() == 5 && device.is_hosted())
        );
    }

    // A raw_id mismatch drops stale companions and rebuilds from the notification;
    // the primary (device 0) and its existing metadata must survive.
    #[tokio::test]
    async fn test_patch_device_add_raw_id_mismatch_preserves_primary() {
        let client = create_test_client().await;

        let mut record = record_with_raw_id("15551234567", &[0, 5], 1);
        record.edit_devices(|devices| {
            let primary = devices
                .iter_mut()
                .find(|device| device.device_id() == 0)
                .unwrap();
            *primary = primary.with_hosting(true);
        });

        client
            .device_registry_cache
            .raw_insert_for_tests("15551234567".into(), Arc::new(record))
            .await;

        // New raw_id (2) != stored (1) → clear + rebuild. Notified device 19 has a
        // valid key index, so the rebuilt list is the companion plus the primary.
        let signed = make_signed_key_index_bytes(&client, "15551234567", 2, 0, vec![7], None).await;
        let key_index_info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(signed.into_vec()),
        };
        let elem = make_device_element(19, Some(7));
        client
            .patch_device_add("15551234567", &elem, Some(&key_index_info))
            .await;

        let updated = client
            .device_registry_cache
            .get("15551234567")
            .await
            .unwrap();
        let dev0 = updated
            .devices
            .iter()
            .find(|d| d.device_id() == 0)
            .unwrap_or_else(|| {
                panic!(
                    "primary (device 0) must survive a raw_id mismatch clear, got {:?}",
                    updated.devices
                )
            });
        // The existing primary metadata is retained; it is not reconstructed from
        // the incoming companion's namespace.
        assert_eq!(dev0.key_index(), None);
        assert!(dev0.is_hosted());
        assert!(updated.devices.iter().any(|d| d.device_id() == 19));
        // Stale companion from the old identity is dropped by the clear.
        assert!(!updated.devices.iter().any(|d| d.device_id() == 5));
    }

    // Same mismatch but the notified device's key index is rejected, so the
    // rebuilt list would be empty without the primary re-seed. Guards the `[]`
    // record that otherwise leaves the user with zero devices.
    #[tokio::test]
    async fn test_patch_device_add_raw_id_mismatch_rejected_device_keeps_primary() {
        let client = create_test_client().await;

        client
            .device_registry_cache
            .raw_insert_for_tests(
                "15551234567".into(),
                Arc::new(record_with_raw_id("15551234567", &[0, 5], 1)),
            )
            .await;

        // current_index 10, empty valid set → notified key index 3 is invalid
        // (not in valid set, not > current_index), so no companion is added.
        let signed = make_signed_key_index_bytes(&client, "15551234567", 2, 10, vec![], None).await;
        let key_index_info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(signed.into_vec()),
        };
        let elem = make_device_element(19, Some(3));
        client
            .patch_device_add("15551234567", &elem, Some(&key_index_info))
            .await;

        let updated = client
            .device_registry_cache
            .get("15551234567")
            .await
            .unwrap();
        assert_eq!(
            updated.devices.len(),
            1,
            "expected only the primary, got {:?}",
            updated.devices
        );
        assert_eq!(updated.devices[0].device_id(), 0);
        assert_eq!(updated.devices[0].key_index(), None);
    }

    #[tokio::test]
    async fn typed_device_list_write_moves_account_type_to_canonical_key() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = "15550109999";
        let lid = "100000000000999";
        setup_lid_pn(&client, lid, pn).await;

        let guard = client.device_topology.lock_registry().await;
        let record = DeviceListRecord {
            user: pn.into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
            timestamp: 1000,
            phash: None,
            raw_id: Some(1),
        };
        client
            .update_device_list_guarded_with_account_type(
                record,
                wacore::store::traits::DeviceAccountTypeUpdate::Store(Type::HOSTED),
                &guard,
            )
            .await
            .unwrap();

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED),
            "the type must land under the canonical LID key"
        );
        assert_eq!(
            backend.get_device_account_type(pn).await.unwrap(),
            None,
            "the stale PN row and its type must be deleted on the flip"
        );
        assert!(backend.get_devices(lid).await.unwrap().is_some());

        let rewrite = DeviceListRecord {
            user: lid.into(),
            devices: [DeviceInfo::new(0, None)].into(),
            timestamp: 2000,
            phash: None,
            raw_id: Some(1),
        };
        client
            .update_device_list_guarded(rewrite, &guard)
            .await
            .unwrap();
        assert_eq!(
            backend.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED),
            "a plain guarded rewrite must preserve the stored type"
        );
    }

    #[tokio::test]
    async fn typed_batch_write_carries_types_and_flipped_preserve() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let backend = client.persistence_manager.backend();
        let pn_b = "15550106666";
        let lid_b = "100000000000666";
        let seeded_b = DeviceListRecord {
            user: pn_b.into(),
            devices: [DeviceInfo::new(0, None)].into(),
            timestamp: 1000,
            phash: None,
            raw_id: Some(2),
        };
        backend
            .update_device_list_with_account_type(
                seeded_b,
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        setup_lid_pn(&client, lid_b, pn_b).await;

        let guard = client.device_topology.lock_registry().await;
        let records = vec![
            DeviceListRecord {
                user: "15550105555".into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: 1000,
                phash: None,
                raw_id: Some(1),
            },
            DeviceListRecord {
                user: pn_b.into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(8, Some(3))].into(),
                timestamp: 2000,
                phash: None,
                raw_id: Some(2),
            },
        ];
        client
            .update_device_lists_guarded_with_account_types(
                records,
                vec![
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                    DeviceAccountTypeUpdate::Preserve,
                ],
                &guard,
            )
            .await
            .unwrap();
        drop(guard);

        assert_eq!(
            backend
                .get_device_account_type("15550105555")
                .await
                .unwrap(),
            Some(Type::HOSTED)
        );
        assert_eq!(
            backend.get_device_account_type(lid_b).await.unwrap(),
            Some(Type::E2EE),
            "Preserve on a flipped row must carry the original epoch type"
        );
        assert_eq!(backend.get_device_account_type(pn_b).await.unwrap(), None);
        let moved_b = backend.get_devices(lid_b).await.unwrap().unwrap();
        assert_eq!(moved_b.timestamp, 2000);
    }

    #[tokio::test]
    async fn typed_batch_count_mismatch_reports_counts_without_user() {
        use wacore::store::error::StoreError;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = create_test_client().await;
        let guard = client.device_topology.lock_registry().await;
        let user = "15550109999";
        let mismatch = client
            .update_device_lists_guarded_with_account_types(
                vec![DeviceListRecord {
                    user: user.into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: 1,
                    phash: None,
                    raw_id: Some(1),
                }],
                vec![],
                &guard,
            )
            .await
            .expect_err("a count mismatch must fail before writing");
        let StoreError::Validation(message) = mismatch else {
            panic!("a count mismatch must fail validation");
        };
        assert!(message.contains("records: 1"), "{message}");
        assert!(message.contains("updates: 0"), "{message}");
        assert!(
            !message.contains(user),
            "the error carries counts only, never user ids: {message}"
        );
    }

    #[tokio::test]
    async fn typed_write_backend_failure_keeps_cache_first_publication_without_backend_type() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::AtomicBool;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (mut probe, _dropped) = ProbeBackend::new();
        let failing = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("update_device_list_with_account_type", failing.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;

        let user = "15550107777";
        let record = DeviceListRecord {
            user: user.into(),
            devices: [DeviceInfo::new(0, None)].into(),
            timestamp: 1000,
            phash: None,
            raw_id: Some(1),
        };
        let guard = client.device_topology.lock_registry().await;
        let result = client
            .update_device_list_guarded_with_account_type(
                record.clone(),
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
                &guard,
            )
            .await;
        assert!(result.is_err(), "the injected backend failure must surface");
        drop(guard);

        // Cache-first publication is the existing contract. The
        // published row stays visible after the failed ACK, but no
        // backend row or type was committed for it to disagree with.
        assert_eq!(
            client
                .device_registry_cache
                .get(user)
                .await
                .unwrap()
                .timestamp,
            1000
        );
        let backend = client.persistence_manager.backend();
        assert!(backend.get_devices(user).await.unwrap().is_none());
        assert_eq!(backend.get_device_account_type(user).await.unwrap(), None);

        failing.store(false, std::sync::atomic::Ordering::SeqCst);
        let guard = client.device_topology.lock_registry().await;
        client
            .update_device_list_guarded_with_account_type(
                record,
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
                &guard,
            )
            .await
            .unwrap();
        drop(guard);
        assert!(client.device_registry_cache.get(user).await.is_some());
        assert_eq!(
            backend.get_device_account_type(user).await.unwrap(),
            Some(Type::HOSTED)
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn typed_write_failure_after_commit_keeps_published_row_coherent() {
        use crate::store::release::tests::ProbeBackend;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let user = "15550104444";
        let old = DeviceListRecord {
            user: user.into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
            timestamp: 1000,
            phash: None,
            raw_id: Some(1),
        };
        let new = DeviceListRecord {
            user: user.into(),
            devices: [DeviceInfo::new(0, None)].into(),
            timestamp: 2000,
            phash: None,
            raw_id: Some(1),
        };

        let (mut probe, _dropped) = ProbeBackend::new();
        probe
            .backend
            .update_device_list_with_account_type(
                old.clone(),
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        probe.fail_after_method = Some("update_device_list_with_account_type");
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        client
            .device_registry_cache
            .raw_insert_for_tests(user.into(), Arc::new(old))
            .await;

        let guard = client.device_topology.lock_registry().await;
        let result = client
            .update_device_list_guarded_with_account_type(
                new.clone(),
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
                &guard,
            )
            .await;
        assert!(result.is_err(), "the after-commit failure must surface");
        drop(guard);

        assert_eq!(
            client
                .device_registry_cache
                .get(user)
                .await
                .unwrap()
                .timestamp,
            2000,
            "the published row and the committed backend row agree here"
        );
        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(user).await.unwrap(),
            Some(Type::HOSTED),
            "the backend committed the new epoch before failing"
        );
        let loaded = client.load_device_record(user).await.unwrap();
        assert_eq!(loaded.timestamp, 2000);
        assert_eq!(
            loaded.raw_id,
            backend.get_devices(user).await.unwrap().unwrap().raw_id
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn plain_flip_without_source_row_preserves_canonical_type() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        // No PN source row, canonical LID row populated. Preserve must
        // keep the canonical type instead of clearing it.
        {
            let client = create_test_client().await;
            let pn = "15550103333";
            let lid = "100000000000333";
            let backend = client.persistence_manager.backend();
            backend
                .update_device_list_with_account_type(
                    DeviceListRecord {
                        user: lid.into(),
                        devices: [DeviceInfo::new(0, None)].into(),
                        timestamp: 1000,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                )
                .await
                .unwrap();
            setup_lid_pn(&client, lid, pn).await;
            let guard = client.device_topology.lock_registry().await;
            client
                .update_device_list_guarded(
                    DeviceListRecord {
                        user: pn.into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(5, Some(2))].into(),
                        timestamp: 2000,
                        phash: None,
                        raw_id: Some(1),
                    },
                    &guard,
                )
                .await
                .unwrap();
            drop(guard);
            assert_eq!(
                backend.get_device_account_type(lid).await.unwrap(),
                Some(Type::HOSTED),
                "no source row must not clear the canonical type"
            );
            assert_eq!(
                backend.get_devices(lid).await.unwrap().unwrap().timestamp,
                2000
            );
        }

        // Source PN row exists with unknown type. Preserve on the flip
        // replaces the canonical epoch and clears its type.
        {
            let client = create_test_client().await;
            let pn = "15550102222";
            let lid = "100000000000222";
            let backend = client.persistence_manager.backend();
            backend
                .update_device_list(DeviceListRecord {
                    user: pn.into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: 1000,
                    phash: None,
                    raw_id: Some(1),
                })
                .await
                .unwrap();
            backend
                .update_device_list_with_account_type(
                    DeviceListRecord {
                        user: lid.into(),
                        devices: [DeviceInfo::new(0, None)].into(),
                        timestamp: 1000,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                )
                .await
                .unwrap();
            setup_lid_pn(&client, lid, pn).await;
            let guard = client.device_topology.lock_registry().await;
            client
                .update_device_list_guarded(
                    DeviceListRecord {
                        user: pn.into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(6, Some(3))].into(),
                        timestamp: 2000,
                        phash: None,
                        raw_id: Some(1),
                    },
                    &guard,
                )
                .await
                .unwrap();
            drop(guard);
            assert_eq!(
                backend.get_device_account_type(lid).await.unwrap(),
                None,
                "an untyped source row clears the replaced canonical type"
            );
            assert_eq!(
                backend.get_devices(lid).await.unwrap().unwrap().timestamp,
                2000
            );
        }
    }

    #[tokio::test]
    async fn test_lid_migration_preserves_registry_cache() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = create_test_client().await;
        let pn = "15550000099";
        let lid = "100000000000099";

        // Store device list under PN in backend
        let record = DeviceListRecord {
            user: pn.into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(39, Some(25))].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client
            .persistence_manager
            .backend()
            .update_device_list(record)
            .await
            .unwrap();

        setup_lid_pn(&client, lid, pn).await;

        // Migrate
        client
            .migrate_device_registry_on_lid_discovery(pn, lid)
            .await;

        // LID entry should exist in registry cache
        let cached = client.device_registry_cache.get(lid).await;
        assert!(
            cached.is_some(),
            "LID key should be in registry cache after migration"
        );
        assert_eq!(cached.unwrap().devices.len(), 2);

        // PN entry should be gone
        let pn_cached = client.device_registry_cache.get(pn).await;
        assert!(
            pn_cached.is_none(),
            "PN key should be invalidated after migration"
        );

        // get_devices_from_registry should find devices via LID lookup
        let lid_jid = Jid::lid(lid);
        let devices = client.get_devices_from_registry(&lid_jid).await;
        assert!(devices.is_some(), "should resolve devices via LID");
        assert_eq!(devices.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn lid_discovery_moves_winning_pn_row_and_its_account_type() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        for pn_wins in [true, false] {
            let client = create_test_client().await;
            let pn = "15550108888";
            let lid = "100000000000888";
            let backend = client.persistence_manager.backend();
            let pn_record = DeviceListRecord {
                user: pn.into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                timestamp: if pn_wins { 2000 } else { 1000 },
                phash: None,
                raw_id: Some(4),
            };
            backend
                .update_device_list_with_account_type(
                    pn_record.clone(),
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                )
                .await
                .unwrap();
            if !pn_wins {
                let lid_record = DeviceListRecord {
                    user: lid.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(9, Some(2))].into(),
                    timestamp: 2000,
                    phash: None,
                    raw_id: Some(4),
                };
                backend
                    .update_device_list_with_account_type(
                        lid_record,
                        DeviceAccountTypeUpdate::Store(Type::E2EE),
                    )
                    .await
                    .unwrap();
            }

            setup_lid_pn(&client, lid, pn).await;
            client
                .migrate_device_registry_on_lid_discovery(pn, lid)
                .await;

            let moved = backend.get_devices(lid).await.unwrap().unwrap();
            assert_eq!(moved.raw_id, Some(4));
            if pn_wins {
                assert_eq!(moved.timestamp, 2000);
                assert!(moved.devices.iter().any(|d| d.device_id() == 7));
                assert_eq!(
                    backend.get_device_account_type(lid).await.unwrap(),
                    Some(Type::HOSTED),
                    "the PN epoch type must move with the winning PN row"
                );
            } else {
                assert_eq!(moved.timestamp, 2000);
                assert!(moved.devices.iter().any(|d| d.device_id() == 9));
                assert_eq!(
                    backend.get_device_account_type(lid).await.unwrap(),
                    Some(Type::E2EE),
                    "a stale PN row must not overwrite the newer LID type"
                );
            }
            assert!(backend.get_devices(pn).await.unwrap().is_none());
            assert_eq!(backend.get_device_account_type(pn).await.unwrap(), None);
        }
    }

    /// Regression: querying a LID-stored record by PN (and vice versa) must
    /// return device JIDs whose user part matches the *query* alias, not the
    /// storage key.
    #[tokio::test]
    async fn test_reconstruct_device_jids_uses_query_alias() {
        let client = create_test_client().await;
        let pn = "15550000088";
        let lid = "100000000000088";

        setup_device_record(&client, lid, &[5]).await;
        setup_lid_pn(&client, lid, pn).await;

        // Query by PN — should find the LID-stored record but return PN-typed JIDs
        let pn_jid = Jid::pn(pn);
        let devices = client
            .get_devices_from_registry(&pn_jid)
            .await
            .expect("should resolve LID record via PN alias");
        assert_eq!(devices.len(), 1);
        assert!(devices[0].is_pn(), "device JID should be PN-typed");
        assert_eq!(
            devices[0].user, pn,
            "device JID user should be the PN, not the LID"
        );
        assert_eq!(devices[0].device, 5);

        // Query by LID — should return LID-typed JIDs
        let lid_jid = Jid::lid(lid);
        let devices = client
            .get_devices_from_registry(&lid_jid)
            .await
            .expect("should resolve LID record via LID");
        assert_eq!(devices.len(), 1);
        assert!(devices[0].is_lid(), "device JID should be LID-typed");
        assert_eq!(devices[0].user, lid, "device JID user should be the LID");
    }

    /// `reconstruct_device_jids` used to skip persisted ids too wide for a
    /// JID's `u16` device field. A registry device id is now a `u16` itself,
    /// so there is no such record to skip; what rejects a blob claiming one is
    /// `DeviceInfo`'s deserializer, covered in `wacore::store::traits`.
    #[test]
    fn reconstruct_device_jids_carries_hosting_through() {
        let record = wacore::store::traits::DeviceListRecord {
            user: "13135550100".into(),
            devices: [wacore::store::traits::DeviceInfo::new(7, None).with_hosting(true)].into(),
            timestamp: 0,
            phash: None,
            raw_id: None,
        };

        assert_eq!(
            Client::reconstruct_device_jids(&Jid::pn("13135550100"), &record),
            vec![Jid::new("13135550100", Server::Hosted).with_device(7)]
        );
    }

    // A present-but-empty record must read as a miss (None), not Some([]). The
    // 1:1 send path reads get_devices_from_registry directly and only warms from
    // the network on None, so an empty Some would shadow that warmup and the
    // bare-JID fallback, leaving the corrupted row unhealed on the send path.
    #[tokio::test]
    async fn get_devices_from_registry_reads_empty_record_as_miss() {
        let client = create_test_client().await;
        let user = "15551234567";
        setup_device_record(&client, user, &[]).await;

        assert!(
            client
                .get_devices_from_registry(&Jid::pn(user))
                .await
                .is_none(),
            "an empty record must read as a miss, not Some([])"
        );
    }

    // ── DB-fallback tests for patch helpers ──────────────────────────────

    #[tokio::test]
    async fn test_patch_device_add_falls_back_to_db() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = create_test_client().await;

        // Seed backend DB directly (bypassing the in-process cache)
        let record = DeviceListRecord {
            user: "15551234567".into(),
            devices: [DeviceInfo::new(0, None)].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client
            .persistence_manager
            .backend()
            .update_device_list(record)
            .await
            .unwrap();

        // Moka cache is empty — old code would no-op here
        assert!(
            client
                .device_registry_cache
                .get("15551234567")
                .await
                .is_none()
        );

        let elem = make_device_element(3, Some(7));
        let (elem, signed) =
            crate::test_utils::signed_device_add_parts(&client, "15551234567", &elem).await;
        assert!(
            client
                .device_registry_cache
                .get("15551234567")
                .await
                .is_none(),
            "the fixture must not warm the cache the patch falls back from"
        );
        client
            .patch_device_add("15551234567", &elem, signed.as_ref())
            .await;

        // Verify patch was applied to DB (not silently dropped)
        let updated = client
            .persistence_manager
            .backend()
            .get_devices("15551234567")
            .await
            .unwrap()
            .expect("record should still exist in DB");
        assert_eq!(updated.devices.len(), 2);
        assert!(updated.devices.iter().any(|d| d.device_id() == 3));

        // Cache should be warm now too
        assert!(
            client
                .device_registry_cache
                .get("15551234567")
                .await
                .is_some()
        );
    }

    #[tokio::test]
    async fn test_patch_device_remove_falls_back_to_db() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = create_test_client().await;

        let record = DeviceListRecord {
            user: "15551234567".into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(5))].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client
            .persistence_manager
            .backend()
            .update_device_list(record)
            .await
            .unwrap();

        assert!(
            client
                .device_registry_cache
                .get("15551234567")
                .await
                .is_none()
        );

        client.patch_device_remove("15551234567", 3).await;

        let updated = client
            .persistence_manager
            .backend()
            .get_devices("15551234567")
            .await
            .unwrap()
            .expect("record should still exist");
        assert_eq!(updated.devices.len(), 1);
        assert_eq!(updated.devices[0].device_id(), 0);
    }

    // ── Sender key device cache: post-fix behavior ──────────────────────

    /// `device_has_key` returns `None` for unknown devices, so an added device
    /// naturally falls into `needs_skdm` on the next send without any cache wipe.
    #[tokio::test]
    async fn test_patch_device_add_keeps_cache_warm_new_device_seen_as_unknown() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;

        let client = create_test_client().await;
        setup_device_record(&client, "15551234567", &[0]).await;

        let group = "120363000000000001@g.us";
        let map =
            SenderKeyDeviceMap::from_db_rows(&[("15551234567:0@s.whatsapp.net".into(), true)]);
        client
            .sender_key_device_cache
            .get_or_init(group, async { Arc::new(map) })
            .await;

        let elem = make_device_element(3, Some(5));
        crate::test_utils::signed_device_add(&client, "15551234567", &elem).await;

        let warm = client
            .sender_key_device_cache
            .get_or_init(group, async {
                panic!("cache should still be warm — no global invalidation")
            })
            .await;
        assert_eq!(warm.device_has_key("15551234567", 0), Some(true));
        assert_eq!(warm.device_has_key("15551234567", 3), None);
    }

    #[tokio::test]
    async fn test_patch_device_add_no_invalidation_when_device_exists() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = create_test_client().await;

        // Pre-populate device registry with device 0 AND device 3
        let record = DeviceListRecord {
            user: "15551234567".into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(5))].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client
            .device_registry_cache
            .raw_insert_for_tests("15551234567".into(), Arc::new(record))
            .await;

        // Warm the sender key device cache
        let group = "120363000000000001@g.us";
        let map = SenderKeyDeviceMap::from_db_rows(&[
            ("15551234567:0@s.whatsapp.net".into(), true),
            ("15551234567:3@s.whatsapp.net".into(), true),
        ]);
        client
            .sender_key_device_cache
            .get_or_init(group, async { Arc::new(map) })
            .await;

        // Re-add device 3 (already exists) — should NOT invalidate cache
        let elem = make_device_element(3, Some(5));
        crate::test_utils::signed_device_add(&client, "15551234567", &elem).await;

        // Cache should still have the old entry
        let cached = client
            .sender_key_device_cache
            .get_or_init(group, async {
                panic!("init should not be called — cache should still be warm")
            })
            .await;
        assert!(!cached.is_empty(), "cache should still be warm");
    }

    /// On remove, the sender_key_devices DB row for the device is dropped
    /// (mirrors WA Web's `senderKey.delete(deviceJid)`). The next resolve sees
    /// the device gone from the registry and skips it, so no SKDM redistribution
    /// is needed for surviving devices.
    #[tokio::test]
    async fn test_patch_device_remove_clears_row_and_keeps_others_warm() {
        let client = create_test_client().await;
        setup_device_record(&client, "15551234567", &[0, 3]).await;

        let group = "120363000000000001@g.us";
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[
                    ("15551234567:0@s.whatsapp.net", true),
                    ("15551234567:3@s.whatsapp.net", true),
                ],
            )
            .await
            .unwrap();

        client.patch_device_remove("15551234567", 3).await;

        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(
            rows.iter()
                .any(|(j, _)| j == "15551234567:0@s.whatsapp.net")
        );
        assert!(
            !rows
                .iter()
                .any(|(j, _)| j == "15551234567:3@s.whatsapp.net")
        );
    }

    // ── LID↔PN zombie-path regression tests (PR #579) ───────────────────

    /// U1 — `update_device_list` deletes the stale DB row when the canonical
    /// key flips (e.g. the LID↔PN mapping is learned between two writes).
    /// Without this, the old PN-keyed row lingers and re-surfaces as a zombie
    /// through alias lookup, causing 406s on group sends.
    #[tokio::test]
    async fn test_update_device_list_canonical_flip_deletes_old_db_row() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = create_test_client().await;
        let pn = "15550000011";
        let lid = "100000000000011";
        let backend = client.persistence_manager.backend();

        // Legacy state: DB row stored under PN (mapping wasn't known yet).
        backend
            .update_device_list(DeviceListRecord {
                user: pn.into(),
                devices: [DeviceInfo::new(5, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        setup_lid_pn(&client, lid, pn).await;

        // New write: `update_device_list` with original_user = PN, canonical
        // now resolves to LID because the mapping is known.
        client
            .update_device_list(DeviceListRecord {
                user: pn.into(),
                devices: [DeviceInfo::new(7, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        assert!(
            backend.get_devices(pn).await.unwrap().is_none(),
            "old PN-keyed DB row must be deleted after canonical flip"
        );
        let lid_row = backend.get_devices(lid).await.unwrap();
        assert!(lid_row.is_some(), "new LID-keyed DB row must exist");
        assert_eq!(lid_row.unwrap().devices[0].device_id(), 7);
    }

    /// A delayed migration must preserve the newest valid device snapshot.
    #[tokio::test]
    async fn migration_preserves_newer_canonical_devices_and_prefers_lid_on_ties() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        for canonical_cached in [false, true] {
            for (pn_time, lid_time, expected_device) in [(1, 2, 2), (2, 1, 7), (1, 1, 2)] {
                let client = create_test_client().await;
                let pn = "12025550141";
                let lid = "100000000000141";
                let make_record = |user: &str, timestamp, companion| DeviceListRecord {
                    user: user.into(),
                    devices: [
                        DeviceInfo::new(0, None),
                        DeviceInfo::new(companion, Some(1)),
                    ]
                    .into(),
                    timestamp,
                    phash: None,
                    raw_id: Some(1),
                };
                let phone_record = make_record(pn, pn_time, 7);
                let canonical_record = make_record(lid, lid_time, 2);
                let backend = client.persistence_manager.backend();
                backend.update_device_list(phone_record).await.unwrap();
                backend
                    .update_device_list(canonical_record.clone())
                    .await
                    .unwrap();
                if canonical_cached {
                    client
                        .device_registry_cache
                        .raw_insert_for_tests(lid.into(), Arc::new(canonical_record))
                        .await;
                }
                setup_lid_pn(&client, lid, pn).await;
                client
                    .migrate_device_registry_on_lid_discovery(pn, lid)
                    .await;
                let stored = backend.get_devices(lid).await.unwrap().unwrap();
                assert_eq!(stored.devices[1].device_id(), expected_device);
                assert_eq!(stored.timestamp, pn_time.max(lid_time));
                assert!(backend.get_devices(pn).await.unwrap().is_none());
                let devices = client
                    .get_devices_from_registry(&Jid::lid(lid))
                    .await
                    .unwrap();
                assert!(devices.contains(&Jid::lid(lid).with_device(expected_device)));
                client.signal_shutdown_sync();
            }
        }
    }

    /// A Remove edits the durable canonical roster: a warm stale PN
    /// row left by a failed flip delete must not replace the
    /// verified HOSTED roster or carry its E2EE type over it.
    #[tokio::test]
    async fn remove_edits_durable_canonical_roster_and_keeps_its_type() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = "12025550142";
        let lid = "100000000000142";
        setup_lid_pn(&client, lid, pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: lid.into(),
                    devices: [
                        DeviceInfo::new(0, None),
                        DeviceInfo::new(7, Some(1)),
                        DeviceInfo::new(8, Some(2)),
                    ]
                    .into(),
                    timestamp: 300,
                    phash: Some(crate::usync::mark_signed_phash(None)),
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();
        let stale_pn = DeviceListRecord {
            user: pn.into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
            timestamp: 100,
            phash: None,
            raw_id: Some(1),
        };
        backend
            .update_device_list_with_account_type(
                stale_pn.clone(),
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        client
            .device_registry_cache
            .raw_insert_for_tests(pn.into(), Arc::new(stale_pn))
            .await;

        assert!(client.patch_device_remove(pn, 7).await);
        let record = backend.get_devices(lid).await.unwrap().unwrap();
        assert_eq!(
            record
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>(),
            [0, 8],
            "the canonical roster loses only the removed companion"
        );
        assert_eq!(
            backend.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED),
            "the stale PN type must not replace the verified type"
        );
        assert!(
            backend.get_devices(pn).await.unwrap().is_none(),
            "the stale PN row is deleted by the same patch"
        );

        // Redelivery shape: the canonical edit landed, the stale
        // alias delete did not, and the removed device is already
        // absent from both rows. The retry must finish the alias
        // deletion, not ack over it.
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        assert!(client.patch_device_remove(pn, 9).await);
        assert!(
            backend.get_devices(pn).await.unwrap().is_none(),
            "a remove retry finishes the owed stale-alias deletion"
        );
        assert_eq!(
            backend.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED)
        );
        client.signal_shutdown_sync();
    }

    /// Signed ordering and wall-clock ordering are separate domains:
    /// a canonical row stamped by signed evidence at 200 survives a
    /// detached migration carrying a wall-clock PN row stamped 1000.
    #[tokio::test]
    async fn migration_keeps_signed_canonical_over_wall_clock_pn() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = "12025550143";
        let lid = "100000000000143";
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list(DeviceListRecord {
                user: pn.into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                timestamp: 1000,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: lid.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(8, Some(2))].into(),
                    timestamp: 200,
                    phash: Some(crate::usync::mark_signed_phash(None)),
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();
        setup_lid_pn(&client, lid, pn).await;
        assert!(
            client
                .migrate_device_registry_on_lid_discovery(pn, lid)
                .await
        );
        let record = backend.get_devices(lid).await.unwrap().unwrap();
        assert_eq!(
            record
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>(),
            [0, 8],
            "the verified canonical roster survives migration"
        );
        assert_eq!(record.timestamp, 200);
        assert_eq!(
            backend.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert!(backend.get_devices(pn).await.unwrap().is_none());
        client.signal_shutdown_sync();
    }

    /// Legacy adapters reject typed writes: migration with Preserve
    /// must take the plain writer or the PN row strands forever.
    #[tokio::test]
    async fn legacy_migration_uses_plain_writer_and_moves_the_row() {
        use crate::store::release::tests::ProbeBackend;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let (mut probe, _dropped) = ProbeBackend::new();
        probe.force_no_device_account_types = true;
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let pn = "12025550144";
        let lid = "100000000000144";
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list(DeviceListRecord {
                user: pn.into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                timestamp: 100,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        setup_lid_pn(&client, lid, pn).await;
        assert!(
            client
                .migrate_device_registry_on_lid_discovery(pn, lid)
                .await,
            "legacy migration must not fail on the typed writer"
        );
        assert!(backend.get_devices(pn).await.unwrap().is_none());
        let record = backend.get_devices(lid).await.unwrap().unwrap();
        assert_eq!(record.devices.len(), 2);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn warm_retry_recovers_durable_pn_source_after_failed_flip() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("update_device_list_with_account_type", failing.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let pn = Jid::pn("15551234567");
        let lid = Jid::lid("100000000000123");
        setup_lid_pn(&client, &lid.user, &pn.user).await;
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.user.clone().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();

        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(100);
        details.current_index = Some(1);
        details.valid_indexes = vec![7, 9];
        details.account_type = Some(Type::HOSTED);
        let signed = crate::test_utils::sign_adv_key_index(
            waproto::codec::adv_key_index_list_to_vec(&details),
        );
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(signed.into_vec()),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(9),
            key_index: Some(9),
            lid: None,
        };

        failing.store(true, Ordering::SeqCst);
        assert!(
            !client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "the first attempt fails at the canonical backend write"
        );
        failing.store(false, Ordering::SeqCst);
        assert!(
            backend.get_devices(&lid.user).await.unwrap().is_none(),
            "the failed flip left no durable LID row"
        );
        let session9 = wacore::types::jid::JidExt::to_protocol_address(&pn.with_device(9));
        client
            .signal_cache
            .put_session(
                &session9,
                wacore::libsignal::protocol::SessionRecord::new_fresh(),
            )
            .await;
        client.flush_signal_cache_batch_safe().await.unwrap();

        assert!(
            client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "the warm retry must succeed"
        );
        assert!(
            backend.get_devices(&pn.user).await.unwrap().is_none(),
            "the warm retry must finish the PN to LID move"
        );
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        let has_session9 = client
            .signal_cache
            .has_session(
                &session9,
                &*client.persistence_manager.get_device_snapshot().backend,
            )
            .await
            .unwrap();
        assert!(
            !has_session9,
            "the cache-only companion from the failed flip must retire"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn warm_identical_lid_cache_recovers_durable_pn_source_on_add() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = Jid::pn("15551234567");
        let lid = Jid::lid("100000000000123");
        setup_lid_pn(&client, &lid.user, &pn.user).await;
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        let devices: [DeviceInfo; 2] = [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))];
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.user.clone().into(),
                    devices: devices.into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        // Warm canonical cache row with metadata identical to the
        // durable PN row, as a failed flip would leave behind.
        client
            .device_registry_cache
            .raw_insert_for_tests(
                lid.user.clone().into(),
                Arc::new(DeviceListRecord {
                    user: lid.user.clone().into(),
                    devices: devices.into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                }),
            )
            .await;
        let session7 = wacore::types::jid::JidExt::to_protocol_address(&lid.with_device(7));
        client
            .signal_cache
            .put_session(
                &session7,
                wacore::libsignal::protocol::SessionRecord::new_fresh(),
            )
            .await;
        client.flush_signal_cache_batch_safe().await.unwrap();

        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(100);
        details.current_index = Some(1);
        details.valid_indexes = vec![7];
        details.account_type = Some(Type::HOSTED);
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
                .into_vec(),
            ),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(7),
            key_index: Some(7),
            lid: None,
        };
        assert!(client.patch_device_add(&pn.user, &elem, Some(&info)).await);
        assert!(
            backend.get_devices(&pn.user).await.unwrap().is_none(),
            "the durable PN source must finish its move to LID"
        );
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        let has_session7 = client
            .signal_cache
            .has_session(
                &session7,
                &*client.persistence_manager.get_device_snapshot().backend,
            )
            .await
            .unwrap();
        assert!(!has_session7, "the type change must retire companion 7");
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn add_after_reverse_eviction_recovers_durable_pn_source() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = Jid::pn("15551234567");
        let lid = Jid::lid("100000000000123");
        setup_lid_pn(&client, &lid.user, &pn.user).await;
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        let devices: [DeviceInfo; 2] = [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))];
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.user.clone().into(),
                    devices: devices.into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        // Warm canonical cache row as a failed flip would leave behind.
        client
            .device_registry_cache
            .raw_insert_for_tests(
                lid.user.clone().into(),
                Arc::new(DeviceListRecord {
                    user: lid.user.clone().into(),
                    devices: devices.into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                }),
            )
            .await;
        let session7_pn = wacore::types::jid::JidExt::to_protocol_address(&pn.with_device(7));
        let session7_lid = wacore::types::jid::JidExt::to_protocol_address(&lid.with_device(7));
        for session in [&session7_pn, &session7_lid] {
            client
                .signal_cache
                .put_session(
                    session,
                    wacore::libsignal::protocol::SessionRecord::new_fresh(),
                )
                .await;
        }
        client.flush_signal_cache_batch_safe().await.unwrap();
        // Forward PN to LID still resolves, reverse LID to PN is gone.
        assert_eq!(
            client
                .lid_pn_cache
                .get_current_lid(&pn.user)
                .await
                .as_deref(),
            Some(lid.user.as_str())
        );
        client.lid_pn_cache.evict_reverse_for_tests(&lid.user).await;
        assert!(
            client
                .lid_pn_cache
                .get_phone_number_compact(&lid.user)
                .await
                .is_none(),
            "setup: reverse direction must miss"
        );

        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(100);
        details.current_index = Some(1);
        details.valid_indexes = vec![7];
        details.account_type = Some(Type::HOSTED);
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
                .into_vec(),
            ),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(7),
            key_index: Some(7),
            lid: None,
        };
        assert!(client.patch_device_add(&pn.user, &elem, Some(&info)).await);
        assert!(
            backend.get_devices(&pn.user).await.unwrap().is_none(),
            "the durable PN source must be found through the notification keys and moved"
        );
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        for session in [&session7_pn, &session7_lid] {
            assert!(
                !client
                    .signal_cache
                    .has_session(
                        session,
                        &*client.persistence_manager.get_device_snapshot().backend,
                    )
                    .await
                    .unwrap(),
                "the E2EE companion session must retire on the HOSTED transition"
            );
        }
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn legacy_add_replay_retries_stale_pn_deletion() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.force_no_device_account_types = true;
        probe.fail_before_method = Some(("delete_devices", failing.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let pn = Jid::pn("15551234568");
        let lid = Jid::lid("100000000000124");
        setup_lid_pn(&client, &lid.user, &pn.user).await;
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list(DeviceListRecord {
                user: pn.user.clone().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                timestamp: 100,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();

        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(100);
        details.current_index = Some(1);
        details.valid_indexes = vec![7];
        details.account_type = Some(Type::HOSTED);
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
                .into_vec(),
            ),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(7),
            key_index: Some(7),
            lid: None,
        };

        failing.store(true, Ordering::SeqCst);
        assert!(
            !client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "the failed flip delete must withhold acknowledgement"
        );
        assert!(
            backend.get_devices(&lid.user).await.unwrap().is_some(),
            "setup: the flip commits at LID before the delete fails"
        );
        assert!(
            backend.get_devices(&pn.user).await.unwrap().is_some(),
            "setup: the stale PN row survives the failed delete"
        );
        failing.store(false, Ordering::SeqCst);
        assert!(
            client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "the replay must converge"
        );
        assert!(
            backend.get_devices(&pn.user).await.unwrap().is_none(),
            "the replay must retry the owed PN deletion on legacy storage"
        );
        let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
        assert!(
            record.devices.iter().any(|device| device.device_id() == 7),
            "stale alias deletion must leave the canonical row untouched"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn stale_add_cannot_roll_back_newer_type() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        fn signed_info(
            ty: Type,
            signed_ts: u64,
            node_ts: i64,
        ) -> wacore::stanza::devices::KeyIndexInfo {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(signed_ts);
            details.current_index = Some(9);
            details.valid_indexes = vec![9];
            details.account_type = Some(ty);
            wacore::stanza::devices::KeyIndexInfo {
                timestamp: node_ts,
                signed_bytes: Some(
                    crate::test_utils::sign_adv_key_index(
                        waproto::codec::adv_key_index_list_to_vec(&details),
                    )
                    .into_vec(),
                ),
            }
        }

        fn elem_for(pn: &Jid) -> wacore::stanza::devices::DeviceElement {
            wacore::stanza::devices::DeviceElement {
                jid: pn.with_device(9),
                key_index: Some(9),
                lid: None,
            }
        }

        async fn has_session(client: &Arc<Client>, pn: &Jid, device: u16) -> bool {
            let session = wacore::types::jid::JidExt::to_protocol_address(&pn.with_device(device));
            client
                .signal_cache
                .has_session(
                    &session,
                    &*client.persistence_manager.get_device_snapshot().backend,
                )
                .await
                .unwrap()
        }

        async fn seed_session(client: &Arc<Client>, pn: &Jid, device: u16) {
            let session = wacore::types::jid::JidExt::to_protocol_address(&pn.with_device(device));
            client
                .signal_cache
                .put_session(
                    &session,
                    wacore::libsignal::protocol::SessionRecord::new_fresh(),
                )
                .await;
            client.flush_signal_cache_batch_safe().await.unwrap();
        }

        // Live sequence: seed at 100, a real HOSTED Add at 300 applies
        // and stamps the record, then a delayed E2EE Add at 200 must
        // not roll the type back or retire companions. The same
        // holds after a restart on the same backend.
        {
            let (probe, _dropped) = ProbeBackend::new();
            let raw_backend = probe.backend.clone();
            let (client, _transport) =
                crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
            let pn = Jid::pn("15551234572");
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            let backend = client.persistence_manager.backend();
            backend
                .update_device_list_with_account_type(
                    DeviceListRecord {
                        user: pn.user.clone().into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                        timestamp: 100,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::E2EE),
                )
                .await
                .unwrap();
            seed_session(&client, &pn, 7).await;

            let hosted300 = signed_info(Type::HOSTED, 300, 300);
            assert!(
                client
                    .patch_device_add(&pn.user, &elem_for(&pn), Some(&hosted300))
                    .await,
                "the newer HOSTED Add must apply"
            );
            assert_eq!(
                backend.get_device_account_type(&pn.user).await.unwrap(),
                Some(Type::HOSTED)
            );
            assert_eq!(
                backend
                    .get_devices(&pn.user)
                    .await
                    .unwrap()
                    .unwrap()
                    .timestamp,
                300,
                "the applied Add must stamp the record with its signed time"
            );
            assert!(
                !has_session(&client, &pn, 7).await,
                "the HOSTED transition retires the E2EE companion"
            );
            seed_session(&client, &pn, 9).await;

            let delayed200 = signed_info(Type::E2EE, 200, 200);
            assert!(
                client
                    .patch_device_add(&pn.user, &elem_for(&pn), Some(&delayed200))
                    .await,
                "the delayed Add is acknowledged without applying"
            );
            assert_eq!(
                backend.get_device_account_type(&pn.user).await.unwrap(),
                Some(Type::HOSTED),
                "the delayed older Add must not roll the type back"
            );
            assert!(
                has_session(&client, &pn, 9).await,
                "the delayed older Add must not retire companions"
            );
            client.signal_shutdown_sync();

            let (client2, _transport2) =
                crate::test_utils::create_iq_test_client_with_backend(raw_backend).await;
            crate::test_utils::seed_adv_primary(&client2, &pn).await;
            assert!(
                client2
                    .patch_device_add(&pn.user, &elem_for(&pn), Some(&delayed200))
                    .await,
                "the delayed Add stays ignored after restart"
            );
            let backend2 = client2.persistence_manager.backend();
            assert_eq!(
                backend2.get_device_account_type(&pn.user).await.unwrap(),
                Some(Type::HOSTED),
                "restart must not resurrect the rolled-back type"
            );
            client2.signal_shutdown_sync();
        }

        // A failed-before-commit HOSTED Add at 300 does not stamp the
        // record, so its retry applies; a later equal-time Add also
        // applies.
        {
            let failing = Arc::new(AtomicBool::new(false));
            let (mut probe, _dropped) = ProbeBackend::new();
            probe.fail_before_method =
                Some(("update_device_list_with_account_type", failing.clone()));
            let (client, _transport) =
                crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
            let pn = Jid::pn("15551234573");
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            let backend = client.persistence_manager.backend();
            backend
                .update_device_list_with_account_type(
                    DeviceListRecord {
                        user: pn.user.clone().into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                        timestamp: 100,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::E2EE),
                )
                .await
                .unwrap();
            let hosted300 = signed_info(Type::HOSTED, 300, 300);
            failing.store(true, Ordering::SeqCst);
            assert!(
                !client
                    .patch_device_add(&pn.user, &elem_for(&pn), Some(&hosted300))
                    .await,
                "the failed write withholds acknowledgement"
            );
            assert_eq!(
                backend.get_device_account_type(&pn.user).await.unwrap(),
                Some(Type::E2EE),
                "the failed write must not stamp or flip"
            );
            failing.store(false, Ordering::SeqCst);
            assert!(
                client
                    .patch_device_add(&pn.user, &elem_for(&pn), Some(&hosted300))
                    .await,
                "the retry applies after the failed write"
            );
            assert_eq!(
                backend.get_device_account_type(&pn.user).await.unwrap(),
                Some(Type::HOSTED)
            );
            seed_session(&client, &pn, 9).await;
            let equal300 = signed_info(Type::E2EE, 300, 300);
            assert!(
                client
                    .patch_device_add(&pn.user, &elem_for(&pn), Some(&equal300))
                    .await,
                "an equal-time transition applies"
            );
            assert_eq!(
                backend.get_device_account_type(&pn.user).await.unwrap(),
                Some(Type::E2EE)
            );
            assert!(
                !has_session(&client, &pn, 9).await,
                "the equal-time transition retires the companion"
            );
            client.signal_shutdown_sync();
        }

        // Missing signed timestamp cannot be ordered or verified:
        // the Add is ignored without flipping the type.
        {
            let client = create_test_client().await;
            let pn = Jid::pn("15551234574");
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            let backend = client.persistence_manager.backend();
            backend
                .update_device_list_with_account_type(
                    DeviceListRecord {
                        user: pn.user.clone().into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                        timestamp: 100,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                )
                .await
                .unwrap();
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.current_index = Some(9);
            details.valid_indexes = vec![9];
            details.account_type = Some(Type::E2EE);
            let missing = wacore::stanza::devices::KeyIndexInfo {
                timestamp: 300,
                signed_bytes: Some(
                    crate::test_utils::sign_adv_key_index(
                        waproto::codec::adv_key_index_list_to_vec(&details),
                    )
                    .into_vec(),
                ),
            };
            assert!(
                client
                    .patch_device_add(&pn.user, &elem_for(&pn), Some(&missing))
                    .await,
                "an unverifiable Add is acknowledged without applying"
            );
            assert_eq!(
                backend.get_device_account_type(&pn.user).await.unwrap(),
                Some(Type::HOSTED),
                "a missing signed timestamp must not flip the type"
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn out_of_range_signed_add_rejected_before_retirement() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = Jid::pn("15551234578");
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.user.clone().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 300,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();
        let session7 = wacore::types::jid::JidExt::to_protocol_address(&pn.with_device(7));
        client
            .signal_cache
            .put_session(
                &session7,
                wacore::libsignal::protocol::SessionRecord::new_fresh(),
            )
            .await;
        client.flush_signal_cache_batch_safe().await.unwrap();

        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some((i64::MAX as u64) + 1);
        details.current_index = Some(7);
        details.valid_indexes = vec![7];
        details.account_type = Some(Type::E2EE);
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: i64::MAX,
            signed_bytes: Some(
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
                .into_vec(),
            ),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(7),
            key_index: Some(7),
            lid: None,
        };
        assert!(
            client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "an out-of-range signed Add is acknowledged without applying"
        );
        assert_eq!(
            backend.get_device_account_type(&pn.user).await.unwrap(),
            Some(Type::HOSTED),
            "rejection must happen before any retirement or type flip"
        );
        let record = backend.get_devices(&pn.user).await.unwrap().unwrap();
        assert_eq!(
            record.timestamp, 300,
            "the stored record must stay untouched"
        );
        assert!(
            client
                .signal_cache
                .has_session(
                    &session7,
                    &*client.persistence_manager.get_device_snapshot().backend,
                )
                .await
                .unwrap(),
            "companions must stay intact on admission rejection"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn add_signed_timestamp_beyond_i32_roundtrips() {
        use crate::store::release::tests::ProbeBackend;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (probe, _dropped) = ProbeBackend::new();
        let raw_backend = probe.backend.clone();
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let pn = Jid::pn("15551234579");
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.user.clone().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();

        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(4_000_000_000);
        details.current_index = Some(9);
        details.valid_indexes = vec![9];
        details.account_type = Some(Type::HOSTED);
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 4_000_000_000,
            signed_bytes: Some(
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
                .into_vec(),
            ),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(9),
            key_index: Some(9),
            lid: None,
        };
        assert!(client.patch_device_add(&pn.user, &elem, Some(&info)).await);
        assert_eq!(
            backend.get_device_account_type(&pn.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert_eq!(
            backend
                .get_devices(&pn.user)
                .await
                .unwrap()
                .unwrap()
                .timestamp,
            4_000_000_000,
            "the signed time beyond i32 must roundtrip losslessly"
        );
        client.signal_shutdown_sync();

        let (client2, _transport2) =
            crate::test_utils::create_iq_test_client_with_backend(raw_backend).await;
        let record2 = client2
            .persistence_manager
            .backend()
            .get_devices(&pn.user)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            record2.timestamp, 4_000_000_000,
            "the beyond-i32 signed time must survive restart"
        );
        client2.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn stale_add_gate_uses_durable_row_not_cache_lead() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        fn signed_info(ty: Type, ts: u64) -> wacore::stanza::devices::KeyIndexInfo {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(ts);
            details.current_index = Some(7);
            details.valid_indexes = vec![7];
            details.account_type = Some(ty);
            wacore::stanza::devices::KeyIndexInfo {
                timestamp: ts as i64,
                signed_bytes: Some(
                    crate::test_utils::sign_adv_key_index(
                        waproto::codec::adv_key_index_list_to_vec(&details),
                    )
                    .into_vec(),
                ),
            }
        }

        fn elem_for(pn: &Jid) -> wacore::stanza::devices::DeviceElement {
            wacore::stanza::devices::DeviceElement {
                jid: pn.with_device(7),
                key_index: Some(7),
                lid: None,
            }
        }

        async fn seed_session(client: &Arc<Client>, pn: &Jid) {
            let session = wacore::types::jid::JidExt::to_protocol_address(&pn.with_device(7));
            client
                .signal_cache
                .put_session(
                    &session,
                    wacore::libsignal::protocol::SessionRecord::new_fresh(),
                )
                .await;
            client.flush_signal_cache_batch_safe().await.unwrap();
        }

        async fn has_session(client: &Arc<Client>, pn: &Jid) -> bool {
            let session = wacore::types::jid::JidExt::to_protocol_address(&pn.with_device(7));
            client
                .signal_cache
                .has_session(
                    &session,
                    &*client.persistence_manager.get_device_snapshot().backend,
                )
                .await
                .unwrap()
        }

        // Direction A: stale cache at 100, durable HOSTED at 300. A
        // delayed E2EE Add at 200 must be ignored against the durable
        // row, not accepted against the cache lead.
        {
            let client = create_test_client().await;
            let pn = Jid::pn("15551234575");
            let lid = Jid::lid("100000000000128");
            setup_lid_pn(&client, &lid.user, &pn.user).await;
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            let backend = client.persistence_manager.backend();
            backend
                .update_device_list_with_account_type(
                    DeviceListRecord {
                        user: lid.user.clone().into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                        timestamp: 300,
                        // A signed-stamped durable row: only the marker
                        // makes its timestamp a signed bound.
                        phash: Some(crate::usync::mark_signed_phash(None)),
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                )
                .await
                .unwrap();
            client
                .device_registry_cache
                .raw_insert_for_tests(
                    lid.user.clone().into(),
                    Arc::new(DeviceListRecord {
                        user: lid.user.clone().into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                        timestamp: 100,
                        phash: None,
                        raw_id: Some(1),
                    }),
                )
                .await;
            seed_session(&client, &pn).await;
            assert!(
                client
                    .patch_device_add(
                        &pn.user,
                        &elem_for(&pn),
                        Some(&signed_info(Type::E2EE, 200))
                    )
                    .await,
                "the stale Add is acknowledged without applying"
            );
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::HOSTED),
                "the durable 300 row must bound the stale 200 Add"
            );
            assert!(
                has_session(&client, &pn).await,
                "the stale Add must not retire companions"
            );
            client.signal_shutdown_sync();
        }

        // Direction B: uncommitted cache lead at 300, durable E2EE at
        // 100. A valid HOSTED Add at 200 must apply against the
        // durable row, not be suppressed by the cache lead.
        {
            let client = create_test_client().await;
            let pn = Jid::pn("15551234576");
            let lid = Jid::lid("100000000000129");
            setup_lid_pn(&client, &lid.user, &pn.user).await;
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            let backend = client.persistence_manager.backend();
            backend
                .update_device_list_with_account_type(
                    DeviceListRecord {
                        user: lid.user.clone().into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                        timestamp: 100,
                        phash: Some(crate::usync::mark_signed_phash(None)),
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::E2EE),
                )
                .await
                .unwrap();
            client
                .device_registry_cache
                .raw_insert_for_tests(
                    lid.user.clone().into(),
                    Arc::new(DeviceListRecord {
                        user: lid.user.clone().into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                        timestamp: 300,
                        phash: None,
                        raw_id: Some(1),
                    }),
                )
                .await;
            seed_session(&client, &pn).await;
            assert!(
                client
                    .patch_device_add(
                        &pn.user,
                        &elem_for(&pn),
                        Some(&signed_info(Type::HOSTED, 200))
                    )
                    .await,
                "the valid Add must apply against the durable row"
            );
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::HOSTED),
                "the cache lead must not suppress a valid retry"
            );
            let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
            assert_eq!(
                record.timestamp, 200,
                "the applied Add stamps its signed time"
            );
            assert!(
                !has_session(&client, &pn).await,
                "the valid transition must retire the old companion"
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn add_with_forward_only_mapping_and_lid_only_row_applies() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = Jid::pn("15551234577");
        let lid = Jid::lid("100000000000130");
        setup_lid_pn(&client, &lid.user, &pn.user).await;
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: lid.user.clone().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        client
            .device_registry_cache
            .raw_insert_for_tests(
                lid.user.clone().into(),
                Arc::new(DeviceListRecord {
                    user: lid.user.clone().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                }),
            )
            .await;
        client.lid_pn_cache.evict_reverse_for_tests(&lid.user).await;
        assert_eq!(
            client
                .lid_pn_cache
                .get_current_lid(&pn.user)
                .await
                .as_deref(),
            Some(lid.user.as_str()),
            "setup: forward PN to LID resolution must remain"
        );

        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(200);
        details.current_index = Some(9);
        details.valid_indexes = vec![9];
        details.account_type = Some(Type::HOSTED);
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 200,
            signed_bytes: Some(
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
                .into_vec(),
            ),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(9),
            key_index: Some(9),
            lid: None,
        };
        assert!(
            client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "forward-only resolution with a LID-only durable row must apply, not retry-loop"
        );
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
        assert!(record.devices.iter().any(|device| device.device_id() == 9));
        client.signal_shutdown_sync();
    }

    /// With only the forward PN->LID mapping cached, a PN Add that
    /// writes the LID-only row must still touch the PN alias, or a
    /// PN-addressed group memo keeps its old fanout.
    #[tokio::test]
    async fn pn_add_touches_pn_alias_with_forward_only_mapping() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = Jid::pn("15551234588");
        let lid = Jid::lid("100000000000131");
        setup_lid_pn(&client, &lid.user, &pn.user).await;
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: lid.user.clone().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        client.lid_pn_cache.evict_reverse_for_tests(&lid.user).await;
        assert_eq!(
            client
                .lid_pn_cache
                .get_current_lid(&pn.user)
                .await
                .as_deref(),
            Some(lid.user.as_str()),
            "setup: forward PN to LID resolution must remain"
        );

        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(200);
        details.current_index = Some(9);
        details.valid_indexes = vec![9];
        details.account_type = Some(Type::HOSTED);
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 200,
            signed_bytes: Some(
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
                .into_vec(),
            ),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(9),
            key_index: Some(9),
            lid: None,
        };
        let generation = client.device_topology.current();
        assert!(client.patch_device_add(&pn.user, &elem, Some(&info)).await);
        assert!(
            !client
                .device_topology
                .unchanged_for(generation, &MemberIndex::from_users([pn.user.as_str()])),
            "the PN alias must be in the touch set for a PN notification writing a LID row"
        );
        let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
        assert!(record.devices.iter().any(|device| device.device_id() == 9));
        client.signal_shutdown_sync();
    }

    /// Same touch requirement on the Remove path: a PN remove that
    /// persists against the LID row must invalidate PN-addressed
    /// memos even when only the forward mapping is cached.
    #[tokio::test]
    async fn pn_remove_touches_pn_alias_with_forward_only_mapping() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = create_test_client().await;
        let pn = Jid::pn("15551234589");
        let lid = Jid::lid("100000000000132");
        setup_lid_pn(&client, &lid.user, &pn.user).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list(DeviceListRecord {
                user: lid.user.clone().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
                timestamp: 100,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        client.lid_pn_cache.evict_reverse_for_tests(&lid.user).await;

        let generation = client.device_topology.current();
        assert!(client.patch_device_remove(&pn.user, 7).await);
        assert!(
            !client
                .device_topology
                .unchanged_for(generation, &MemberIndex::from_users([pn.user.as_str()])),
            "the PN alias must be in the touch set for a PN remove against a LID row"
        );
        let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
        assert_eq!(
            record
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>(),
            vec![0]
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn migration_retires_old_pn_session_when_newer_lid_type_wins() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use wacore::types::jid::JidExt as _;
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = Jid::pn("12025550165");
        let lid = Jid::lid("100000000000165");
        let backend = client.persistence_manager.backend();
        for (jid, timestamp, account_type) in [(&pn, 100, Type::E2EE), (&lid, 200, Type::HOSTED)] {
            backend
                .update_device_list_with_account_type(
                    DeviceListRecord {
                        user: jid.user.clone().into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                        timestamp,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(account_type),
                )
                .await
                .unwrap();
        }
        setup_lid_pn(&client, &lid.user, &pn.user).await;
        let old_session = pn.with_device(7).to_protocol_address();
        let current_session = lid.with_device(7).to_protocol_address();
        let unrelated_session = Jid::lid(pn.user.as_str())
            .with_device(7)
            .to_protocol_address();
        client
            .signal_cache
            .put_session(
                &old_session,
                wacore::libsignal::protocol::SessionRecord::new_fresh(),
            )
            .await;
        client
            .signal_cache
            .put_session(
                &current_session,
                wacore::libsignal::protocol::SessionRecord::new_fresh(),
            )
            .await;
        client
            .signal_cache
            .put_session(
                &unrelated_session,
                wacore::libsignal::protocol::SessionRecord::new_fresh(),
            )
            .await;
        client.flush_signal_cache_batch_safe().await.unwrap();
        assert!(
            client
                .migrate_device_registry_on_lid_discovery(&pn.user, &lid.user)
                .await
        );
        assert!(
            client
                .migrate_signal_sessions_on_lid_discovery_scoped(&pn.user, &lid.user, None)
                .await
                .0
        );
        assert!(
            !client
                .signal_cache
                .has_session(&old_session, backend.as_ref())
                .await
                .unwrap(),
            "the old PN companion must be retired before Signal migration"
        );
        assert!(
            client
                .signal_cache
                .has_session(&current_session, backend.as_ref())
                .await
                .unwrap(),
            "the winning LID companion must be preserved"
        );
        assert!(
            client
                .signal_cache
                .has_session(&unrelated_session, backend.as_ref())
                .await
                .unwrap(),
            "an unrelated LID with the same digits must be preserved"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn migration_never_pairs_cache_only_winner_with_durable_lid_type() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        // A newer cache-only LID projection loses to the durable PN
        // winner and cannot inherit the older durable LID type.
        {
            let client = create_test_client().await;
            let pn = "12025550165";
            let lid = "100000000000165";
            let backend = client.persistence_manager.backend();
            let row = |user: &str, timestamp, companion: u16| DeviceListRecord {
                user: user.into(),
                devices: [
                    DeviceInfo::new(0, None),
                    DeviceInfo::new(companion, Some(1)),
                ]
                .into(),
                timestamp,
                phash: None,
                raw_id: Some(1),
            };
            backend
                .update_device_list_with_account_type(
                    row(pn, 100, 7),
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                )
                .await
                .unwrap();
            backend
                .update_device_list_with_account_type(
                    row(lid, 50, 7),
                    DeviceAccountTypeUpdate::Store(Type::E2EE),
                )
                .await
                .unwrap();
            client
                .device_registry_cache
                .raw_insert_for_tests(lid.into(), Arc::new(row(lid, 200, 9)))
                .await;
            setup_lid_pn(&client, lid, pn).await;
            client
                .migrate_device_registry_on_lid_discovery(pn, lid)
                .await;

            let stored = backend.get_devices(lid).await.unwrap().unwrap();
            assert_eq!(
                stored
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0, 7],
                "the durable PN winner must migrate, not the cache-only projection"
            );
            assert_eq!(
                backend.get_device_account_type(lid).await.unwrap(),
                Some(Type::HOSTED),
                "the PN winner carries its own type"
            );
            assert!(backend.get_devices(pn).await.unwrap().is_none());
            client.signal_shutdown_sync();
        }

        // A newer committed LID row still wins and keeps its type.
        {
            let client = create_test_client().await;
            let pn = "12025550166";
            let lid = "100000000000166";
            let backend = client.persistence_manager.backend();
            let row = |user: &str, timestamp, companion: u16| DeviceListRecord {
                user: user.into(),
                devices: [
                    DeviceInfo::new(0, None),
                    DeviceInfo::new(companion, Some(1)),
                ]
                .into(),
                timestamp,
                phash: None,
                raw_id: Some(1),
            };
            backend
                .update_device_list_with_account_type(
                    row(pn, 100, 7),
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                )
                .await
                .unwrap();
            backend
                .update_device_list_with_account_type(
                    row(lid, 200, 9),
                    DeviceAccountTypeUpdate::Store(Type::E2EE),
                )
                .await
                .unwrap();
            client
                .device_registry_cache
                .raw_insert_for_tests(lid.into(), Arc::new(row(lid, 50, 7)))
                .await;
            setup_lid_pn(&client, lid, pn).await;
            client
                .migrate_device_registry_on_lid_discovery(pn, lid)
                .await;

            let stored = backend.get_devices(lid).await.unwrap().unwrap();
            assert_eq!(
                stored
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0, 9],
                "the newer committed LID row must win"
            );
            assert_eq!(
                backend.get_device_account_type(lid).await.unwrap(),
                Some(Type::E2EE)
            );
            assert!(backend.get_devices(pn).await.unwrap().is_none());
            client.signal_shutdown_sync();
        }
    }

    /// U2 — `migrate_device_registry_on_lid_discovery` deletes the PN-keyed DB
    /// row, not just the cache entry. Without this the PN row stayed around
    /// as a zombie that surfaced via alias lookup on future sends.
    #[tokio::test]
    async fn test_migrate_device_registry_deletes_pn_db_row() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = create_test_client().await;
        let pn = "15550000022";
        let lid = "100000000000022";
        let backend = client.persistence_manager.backend();

        backend
            .update_device_list(DeviceListRecord {
                user: pn.into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        setup_lid_pn(&client, lid, pn).await;

        client
            .migrate_device_registry_on_lid_discovery(pn, lid)
            .await;

        assert!(
            backend.get_devices(pn).await.unwrap().is_none(),
            "PN-keyed DB row must be gone after migration"
        );
        assert!(
            backend.get_devices(lid).await.unwrap().is_some(),
            "LID-keyed DB row must exist after migration"
        );
    }

    /// U3 — `invalidate_device_cache` with a known LID↔PN mapping clears both
    /// aliases from the DB (not only the cache). This is the primary fix for
    /// the 23-batches-in-3h45m zombie loop from the field report.
    #[tokio::test]
    async fn test_invalidate_device_cache_clears_both_aliases_from_db() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = create_test_client().await;
        let pn = "15550000033";
        let lid = "100000000000033";
        let backend = client.persistence_manager.backend();

        // Seed DB under BOTH aliases (simulating split-brain legacy state).
        for user in [pn, lid] {
            backend
                .update_device_list(DeviceListRecord {
                    user: user.into(),
                    devices: [DeviceInfo::new(1, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .unwrap();
        }
        setup_lid_pn(&client, lid, pn).await;

        client.invalidate_device_cache(lid).await;

        assert!(
            backend.get_devices(pn).await.unwrap().is_none(),
            "PN DB row must be deleted via alias resolution"
        );
        assert!(
            backend.get_devices(lid).await.unwrap().is_none(),
            "LID DB row must be deleted"
        );
        assert!(
            client.device_registry_cache.get(pn).await.is_none(),
            "PN cache entry must be gone"
        );
        assert!(
            client.device_registry_cache.get(lid).await.is_none(),
            "LID cache entry must be gone"
        );
    }

    /// U4 — canonical-flip path with a warm cache: no zombie entry survives.
    ///
    /// This does *not* deterministically exercise the TOCTOU window between
    /// invalidate1 and delete — the first invalidate clears the pre-seeded
    /// cache, so the test would pass even without the post-delete second
    /// invalidate. Reaching that window requires interleaving a concurrent
    /// reader between those two calls, which would need a backend-level
    /// latch (i.e., wrapping `Backend` to run a hook before `delete_devices`).
    /// The full trait has ~50 methods via blanket impl, so that machinery is
    /// out of scope for this PR; the double-invalidate lives on as
    /// defense-in-depth validated by code review rather than this test.
    ///
    /// What this still guards: the first invalidate + DB delete end-to-end
    /// (removing either one would fail this test).
    #[tokio::test]
    async fn test_update_device_list_canonical_flip_clears_warm_cache() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = create_test_client().await;
        let pn = "15550000044";
        let lid = "100000000000044";
        let backend = client.persistence_manager.backend();

        let legacy = DeviceListRecord {
            user: pn.into(),
            devices: [DeviceInfo::new(9, None)].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        backend.update_device_list(legacy.clone()).await.unwrap();
        // Warm cache under PN to simulate a reader that populated it before
        // the mapping was learned.
        client
            .device_registry_cache
            .raw_insert_for_tests(pn.into(), Arc::new(legacy))
            .await;

        setup_lid_pn(&client, lid, pn).await;

        client
            .update_device_list(DeviceListRecord {
                user: pn.into(),
                devices: [DeviceInfo::new(10, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        assert!(
            client.device_registry_cache.get(pn).await.is_none(),
            "cache[pn] must be cleared after canonical flip"
        );
        assert!(
            backend.get_devices(pn).await.unwrap().is_none(),
            "DB[pn] must be deleted after canonical flip"
        );
    }

    // ── SKDM flow regression tests ─────────────────────────────────────

    /// After remove, the in-memory cache must not return `has_key=true` for
    /// the removed JID. A future re-add of the same device_id would otherwise
    /// hit the stale entry and skip SKDM redistribution.
    #[tokio::test]
    async fn patch_device_remove_evicts_cached_has_key_for_removed_device() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;

        let client = create_test_client().await;
        let user = "15551234567";
        setup_device_record(&client, user, &[0, 5]).await;

        let group = "120363000000000001@g.us";
        let map = SenderKeyDeviceMap::from_db_rows(&[(format!("{user}:5@s.whatsapp.net"), true)]);
        client
            .sender_key_device_cache
            .get_or_init(group, async { Arc::new(map) })
            .await;

        client.patch_device_remove(user, 5).await;

        let reloaded = client
            .sender_key_device_cache
            .get_or_init(group, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(
                    &client
                        .persistence_manager
                        .get_sender_key_devices(group)
                        .await
                        .unwrap(),
                ))
            })
            .await;
        assert_eq!(reloaded.device_has_key(user, 5), None);
    }

    #[tokio::test]
    async fn patch_device_remove_clears_sender_key_device_rows() {
        let client = create_test_client().await;
        let user = "15551234567";
        setup_device_record(&client, user, &[0, 5]).await;

        let group = "120363000000000001@g.us";
        let device_jid = format!("{user}:5@s.whatsapp.net");
        client
            .persistence_manager
            .set_sender_key_status(group, &[(device_jid.as_str(), true)])
            .await
            .unwrap();

        client.patch_device_remove(user, 5).await;

        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(rows.iter().all(|(jid, _)| jid != &device_jid));
    }

    #[tokio::test]
    async fn device_add_key_index_pruning_makes_reused_id_cold() {
        let client = create_test_client().await;
        let user = "12025550126";
        let group = "120363000000000126@g.us";
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: user.into(),
                devices: [
                    wacore::store::traits::DeviceInfo::new(0, None),
                    wacore::store::traits::DeviceInfo::new(7, Some(3)),
                ]
                .into(),
                timestamp: 1,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        let device = Jid::pn(user).with_device(7).to_string();
        client
            .persistence_manager
            .set_sender_key_status(group, &[(device.as_str(), true)])
            .await
            .unwrap();
        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(
                make_signed_key_index_bytes(&client, user, 1, 4, vec![4], None)
                    .await
                    .into_vec(),
            ),
        };
        client
            .patch_device_add(
                user,
                &wacore::stanza::devices::DeviceElement {
                    jid: Jid::pn(user).with_device(7),
                    key_index: Some(4),
                    lid: None,
                },
                Some(&info),
            )
            .await;
        assert!(
            client
                .persistence_manager
                .get_sender_key_devices(group)
                .await
                .unwrap()
                .is_empty()
        );
        let record = client.load_device_record(user).await.unwrap();
        assert_eq!(
            record
                .devices
                .iter()
                .find(|device| device.device_id() == 7)
                .unwrap()
                .key_index(),
            Some(4)
        );
    }

    // A remove targeting the primary (device 0) must be a no-op: WA Web never
    // drops device 0. Regression guard for the symmetric failure to the add path
    // — dropping the primary persists a record that suppresses usync forever.
    #[tokio::test]
    async fn patch_device_remove_keeps_primary() {
        let client = create_test_client().await;
        let user = "15551234567";
        setup_device_record(&client, user, &[0, 5]).await;

        client.patch_device_remove(user, 0).await;

        let record = client.device_registry_cache.get(user).await.unwrap();
        assert!(
            record.devices.iter().any(|d| d.device_id() == 0),
            "remove for the primary must be ignored, got {:?}",
            record.devices
        );
        // The companion is untouched too — the remove is a full no-op.
        assert!(record.devices.iter().any(|d| d.device_id() == 5));
    }

    #[tokio::test]
    async fn patch_device_add_preserves_unrelated_group_caches() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;

        let client = create_test_client().await;
        setup_device_record(&client, "15551234567", &[0]).await;

        let group = "120363000000000002@g.us";
        let map =
            SenderKeyDeviceMap::from_db_rows(&[("99999999999:0@s.whatsapp.net".into(), true)]);
        client
            .sender_key_device_cache
            .get_or_init(group, async { Arc::new(map) })
            .await;

        let elem = make_device_element(3, Some(5));
        crate::test_utils::signed_device_add(&client, "15551234567", &elem).await;

        let warm = client
            .sender_key_device_cache
            .get_or_init(group, async {
                panic!("cache should still be warm — no global invalidation")
            })
            .await;
        assert_eq!(warm.device_has_key("99999999999", 0), Some(true));
    }

    #[tokio::test]
    async fn patch_device_remove_preserves_unrelated_group_caches() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;

        let client = create_test_client().await;
        setup_device_record(&client, "15551234567", &[0, 5]).await;

        let group = "120363000000000002@g.us";
        let map =
            SenderKeyDeviceMap::from_db_rows(&[("99999999999:0@s.whatsapp.net".into(), true)]);
        client
            .sender_key_device_cache
            .get_or_init(group, async { Arc::new(map) })
            .await;

        client.patch_device_remove("15551234567", 5).await;

        let warm = client
            .sender_key_device_cache
            .get_or_init(group, async {
                panic!("cache should still be warm — no global invalidation")
            })
            .await;
        assert_eq!(warm.device_has_key("99999999999", 0), Some(true));
    }

    /// Forward secrecy: removing a participant who had `has_key=true` must
    /// drop the bot's own sender key and clear the group's tracker so the
    /// next send forces full SKDM redistribution.
    #[tokio::test]
    async fn participant_remove_rotates_sender_key_when_any_had_key() {
        use std::str::FromStr;
        use wacore::libsignal::protocol::SenderKeyRecord;
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore::types::jid::JidExt;

        let client = create_test_client().await;
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let group_id = group.to_string();
        let own_lid = Jid::from_str("193832511623409:13@lid").unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;

        let sk_name = SenderKeyName::from_parts(&group_id, own_lid.to_protocol_address().as_str());
        client
            .signal_cache
            .put_sender_key(&sk_name, SenderKeyRecord::new_empty())
            .await;

        client
            .persistence_manager
            .set_sender_key_status(
                &group_id,
                &[
                    ("271060335329480:0@lid", true),
                    ("77610646245392:0@lid", true),
                ],
            )
            .await
            .unwrap();

        client
            .rotate_sender_key_on_participant_remove(&group, &["271060335329480"])
            .await;

        let device_snapshot = client.persistence_manager.get_device_snapshot();
        let key = client
            .signal_cache
            .get_sender_key(&sk_name, &*device_snapshot.backend)
            .await
            .unwrap();
        assert!(
            key.is_none(),
            "sender key must be deleted on remove rotation"
        );

        let rows = client
            .persistence_manager
            .get_sender_key_devices(&group_id)
            .await
            .unwrap();
        assert!(rows.is_empty(), "sender_key_devices must be cleared");
    }

    /// A retry cools the row of a device that may already hold the key, so a
    /// cold row still rotates. Only an untracked participant, who was never
    /// sent the key, skips the redistribute cost.
    #[tokio::test]
    async fn participant_remove_skips_rotation_only_when_untracked() {
        use std::str::FromStr;
        use wacore::libsignal::protocol::SenderKeyRecord;
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore::types::jid::JidExt;

        let client = create_test_client().await;
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let group_id = group.to_string();
        let own_lid = Jid::from_str("193832511623409:13@lid").unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;

        let sk_name = SenderKeyName::from_parts(&group_id, own_lid.to_protocol_address().as_str());
        client
            .signal_cache
            .put_sender_key(&sk_name, SenderKeyRecord::new_empty())
            .await;

        client
            .persistence_manager
            .set_sender_key_status(&group_id, &[("271060335329480:0@lid", false)])
            .await
            .unwrap();

        let device_snapshot = client.persistence_manager.get_device_snapshot();
        for (removed, survives) in [("271060335329499", true), ("271060335329480", false)] {
            client
                .rotate_sender_key_on_participant_remove(&group, &[removed])
                .await;
            let key = client
                .signal_cache
                .get_sender_key(&sk_name, &*device_snapshot.backend)
                .await
                .unwrap();
            assert_eq!(key.is_some(), survives, "removed {removed}");
        }
    }

    #[tokio::test]
    async fn rotation_waits_for_in_flight_sender_key_advance() {
        use wacore::libsignal::protocol::{
            KeyPair, SENDERKEY_MESSAGE_CURRENT_VERSION, SenderKeyRecord, group_encrypt,
        };
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore::types::jid::JidExt;

        let client = create_test_client().await;
        let group: Jid = "120363000000000003@g.us".parse().unwrap();
        let group_id = group.to_string();
        let own_lid: Jid = "193832511623410:13@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;

        let name = SenderKeyName::from_parts(&group_id, own_lid.to_protocol_address().as_str());
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let key_pair = KeyPair::generate(&mut rng);
        let mut record = SenderKeyRecord::new_empty();
        record
            .add_sender_key_state(
                SENDERKEY_MESSAGE_CURRENT_VERSION,
                7,
                0,
                &[9; 32],
                key_pair.public_key,
                Some(key_pair.private_key),
            )
            .unwrap();
        client.signal_cache.put_sender_key(&name, record).await;

        let chain_lock = client.signal_cache.sender_key_lock(&name).await;
        let held = chain_lock.lock().await;
        let lock_refs = Arc::strong_count(&chain_lock);
        let started = Arc::new(tokio::sync::Barrier::new(2));
        let rotation = tokio::spawn({
            let client = client.clone();
            let group = group.clone();
            let started = started.clone();
            async move {
                started.wait().await;
                client.force_rotate_own_sender_key(&group).await;
            }
        });

        started.wait().await;
        wait_for_lock_waiter(&chain_lock, lock_refs).await;
        let snapshot = client.persistence_manager.get_device_snapshot();
        assert!(
            client
                .signal_cache
                .get_sender_key(&name, &*snapshot.backend)
                .await
                .unwrap()
                .is_some(),
            "rotation must wait for the in-flight advance"
        );

        let mut sender_key_store = client.sender_key_adapter();
        group_encrypt(
            &mut sender_key_store,
            &name,
            b"in-flight ciphertext",
            &mut rng,
        )
        .await
        .expect("advance under the held chain lock");
        drop(held);

        tokio::time::timeout(std::time::Duration::from_secs(5), rotation)
            .await
            .expect("rotation must resume")
            .expect("rotation task");
        assert!(
            client
                .signal_cache
                .get_sender_key(&name, &*snapshot.backend)
                .await
                .unwrap()
                .is_none(),
            "rotation must retire the state written by the in-flight advance"
        );
    }

    #[tokio::test]
    async fn participant_rotation_audit_waits_for_group_distribution_guard() {
        use wacore::libsignal::protocol::SenderKeyRecord;
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore::types::jid::JidExt;

        let client = create_test_client().await;
        let group: Jid = "120363000000000004@g.us".parse().unwrap();
        let group_id = group.to_string();
        let own_lid: Jid = "193832511623411:13@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;

        let name = SenderKeyName::from_parts(&group_id, own_lid.to_protocol_address().as_str());
        client
            .signal_cache
            .put_sender_key(&name, SenderKeyRecord::new_empty())
            .await;
        client
            .persistence_manager
            .set_sender_key_status(&group_id, &[("271060335329481:0@lid", true)])
            .await
            .unwrap();

        let held = client.group_distribution_lock(&group).await;
        let lock = client
            .group_distribution_locks
            .get(&group)
            .await
            .expect("cached distribution lock");
        let lock_refs = Arc::strong_count(&lock);
        let started = Arc::new(tokio::sync::Barrier::new(2));
        let rotation = tokio::spawn({
            let client = client.clone();
            let group = group.clone();
            let started = started.clone();
            async move {
                started.wait().await;
                client
                    .rotate_sender_key_on_participant_remove(&group, &["271060335329481"])
                    .await;
            }
        });

        started.wait().await;
        wait_for_lock_waiter(&lock, lock_refs).await;
        let snapshot = client.persistence_manager.get_device_snapshot();
        assert!(
            client
                .signal_cache
                .get_sender_key(&name, &*snapshot.backend)
                .await
                .unwrap()
                .is_some(),
            "rotation must not delete before the active distribution ends"
        );
        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&group_id)
                .await
                .unwrap()
                .len(),
            1,
            "rotation must not clear tracking before it owns the distribution lane"
        );

        drop(held);
        tokio::time::timeout(std::time::Duration::from_secs(5), rotation)
            .await
            .expect("rotation must resume")
            .expect("rotation task");
        assert!(
            client
                .signal_cache
                .get_sender_key(&name, &*snapshot.backend)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            client
                .persistence_manager
                .get_sender_key_devices(&group_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// The hash names a contact; the notification's `from` is our own account,
    /// whose companion list must survive.
    #[tokio::test]
    async fn hash_only_device_update_keeps_the_notified_users_registry() {
        use wacore_binary::builder::NodeBuilder;

        let client = create_test_client().await;
        let own_lid = "100000000000042";
        setup_device_record(&client, own_lid, &[0, 58, 65]).await;

        let node = NodeBuilder::new("notification")
            .attr("from", format!("{own_lid}@lid"))
            .attr("type", "devices")
            .attr("id", "NOTIF-UPDATE-HASH")
            .attr("t", "1784584925")
            .children([NodeBuilder::new("update").attr("hash", "kcEm").build()])
            .build();

        crate::handlers::notification::handle_devices_notification(&client, &node.as_node_ref())
            .await;

        let record = client
            .device_registry_cache
            .get(own_lid)
            .await
            .expect("a hash-only <update> must not drop the device registry");
        assert!(
            record.devices.iter().any(|d| d.device_id() == 65),
            "companion devices must survive a hash-only <update>"
        );
    }

    /// The hashed contact, not the notification's `from`, is the one refreshed.
    #[tokio::test]
    async fn hash_only_device_update_refreshes_the_hashed_contact() {
        use wacore_binary::builder::NodeBuilder;

        let client = create_test_client().await;
        let contact_lid = "100000000000001"; // hashes to "s7oK"
        setup_lid_pn(&client, contact_lid, "5511999990000").await;
        setup_device_record(&client, contact_lid, &[0, 12]).await;

        let node = NodeBuilder::new("notification")
            .attr("from", "100000000000042@lid")
            .attr("type", "devices")
            .attr("id", "NOTIF-UPDATE-HASH-2")
            .attr("t", "1784584925")
            .children([NodeBuilder::new("update").attr("hash", "s7oK").build()])
            .build();

        // Explicit offline drain mode, so the hashed contact queues for
        // the deferred batch instead of taking an ephemeral online claim.
        client.enter_drain_mode_for_tests();
        client
            .offline_sync_metrics
            .active
            .store(true, std::sync::atomic::Ordering::Release);
        crate::handlers::notification::handle_devices_notification(&client, &node.as_node_ref())
            .await;

        let hashed: Jid = format!("{contact_lid}@lid").parse().expect("jid");
        let (queued, epoch, revision) = client
            .pending_device_sync
            .queued_binding()
            .expect("hashed contact queued offline");
        let taken = client
            .pending_device_sync
            .take_offline_scoped(queued.as_ref(), epoch, revision, || {
                client.device_sync_account_and_revision()
            })
            .expect("current binding takes");
        assert_eq!(
            taken,
            vec![hashed],
            "the hashed contact, not the notification sender, is queued"
        );
    }

    /// A hash no contact matches must not touch anything.
    #[tokio::test]
    async fn unresolvable_contact_hash_syncs_nothing() {
        use wacore_binary::builder::NodeBuilder;

        let client = create_test_client().await;
        setup_lid_pn(&client, "100000000000001", "5511999990000").await;

        let node = NodeBuilder::new("notification")
            .attr("from", "100000000000042@lid")
            .attr("type", "devices")
            .attr("id", "NOTIF-UPDATE-HASH-3")
            .attr("t", "1784584925")
            .children([NodeBuilder::new("update").attr("hash", "AAAA").build()])
            .build();

        crate::handlers::notification::handle_devices_notification(&client, &node.as_node_ref())
            .await;

        assert_eq!(
            client.pending_device_sync.len(),
            0,
            "an unresolvable hash must not refresh an unrelated contact"
        );
    }

    /// Single-row publish whose cache write fails after the durable
    /// write lands: topology advances once, the stale cache entry is
    /// evicted, and the durable row is what later reads see. Because
    /// eviction is confirmed, the publish counts as persisted and
    /// returns Ok: the durable row is the truth from here on.
    #[tokio::test]
    async fn single_publish_cache_failure_evicts_shadow_and_records_topology_once() {
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store.clone() as Arc<dyn crate::cache_store::CacheStore>
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "single_publish_cache_failure",
            Arc::new(crate::test_utils::MockHttpClient),
            config,
        )
        .await;
        let user = "12025551071";
        setup_device_record(&client, user, &[0]).await;

        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let before = client.device_topology.current();
        let record = wacore::store::traits::DeviceListRecord {
            user: user.into(),
            devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
            timestamp: 2,
            phash: None,
            raw_id: Some(1),
        };
        let result = client.update_device_list(record).await;
        assert!(
            result.is_ok(),
            "confirmed eviction after the durable commit counts as persisted: {result:?}"
        );
        assert_eq!(
            client.device_topology.current(),
            before + 1,
            "topology advances once for the durable change"
        );
        assert!(
            client.device_registry_cache.get(user).await.is_none(),
            "no stale alias shadows the durable row"
        );
        let durable = client
            .persistence_manager
            .backend()
            .get_devices(user)
            .await
            .unwrap()
            .expect("durable row landed");
        assert_eq!(durable.timestamp, 2);
    }

    /// Migration whose canonical cache write fails after the durable
    /// LID update: the stale LID entry is evicted, both alias memos
    /// advance, and reads see the committed LID roster.
    #[tokio::test]
    async fn migration_cache_failure_evicts_stale_lid_and_records_both_aliases() {
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store.clone() as Arc<dyn crate::cache_store::CacheStore>
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "migration_cache_failure",
            Arc::new(crate::test_utils::MockHttpClient),
            config,
        )
        .await;
        let pn = "12025551095";
        let lid = "100000000000995";
        setup_lid_pn(&client, lid, pn).await;
        client
            .device_registry_cache
            .raw_insert_for_tests(
                lid.into(),
                Arc::new(wacore::store::traits::DeviceListRecord {
                    user: lid.into(),
                    devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                    timestamp: 1,
                    phash: None,
                    raw_id: Some(1),
                }),
            )
            .await;
        client
            .persistence_manager
            .backend()
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: pn.into(),
                devices: [
                    wacore::store::traits::DeviceInfo::new(0, None),
                    wacore::store::traits::DeviceInfo::new(3, None),
                ]
                .into(),
                timestamp: 2,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();

        let member_index = |user: &str| {
            let mut builder = MemberIndex::builder(1);
            builder.insert(user);
            builder.build()
        };
        let before = client.device_topology.current();
        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        client
            .migrate_device_registry_on_lid_discovery(pn, lid)
            .await;

        assert!(
            client.device_registry_cache.get(lid).await.is_none(),
            "stale LID cache entry is evicted"
        );
        assert!(
            !client
                .device_topology
                .unchanged_for(before, &member_index(lid)),
            "LID memo is touched"
        );
        assert!(
            !client
                .device_topology
                .unchanged_for(before, &member_index(pn)),
            "PN memo is touched"
        );
        assert!(
            client
                .device_topology
                .unchanged_for(before, &member_index("12025551999")),
            "unrelated memo is untouched"
        );
        let pn_jid = Jid::pn(pn);
        let lid_jid = Jid::lid(lid);
        let devices = client
            .get_user_devices(std::slice::from_ref(&pn_jid))
            .await
            .unwrap();
        assert!(
            devices.contains(&pn_jid.with_device(3)) || devices.contains(&lid_jid.with_device(3)),
            "committed LID companion is visible: {devices:?}"
        );
        client.signal_shutdown_sync();
    }

    /// Single-row publish whose canonical cache write fails after the
    /// durable write lands: every alias entry is evicted so the stale
    /// PN row cannot shadow the new durable LID roster, and topology
    /// advances once. With eviction confirmed the publish returns Ok
    /// so a device notification keeps processing its remaining
    /// companions; with eviction itself failing it returns Err.
    #[tokio::test]
    async fn single_publish_cache_failure_evicts_alias_shadow() {
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store.clone() as Arc<dyn crate::cache_store::CacheStore>
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "single_publish_alias_shadow",
            Arc::new(crate::test_utils::MockHttpClient),
            config,
        )
        .await;
        let pn = "12025551091";
        let lid = "100000000000991";
        setup_lid_pn(&client, lid, pn).await;
        setup_device_record(&client, pn, &[0]).await;
        client
            .persistence_manager
            .backend()
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: pn.into(),
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: 1,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();

        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let before = client.device_topology.current();
        let pn_jid = Jid::pn(pn);
        let lid_jid = Jid::lid(lid);
        let result = client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: pn.into(),
                devices: [
                    wacore::store::traits::DeviceInfo::new(0, None),
                    wacore::store::traits::DeviceInfo::new(7, None),
                ]
                .into(),
                timestamp: 2,
                phash: None,
                raw_id: Some(1),
            })
            .await;
        assert!(
            result.is_ok(),
            "confirmed alias eviction counts the durable commit as persisted: {result:?}"
        );
        assert_eq!(
            client.device_topology.current(),
            before + 1,
            "one full-alias topology record for the durable change"
        );
        let member_index = |user: &str| {
            let mut builder = MemberIndex::builder(1);
            builder.insert(user);
            builder.build()
        };
        assert!(
            !client
                .device_topology
                .unchanged_for(before, &member_index(pn)),
            "PN memo is touched"
        );
        assert!(
            !client
                .device_topology
                .unchanged_for(before, &member_index(lid)),
            "LID memo is touched even though only PN was invalidated physically"
        );
        assert!(
            client
                .device_topology
                .unchanged_for(before, &member_index("12025551999")),
            "unrelated memo is untouched"
        );
        assert!(
            client.device_registry_cache.get(pn).await.is_none(),
            "PN alias entry is evicted"
        );
        assert!(
            client.device_registry_cache.get(lid).await.is_none(),
            "canonical entry holds no stale shadow"
        );
        let devices = client
            .get_user_devices(std::slice::from_ref(&pn_jid))
            .await
            .unwrap();
        assert!(
            devices.contains(&pn_jid.with_device(7)) || devices.contains(&lid_jid.with_device(7)),
            "durable roster is visible by PN: {devices:?}"
        );

        // Unconfirmed eviction is a durable failure again: with cache
        // deletes failing too, the same committed publish surfaces Err
        // even though the backend row landed.
        store
            .fail_delete
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let before_second = client.device_topology.current();
        let result = client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: pn.into(),
                devices: [
                    wacore::store::traits::DeviceInfo::new(0, None),
                    wacore::store::traits::DeviceInfo::new(9, None),
                ]
                .into(),
                timestamp: 3,
                phash: None,
                raw_id: Some(1),
            })
            .await;
        assert!(
            result.is_err(),
            "unconfirmed alias eviction must surface as a failure"
        );
        assert_eq!(
            client.device_topology.current(),
            before_second + 1,
            "the durable change still records topology exactly once"
        );
        let durable = client
            .persistence_manager
            .backend()
            .get_devices(lid)
            .await
            .unwrap()
            .expect("the second durable row landed");
        assert_eq!(
            durable
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>(),
            vec![0, 9]
        );
        client.signal_shutdown_sync();
    }

    /// A backend failure after part of the batch landed must
    /// reconcile every batch position: the committed prefix's rows
    /// and the uncommitted rows alike have their stale PN and LID
    /// aliases evicted and recorded in topology, so a response
    /// stamped before publication cannot overwrite the committed
    /// prefix and a retry replans uncommitted users from their old
    /// durable roster instead of the optimistic cache publish.
    /// Covers a mixed batch, an all-failed batch, and a batch where
    /// the committed prefix row also failed its cache write.
    #[tokio::test]
    async fn batch_publish_backend_failure_reconciles_failed_cache_positions() {
        use crate::store::release::tests::ProbeBackend;
        use crate::test_utils::create_iq_test_client_with_runtime_and_config;

        for (mixed, fail_a_cache, backend_after) in [
            (true, false, 1usize),
            (false, false, 0usize),
            (true, true, 1usize),
        ] {
            let store = Arc::new(crate::test_utils::FailingCacheStore::default());
            let config = crate::cache_config::CacheConfig {
                cache_stores: crate::cache_config::CacheStores {
                    device_registry_cache: Some(
                        store.clone() as Arc<dyn crate::cache_store::CacheStore>
                    ),
                    ..Default::default()
                },
                ..Default::default()
            };
            let (mut probe, _dropped) = ProbeBackend::new();
            probe.fail_device_lists_after = Some(backend_after);
            let (client, _transport) = create_iq_test_client_with_runtime_and_config(
                Arc::new(probe),
                Arc::new(crate::runtime_impl::TokioRuntime),
                config,
            )
            .await;
            crate::test_utils::wait_for_lid_pn_startup(&client).await;

            let pn_a = "12025551081";
            let pn_b = "12025551082";
            let lid_b = "100000000000982";
            setup_lid_pn(&client, lid_b, pn_b).await;
            setup_device_record(&client, pn_b, &[0]).await;
            setup_device_record(&client, lid_b, &[0]).await;
            if mixed {
                setup_device_record(&client, pn_a, &[0]).await;
            }
            let backend = client.persistence_manager.backend();
            backend
                .update_device_list(wacore::store::traits::DeviceListRecord {
                    user: pn_b.into(),
                    devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                    timestamp: 1,
                    phash: None,
                    raw_id: Some(1),
                })
                .await
                .unwrap();

            store
                .fail_set_for_keys
                .lock()
                .unwrap()
                .push(lid_b.to_string());
            if fail_a_cache {
                store
                    .fail_set_for_keys
                    .lock()
                    .unwrap()
                    .push(pn_a.to_string());
            }
            let stamp = client.device_topology.current();
            let record_b = wacore::store::traits::DeviceListRecord {
                user: pn_b.into(),
                devices: [
                    wacore::store::traits::DeviceInfo::new(0, None),
                    wacore::store::traits::DeviceInfo::new(4, None),
                ]
                .into(),
                timestamp: 2,
                phash: None,
                raw_id: Some(1),
            };
            let mut records = Vec::new();
            if mixed {
                records.push(wacore::store::traits::DeviceListRecord {
                    user: pn_a.into(),
                    devices: [
                        wacore::store::traits::DeviceInfo::new(0, None),
                        wacore::store::traits::DeviceInfo::new(2, None),
                    ]
                    .into(),
                    timestamp: 2,
                    phash: None,
                    raw_id: Some(1),
                });
            }
            records.push(record_b);

            let error = client
                .update_device_lists(records)
                .await
                .expect_err("the backend failure surfaces");
            assert!(
                format!("{error:?}").contains("synthetic partial device-list failure"),
                "original backend error is preserved: {error:?}"
            );
            assert!(
                client.device_registry_cache.get(pn_b).await.is_none(),
                "stale PN alias is evicted (mixed={mixed})"
            );
            assert!(
                client.device_registry_cache.get(lid_b).await.is_none(),
                "stale LID alias is evicted (mixed={mixed})"
            );
            let member_index = |user: &str| {
                let mut builder = MemberIndex::builder(1);
                builder.insert(user);
                builder.build()
            };
            assert!(
                !client
                    .device_topology
                    .unchanged_for(stamp, &member_index(pn_b)),
                "PN memo is touched so a pre-publication stamp rejects stale work (mixed={mixed})"
            );
            assert!(
                !client
                    .device_topology
                    .unchanged_for(stamp, &member_index(lid_b)),
                "LID memo is touched (mixed={mixed})"
            );
            assert!(
                client
                    .device_topology
                    .unchanged_for(stamp, &member_index("12025551999")),
                "unrelated memo is untouched (mixed={mixed})"
            );
            let durable_pn_b = backend
                .get_devices(pn_b)
                .await
                .unwrap()
                .expect("original PN row survives: flip cleanup must not run");
            assert_eq!(
                durable_pn_b
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>(),
                vec![0]
            );
            assert!(
                backend.get_devices(lid_b).await.unwrap().is_none(),
                "failed row never landed under its canonical key (mixed={mixed})"
            );
            if mixed {
                let durable_a = backend
                    .get_devices(pn_a)
                    .await
                    .unwrap()
                    .expect("the committed prefix landed durably");
                assert_eq!(
                    durable_a
                        .devices
                        .iter()
                        .map(|device| device.device_id())
                        .collect::<Vec<_>>(),
                    vec![0, 2],
                    "A updated durably (fail_a_cache={fail_a_cache})"
                );
                assert!(
                    !client
                        .device_topology
                        .unchanged_for(stamp, &member_index(pn_a)),
                    "pre-batch stamp rejects stale work for A (fail_a_cache={fail_a_cache})"
                );
                // Every position is reconciled on backend failure,
                // whether A's cache insert succeeded or not: the
                // committed row repopulates from storage on the next
                // read, and no optimistic publish survives.
                assert!(
                    client.device_registry_cache.get(pn_a).await.is_none(),
                    "A alias is evicted on backend failure (fail_a_cache={fail_a_cache})"
                );
                let visible_a = client
                    .load_device_record_for_jid(&Jid::pn(pn_a))
                    .await
                    .expect("committed A roster repopulates from storage");
                assert_eq!(
                    visible_a
                        .devices
                        .iter()
                        .map(|device| device.device_id())
                        .collect::<Vec<_>>(),
                    vec![0, 2],
                    "committed A roster repopulates from storage (fail_a_cache={fail_a_cache})"
                );
            }
            client.signal_shutdown_sync();
        }
    }

    /// When both cache invalidations fail but the durable delete
    /// succeeds, topology still advances exactly once so memos cannot
    /// ride the retained stale entry.
    #[tokio::test]
    async fn guarded_invalidate_records_topology_once_when_cache_delete_fails() {
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store.clone() as Arc<dyn crate::cache_store::CacheStore>
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "guarded_invalidate_topology",
            Arc::new(crate::test_utils::MockHttpClient),
            config,
        )
        .await;
        let user = "12025550999";
        setup_device_record(&client, user, &[0]).await;

        store
            .fail_delete
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let guard = client.device_topology.lock_registry().await;
        let before = client.device_topology.current();
        let result = client
            .try_invalidate_device_cache_guarded(user, &guard)
            .await;
        assert!(result.is_err(), "cache delete failure propagates");
        assert_eq!(
            client.device_topology.current(),
            before + 1,
            "topology advances once despite both cache attempts failing"
        );
        assert!(
            client.device_registry_cache.get(user).await.is_some(),
            "stale entry is retained while the store fails"
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .get_devices(user)
                .await
                .unwrap()
                .is_none(),
            "durable row was deleted"
        );

        store
            .fail_delete
            .store(false, std::sync::atomic::Ordering::SeqCst);
        client
            .try_invalidate_device_cache_guarded(user, &guard)
            .await
            .unwrap();
        assert!(
            client.device_registry_cache.get(user).await.is_none(),
            "recovery clears the stale entry"
        );
    }

    // -- DM device-list memo --

    /// Fictitious identities for the DM memo tests.
    const DM_RECIPIENT_PN: &str = "5511999991001";
    const DM_RECIPIENT_LID: &str = "100000000001001";
    pub(super) const DM_OWN_PN: &str = "5511999992002";
    const DM_OWN_LID: &str = "100000000002002";
    const DM_REPAIRED_OWN_PN: &str = "5511999993003";

    pub(super) fn dm_own_jid() -> Jid {
        let mut own = Jid::pn(DM_OWN_PN);
        own.device = 1;
        own
    }

    pub(super) fn dm_own_lid_jid() -> Jid {
        let mut lid = Jid::lid(DM_OWN_LID);
        lid.device = 1;
        lid
    }

    /// Device ids resolved for one user, sorted, so assertions read as the
    /// device set instead of a fan-out order that is deliberately unstable.
    pub(super) fn device_ids_of(devices: &[Jid], user: &str) -> Vec<u16> {
        let mut ids: Vec<u16> = devices
            .iter()
            .filter(|jid| jid.user == user)
            .map(|jid| jid.device)
            .collect();
        ids.sort_unstable();
        ids
    }

    fn dm_recomputes(client: &Arc<Client>) -> u64 {
        client
            .dm_devices_memo_recomputes
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Seed a device record straight into the registry cache WITHOUT recording a
    /// topology change, so a memo that is really hitting must serve it stale.
    async fn setup_hosted_device_record(client: &Arc<Client>, user: &str, devices: &[(u16, bool)]) {
        let record = wacore::store::traits::DeviceListRecord {
            user: user.into(),
            devices: devices
                .iter()
                .map(|&(id, hosted)| {
                    wacore::store::traits::DeviceInfo::new(id, None).with_hosting(hosted)
                })
                .collect(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client
            .device_registry_cache
            .raw_insert_for_tests(user.into(), Arc::new(record))
            .await;
    }

    /// Publish a device record through the real write path, which records the
    /// topology change every invalidation rule depends on.
    async fn publish_device_record(client: &Arc<Client>, user: &str, device_ids: &[u16]) {
        let record = wacore::store::traits::DeviceListRecord {
            user: user.into(),
            devices: device_ids
                .iter()
                .map(|&id| wacore::store::traits::DeviceInfo::new(id, None))
                .collect(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client
            .update_device_list(record)
            .await
            .expect("device list should publish");
    }

    async fn resolve_dm(
        client: &Arc<Client>,
        recipient: &Jid,
        freshness: crate::cache::Freshness,
    ) -> Result<Arc<wacore::send::ResolvedDmDevices>, crate::usync::DeviceSyncError> {
        let own = dm_own_jid();
        client
            .resolve_dm_devices_memoized(recipient, recipient, &own, None, freshness)
            .await
    }

    /// A repeat DM must serve the memo: proved by a raw registry write that
    /// records NO topology change still being served stale, with the recompute
    /// counter unmoved.
    #[tokio::test]
    async fn dm_devices_memo_hits_on_a_repeat_send() {
        let client = create_test_client().await;
        setup_device_record(&client, DM_RECIPIENT_PN, &[0, 3]).await;
        setup_device_record(&client, DM_OWN_PN, &[0, 1, 2]).await;
        let recipient = Jid::pn(DM_RECIPIENT_PN);

        let first = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("first resolve");
        assert_eq!(device_ids_of(first.devices(), DM_RECIPIENT_PN), vec![0, 3]);
        // Our own sending device (1) is excluded; the companions remain.
        assert_eq!(device_ids_of(first.devices(), DM_OWN_PN), vec![0, 2]);
        assert_eq!(dm_recomputes(&client), 1);

        setup_device_record(&client, DM_RECIPIENT_PN, &[0, 3, 9]).await;
        let second = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("second resolve");
        assert_eq!(
            device_ids_of(second.devices(), DM_RECIPIENT_PN),
            vec![0, 3],
            "an untracked raw write must be served stale, proving this was a memo hit"
        );
        assert_eq!(dm_recomputes(&client), 1, "a hit must not recompute");
        assert!(
            Arc::ptr_eq(&first, &second),
            "a hit shares the snapshot instead of rebuilding it"
        );
    }

    #[tokio::test]
    async fn dm_devices_memo_restamps_in_place_after_an_unrelated_write() {
        let client = create_test_client().await;
        setup_device_record(&client, DM_RECIPIENT_PN, &[0, 3]).await;
        setup_device_record(&client, DM_OWN_PN, &[0, 1, 2]).await;
        let recipient = Jid::pn(DM_RECIPIENT_PN);
        let freshness = crate::cache::Freshness::CachePreferred;
        let first = resolve_dm(&client, &recipient, freshness).await.unwrap();
        let memo = client.dm_devices_memo.get(&recipient).await.unwrap();

        publish_device_record(&client, "15550103177", &[0, 7]).await;
        let reused = resolve_dm(&client, &recipient, freshness).await.unwrap();
        assert!(Arc::ptr_eq(&first, &reused));
        assert!(Arc::ptr_eq(
            &memo,
            &client.dm_devices_memo.get(&recipient).await.unwrap()
        ));
        assert_eq!(
            memo.generation.load(std::sync::atomic::Ordering::Acquire),
            client.device_topology.current()
        );
        assert_eq!(dm_recomputes(&client), 1);

        publish_device_record(&client, DM_RECIPIENT_PN, &[0, 3, 9]).await;
        let updated = resolve_dm(&client, &recipient, freshness).await.unwrap();
        assert_eq!(
            device_ids_of(updated.devices(), DM_RECIPIENT_PN),
            vec![0, 3, 9]
        );
        assert_eq!(dm_recomputes(&client), 2);
    }

    /// `Freshness::Refresh` must never be answered from the memo: it enters the
    /// recompute body (and here fails on the offline usync) instead of returning
    /// the warm entry.
    #[tokio::test]
    async fn dm_devices_memo_refresh_bypasses_the_memo() {
        let client = create_test_client().await;
        setup_device_record(&client, DM_RECIPIENT_PN, &[0, 3]).await;
        setup_device_record(&client, DM_OWN_PN, &[0, 1, 2]).await;
        let recipient = Jid::pn(DM_RECIPIENT_PN);

        resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("warm the memo");
        assert_eq!(dm_recomputes(&client), 1);

        let refreshed = resolve_dm(&client, &recipient, crate::cache::Freshness::Refresh).await;
        assert!(
            refreshed.is_err(),
            "Refresh must attempt the authoritative usync, not answer from the memo"
        );
        assert_eq!(
            dm_recomputes(&client),
            2,
            "Refresh must enter the recompute body"
        );
    }

    /// A device added to the recipient reaches the next message.
    #[tokio::test]
    async fn dm_devices_memo_invalidates_on_device_add() {
        let client = create_test_client().await;
        publish_device_record(&client, DM_RECIPIENT_PN, &[0, 3]).await;
        publish_device_record(&client, DM_OWN_PN, &[0, 1, 2]).await;
        let recipient = Jid::pn(DM_RECIPIENT_PN);

        let first = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("first resolve");
        assert_eq!(device_ids_of(first.devices(), DM_RECIPIENT_PN), vec![0, 3]);
        resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("repeat resolve");
        assert_eq!(
            dm_recomputes(&client),
            1,
            "the memo must be warm to invalidate"
        );

        publish_device_record(&client, DM_RECIPIENT_PN, &[0, 3, 9]).await;

        let second = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("second resolve");
        assert_eq!(
            device_ids_of(second.devices(), DM_RECIPIENT_PN),
            vec![0, 3, 9],
            "a newly added device must not be missed by the fan-out"
        );
        assert_eq!(
            dm_recomputes(&client),
            2,
            "the add must force exactly one recompute"
        );
    }

    /// A device removed from the recipient stops being addressed.
    #[tokio::test]
    async fn dm_devices_memo_invalidates_on_device_remove() {
        let client = create_test_client().await;
        publish_device_record(&client, DM_RECIPIENT_PN, &[0, 3]).await;
        publish_device_record(&client, DM_OWN_PN, &[0, 1, 2]).await;
        let recipient = Jid::pn(DM_RECIPIENT_PN);

        let first = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("first resolve");
        assert_eq!(device_ids_of(first.devices(), DM_RECIPIENT_PN), vec![0, 3]);
        resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("repeat resolve");
        assert_eq!(
            dm_recomputes(&client),
            1,
            "the memo must be warm to invalidate"
        );

        publish_device_record(&client, DM_RECIPIENT_PN, &[0]).await;

        let second = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("second resolve");
        assert_eq!(
            device_ids_of(second.devices(), DM_RECIPIENT_PN),
            vec![0],
            "a removed device must drop out of the fan-out"
        );
        assert_eq!(
            dm_recomputes(&client),
            2,
            "the removal must force exactly one recompute"
        );
    }

    /// A learned PN <-> LID mapping changes which record a lookup resolves to,
    /// so it must invalidate even though no device row was touched. Proved with
    /// an untracked raw write that only a real recompute can observe.
    #[tokio::test]
    async fn dm_devices_memo_invalidates_on_lid_pn_migration() {
        let client = create_test_client().await;
        setup_device_record(&client, DM_RECIPIENT_PN, &[0, 3]).await;
        setup_device_record(&client, DM_OWN_PN, &[0, 1, 2]).await;
        let recipient = Jid::pn(DM_RECIPIENT_PN);

        let first = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("first resolve");
        assert_eq!(device_ids_of(first.devices(), DM_RECIPIENT_PN), vec![0, 3]);
        resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("repeat resolve");
        assert_eq!(
            dm_recomputes(&client),
            1,
            "the memo must be warm to invalidate"
        );

        setup_device_record(&client, DM_RECIPIENT_PN, &[0, 3, 9]).await;
        setup_lid_pn(&client, DM_RECIPIENT_LID, DM_RECIPIENT_PN).await;

        let second = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("second resolve");
        assert_eq!(
            device_ids_of(second.devices(), DM_RECIPIENT_PN),
            vec![0, 3, 9],
            "a mapping change must invalidate the memo, not re-stamp it"
        );

        // The same identity addressed as a LID resolves through the mapping to
        // the same record, in the LID namespace.
        let lid_recipient = Jid::lid(DM_RECIPIENT_LID);
        let via_lid = resolve_dm(
            &client,
            &lid_recipient,
            crate::cache::Freshness::CachePreferred,
        )
        .await;
        assert!(
            via_lid.is_err(),
            "a LID-addressed DM without a known own LID must be rejected, not silently mis-addressed"
        );

        let via_lid = client
            .resolve_dm_devices_memoized(
                &lid_recipient,
                &lid_recipient,
                &dm_own_jid(),
                Some(&dm_own_lid_jid()),
                crate::cache::Freshness::CachePreferred,
            )
            .await
            .expect("LID resolve");
        assert_eq!(
            device_ids_of(via_lid.devices(), DM_RECIPIENT_LID),
            vec![0, 3, 9]
        );
        assert!(
            via_lid.devices().iter().all(|jid| jid.is_lid()),
            "a LID recipient must not be mixed with PN-addressed own devices"
        );
    }

    mod dm_identity;

    /// Hosted devices are included in 1:1 DM fan-out for WhatsApp Business Coexistence
    /// (WA Web: WAWebSendUserMsgJob and WAWebDBDeviceListFanout), on the memoized
    /// path exactly as on the cold one.
    #[tokio::test]
    async fn dm_devices_memo_includes_hosted_devices() {
        let client = create_test_client().await;
        setup_hosted_device_record(
            &client,
            DM_RECIPIENT_PN,
            &[(0, false), (2, true), (5, false)],
        )
        .await;
        setup_hosted_device_record(&client, DM_OWN_PN, &[(0, false), (1, false), (3, true)]).await;
        let recipient = Jid::pn(DM_RECIPIENT_PN);

        let first = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("first resolve");
        assert_eq!(
            device_ids_of(first.devices(), DM_RECIPIENT_PN),
            vec![0, 2, 5],
            "recipient hosted device (:2) is included"
        );
        assert_eq!(
            device_ids_of(first.devices(), DM_OWN_PN),
            vec![0, 3],
            "own hosted device (:3) is included"
        );

        let recipient_hosted = first
            .devices()
            .iter()
            .find(|j| j.user == DM_RECIPIENT_PN && j.device == 2)
            .expect("recipient hosted device present");
        assert_eq!(recipient_hosted.server, Server::Hosted);

        let own_hosted = first
            .devices()
            .iter()
            .find(|j| j.user == DM_OWN_PN && j.device == 3)
            .expect("own hosted device present");
        assert_eq!(own_hosted.server, Server::Hosted);

        let second = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("second resolve");
        assert_eq!(dm_recomputes(&client), 1);
        assert!(Arc::ptr_eq(&first, &second));
    }

    /// When sending to a LID recipient, own hosted devices are properly aligned to
    /// Server::HostedLid alongside regular companion devices.
    #[tokio::test]
    async fn dm_devices_memo_includes_hosted_devices_with_lid_recipient() {
        let client = create_test_client().await;
        setup_hosted_device_record(&client, DM_RECIPIENT_LID, &[(0, false), (99, true)]).await;
        setup_hosted_device_record(&client, DM_OWN_PN, &[(0, false), (1, false), (99, true)]).await;
        let recipient = Jid::lid(DM_RECIPIENT_LID);

        let own = dm_own_jid();
        let own_lid = dm_own_lid_jid();

        let resolved = client
            .resolve_dm_devices_memoized(
                &recipient,
                &recipient,
                &own,
                Some(&own_lid),
                crate::cache::Freshness::CachePreferred,
            )
            .await
            .expect("resolve with LID recipient");

        assert_eq!(
            device_ids_of(resolved.devices(), DM_RECIPIENT_LID),
            vec![0, 99]
        );
        assert_eq!(device_ids_of(resolved.devices(), DM_OWN_LID), vec![0, 99]);

        let own_hosted = resolved
            .devices()
            .iter()
            .find(|j| j.user == DM_OWN_LID && j.device == 99)
            .expect("own hosted device aligned to LID");
        assert_eq!(own_hosted.server, Server::HostedLid);

        let recipient_hosted = resolved
            .devices()
            .iter()
            .find(|j| j.user == DM_RECIPIENT_LID && j.device == 99)
            .expect("recipient hosted device");
        assert_eq!(recipient_hosted.server, Server::HostedLid);

        assert!(
            resolved.devices().iter().all(|j| j.server.is_lid_family()),
            "all devices must belong to the LID family for a LID recipient"
        );
    }

    /// The memo is keyed by recipient only, so the sending identity it was built
    /// for is part of its validity: a first-time-known own LID or a re-pair must
    /// never be served an entry built as somebody else.
    #[tokio::test]
    async fn dm_devices_memo_pins_the_sending_identity() {
        let client = create_test_client().await;
        setup_device_record(&client, DM_RECIPIENT_PN, &[0]).await;
        setup_device_record(&client, DM_OWN_PN, &[0, 1, 2]).await;
        setup_device_record(&client, DM_REPAIRED_OWN_PN, &[0]).await;
        let recipient = Jid::pn(DM_RECIPIENT_PN);
        let own = dm_own_jid();

        let warm = client
            .resolve_dm_devices_memoized(
                &recipient,
                &recipient,
                &own,
                None,
                crate::cache::Freshness::CachePreferred,
            )
            .await
            .expect("warm the memo");
        assert_eq!(dm_recomputes(&client), 1);

        // A first-time-known own LID changes both the sender exclusion and the
        // PN->LID realignment rule, so the entry built without it must miss.
        let with_lid = client
            .resolve_dm_devices_memoized(
                &recipient,
                &recipient,
                &own,
                Some(&dm_own_lid_jid()),
                crate::cache::Freshness::CachePreferred,
            )
            .await
            .expect("resolve once the own LID is known");
        assert_eq!(
            dm_recomputes(&client),
            2,
            "a changed sending identity must recompute"
        );
        assert!(!Arc::ptr_eq(&warm, &with_lid));

        // A re-pair under a different account must not inherit the previous
        // account's companion devices.
        let mut repaired_own = Jid::pn(DM_REPAIRED_OWN_PN);
        repaired_own.device = 1;
        let repaired = client
            .resolve_dm_devices_memoized(
                &recipient,
                &recipient,
                &repaired_own,
                None,
                crate::cache::Freshness::CachePreferred,
            )
            .await
            .expect("resolve as the re-paired account");
        assert_eq!(dm_recomputes(&client), 3);
        assert!(
            device_ids_of(repaired.devices(), DM_OWN_PN).is_empty(),
            "the previous account's companions must not survive a re-pair"
        );
        assert_eq!(
            device_ids_of(repaired.devices(), DM_REPAIRED_OWN_PN),
            vec![0]
        );
    }

    /// A degraded resolution (registry miss whose network warm-up also failed)
    /// must NOT be memoized, or one failed warm-up would pin a chat to the
    /// bare-jid fan-out for as long as the entry lives.
    #[tokio::test]
    async fn dm_devices_memo_skips_a_degraded_fallback() {
        let client = create_test_client().await;
        setup_device_record(&client, DM_OWN_PN, &[0, 1, 2]).await;
        let recipient = Jid::pn(DM_RECIPIENT_PN);

        let fallback = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("fallback resolve");
        assert_eq!(
            device_ids_of(fallback.devices(), DM_RECIPIENT_PN),
            vec![0],
            "an unknown recipient falls back to the bare jid"
        );

        // Untracked raw write: only a recompute can see it.
        setup_device_record(&client, DM_RECIPIENT_PN, &[0, 7]).await;
        let healed = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("healed resolve");
        assert_eq!(
            device_ids_of(healed.devices(), DM_RECIPIENT_PN),
            vec![0, 7],
            "the next send must retry the resolution instead of reusing the fallback"
        );
    }

    // -- Retained memory --

    /// A group memo of `members` users, each contributing `devices_per_user`
    /// resolved devices in both namespaces — the shape a community group
    /// actually parks in the cache for the life of the connection.
    fn group_memo_fixture(members: usize, devices_per_user: usize) -> GroupDevicesMemo {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let mut participants = Vec::with_capacity(members);
        let mut lid_to_pn = HashMap::with_capacity(members);
        for i in 0..members {
            let lid_user = wacore_binary::CompactString::from(format!("1000000{i:08}"));
            let pn_user = wacore_binary::CompactString::from(format!("5511{i:09}"));
            participants.push(Jid::lid(lid_user.clone()));
            lid_to_pn.insert(lid_user, Jid::pn(pn_user));
        }
        let group_info = Arc::new(GroupRoutingInfo::with_lid_to_pn_map(
            participants.clone(),
            AddressingMode::Lid,
            lid_to_pn.clone(),
        ));

        // Reserved the way `get_user_devices_owned` does — two devices per
        // input user — and then grown past it, so the fixture carries the same
        // idle capacity a real fan-out hands the memo.
        let mut devices = Vec::with_capacity(members * 2);
        for participant in &participants {
            for device in 0..devices_per_user {
                devices.push(Jid::lid_device(participant.user.clone(), device as u16));
            }
        }

        // Exactly what `resolve_group_devices_memoized` builds: every member in
        // both namespaces, plus the sender and every resolved device user.
        let mut member_index = MemberIndex::builder(participants.len() * 2 + devices.len() + 2);
        for participant in &participants {
            member_index.insert(&participant.user);
            if let Some(pn) = lid_to_pn.get(&participant.user) {
                member_index.insert(&pn.user);
            }
        }
        member_index.insert("5511999990000");
        for device in &devices {
            member_index.insert(&device.user);
        }

        GroupDevicesMemo {
            group_info: Arc::downgrade(&group_info),
            generation: AtomicU64::new(0),
            members: member_index.build(),
            devices: Arc::new(wacore::send::ResolvedGroupDevices::new(devices)),
            sender_revision: 0,
            sender_projection: None,
            aliases: Box::default(),
        }
        // `group_info` drops here on purpose: the memo retains only the
        // allocation header behind its `Weak`, which is the point of the Weak
        // and is what the bound below must be measured against.
    }

    /// The memo is per group and lives as long as the group stays warm, so its
    /// cost has to be a bound rather than a comment. Measured per (member,
    /// device) pair because both halves scale with it: the membership index is
    /// keyed by user and the device list by device. Budget: rebaseline per
    /// [layout asserts](../../agent_docs/testing.md).
    #[test]
    fn group_devices_memo_retained_bytes_stay_bounded() {
        use wacore::stats::HeapSize;

        const MEMBERS: usize = 1024;
        const DEVICES_PER_USER: usize = 3;

        let memo = group_memo_fixture(MEMBERS, DEVICES_PER_USER);
        let per_device =
            (size_of::<GroupDevicesMemo>() + memo.heap_bytes()) / (MEMBERS * DEVICES_PER_USER);
        assert!(
            per_device <= 37,
            "a warm 1024-member group memo must stay within 37 B per resolved device, \
             got {per_device}"
        );
    }
}
