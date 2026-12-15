//! Device Registry methods for Client.
//!
//! Manages the device registry cache for tracking known devices per user.
//! Uses LID-first storage with bidirectional lookup support.

use log::{debug, info, warn};
use portable_atomic::AtomicU64;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use wacore_binary::{Jid, JidExt as _, Server};

use super::Client;
use super::device_topology::DeviceRegistryMutationGuard;
use super::member_index::MemberIndex;

const SIGNAL_NAMESPACE_COUNT: usize = 4;

#[derive(Clone, Copy)]
enum RegistryReadKind {
    Single { include_empty: bool },
    Batch,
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
            RegistryReadKind::Single { include_empty } => {
                let mut selected = Vec::new();
                for key in keys {
                    match backend.get_devices(key).await {
                        Ok(Some(record)) if include_empty || !record.devices.is_empty() => {
                            selected.push(record);
                            break;
                        }
                        Ok(_) => {}
                        Err(error) => warn!(
                            "device registry DB lookup failed for {}: {error}",
                            wacore_binary::jid::ObservedJid::from(*key)
                        ),
                    }
                }
                selected
            }
        };
        let include_empty = matches!(
            kind,
            RegistryReadKind::Single {
                include_empty: true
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

/// Per-group device-list snapshot for `resolve_group_devices_memoized`.
/// Valid while the producing `GroupRoutingInfo` Arc is still the cached one AND the
/// device-topology generation is unchanged.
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
}

impl wacore::stats::HeapSize for GroupDevicesMemo {
    fn heap_bytes(&self) -> usize {
        // The Weak keeps only the GroupRoutingInfo allocation header alive; the memo
        // does not retain its payload.
        self.members.heap_bytes() + self.devices.heap_bytes()
    }
}

/// Per-recipient DM fan-out snapshot for `resolve_dm_devices_memoized`.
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
}

impl wacore::stats::HeapSize for DmDevicesMemo {
    fn heap_bytes(&self) -> usize {
        self.own_pn.heap_bytes()
            + self.own_lid.as_ref().map_or(0, |lid| lid.heap_bytes())
            + self.members.heap_bytes()
            + self.devices.heap_bytes()
    }
}

/// Result of resolving a user identifier to lookup keys.
/// This makes the LID/PN relationship explicit instead of using magic indices.
#[derive(Debug, Clone)]
enum UserLookupKeys {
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
    Unknown { user: wacore_binary::CompactString },
}

impl UserLookupKeys {
    /// Returns all keys to try for lookups, in preference order.
    fn all_keys(&self) -> impl Iterator<Item = &str> {
        let (first, second) = match self {
            Self::LidWithPn { lid, pn } | Self::PnWithLid { lid, pn } => {
                (lid.as_str(), Some(pn.as_str()))
            }
            Self::Unknown { user } => (user.as_str(), None),
        };
        std::iter::once(first).chain(second)
    }

    /// Returns the canonical (preferred) key for storage.
    fn canonical_key(&self) -> &str {
        match self {
            Self::LidWithPn { lid, .. } | Self::PnWithLid { lid, .. } => lid,
            Self::Unknown { user } => user,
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
        }
    }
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
    /// The input set is a pure function of `group_info` (participants + LID
    /// normalization), so the memo is valid exactly while BOTH hold:
    /// the same `GroupRoutingInfo` snapshot (`Arc` identity — any metadata refresh or
    /// membership change produces a new `Arc`) and an unchanged
    /// `device_topology_generation` (any registry/mapping write bumps it).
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
        let generation;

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
            } else if memo_generation == generation {
                // Refcount bump: the snapshot is immutable, so a hit shares
                // it instead of cloning the device Vec.
                self.device_memo_counters.record_group_devices(Outcome::Hit);
                return Ok(Arc::clone(&memo.devices));
            } else if self
                .device_topology
                .unchanged_for(memo_generation, &memo.members)
            {
                // Stale stamp, but every change since it touched only users
                // outside this group: re-stamp instead of recomputing, so
                // write storms on unrelated groups don't tank the hit rate.
                // Any doubt (log overflow, member touched) falls through to
                // the recompute below.
                self.device_memo_counters
                    .record_group_devices(Outcome::Restamp);
                // A concurrent validation may have published a later stamp.
                memo.generation.fetch_max(generation, Ordering::AcqRel);
                return Ok(Arc::clone(&memo.devices));
            } else {
                self.device_memo_counters
                    .record_group_devices(Outcome::MissTopology);
            }
        } else {
            generation = self.device_topology.current();
            self.device_memo_counters
                .record_group_devices(Outcome::MissAbsent);
        }

        let (devices, complete) = self
            .resolve_group_devices_checked(
                group_info,
                own_sending_jid,
                crate::cache::Freshness::CachePreferred,
            )
            .await?;
        if !complete {
            return Ok(Arc::new(devices));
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
        let members = members.build();

        let devices = Arc::new(devices);
        self.group_devices_memo
            .insert(
                group.clone(),
                Arc::new(GroupDevicesMemo {
                    group_info: Arc::downgrade(group_info),
                    generation: AtomicU64::new(generation),
                    members,
                    devices: Arc::clone(&devices),
                }),
            )
            .await;
        Ok(devices)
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
            .map(|(devices, _)| devices)
    }

    /// As [`Self::resolve_group_devices_uncached`], plus whether every member
    /// resolved. A partial view must not be memoized: a member rejected on a
    /// transient failure writes nothing to the topology, so a memo would keep
    /// it out of the fanout until an unrelated change.
    async fn resolve_group_devices_checked(
        &self,
        group_info: &wacore::client::context::GroupRoutingInfo,
        own_sending_jid: &Jid,
        freshness: crate::cache::Freshness,
    ) -> Result<(wacore::send::ResolvedGroupDevices, bool), crate::usync::DeviceSyncError> {
        let is_lid_mode = group_info.addressing_mode == wacore::types::message::AddressingMode::Lid;
        let mut jids_to_resolve: Vec<Jid> = group_info
            .participants
            .iter()
            .map(|jid| {
                if is_lid_mode
                    && jid.is_lid()
                    && let Some(pn) = group_info.phone_jid_for_lid_user(&jid.user)
                {
                    return pn.to_non_ad();
                }
                jid.to_non_ad()
            })
            .collect();
        if !group_info
            .participants
            .iter()
            .any(|participant| wacore_binary::JidExt::is_same_user_as(participant, own_sending_jid))
        {
            let own = if is_lid_mode
                && own_sending_jid.is_lid()
                && let Some(pn) = group_info.phone_jid_for_lid_user(&own_sending_jid.user)
            {
                pn.to_non_ad()
            } else {
                own_sending_jid.to_non_ad()
            };
            jids_to_resolve.push(own);
        }

        let (mut devices, complete) = match freshness {
            crate::cache::Freshness::CachePreferred => {
                self.get_group_user_devices_owned(jids_to_resolve).await?
            }
            crate::cache::Freshness::Refresh => (
                self.refresh_group_user_devices(jids_to_resolve).await?,
                true,
            ),
        };
        if is_lid_mode {
            // WA Web expects LID addressing in SKDM <to> nodes for LID groups.
            devices = devices
                .into_iter()
                .map(|d| group_info.phone_device_jid_into_lid(d))
                .collect();
        }
        let devices = self
            .normalize_group_devices_for_addressing_mode(devices, is_lid_mode)
            .await;
        Ok((devices, complete))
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
    /// the group query itself carried; this pass covers the rest through
    /// the global LID↔PN cache, then drops what remains unconvertible.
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
    ) -> wacore::send::ResolvedGroupDevices {
        let mut normalized = Vec::with_capacity(devices.len());
        let mut frozen: Vec<(Jid, Jid)> = Vec::new();
        let mut dropped = 0usize;
        for device in devices {
            // `Some(wire)` survives, `None` drops. Only the PN-mode LID
            // conversion differs from its wire form, so only it records a
            // frozen pair. The LID-mode PN conversion lands on its own
            // Signal address, and an already-matching device is its own.
            let wire = match (is_lid_mode, device.server) {
                (true, server) if server.is_pn_family() => {
                    match self.lid_pn_cache.get_current_lid(&device.user).await {
                        Some(lid) => Some(
                            Jid::lid(lid).with_device_hosting(device.device, device.is_hosted()),
                        ),
                        None => None,
                    }
                }
                (false, server) if server.is_lid_family() => {
                    // A stale reverse row would convert this LID to a phone
                    // number whose current LID is a different account. Only a
                    // reciprocal pair converges, so anything else drops.
                    match self
                        .lid_pn_cache
                        .reciprocal_phone_number(&device.user)
                        .await
                    {
                        Some(pn) => {
                            let converted =
                                Jid::pn(pn).with_device_hosting(device.device, device.is_hosted());
                            frozen.push((converted.clone(), device));
                            Some(converted)
                        }
                        None => None,
                    }
                }
                _ if device.server.is_lid_family() == is_lid_mode => Some(device),
                _ => None,
            };
            match wire {
                Some(wire) => normalized.push(wire),
                None => dropped += 1,
            }
        }
        if dropped > 0 {
            warn!(
                "Dropped {dropped} incorrectly addressed group device(s) from a {}-mode fan-out",
                if is_lid_mode { "lid" } else { "pn" }
            );
        }
        // The constructor sorts and deduplicates under the canonical device
        // key and prunes the frozen pairs to surviving wire devices.
        wacore::send::ResolvedGroupDevices::with_frozen_signal_addresses(normalized, frozen)
    }

    /// Resolve the DM fan-out (recipient devices + our own companions),
    /// memoized per recipient.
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
    pub(crate) async fn resolve_dm_devices_memoized(
        &self,
        to: &Jid,
        recipient_bare: &Jid,
        own_jid: &Jid,
        own_lid: Option<&Jid>,
        freshness: crate::cache::Freshness,
    ) -> Result<Arc<wacore::send::ResolvedDmDevices>, crate::usync::DeviceSyncError> {
        // Refresh asks for the server's truth, so a memo hit would serve
        // exactly what the caller asked to bypass. Store-backed registry or
        // mapping caches can be written by OTHER processes (e.g. a shared
        // Redis across pods), which this process's topology tracker cannot
        // observe, so the memo's freshness contract does not hold there.
        if freshness == crate::cache::Freshness::Refresh || !self.device_memos_enabled {
            let (devices, _) = self
                .resolve_dm_devices_uncached(to, recipient_bare, own_jid, own_lid, freshness)
                .await?;
            return Ok(Arc::new(wacore::send::ResolvedDmDevices::new(
                devices, own_jid, own_lid,
            )));
        }

        // Load the generation BEFORE resolving (do NOT move this after the
        // registry reads): a write racing the resolve bumps it afterwards, so
        // the memo we store is already stale by its own stamp and the next
        // read revalidates. Loading after would stamp racing writes as seen
        // and serve their effects stale.
        let generation = self.device_topology.current();

        if let Some(memo) = self.dm_devices_memo.get(recipient_bare).await
            && memo.own_pn == *own_jid
            && memo.own_lid.as_ref() == own_lid
        {
            // Re-read after the await above: a device-list update can land
            // while the memo is being loaded, and validating the hit against
            // the pre-await snapshot would serve the pre-write fan-out, which
            // is exactly the missed-device case this memo must never cause.
            // The store below deliberately keeps the earlier snapshot, so a
            // racing write leaves the stored entry stale by its own stamp.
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

        let (devices, complete) = self
            .resolve_dm_devices_uncached(to, recipient_bare, own_jid, own_lid, freshness)
            .await?;
        let resolved = Arc::new(wacore::send::ResolvedDmDevices::new(
            devices, own_jid, own_lid,
        ));
        // A partial resolution (registry miss whose network warm-up also
        // failed) falls back to the bare recipient jid or silently drops our
        // companions. Memoizing it would turn one failed warm-up into a
        // permanently degraded chat, so only a complete one is stored.
        if complete {
            let members = self
                .dm_memo_members(recipient_bare, own_jid, own_lid, resolved.devices())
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
    /// The second return value is whether this is a COMPLETE resolution, i.e.
    /// every registry lookup it needed answered. A partial one is degraded
    /// (bare-jid fallback, or missing companions) and must not be memoized.
    async fn resolve_dm_devices_uncached(
        &self,
        to: &Jid,
        recipient_bare: &Jid,
        own_jid: &Jid,
        own_lid: Option<&Jid>,
        freshness: crate::cache::Freshness,
    ) -> Result<(Vec<Jid>, bool), crate::usync::DeviceSyncError> {
        #[cfg(test)]
        self.dm_devices_memo_recomputes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        if freshness == crate::cache::Freshness::Refresh {
            self.refresh_user_devices(vec![recipient_bare.to_non_ad(), own_jid.to_non_ad()])
                .await?;
        }

        // Local registry first; network warm only on miss to avoid
        // unnecessary LID-migration side effects from get_user_devices
        let mut recipient_cached = self.get_devices_from_registry(recipient_bare).await;
        if recipient_cached.is_none() {
            if let Err(e) = self.get_user_devices(std::slice::from_ref(to)).await {
                // The bare-JID fallback below can drop companion devices, so
                // leave a trace when the warmup that would prevent it fails.
                warn!("device-list warmup for {} failed: {e:#}", to.observe());
            }
            recipient_cached = self.get_devices_from_registry(recipient_bare).await;
        }

        let is_self_dm = crate::send::is_self_dm_recipient(recipient_bare, own_jid, own_lid);

        // Skip the own-device lookup only when we already have the
        // recipient's list: that record covers every own device in a
        // single namespace. If `recipient_cached` is `None` (cache miss
        // + warmup failed), the PN-keyed `own_cached` is the only thing
        // standing between us and a bare-JID fallback that would drop
        // companion devices.
        let own_lookup_skipped = is_self_dm && recipient_cached.is_some();
        let own_cached: Option<Vec<Jid>> = if own_lookup_skipped {
            None
        } else {
            let mut cached = self.get_devices_from_registry(own_jid).await;
            if cached.is_none() {
                if let Err(e) = self.get_user_devices(std::slice::from_ref(own_jid)).await {
                    warn!("own device-list warmup failed: {e:#}");
                }
                cached = self.get_devices_from_registry(own_jid).await;
            }
            cached
        };

        let complete = recipient_cached.is_some() && (own_lookup_skipped || own_cached.is_some());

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

        // Exclude exact sender device (WA Web: isMeDevice in getFanOutList)
        // so ensure_e2e_sessions never creates a self-session
        all_dm_jids.retain(|j| {
            let is_sender = (j.is_same_user_as(own_jid) && j.device == own_jid.device)
                || own_lid.is_some_and(|lid| j.is_same_user_as(lid) && j.device == lid.device);
            !is_sender
        });

        // own_cached is keyed by the bot's PN, so own devices come back
        // PN-addressed (either Server::Pn or Server::Hosted). The server rejects
        // a stanza that mixes PN and LID participants, so align own devices to LID
        // for a LID recipient (whatsmeow switches ownID to LID before fanout;
        // Server::Pn becomes Server::Lid, Server::Hosted becomes Server::HostedLid).
        if recipient_bare.is_lid() {
            let lid = own_lid.ok_or(crate::usync::DeviceSyncErrorKind::MissingOwnLidForLidDm)?;
            for j in all_dm_jids.iter_mut() {
                if j.server.is_pn_family() && j.is_same_user_as(own_jid) {
                    *j = lid.with_device_hosting(j.device, j.is_hosted());
                }
            }
        }

        // Same-namespace dedup only; cross-namespace overlap is avoided
        // upstream via `is_self_dm_recipient`.
        wacore::types::jid::sort_dedup_by_device(&mut all_dm_jids);

        Ok((all_dm_jids, complete))
    }

    /// Every identifier a topology change relevant to this fan-out could be
    /// logged under. Registry writes record all lookup aliases of the user
    /// they touch and mapping writes record both sides, so covering both
    /// namespaces of every identity involved is what makes the scoped
    /// revalidation sound. Over-inclusion only costs a recompute; the set
    /// missing an identifier is what would serve stale.
    async fn dm_memo_members(
        &self,
        recipient_bare: &Jid,
        own_jid: &Jid,
        own_lid: Option<&Jid>,
        devices: &[Jid],
    ) -> MemberIndex {
        let mut members = MemberIndex::builder(devices.len() + 6);
        // The skip below is control flow, so it dedups on the identifiers
        // themselves and not on their fingerprints: a collision that skipped a
        // distinct user would leave that user's mapped counterpart out of the
        // index entirely, which is the one error direction the index must not
        // have. The set is one fan-out's worth of devices, so a linear scan
        // over borrowed strs beats a hash set.
        let mut probed: Vec<&str> = Vec::with_capacity(devices.len() + 3);
        for user in [recipient_bare.user.as_str(), own_jid.user.as_str()]
            .into_iter()
            .chain(own_lid.map(|lid| lid.user.as_str()))
            .chain(devices.iter().map(|d| d.user.as_str()))
        {
            members.insert(user);
            if probed.contains(&user) {
                // Already probed on an earlier pass; the mapping relation is
                // symmetric, so its counterpart is in too.
                continue;
            }
            probed.push(user);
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
        members.build()
    }

    /// Own both alias keys while publication releases its guards for host code.
    pub(crate) async fn device_registry_lookup_keys(&self, user: &str) -> Vec<String> {
        self.resolve_lookup_keys(user)
            .await
            .all_keys()
            .map(str::to_owned)
            .collect()
    }

    /// Resolve a user identifier to its lookup keys with type information.
    ///
    /// Returns a `UserLookupKeys` enum that explicitly represents:
    /// - `LidWithPn`: User is a LID with known phone number mapping
    /// - `PnWithLid`: User is a phone number with known LID mapping
    /// - `Unknown`: No LID-PN mapping exists (could be either type)
    async fn resolve_lookup_keys(&self, user: &str) -> UserLookupKeys {
        // Check if user is a LID (has a phone number mapping). The `user`-derived
        // key is built inline via CompactString (LID/PN are short), avoiding a
        // heap String per member on every group send.
        if let Some(pn) = self.lid_pn_cache.get_phone_number_compact(user).await {
            return UserLookupKeys::LidWithPn {
                lid: user.into(),
                pn,
            };
        }

        // Check if user is a PN (has a LID mapping)
        if let Some(lid) = self.lid_pn_cache.get_current_lid(user).await {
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
    async fn resolve_lookup_keys_for_jid(&self, jid: &Jid) -> UserLookupKeys {
        if jid.server == Server::Lid {
            if let Some(pn) = self.lid_pn_cache.get_phone_number_compact(&jid.user).await {
                return UserLookupKeys::LidWithPn {
                    lid: jid.user.as_str().into(),
                    pn,
                };
            }
            return UserLookupKeys::Unknown {
                user: jid.user.as_str().into(),
            };
        }
        if jid.server == Server::Pn {
            if let Some(lid) = self.lid_pn_cache.get_current_lid(&jid.user).await {
                return UserLookupKeys::PnWithLid {
                    lid,
                    pn: jid.user.as_str().into(),
                };
            }
            return UserLookupKeys::Unknown {
                user: jid.user.as_str().into(),
            };
        }
        self.resolve_lookup_keys(&jid.user).await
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
            UserLookupKeys::Unknown { .. } => None,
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
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        let lookup = self.resolve_lookup_keys_for_jid(user).await;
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

    /// Replace earlier cached aliases with the identities covered by a network result.
    pub(crate) async fn remove_superseded_cached_devices(
        &self,
        cached: &mut Vec<Jid>,
        fetched: &[Jid],
    ) {
        if cached.is_empty() || fetched.is_empty() {
            return;
        }
        // A response may teach a mapping after the caller's initial cache read.
        // Resolve each fetched identity once against one published mapping view.
        let _mapping_guard = self.lid_pn_cache.lock_mutation().await;
        let mut refreshed = HashSet::<wacore_binary::CompactString>::new();
        for device in fetched {
            if refreshed.contains(device.user.as_str()) {
                continue;
            }
            let lookup = self.resolve_lookup_keys_for_jid(device).await;
            refreshed.extend(lookup.all_keys().map(wacore_binary::CompactString::from));
        }
        cached.retain(|device| !refreshed.contains(device.user.as_str()));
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
        mut record: wacore::store::traits::DeviceListRecord,
        guard: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<(), wacore::store::error::StoreError> {
        let original_user = Arc::clone(&record.user);
        let lookup = self.resolve_lookup_keys(&original_user).await;
        // One allocation for the canonical name: the record carries it and
        // the cache is keyed by it, and both hold the same `Arc`.
        let canonical_key: Arc<str> = Arc::from(lookup.canonical_key());
        record.user = Arc::clone(&canonical_key);

        // Clone record for cache before moving to backend
        let record_for_cache = record.clone();

        // Record every lookup alias, not just canonical+original: a LID-keyed
        // update must also touch the mapped PN, or a PN-addressed group's memo
        // (whose member set only knows the PN side) would re-stamp stale.
        let cache_result = self
            .device_registry_cache
            .try_insert(
                guard,
                Arc::clone(&canonical_key),
                Arc::new(record_for_cache),
                lookup.all_keys(),
            )
            .await;

        let backend = self.persistence_manager.backend();
        backend.update_device_list(record).await?;

        // On the cache-failure flip path the original key is evicted by
        // the cleanup below rather than by `evict_lookup_aliases`, so
        // track whether that second eviction was confirmed.
        let mut original_eviction_confirmed = cache_result.is_ok();
        if *canonical_key != *original_user {
            // Invalidate before + after delete so a concurrent reader that
            // resurrects the cache from the about-to-be-deleted DB row still
            // gets cleared. Run the second invalidate unconditionally: even
            // if delete fails, the cache may have been repopulated with data
            // that no longer reflects our intent. On the cache-failure
            // path these are non-recording evictions; the single
            // full-alias record below covers topology exactly once.
            if cache_result.is_err() {
                let _ = self.device_registry_cache.try_evict(&original_user).await;
            } else {
                self.device_registry_cache
                    .invalidate(guard, &original_user)
                    .await;
            }
            if let Err(e) = backend.delete_devices(&original_user).await {
                warn!(
                    "Failed to delete stale device row under {} after canonical flip: {e}",
                    wacore_binary::jid::ObservedJid::from(&original_user)
                );
            }
            if cache_result.is_err() {
                original_eviction_confirmed = self
                    .device_registry_cache
                    .try_evict(&original_user)
                    .await
                    .is_ok();
            } else {
                self.device_registry_cache
                    .invalidate(guard, &original_user)
                    .await;
            }
            debug!(
                "Device registry: stored under LID {} (resolved from {})",
                wacore_binary::jid::ObservedJid::from(&canonical_key),
                wacore_binary::jid::ObservedJid::from(&original_user)
            );
        }

        if let Err(e) = cache_result {
            // The durable row landed but the cache write did not.
            // Evict every alias so no stale entry shadows the durable
            // row (the flip cleanup above already evicted the original
            // key on this path), and record the full alias set once.
            // When every alias eviction is confirmed, the durable row
            // is the truth and the next read repopulates the cache, so
            // the patch counts as persisted and remaining companions
            // in a notification still process. Only an unconfirmed
            // eviction reports the failure for retry.
            let flipped = *canonical_key != *original_user;
            let evicted = self
                .evict_lookup_aliases(&lookup, &original_user, flipped)
                .await
                && (!flipped || original_eviction_confirmed);
            self.device_topology
                .record_registry(guard, lookup.all_keys());
            if evicted {
                warn!(
                    "Device registry cache write failed for {} after the durable write landed; \
                     evicted every alias so the next read repopulates from storage: {e}",
                    wacore_binary::jid::ObservedJid::from(&original_user)
                );
                return Ok(());
            }
            return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                e,
            )));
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
            .update_device_lists_guarded_scoped(records, guard, None)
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

    /// Scoped publish for refresh callers. The scope is rechecked after
    /// the alias lookup waits and immediately before the first cache
    /// insert, so a refresh that retired during planning publishes
    /// nothing. Once the inserts and the durable write start, the
    /// publish always runs to its ACK: a cache failure after that ACK
    /// comes back as a deferred outcome so the caller can finish its
    /// post-commit cleanup before reporting the failure.
    pub(crate) async fn update_device_lists_guarded_scoped(
        &self,
        records: Vec<wacore::store::traits::DeviceListRecord>,
        guard: &DeviceRegistryMutationGuard<'_>,
        scope: Option<&crate::usync::DeviceRefreshScope>,
    ) -> Result<
        super::device_topology::DeviceListBatchPublishOutcome,
        wacore::store::error::StoreError,
    > {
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

        for mut record in records {
            let original_user = Arc::clone(&record.user);
            let lookup = self.resolve_lookup_keys(&original_user).await;
            let canonical_key: Arc<str> = Arc::from(lookup.canonical_key());
            record.user = Arc::clone(&canonical_key);

            cache_rows.push((Arc::clone(&canonical_key), Arc::new(record.clone())));
            lookups.push((lookup, original_user));
            prepared.push(record);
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

        let backend = self.persistence_manager.backend();
        // The backend may have committed a prefix before failing, and
        // this layer cannot tell which prefix landed, so canonical-flip
        // durable deletions must not run. Reconcile every batch
        // position, not only the cache-failed rows: an uncommitted
        // row's optimistic cache publish would otherwise shadow the
        // old durable roster and a retry could no longer derive its
        // removal plan from the previous record. Evicting a committed
        // row is safe because the next read repopulates it from the
        // durable roster. Return the original error.
        if let Err(error) = backend.update_device_lists(prepared).await {
            let all_positions: Vec<usize> = (0..lookups.len()).collect();
            self.reconcile_failed_cache_positions(&lookups, &all_positions, guard)
                .await;
            return Err(error);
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
            if let Err(e) = backend.delete_devices(original_user).await {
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
        let mut failure = None;
        let lookup = self.resolve_lookup_keys(user).await;

        // Writers invalidate before refetching, so no remembered verdict
        // for this account may survive into that refetch.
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
                Ok(()) => true,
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
            let maintenance = match client.begin_signal_maintenance().await {
                Ok(maintenance) => maintenance,
                Err(error) => {
                    warn!("patch_device_add: cannot enter Signal maintenance: {error}");
                    return false;
                }
            };
            let guard = self.device_topology.lock_registry().await;

            let Some(mut record) = self.load_device_record_guarded(user, &guard).await else {
                return true;
            };

            let signed_bytes = key_index_info.and_then(|ki| ki.signed_bytes.as_deref());

            let Some(bytes) = signed_bytes else {
                return true;
            };
            let Ok(Some(identity)) = self.cached_adv_account_identity(&device.jid).await else {
                return true;
            };
            if let Some(decoded) = wacore::adv::verify_key_index_list(bytes, &identity) {
                // Clear tracking before pruning, including an ID re-added by
                // this same notification with a different key index.
                let identity_changed = record.raw_id.is_some_and(|raw_id| raw_id != decoded.raw_id);
                for previous in &record.devices {
                    if previous.device_id() != 0
                        && (identity_changed
                            || !wacore::adv::is_key_index_valid(previous.key_index(), &decoded))
                        && let Err(error) = self
                            .delete_sender_key_rows_for_device(user, previous.device_id())
                            .await
                    {
                        warn!(
                            "patch_device_add: sender-key cleanup failed for {}: {error}",
                            wacore_binary::jid::ObservedJid::from(user)
                        );
                        return false;
                    }
                }
                // Check raw_id mismatch (identity change)
                // TODO: WA Web also triggers clearRecord on advAccountType change
                // (HOSTED ↔ E2EE), gated behind bizCoexGatingUtils.bizHostedDevicesEnabled().
                // Add when we implement hosted device coexistence support.
                if let Some(stored_raw_id) = record.raw_id
                    && stored_raw_id != decoded.raw_id
                {
                    info!(
                        "raw_id mismatch for user {}: stored={stored_raw_id}, received={}. Resetting companion devices.",
                        wacore_binary::jid::ObservedJid::from(user),
                        decoded.raw_id
                    );
                    if let Err(error) = maintenance.clear_device_record(user, &record).await {
                        warn!("patch_device_add: cannot persist session retirement: {error}");
                        return false;
                    }
                    record.edit_devices(|devices| devices.retain(|device| device.device_id() == 0));
                } else {
                    // Filter stale devices by valid_indexes. A raw_id reset already
                    // removed every companion while preserving primary metadata.
                    record.edit_devices(|devices| {
                        wacore::adv::retain_devices_by_key_index(devices, &decoded)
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
            if let Err(e) = self.update_device_list_guarded(record, &guard).await {
                warn!("patch_device_add: failed to persist: {e}");
                return false;
            }
            true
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
        for (key, server) in lookup.signal_namespaces() {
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
        _server: &str,
        record: &wacore::store::traits::DeviceListRecord,
    ) {
        let _identity_change = self.signal_cache.identity_continuity.changing([user]);
        self.clear_device_record_unflushed(user, record).await;
        self.flush_signal_cache_batch_safe_logged("delete_sessions_for_devices", None)
            .await;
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
            let maintenance = match client.begin_signal_maintenance().await {
                Ok(maintenance) => maintenance,
                Err(error) => {
                    warn!("patch_device_remove: cannot enter Signal maintenance: {error}");
                    return false;
                }
            };
            let guard = self.device_topology.lock_registry().await;
            if let Some(mut record) = self.load_device_record_guarded(user, &guard).await {
                let before = record.devices.len();
                record.edit_devices(|devices| devices.retain(|d| d.device_id() != device_id));
                if record.devices.len() != before {
                    // WA Web's `updateGroupParticipantsInTransaction` deletes the
                    // device JID from each affected group's senderKey Map. Skip
                    // the registry update on failure: a half-applied state where
                    // `resolve_devices` says "gone" but the tracker still vouches
                    // `has_key=true` would silently skip SKDM redistribution.
                    if let Err(e) = self
                        .delete_sender_key_rows_for_device(user, device_id)
                        .await
                    {
                        warn!(
                            "patch_device_remove: sender-key cleanup failed for {user}:{device_id}: {e} \
                         — aborting registry update",
                            user = wacore_binary::jid::ObservedJid::from(user)
                        );
                        return false;
                    }
                    self.delete_sessions_for_devices_unflushed(user, &[device_id])
                        .await;
                    if let Err(error) = maintenance.flush().await {
                        warn!("patch_device_remove: cannot persist session retirement: {error}");
                        return false;
                    }
                    if let Err(e) = self.update_device_list_guarded(record, &guard).await {
                        warn!("patch_device_remove: failed to persist: {e}");
                        return false;
                    }
                }
            }
            true
        })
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
        self.delete_sender_key_rows_for_device_inner(user, device_id)
            .await
    }

    // Notifications and USync share this cold cleanup state machine instead
    // of embedding its namespace construction and cache polling in each caller.
    #[inline(never)]
    fn delete_sender_key_rows_for_device_inner<'a>(
        &'a self,
        user: &'a str,
        device_id: u16,
    ) -> wacore::runtime::BoxFuture<'a, Result<(), wacore::store::error::StoreError>> {
        Box::pin(async move {
            let lookup = self.resolve_lookup_keys(user).await;
            let namespaces = lookup.signal_namespaces();
            let mut device_id_buffer = itoa::Buffer::new();
            let device_id_text = device_id_buffer.format(device_id);
            let separator_len = ':'.len_utf8() + '@'.len_utf8();
            let capacity = namespaces
                .iter()
                .map(|(key, server)| {
                    key.len() + device_id_text.len() + server.as_str().len() + separator_len
                })
                .sum();
            let mut candidates = String::with_capacity(capacity);
            let mut ranges = [(0, 0); SIGNAL_NAMESPACE_COUNT];
            for ((key, server), range) in namespaces.into_iter().zip(&mut ranges) {
                let start = candidates.len();
                wacore_binary::push_jid_to_string(key, server, 0, device_id, &mut candidates);
                *range = (start, candidates.len());
            }
            let refs: [&str; SIGNAL_NAMESPACE_COUNT] =
                ranges.map(|(start, end)| &candidates[start..end]);
            self.persistence_manager
                .delete_sender_key_device_rows(&refs)
                .await?;

            for key in lookup.all_keys() {
                self.sender_key_device_cache
                    .invalidate_entries_for_device(key, device_id)
                    .await;
            }
            Ok(())
        })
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
    ) {
        let guard = self.device_topology.lock_registry().await;
        let Ok(device_id) = u16::try_from(device.device_id()) else {
            return;
        };

        if let Some(mut record) = self.load_device_record_guarded(user, &guard).await {
            let mut updated = false;
            record.edit_devices(|devices| {
                if let Some(d) = devices.iter_mut().find(|d| d.device_id() == device_id) {
                    *d = wacore::store::traits::DeviceInfo::new(device_id, device.key_index)
                        .with_hosting(d.is_hosted());
                    updated = true;
                }
            });
            if updated && let Err(e) = self.update_device_list_guarded(record, &guard).await {
                warn!("patch_device_update: failed to persist: {e}");
            }
        }
    }

    /// Load a `DeviceListRecord` from cache or DB for patching.
    pub(crate) async fn load_device_record(
        &self,
        user: &str,
    ) -> Option<wacore::store::traits::DeviceListRecord> {
        let lookup = self.resolve_lookup_keys(user).await;
        self.load_device_record_in(&lookup, None).await
    }

    /// Patch callers already serialize the read and their later authoritative
    /// write. Do not start a second cache-fill worker or a cancellation-unsafe
    /// promotion while their borrowed registry guard is held.
    async fn load_device_record_guarded(
        &self,
        user: &str,
        guard: &DeviceRegistryMutationGuard<'_>,
    ) -> Option<wacore::store::traits::DeviceListRecord> {
        let lookup = self.resolve_lookup_keys(user).await;
        self.load_device_record_in(&lookup, Some(guard)).await
    }

    /// `load_device_record` for a caller holding the full `Jid`, so the known
    /// namespace costs one `lid_pn_cache` probe instead of two per user of a
    /// device-list response.
    pub(crate) async fn load_device_record_for_jid(
        &self,
        jid: &Jid,
    ) -> Option<wacore::store::traits::DeviceListRecord> {
        let lookup = self.resolve_lookup_keys_for_jid(jid).await;
        self.load_device_record_in(&lookup, None).await
    }

    /// Prefer the current alias cache rows, then load a durable row under the supplied publication scope.
    async fn load_device_record_in(
        &self,
        lookup: &UserLookupKeys,
        patch: Option<&DeviceRegistryMutationGuard<'_>>,
    ) -> Option<wacore::store::traits::DeviceListRecord> {
        for key in lookup.all_keys() {
            if let Some(record) = self.device_registry_cache.get(key).await {
                // Cold load-modify-persist path: callers mutate the owned record.
                return Some((*record).clone());
            }
        }

        let keys: Vec<_> = lookup.all_keys().collect();
        let kind = RegistryReadKind::Single {
            include_empty: true,
        };
        let result = if let Some(guard) = patch {
            self.read_device_registry_rows_guarded(&keys, kind, guard, false)
                .await
        } else {
            self.read_device_registry_rows(&keys, kind, None).await
        };
        match result {
            Ok(records) => records.first().map(|record| (**record).clone()),
            Err(error) => {
                warn!("load_device_record: DB lookup failed: {error}");
                None
            }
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
        let (records, status) = self
            .load_device_records_projected_inner(users, proposed, None)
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
        let (records, status) = self
            .load_device_records_projected_inner(users, proposed, Some(publication))
            .await;
        status?;
        Ok(records)
    }

    /// Load positional records under an existing publication guard and preserve backend errors.
    pub(crate) async fn load_device_records_batch_checked(
        &self,
        users: &[&Jid],
        publication: &DeviceRegistryMutationGuard<'_>,
    ) -> Result<
        Vec<Option<wacore::store::traits::DeviceListRecord>>,
        wacore::store::error::StoreError,
    > {
        self.load_device_records_batch_projected_checked(users, &HashMap::new(), publication)
            .await
    }

    /// Resolve prospective aliases without publishing them, retaining per-user cache preference and batch errors.
    async fn load_device_records_projected_inner(
        &self,
        users: &[&Jid],
        proposed: &HashMap<Jid, Jid>,
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
    ) -> (
        Vec<Option<wacore::store::traits::DeviceListRecord>>,
        Result<(), wacore::store::error::StoreError>,
    ) {
        let mut out: Vec<Option<wacore::store::traits::DeviceListRecord>> =
            Vec::with_capacity(users.len());
        let mut pending: Vec<(usize, UserLookupKeys)> = Vec::new();
        for (index, jid) in users.iter().enumerate() {
            let lookup = match proposed.get(&jid.with_device(0)) {
                Some(alias) if jid.server == Server::Pn => UserLookupKeys::PnWithLid {
                    lid: alias.user.clone(),
                    pn: jid.user.clone(),
                },
                Some(alias) if jid.server == Server::Lid => UserLookupKeys::LidWithPn {
                    lid: jid.user.clone(),
                    pn: alias.user.clone(),
                },
                _ => self.resolve_lookup_keys_for_jid(jid).await,
            };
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
            return (out, Ok(()));
        }
        let keys: Vec<&str> = pending
            .iter()
            .flat_map(|(_, lookup)| lookup.all_keys())
            .collect();
        let rows = match self.fetch_registry_rows_checked(&keys, publication).await {
            Ok(rows) => rows,
            Err(e) => return (out, Err(e)),
        };
        for (index, lookup) in &pending {
            if let Some(record) = lookup.all_keys().find_map(|key| rows.get(key)) {
                out[*index] = Some((**record).clone());
            }
        }
        (out, Ok(()))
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
        self.get_devices_from_registry_batch_inner(jids, None).await
    }

    pub(crate) async fn get_devices_from_registry_batch_guarded(
        &self,
        jids: Vec<Jid>,
        publication: &DeviceRegistryMutationGuard<'_>,
    ) -> (Vec<Jid>, Vec<Jid>) {
        self.get_devices_from_registry_batch_inner(jids, Some(publication))
            .await
    }

    /// Resolve cached device sets first and batch the remaining durable lookups under publication ordering.
    async fn get_devices_from_registry_batch_inner(
        &self,
        jids: Vec<Jid>,
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
    ) -> (Vec<Jid>, Vec<Jid>) {
        let mut devices = Vec::with_capacity(jids.len() * 2);
        let mut pending: Vec<(Jid, UserLookupKeys)> = Vec::new();
        // Keep alias reads for mappings subject to expiry, eviction, or an external store.
        let can_skip_alias_lookup = self.lid_pn_cache.is_unbounded_local();
        'users: for jid in jids {
            // For a LID query, its own key is always first, even with a PN alias.
            let lid_first = can_skip_alias_lookup && jid.server == Server::Lid;
            if lid_first
                && let Some(record) = self.device_registry_cache.get(&jid.user).await
                && !record.devices.is_empty()
            {
                devices.extend(Self::device_jids(&jid, &record));
                continue;
            }

            let lookup = self.resolve_lookup_keys_for_jid(&jid).await;
            if lid_first {
                if let UserLookupKeys::LidWithPn { pn, .. } = &lookup
                    && let Some(record) = self.device_registry_cache.get(pn).await
                    && !record.devices.is_empty()
                {
                    devices.extend(Self::device_jids(&jid, &record));
                    continue;
                }
            } else {
                for key in lookup.all_keys() {
                    if let Some(record) = self.device_registry_cache.get(key).await {
                        let found = Self::device_jids(&jid, &record);
                        if found.len() != 0 {
                            devices.extend(found);
                            continue 'users;
                        }
                    }
                }
            }
            pending.push((jid, lookup));
        }
        if pending.is_empty() {
            return (devices, Vec::new());
        }
        // Distinct users never share a lookup key, so the list needs no
        // deduplication.
        let keys: Vec<&str> = pending
            .iter()
            .flat_map(|(_, lookup)| lookup.all_keys())
            .collect();
        let rows = self.fetch_registry_rows(&keys, publication).await;
        let mut missing = Vec::new();
        for (jid, lookup) in pending {
            let found = lookup
                .all_keys()
                .find_map(|key| rows.get(key))
                .map(|record| Self::device_jids(&jid, record))
                .filter(|found| found.len() != 0);
            match found {
                Some(found) => devices.extend(found),
                None => missing.push(jid),
            }
        }
        (devices, missing)
    }

    /// Look up device JIDs from the device registry (cache + DB) for a single user.
    ///
    /// Returns `None` if no record exists. On DB hit, re-populates the
    /// `device_registry_cache` for subsequent `has_device()` calls.
    ///
    /// This follows the same 2-tier pattern as [`has_device`]: registry cache first,
    /// then the backend database.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.get_devices_from_registry", level = "trace", skip_all, fields(peer = %jid.observe())))]
    pub(crate) async fn get_devices_from_registry(&self, jid: &Jid) -> Option<Vec<Jid>> {
        // Use the borrowed `&str` keys directly: both the in-process cache and the
        // backend take `&str`, so going through `get_lookup_keys` (which re-owns
        // the already-cloned keys into a `Vec<String>`) just churns per member on
        // every group send. `lookup` owns the key Strings for the duration here.
        let lookup = self.resolve_lookup_keys_for_jid(jid).await;

        // L1: device_registry_cache (in-process, fast)
        for key in lookup.all_keys() {
            if let Some(record) = self.device_registry_cache.get(key).await {
                let devices = Self::reconstruct_device_jids(jid, &record);
                // An empty record is never a valid device set — WA Web always keeps
                // the primary (device 0) — so read it as a miss instead of `Some([])`.
                // The 1:1 send path reads this directly and only warms from the network
                // on `None`; returning `Some([])` would shadow that warmup and the
                // bare-JID fallback, leaving a corrupted empty row unhealed.
                if !devices.is_empty() {
                    return Some(devices);
                }
            }
        }

        // L2: backend DB
        let keys: Vec<_> = lookup.all_keys().collect();
        match self
            .read_device_registry_rows(
                &keys,
                RegistryReadKind::Single {
                    include_empty: false,
                },
                None,
            )
            .await
        {
            Ok(records) => records
                .first()
                .map(|record| Self::reconstruct_device_jids(jid, record)),
            Err(error) => {
                warn!("get_devices_from_registry: DB lookup failed: {error}");
                None
            }
        }
    }

    /// Reconstruct `Vec<Jid>` from a `DeviceListRecord`, using the query JID's
    /// user part and addressing family while honoring each device's hosted bit.
    /// This keeps PN/LID selection independent from the registry's storage key.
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

    #[cfg(test)]
    pub(crate) async fn migrate_device_registry_on_lid_discovery(&self, pn: &str, lid: &str) {
        let _ = self
            .migrate_device_registry_on_lid_discovery_scoped(pn, lid, None)
            .await;
    }

    /// Migrate device registry entries from PN key to LID key. Scoped
    /// calls recheck `scope` after the guards are held and before each
    /// backend or cache mutation, since identity commands take device
    /// ownership, not these guards, and can land during the reads.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.migrate_device_registry",
            level = "debug",
            skip_all
        )
    )]
    /// Whether the registry migration completed or had nothing to
    /// do. Transient read/write failures and scope retirement
    /// return `false` so the pair stays migration-pending.
    pub(crate) async fn migrate_device_registry_on_lid_discovery_scoped(
        &self,
        pn: &str,
        lid: &str,
        scope: Option<&crate::send::ColdLidScope>,
    ) -> bool {
        let mapping_guard = self.lid_pn_cache.lock_mutation().await;
        let guard = self.device_topology.lock_registry().await;
        match self
            .discovery_pair_is_current_guarded(pn, lid, &mapping_guard)
            .await
        {
            Ok(true) => {}
            Ok(false) => return true,
            Err(error) => {
                warn!(
                    "Skipping registry discovery migration after ownership lookup failure: {error:#}"
                );
                return false;
            }
        }
        if !self.cold_lid_scope_valid(scope) {
            return false;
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
                let canonical = if let Some(current) = self.device_registry_cache.get(lid).await {
                    Some((*current).clone())
                } else {
                    match backend.get_devices(lid).await {
                        Ok(current) => current,
                        Err(error) => {
                            warn!(
                                "Failed to check canonical device registry during migration: {error}"
                            );
                            return false;
                        }
                    }
                };
                if let Some(current) = canonical
                    && !current.devices.is_empty()
                    && (record.devices.is_empty() || current.timestamp >= record.timestamp)
                {
                    record = current;
                }
                record.user = Arc::from(lid);

                if !self.cold_lid_scope_valid(scope) {
                    return false;
                }
                let update_error = backend.update_device_list(record.clone()).await.err();
                if update_error.is_some() || !self.cold_lid_scope_valid(scope) {
                    // The backend row may have changed, so evict both
                    // cached aliases before returning. Batch
                    // invalidation records the topology change itself,
                    // and durable PN and LID rows stay in place for the
                    // next lookup to reload.
                    self.device_registry_cache
                        .invalidate_batch(&guard, &[pn, lid])
                        .await;
                    if let Some(error) = &update_error {
                        warn!("Failed to migrate device registry to LID: {error}");
                    }
                    return false;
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
                    return false;
                }
                if let Err(e) = backend.delete_devices(pn).await {
                    warn!("Failed to delete PN-keyed device row during LID migration: {e}");
                    self.device_registry_cache.invalidate(&guard, pn).await;
                    return false;
                }
                self.device_registry_cache.invalidate(&guard, pn).await;
                true
            }
            Ok(None) => true,
            Err(e) => {
                warn!("Failed to check for PN device registry entry: {}", e);
                false
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::lid_pn_cache::LearningSource;
    use crate::test_utils::{create_test_client_with_failing_http, wait_for_lock_waiter};
    use std::sync::Arc;

    async fn create_test_client() -> Arc<Client> {
        create_test_client_with_failing_http("device_registry").await
    }

    async fn setup_lid_pn(client: &Arc<Client>, lid: &str, pn: &str) {
        use crate::lid_pn_cache::LidPnEntry;
        let entry = LidPnEntry::new(lid.to_string(), pn.to_string(), LearningSource::Usync);
        client.lid_pn_cache.add(&entry).await;
    }

    async fn setup_device_record(client: &Arc<Client>, user: &str, device_ids: &[u16]) {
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

    /// The server-aware probe must resolve the same canonical record as the
    /// blind two-probe for both namespaces: a LID jid via its lid->pn mapping
    /// and a PN jid via pn->lid, plus the unmapped-PN fallback.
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
        setup_device_record(&client, &own_pn.user, &[0]).await;
        setup_device_record(&client, &member_pn.user, &[0, 6]).await;
        setup_device_record(&client, &stray_lid.user, &[0, 1]).await;

        let info = GroupRoutingInfo::new(
            vec![own_pn.clone(), member_pn.clone(), stray_lid.clone()],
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
            std::sync::Arc::ptr_eq(&stale, &first),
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
            std::sync::Arc::ptr_eq(&stale, &first),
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
    ) -> Vec<u8> {
        crate::test_utils::seed_adv_primary(client, &Jid::pn(user)).await;
        crate::test_utils::seed_adv_primary(client, &Jid::new(user, Server::Hosted)).await;
        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(raw_id);
        details.timestamp = Some(100);
        details.current_index = Some(current_index);
        details.valid_indexes = valid_indexes;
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
            timestamp: 1000,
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
                make_signed_key_index_bytes(&client, "15551234567", 1, 0, vec![7]).await,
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
        let signed = make_signed_key_index_bytes(&client, "15551234567", 2, 0, vec![7]).await;
        let key_index_info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(signed),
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
        let signed = make_signed_key_index_bytes(&client, "15551234567", 2, 10, vec![]).await;
        let key_index_info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 100,
            signed_bytes: Some(signed),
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
        crate::test_utils::signed_device_add(&client, "15551234567", &elem).await;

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
            .get_or_init(group, async { std::sync::Arc::new(map) })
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
            .get_or_init(group, async { std::sync::Arc::new(map) })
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
            .get_or_init(group, async { std::sync::Arc::new(map) })
            .await;

        client.patch_device_remove(user, 5).await;

        let reloaded = client
            .sender_key_device_cache
            .get_or_init(group, async {
                std::sync::Arc::new(SenderKeyDeviceMap::from_db_rows(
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
            signed_bytes: Some(make_signed_key_index_bytes(&client, user, 1, 4, vec![4]).await),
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
            .get_or_init(group, async { std::sync::Arc::new(map) })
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
            .get_or_init(group, async { std::sync::Arc::new(map) })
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

    /// No rotation when removed participants never received an SKDM — there
    /// is nothing for them to decrypt forward, so don't pay the redistribute cost.
    #[tokio::test]
    async fn participant_remove_skips_rotation_when_none_had_key() {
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
            key.is_some(),
            "sender key must survive when removed had no key"
        );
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
        let store = std::sync::Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store.clone() as std::sync::Arc<dyn crate::cache_store::CacheStore>
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "single_publish_cache_failure",
            std::sync::Arc::new(crate::test_utils::MockHttpClient),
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
        let store = std::sync::Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store.clone() as std::sync::Arc<dyn crate::cache_store::CacheStore>
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "migration_cache_failure",
            std::sync::Arc::new(crate::test_utils::MockHttpClient),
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
        let store = std::sync::Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store.clone() as std::sync::Arc<dyn crate::cache_store::CacheStore>
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "single_publish_alias_shadow",
            std::sync::Arc::new(crate::test_utils::MockHttpClient),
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
            let store = std::sync::Arc::new(crate::test_utils::FailingCacheStore::default());
            let config = crate::cache_config::CacheConfig {
                cache_stores: crate::cache_config::CacheStores {
                    device_registry_cache: Some(
                        store.clone() as std::sync::Arc<dyn crate::cache_store::CacheStore>
                    ),
                    ..Default::default()
                },
                ..Default::default()
            };
            let (mut probe, _dropped) = ProbeBackend::new();
            probe.fail_device_lists_after = Some(backend_after);
            let (client, _transport) = create_iq_test_client_with_runtime_and_config(
                std::sync::Arc::new(probe),
                std::sync::Arc::new(crate::runtime_impl::TokioRuntime),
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
        let store = std::sync::Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store.clone() as std::sync::Arc<dyn crate::cache_store::CacheStore>
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "guarded_invalidate_topology",
            std::sync::Arc::new(crate::test_utils::MockHttpClient),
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
    const DM_OWN_PN: &str = "5511999992002";
    const DM_OWN_LID: &str = "100000000002002";
    const DM_REPAIRED_OWN_PN: &str = "5511999993003";

    fn dm_own_jid() -> Jid {
        let mut own = Jid::pn(DM_OWN_PN);
        own.device = 1;
        own
    }

    fn dm_own_lid_jid() -> Jid {
        let mut lid = Jid::lid(DM_OWN_LID);
        lid.device = 1;
        lid
    }

    /// Device ids resolved for one user, sorted, so assertions read as the
    /// device set instead of a fan-out order that is deliberately unstable.
    fn device_ids_of(devices: &[Jid], user: &str) -> Vec<u16> {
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

    /// A message to our own chat addresses each own device exactly once and
    /// never the sending device itself.
    #[tokio::test]
    async fn dm_devices_memo_self_dm_stays_correct() {
        let client = create_test_client().await;
        setup_device_record(&client, DM_OWN_PN, &[0, 1, 2, 4]).await;
        let recipient = Jid::pn(DM_OWN_PN);

        let first = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("self-DM resolve");
        assert_eq!(
            device_ids_of(first.devices(), DM_OWN_PN),
            vec![0, 2, 4],
            "the sending device is excluded and no device is addressed twice"
        );
        assert_eq!(first.devices().len(), 3, "no cross-namespace duplicates");

        let second = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
            .await
            .expect("repeat self-DM resolve");
        assert_eq!(dm_recomputes(&client), 1, "a repeat self-DM hits the memo");
        assert!(Arc::ptr_eq(&first, &second));
    }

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
