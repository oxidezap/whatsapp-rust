//! Roster provenance classification and alias gating.

use super::*;

/// Bounded overlap for pair-verdict batches.
const VERDICT_BATCH: usize = 64;

pub(crate) struct DeviceRegistryProbe {
    pub(crate) devices: Vec<Jid>,
    pub(super) pending: Vec<(Jid, UserLookupKeys)>,
    pub(crate) certain: bool,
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
    Alias {
        pn: String,
        lid: String,
        devices: Vec<Jid>,
        fallback: Option<Vec<Jid>>,
    },
    Missing,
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
    pub(super) alias: Option<(String, String, Vec<Jid>)>,
}

impl RosterClassifier {
    /// Feed one key's roster; `Some` once classification is final.
    pub(super) fn push(
        &mut self,
        lookup: &UserLookupKeys,
        jid: &Jid,
        key: &str,
        devices: Option<Vec<Jid>>,
    ) -> Option<RosterCandidate> {
        let devices = devices.filter(|devices| !devices.is_empty())?;
        if key != jid.user.as_str()
            && let UserLookupKeys::LidWithPn { lid, pn } | UserLookupKeys::PnWithLid { lid, pn } =
                lookup
        {
            self.alias = Some((pn.to_string(), lid.to_string(), devices));
            return None;
        }
        Some(match self.alias.take() {
            Some((pn, lid, alias_devices)) => RosterCandidate::Alias {
                pn,
                lid,
                devices: alias_devices,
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
            Some((pn, lid, devices)) => RosterCandidate::Alias {
                pn,
                lid,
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
        candidate: RosterCandidate,
    ) -> (Option<Vec<Jid>>, bool) {
        match candidate {
            RosterCandidate::Ready(devices) => (Some(devices), true),
            RosterCandidate::Missing => (None, true),
            RosterCandidate::Alias {
                pn,
                lid,
                devices,
                fallback,
            } => match self.pair_verdict(&pn, &lid).await {
                crate::client::PairVerdict::Current => (Some(devices), true),
                crate::client::PairVerdict::Unknown => (fallback, false),
                _ => (fallback, true),
            },
        }
    }

    /// Resolve roster candidates in order, gating every alias roster
    /// on its pair still being current; the native steady state
    /// pays no verdict at all.
    pub(super) async fn resolve_roster_candidates(
        &self,
        candidates: Vec<RosterCandidate>,
    ) -> Vec<(Option<Vec<Jid>>, bool)> {
        let alias_pairs: Vec<(&str, &str)> = candidates
            .iter()
            .filter_map(|candidate| match candidate {
                RosterCandidate::Alias { pn, lid, .. } => Some((pn.as_str(), lid.as_str())),
                _ => None,
            })
            .collect();
        let mut current = self.current_pairs(&alias_pairs).await.into_iter();
        candidates
            .into_iter()
            .map(|candidate| match candidate {
                RosterCandidate::Ready(devices) => (Some(devices), true),
                RosterCandidate::Missing => (None, true),
                RosterCandidate::Alias {
                    devices, fallback, ..
                } => {
                    match current.next() {
                        Some(crate::client::PairVerdict::Current) => (Some(devices), true),
                        // Unknown must not memoize the smaller fallback.
                        Some(crate::client::PairVerdict::Unknown) => (fallback, false),
                        _ => (fallback, true),
                    }
                }
            })
            .collect()
    }

    /// Whether each PN/LID pair is still current, verdicts overlapped
    /// in bounded batches: a group-scale caller must not serialize
    /// one durable precedence read per member.
    async fn current_pairs(&self, pairs: &[(&str, &str)]) -> Vec<crate::client::PairVerdict> {
        let mut current = Vec::with_capacity(pairs.len());
        for batch in pairs.chunks(VERDICT_BATCH) {
            current.extend(
                futures::future::join_all(batch.iter().map(|(pn, lid)| self.pair_verdict(pn, lid)))
                    .await,
            );
        }
        current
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
    ) -> (Vec<Jid>, bool, Vec<wacore_binary::CompactString>) {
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
            return (devices, true, Vec::new());
        }
        let verdicts = self.current_pairs(&pairs).await;
        let unknown: Vec<_> = pairs
            .iter()
            .zip(&verdicts)
            .filter(|(_, verdict)| **verdict == crate::client::PairVerdict::Unknown)
            .map(|((pn, _), _)| (*pn).into())
            .collect();
        let certain = unknown.is_empty();
        for device in &mut devices {
            if device.is_pn()
                && pair_index
                    .get(device.user.as_str())
                    .is_some_and(|index| verdicts[*index] == crate::client::PairVerdict::Current)
            {
                *device = group_info.phone_device_jid_into_lid(std::mem::take(device));
            }
        }
        (devices, certain, unknown)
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
    ) -> (
        HashMap<wacore_binary::CompactString, wacore_binary::CompactString>,
        bool,
    ) {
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
        let mut conversions = HashMap::new();
        let mut certain = true;
        for batch in users.chunks(VERDICT_BATCH) {
            let counterparts = futures::future::join_all(batch.iter().map(|user| async {
                if is_lid_mode {
                    self.lid_pn_cache.reciprocal_lid(user).await
                } else {
                    self.lid_pn_cache.reciprocal_phone_number(user).await
                }
            }))
            .await;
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
            let mut verdicts = self.current_pairs(&pairs).await.into_iter();
            for (user, counterpart) in batch.iter().zip(counterparts) {
                if let Some(counterpart) = counterpart {
                    match verdicts.next() {
                        Some(crate::client::PairVerdict::Current) => {
                            conversions.insert((*user).into(), counterpart);
                        }
                        Some(crate::client::PairVerdict::Unknown) => certain = false,
                        _ => {}
                    }
                }
            }
        }
        (conversions, certain)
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
        self.get_devices_from_registry_checked(jid).await.0
    }

    /// As above, plus verdict certainty for memo completeness.
    pub(crate) async fn get_devices_from_registry_checked(
        &self,
        jid: &Jid,
    ) -> (Option<Vec<Jid>>, bool) {
        // Use the borrowed `&str` keys directly: both the in-process cache and the
        // backend take `&str`, so going through `get_lookup_keys` (which re-owns
        // the already-cloned keys into a `Vec<String>`) just churns per member on
        // every group send. `lookup` owns the key Strings for the duration here.
        let lookup = self.resolve_lookup_keys_for_jid(jid).await;

        // L1: device_registry_cache (in-process, fast)
        let mut classifier = RosterClassifier::default();
        let mut candidate = None;
        for key in lookup.all_keys() {
            let devices = self
                .device_registry_cache
                .get(key)
                .await
                .map(|record| Self::reconstruct_device_jids(jid, &record));
            candidate = classifier.push(&lookup, jid, key, devices);
            // As in the batch probe, the native fallback behind an
            // alias roster is read only on rejection.
            if candidate.is_some() || classifier.has_alias() {
                break;
            }
        }
        let candidate = candidate.unwrap_or_else(|| classifier.finish());
        if !matches!(candidate, RosterCandidate::Missing) {
            let (resolved, certain) = self.resolve_roster_candidate(candidate).await;
            if resolved.is_some() {
                return (resolved, certain);
            }
            // The alias roster was rejected and no native roster is
            // cached; a native durable row may still sit behind it.
            return (self.get_native_devices_from_registry(jid).await, certain);
        }

        // L2: backend DB. The single read stops at the first key with
        // a row, so an alias row can hide the native row behind it;
        // classify by the row's own key and fall through to the
        // native read when the alias pair is no longer current.
        let keys: Vec<_> = lookup.all_keys().collect();
        let records = match self
            .read_device_registry_rows(
                &keys,
                RegistryReadKind::Single {
                    include_empty: false,
                    checked: false,
                },
                None,
            )
            .await
        {
            Ok(records) => records,
            Err(error) => {
                warn!("get_devices_from_registry: DB lookup failed: {error}");
                return (None, false);
            }
        };
        let Some(record) = records.first() else {
            return (None, true);
        };
        let mut classifier = RosterClassifier::default();
        let candidate = classifier
            .push(
                &lookup,
                jid,
                record.user.as_ref(),
                Some(Self::reconstruct_device_jids(jid, record)),
            )
            .unwrap_or_else(|| classifier.finish());
        let (resolved, certain) = self.resolve_roster_candidate(candidate).await;
        if resolved.is_some() {
            return (resolved, certain);
        }
        (self.get_native_devices_from_registry(jid).await, certain)
    }

    /// Roster under the query's own key only, cache then durable:
    /// the fallback a rejected alias roster must not shadow.
    async fn get_native_devices_from_registry(&self, jid: &Jid) -> Option<Vec<Jid>> {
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
}

impl Client {
    /// One-shot status conversion for `Unknown` verdicts: refresh
    /// those members once, then snapshot-convert only still-unknown
    /// pairs so the sender key reaches them in LID form. Rejected
    /// pairs are untouched here and dropped by the caller.
    pub(crate) async fn convert_unknown_status_devices(
        &self,
        group_info: &wacore::client::context::GroupRoutingInfo,
        mut devices: Vec<Jid>,
        unknown: Vec<wacore_binary::CompactString>,
    ) -> Vec<Jid> {
        if unknown.is_empty() {
            return devices;
        }
        let is_unknown = |device: &Jid| {
            device.is_pn() && unknown.iter().any(|pn| pn.as_str() == device.user.as_str())
        };
        let retry: Vec<Jid> = unknown.iter().map(|pn| Jid::pn(pn.as_str())).collect();
        if let Ok(refreshed) = self.refresh_user_devices(retry).await {
            let (converted, _, still_unknown) = self
                .phone_devices_into_current_group_lids(group_info, refreshed)
                .await;
            devices.retain(|device| !is_unknown(device));
            devices.extend(converted.into_iter().map(|device| {
                if device.is_pn()
                    && still_unknown
                        .iter()
                        .any(|pn| pn.as_str() == device.user.as_str())
                {
                    group_info.phone_device_jid_into_lid(device)
                } else {
                    device
                }
            }));
        } else {
            for device in &mut devices {
                if is_unknown(device) {
                    *device = group_info.phone_device_jid_into_lid(std::mem::take(device));
                }
            }
        }
        devices
    }
}
