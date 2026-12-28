//! Roster provenance classification and alias gating.

use super::*;
use crate::usync::{ColdFetchScope, DeviceSyncError, race_scope_shutdown};

impl<'a> LidGroupAudience<'a> {
    #[inline(never)]
    pub(super) fn plan(
        group_info: &'a wacore::client::context::GroupRoutingInfo,
        own_sending_jid: &'a Jid,
        own_phone: Option<&Jid>,
        is_lid_mode: bool,
    ) -> (Vec<Jid>, Option<Self>) {
        let mut lid_audience = is_lid_mode.then(LidGroupAudience::default);
        let mut jids_to_resolve = Vec::with_capacity(group_info.participants.len() + 1);
        for member in &group_info.participants {
            let pinned_lid = if own_phone.is_some_and(|phone| member.is_same_chat_as(phone)) {
                Some(&own_sending_jid.user)
            } else if is_lid_mode && member.server.is_pn_family() {
                group_info.lid_user_for_phone_user(&member.user)
            } else {
                None
            };
            if let Some(audience) = &mut lid_audience {
                let named_lid = pinned_lid.map(|lid| lid.as_str()).or_else(|| {
                    member
                        .server
                        .is_lid_family()
                        .then_some(member.user.as_str())
                });
                let duplicate = match named_lid {
                    Some(lid) => audience.lids.insert(lid, false).is_some(),
                    None => {
                        // Unpinned phones remain subject to addressing-mode filtering.
                        member.server.is_pn_family()
                            && !audience.unpinned_phones.insert(member.user.as_str())
                    }
                };
                if duplicate {
                    continue;
                }
            }
            jids_to_resolve
                .push(pinned_lid.map_or_else(|| member.to_non_ad(), |lid| Jid::lid(lid.clone())));
        }
        if !crate::send::includes_sender(&jids_to_resolve, own_sending_jid) {
            jids_to_resolve.push(own_sending_jid.to_non_ad());
        }
        if let Some(audience) = &mut lid_audience {
            audience.lids.insert(own_sending_jid.user.as_str(), true);
        }
        (jids_to_resolve, lid_audience)
    }

    #[inline(never)]
    pub(super) fn normalize(
        devices: Vec<Jid>,
        is_lid_mode: bool,
        mut lid_audience: Option<&mut Self>,
        conversions: &HashMap<wacore_binary::CompactString, wacore_binary::CompactString>,
        certain: bool,
    ) -> Result<(wacore::send::ResolvedGroupDevices, bool), DeviceSyncError> {
        let mut normalized = Vec::with_capacity(devices.len());
        let mut frozen: Vec<(Jid, Jid)> = Vec::new();
        let mut dropped = 0usize;
        for device in devices {
            let unpinned_phone = device.server.is_pn_family()
                && lid_audience.as_ref().is_some_and(|audience| {
                    audience.unpinned_phones.contains(device.user.as_str())
                });
            // `Some(wire)` survives, `None` drops. Only the PN-mode LID
            // conversion differs from its wire form, so only it records a
            // frozen pair. The LID-mode PN conversion lands on its own
            // Signal address, and an already-matching device is its own.
            let wire = match (is_lid_mode, device.server) {
                (true, server) if server.is_pn_family() => {
                    conversions.get(&device.user).map(|lid| {
                        Jid::lid(lid.clone()).with_device_hosting(device.device, device.is_hosted())
                    })
                }
                (false, server) if server.is_lid_family() => match conversions.get(&device.user) {
                    Some(pn) => {
                        let converted = Jid::pn(pn.clone())
                            .with_device_hosting(device.device, device.is_hosted());
                        frozen.push((converted.clone(), device));
                        Some(converted)
                    }
                    None => None,
                },
                _ if device.server.is_lid_family() == is_lid_mode => Some(device),
                _ => None,
            };
            let Some(wire) = wire else {
                dropped += 1;
                continue;
            };
            let requires_coverage = lid_audience.is_some() && !unpinned_phone;
            if let Some(covered) = lid_audience
                .as_deref_mut()
                .and_then(|audience| audience.lids.get_mut(wire.user.as_str()))
            {
                *covered |= !wire.is_hosted();
            } else if requires_coverage {
                dropped += 1;
                continue;
            }
            normalized.push(wire);
        }
        if lid_audience.is_some_and(|audience| audience.lids.values().any(|covered| !covered)) {
            return Err(crate::usync::DeviceSyncErrorKind::UnresolvedGroupAudience.into());
        }
        if dropped > 0 {
            warn!(
                "Dropped {dropped} incorrectly addressed group device(s) from a {}-mode fan-out",
                if is_lid_mode { "lid" } else { "pn" }
            );
        }
        // The constructor sorts and deduplicates under the canonical device
        // key and prunes the frozen pairs to surviving wire devices.
        Ok((
            wacore::send::ResolvedGroupDevices::with_frozen_signal_addresses(normalized, frozen),
            certain && dropped == 0,
        ))
    }
}

/// Bounded overlap for pair-verdict batches.
const VERDICT_BATCH: usize = 64;

pub(crate) struct DeviceRegistryProbe {
    pub(crate) devices: Vec<Jid>,
    pub(super) pending: Vec<(Jid, UserLookupKeys)>,
    pub(crate) certain: bool,
    pub(crate) aliases: Vec<RosterAlias>,
}

impl DeviceRegistryProbe {
    pub(crate) fn is_complete(&self) -> bool {
        self.pending.is_empty()
    }
}

/// One registry roster candidate, classified by provenance. A roster
/// stored under the query's own key is the account's by construction.
/// A roster stored under the alias key is relabeled into the query's
/// namespace, which is sound only while that PN/LID pair is still the
/// current one: a durable row superseding the cached pair makes the
/// alias roster another account's devices under this address. The
/// native roster, when one also exists, is the fallback a rejected
/// alias roster falls back to instead of shadowing it.
pub(super) enum RosterCandidate {
    Ready(Vec<Jid>),
    Uncertain(Vec<Jid>),
    Alias {
        alias: RosterAlias,
        devices: Vec<Jid>,
        fallback: Option<Vec<Jid>>,
    },
    Missing,
}

pub(super) enum ResolvedRoster {
    Native(Option<Vec<Jid>>),
    VerifiedAlias(Vec<Jid>, RosterAlias),
    Uncertain(Option<Vec<Jid>>),
}

/// Incremental [`RosterCandidate`] classification in key order, so
/// batch probes classify as they read instead of collecting a
/// per-user candidate list. An empty device set is a miss, never a
/// valid roster (WA Web always keeps the primary), so it must not
/// shadow the warmup a miss triggers. Classification completes at
/// the native roster: it is acceptable unconditionally, and anything
/// behind it is unreachable whether the alias roster ahead of it is
/// current or rejected.
#[derive(Default)]
pub(super) struct RosterClassifier {
    pub(super) alias: Option<(RosterAlias, Vec<Jid>)>,
}

impl RosterClassifier {
    /// Feed one key's roster; `Some` once classification is final.
    pub(super) fn push(
        &mut self,
        lookup: &UserLookupKeys,
        jid: &Jid,
        key: &str,
        record: Option<Arc<wacore::store::traits::DeviceListRecord>>,
    ) -> Option<RosterCandidate> {
        let record = record.filter(|record| !record.devices.is_empty())?;
        let devices = Client::reconstruct_device_jids(jid, &record);
        if key != jid.user.as_str()
            && let UserLookupKeys::LidWithPn { lid, pn } | UserLookupKeys::PnWithLid { lid, pn } =
                lookup
        {
            self.alias = Some((
                RosterAlias {
                    pn: pn.clone(),
                    lid: lid.clone(),
                    record,
                },
                devices,
            ));
            return None;
        }
        Some(match self.alias.take() {
            Some((alias, devices_from_alias)) => RosterCandidate::Alias {
                alias,
                devices: devices_from_alias,
                fallback: Some(devices),
            },
            None => RosterCandidate::Ready(devices),
        })
    }

    pub(super) fn has_alias(&self) -> bool {
        self.alias.is_some()
    }

    pub(super) fn finish(self) -> RosterCandidate {
        match self.alias {
            Some((alias, devices)) => RosterCandidate::Alias {
                alias,
                devices,
                fallback: None,
            },
            None => RosterCandidate::Missing,
        }
    }
}

impl Client {
    /// Resolve one roster candidate, gating an alias roster on its
    /// pair still being current.
    pub(super) async fn resolve_roster_candidate(
        &self,
        jid: &Jid,
        candidate: RosterCandidate,
    ) -> Result<(Option<Vec<Jid>>, RosterReadAuthority), DeviceSyncError> {
        match candidate {
            RosterCandidate::Ready(devices) => Ok((Some(devices), RosterReadAuthority::Native)),
            RosterCandidate::Uncertain(devices) => {
                Ok((Some(devices), RosterReadAuthority::Uncertain))
            }
            RosterCandidate::Missing => Ok((None, RosterReadAuthority::Native)),
            RosterCandidate::Alias {
                alias,
                devices,
                fallback,
            } => {
                let scope = ColdFetchScope::capture(self);
                let (roster, authority) = race_scope_shutdown(&scope, async {
                    let verdict = self.pair_verdict(&alias.pn, &alias.lid).await;
                    scope.ensure_current(self)?;
                    if verdict == crate::client::PairVerdict::Current {
                        return Ok::<_, DeviceSyncError>((
                            Some(devices),
                            RosterReadAuthority::Alias(alias),
                        ));
                    }
                    let roster = if fallback.is_some() {
                        fallback
                    } else {
                        self.get_native_devices_from_registry(jid).await
                    };
                    Ok((roster, RosterReadAuthority::Uncertain))
                })
                .await??;
                scope.ensure_current(self)?;
                Ok((roster, authority))
            }
        }
    }

    /// Resolve roster candidates in order, gating every alias roster
    /// on its pair still being current; the native steady state
    /// pays no verdict at all.
    pub(super) async fn resolve_roster_candidates(
        &self,
        candidates: Vec<RosterCandidate>,
    ) -> Vec<ResolvedRoster> {
        let alias_pairs: Vec<(&str, &str)> = candidates
            .iter()
            .filter_map(|candidate| match candidate {
                RosterCandidate::Alias { alias, .. } => {
                    Some((alias.pn.as_str(), alias.lid.as_str()))
                }
                _ => None,
            })
            .collect();
        let mut current = if alias_pairs.is_empty() {
            Vec::new()
        } else {
            self.current_pairs(&alias_pairs).await
        }
        .into_iter();
        candidates
            .into_iter()
            .map(|candidate| match candidate {
                RosterCandidate::Ready(devices) => ResolvedRoster::Native(Some(devices)),
                RosterCandidate::Uncertain(devices) => ResolvedRoster::Uncertain(Some(devices)),
                RosterCandidate::Missing => ResolvedRoster::Native(None),
                RosterCandidate::Alias {
                    alias,
                    devices,
                    fallback,
                } => {
                    if current.next() == Some(crate::client::PairVerdict::Current) {
                        ResolvedRoster::VerifiedAlias(devices, alias)
                    } else {
                        ResolvedRoster::Uncertain(fallback)
                    }
                }
            })
            .collect()
    }

    /// Whether each PN/LID pair is still current, verdicts overlapped
    /// in bounded batches: a group-scale caller must not serialize
    /// one durable precedence read per member.
    #[inline(never)]
    pub(super) fn current_pairs<'a>(
        &'a self,
        pairs: &'a [(&str, &str)],
    ) -> wacore::runtime::BoxFuture<'a, Vec<crate::client::PairVerdict>> {
        Box::pin(async move {
            let mut current = Vec::with_capacity(pairs.len());
            for batch in pairs.chunks(VERDICT_BATCH) {
                current.extend(
                    futures::future::join_all(
                        batch.iter().map(|(pn, lid)| self.pair_verdict(pn, lid)),
                    )
                    .await,
                );
            }
            current
        })
    }

    pub(crate) async fn group_device_wire_users(
        &self,
        users: &[Jid],
        routing: &wacore::client::context::GroupRoutingInfo,
        scope: &ColdFetchScope,
        sender_scope: Option<&crate::usync::DeviceRefreshScope>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        let mut wire = users.to_vec();
        // A PN-only reply can update the logical LID only if the registry
        // already knows the pair. Expiring or external mappings cannot
        // provide that continuity through publication.
        if !self.lid_pn_cache.is_unbounded_local() {
            return Ok(wire);
        }
        let lookup = async {
            let mut candidates = Vec::new();
            for (position, lid) in users.iter().enumerate() {
                if lid.is_lid()
                    && let Some(pn) = routing.phone_jid_for_lid_user(&lid.user)
                    && routing.lid_user_for_phone_user(&pn.user) == Some(&lid.user)
                    && self
                        .lid_pn_cache
                        .reciprocal_phone_number(&lid.user)
                        .await
                        .as_deref()
                        == Some(pn.user.as_str())
                {
                    candidates.push((position, pn, lid));
                }
            }
            let pairs: Vec<_> = candidates
                .iter()
                .map(|(_, pn, lid)| (pn.user.as_str(), lid.user.as_str()))
                .collect();
            let verdicts = self.current_pairs(&pairs).await;
            for ((position, pn, _), verdict) in candidates.into_iter().zip(verdicts) {
                if verdict == crate::client::PairVerdict::Current {
                    wire[position] = pn.to_non_ad();
                }
            }
            wire
        };
        let wire = match sender_scope {
            Some(sender) => self.wait_in_refresh_scope(sender, lookup).await?,
            None => race_scope_shutdown(scope, lookup).await?,
        };
        scope.ensure_current(self)?;
        Ok(wire)
    }

    /// Relabel native PN devices to the LID the group snapshot maps
    /// them to, but only while that pair is still current: the
    /// snapshot can carry a superseded LID, and relabeling the PN
    /// roster under it puts the account's devices on the wire under
    /// the rejected identity. A rejected pair keeps its PN devices,
    /// so addressing-mode normalization can still convert them
    /// through the current mapping or drop them. One verdict per
    /// distinct user; devices the group map cannot convert pay none.
    /// Certainty plus the PN users whose verdict was `Unknown`
    /// (transient backend error): memoized callers must not cache
    /// the reduced fan-out, one-shot callers may retry/refresh.
    pub(crate) async fn phone_devices_into_current_group_lids(
        &self,
        group_info: &wacore::client::context::GroupRoutingInfo,
        mut devices: Vec<Jid>,
    ) -> Result<(Vec<Jid>, bool, Vec<wacore_binary::CompactString>), DeviceSyncError> {
        let mut pairs: Vec<(&str, &str)> = Vec::new();
        let mut pair_index: HashMap<&str, usize> = HashMap::new();
        for device in &devices {
            if device.is_pn()
                && !pair_index.contains_key(device.user.as_str())
                && let Some(lid) = group_info.lid_user_for_phone_user(&device.user)
                && let Some(pn) = group_info.phone_jid_for_lid_user(lid)
                && pn.user == device.user
            {
                pair_index.insert(pn.user.as_str(), pairs.len());
                pairs.push((pn.user.as_str(), lid.as_str()));
            }
        }
        if pairs.is_empty() {
            return Ok((devices, true, Vec::new()));
        }
        let scope = ColdFetchScope::capture(self);
        let verdicts = race_scope_shutdown(&scope, self.current_pairs(&pairs)).await?;
        scope.ensure_current(self)?;
        let unknown: Vec<_> = pairs
            .iter()
            .zip(&verdicts)
            .filter(|(_, verdict)| **verdict == crate::client::PairVerdict::Unknown)
            .map(|((pn, _), _)| (*pn).into())
            .collect();
        for device in &mut devices {
            if device.is_pn()
                && pair_index
                    .get(device.user.as_str())
                    .is_some_and(|index| verdicts[*index] == crate::client::PairVerdict::Current)
            {
                *device = group_info.phone_device_jid_into_lid(std::mem::take(device));
            }
        }
        Ok((devices, false, unknown))
    }

    /// Reciprocal addressing conversions for devices resolved in the
    /// wrong namespace for the group's mode, keyed by device user:
    /// the counterpart user only while that pair is still current. A
    /// reciprocal cache pair a durable row has superseded must not
    /// convert, or normalization re-derives the superseded identity
    /// the roster and group-map gates just rejected. Reciprocal
    /// lookups and verdicts overlap in bounded batches, once per
    /// distinct user; devices already in the mode's namespace (the
    /// steady state) pay neither.
    pub(super) async fn current_addressing_conversions(
        &self,
        devices: &[Jid],
        is_lid_mode: bool,
    ) -> Result<
        (
            HashMap<wacore_binary::CompactString, wacore_binary::CompactString>,
            bool,
        ),
        DeviceSyncError,
    > {
        let mut users: Vec<&str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for device in devices {
            let mismatched = if is_lid_mode {
                device.server.is_pn_family()
            } else {
                device.server.is_lid_family()
            };
            if mismatched && seen.insert(device.user.as_str()) {
                users.push(device.user.as_str());
            }
        }
        if users.is_empty() {
            return Ok((HashMap::new(), true));
        }
        let scope = ColdFetchScope::capture(self);
        let mut conversions = HashMap::new();
        for batch in users.chunks(VERDICT_BATCH) {
            let lookup = futures::future::join_all(batch.iter().map(|user| async {
                if is_lid_mode {
                    self.lid_pn_cache.reciprocal_lid(user).await
                } else {
                    self.lid_pn_cache.reciprocal_phone_number(user).await
                }
            }));
            let counterparts = race_scope_shutdown(&scope, lookup).await?;
            let pairs: Vec<(&str, &str)> = batch
                .iter()
                .zip(&counterparts)
                .filter_map(|(user, counterpart)| {
                    counterpart.as_ref().map(|counterpart| {
                        if is_lid_mode {
                            (*user, counterpart.as_str())
                        } else {
                            (counterpart.as_str(), *user)
                        }
                    })
                })
                .collect();
            let mut verdicts = race_scope_shutdown(&scope, self.current_pairs(&pairs))
                .await?
                .into_iter();
            scope.ensure_current(self)?;
            for (user, counterpart) in batch.iter().zip(counterparts) {
                if let Some(counterpart) = counterpart
                    && verdicts.next() == Some(crate::client::PairVerdict::Current)
                {
                    conversions.insert((*user).into(), counterpart);
                }
            }
        }
        Ok((conversions, false))
    }

    #[inline(never)]
    pub(super) async fn classify_cached_roster(
        &self,
        jid: &Jid,
        lookup: &UserLookupKeys,
        native_lid_checked: bool,
        sender: Option<&crate::usync::GroupSenderRoster>,
    ) -> RosterCandidate {
        let mut classifier = RosterClassifier::default();
        let keys = lookup
            .visible_roster_keys(jid, sender)
            .filter(|key| !native_lid_checked || *key != jid.user.as_str());
        for key in keys {
            let record = self.device_registry_cache.get(key).await;
            if let Some(candidate) = classifier.push(lookup, jid, key, record) {
                return candidate;
            }
            // Probe behind an alias only after its owner fails validation.
            if classifier.has_alias() {
                break;
            }
        }
        classifier.finish()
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
        self.get_devices_from_registry_checked(jid).await.ok()?.0
    }

    /// As above, plus verdict certainty for memo completeness.
    pub(crate) async fn get_devices_from_registry_checked(
        &self,
        jid: &Jid,
    ) -> Result<(Option<Vec<Jid>>, bool), DeviceSyncError> {
        let (devices, authority) = self.read_registry_roster(jid).await?;
        Ok((devices, matches!(authority, RosterReadAuthority::Native)))
    }

    pub(super) async fn read_registry_roster(
        &self,
        jid: &Jid,
    ) -> Result<(Option<Vec<Jid>>, RosterReadAuthority), DeviceSyncError> {
        if let Some(lookup) = self.paired_device_registry_keys(&jid.user, Some(jid.server)) {
            let scope = ColdFetchScope::capture(self);
            let visible = race_scope_shutdown(
                &scope,
                self.load_visible_paired_roster(&lookup, None, PairedRosterRead::UsableRoster),
            )
            .await?;
            scope.ensure_current(self)?;
            let devices = visible
                .record
                .filter(|record| !record.devices.is_empty())
                .map(|record| Self::reconstruct_device_jids(jid, &record));
            let authority = if visible.certain {
                RosterReadAuthority::Native
            } else {
                RosterReadAuthority::Uncertain
            };
            return Ok((devices, authority));
        }
        // Use the borrowed `&str` keys directly: both the in-process cache and the
        // backend take `&str`, so going through `get_lookup_keys` (which re-owns
        // the already-cloned keys into a `Vec<String>`) just churns per member on
        // every group send. `lookup` owns the key Strings for the duration here.
        let lookup = self.resolve_lookup_keys_for_jid(jid).await;

        let candidate = self.classify_cached_roster(jid, &lookup, false, None).await;
        if !matches!(candidate, RosterCandidate::Missing) {
            return self.resolve_roster_candidate(jid, candidate).await;
        }

        // L2: backend DB. The single read stops at the first key with
        // a row, so an alias row can hide the native row behind it;
        // classify by the row's own key and fall through to the
        // native read when the alias pair is no longer current.
        let keys: Vec<_> = lookup.all_keys().collect();
        let scope = ColdFetchScope::capture(self);
        let read = race_scope_shutdown(
            &scope,
            self.read_device_registry_rows(
                &keys,
                RegistryReadKind::Single {
                    include_empty: false,
                    checked: false,
                },
                None,
            ),
        )
        .await?;
        scope.ensure_current(self)?;
        let records = match read {
            Ok(records) => records,
            Err(error) => {
                warn!("get_devices_from_registry: DB lookup failed: {error}");
                return Ok((None, RosterReadAuthority::Uncertain));
            }
        };
        let Some(record) = records.first() else {
            return Ok((None, RosterReadAuthority::Native));
        };
        let mut classifier = RosterClassifier::default();
        let candidate = classifier
            .push(&lookup, jid, record.user.as_ref(), Some(Arc::clone(record)))
            .unwrap_or_else(|| classifier.finish());
        self.resolve_roster_candidate(jid, candidate).await
    }

    /// Roster under the query's own key only, cache then durable:
    /// the fallback a rejected alias roster must not shadow.
    pub(crate) async fn get_native_devices_from_registry(&self, jid: &Jid) -> Option<Vec<Jid>> {
        if let Some(record) = self.device_registry_cache.get(&jid.user).await
            && !record.devices.is_empty()
        {
            return Some(Self::reconstruct_device_jids(jid, &record));
        }
        match self
            .read_device_registry_rows(
                &[jid.user.as_str()],
                RegistryReadKind::Single {
                    include_empty: false,
                    checked: false,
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

    pub(crate) async fn get_saved_paired_roster(
        &self,
        lid: &Jid,
        phone: &Jid,
        publication: Option<&DeviceRegistryMutationGuard<'_>>,
    ) -> Result<(Option<Vec<Jid>>, bool), DeviceSyncError> {
        let lookup = UserLookupKeys::LidWithPn {
            lid: lid.user.clone(),
            pn: phone.user.clone(),
        };
        let visible = self
            .load_visible_paired_roster(&lookup, publication, PairedRosterRead::UsableRoster)
            .await;
        match (visible.record, visible.read) {
            (None, Err(error)) => Err(error.into()),
            (record, _) => Ok((
                record.map(|record| Self::reconstruct_device_jids(lid, &record)),
                visible.certain,
            )),
        }
    }
}

impl Client {
    pub(crate) async fn convert_unknown_status_devices(
        &self,
        group_info: &wacore::client::context::GroupRoutingInfo,
        mut devices: Vec<Jid>,
        unknown: Vec<wacore_binary::CompactString>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        if unknown.is_empty() {
            return Ok(devices);
        }
        let asked: HashSet<_> = unknown.iter().map(|pn| pn.as_str()).collect();
        let retry: Vec<Jid> = unknown.iter().map(|pn| Jid::pn(pn.as_str())).collect();
        let refreshed = self.refresh_user_devices(retry).await?;
        let (converted, _, still_unknown) = self
            .phone_devices_into_current_group_lids(group_info, refreshed)
            .await?;
        let resolved_lids: HashSet<_> = converted
            .iter()
            .filter(|device| device.server.is_lid_family())
            .map(|device| device.user.as_str())
            .collect();
        if !still_unknown.is_empty()
            || unknown.iter().any(|phone| {
                group_info
                    .lid_user_for_phone_user(phone)
                    .is_none_or(|lid| !resolved_lids.contains(lid.as_str()))
            })
        {
            return Err(
                crate::usync::DeviceSyncErrorKind::PrimaryIdentityRetiredBeforePublication.into(),
            );
        }
        devices.retain(|device| !device.is_pn() || !asked.contains(device.user.as_str()));
        devices.extend(converted);
        Ok(devices)
    }
}
