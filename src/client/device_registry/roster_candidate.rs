//! Roster provenance classification and alias gating.

use super::*;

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
    ) -> Option<Vec<Jid>> {
        match candidate {
            RosterCandidate::Ready(devices) => Some(devices),
            RosterCandidate::Missing => None,
            RosterCandidate::Alias {
                pn,
                lid,
                devices,
                fallback,
            } => {
                if self.pair_verdict(&pn, &lid).await == crate::client::PairVerdict::Current {
                    Some(devices)
                } else {
                    fallback
                }
            }
        }
    }

    /// Resolve roster candidates in order, gating every alias roster
    /// on its pair still being current. Verdicts overlap in bounded
    /// batches: a group whose rosters are all still PN-keyed must not
    /// serialize one durable precedence read per member, and the
    /// native steady state pays no verdict at all.
    pub(super) async fn resolve_roster_candidates(
        &self,
        candidates: Vec<RosterCandidate>,
    ) -> Vec<Option<Vec<Jid>>> {
        let alias_pairs: Vec<(&str, &str)> = candidates
            .iter()
            .filter_map(|candidate| match candidate {
                RosterCandidate::Alias { pn, lid, .. } => Some((pn.as_str(), lid.as_str())),
                _ => None,
            })
            .collect();
        const VERDICT_BATCH: usize = 64;
        let mut current: Vec<bool> = Vec::with_capacity(alias_pairs.len());
        for batch in alias_pairs.chunks(VERDICT_BATCH) {
            let verdicts =
                futures::future::join_all(batch.iter().map(|(pn, lid)| self.pair_verdict(pn, lid)))
                    .await;
            current.extend(
                verdicts
                    .into_iter()
                    .map(|verdict| verdict == crate::client::PairVerdict::Current),
            );
        }
        let mut current = current.into_iter();
        candidates
            .into_iter()
            .map(|candidate| match candidate {
                RosterCandidate::Ready(devices) => Some(devices),
                RosterCandidate::Missing => None,
                RosterCandidate::Alias {
                    devices, fallback, ..
                } => {
                    if current.next().unwrap_or(false) {
                        Some(devices)
                    } else {
                        fallback
                    }
                }
            })
            .collect()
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
            let resolved = self.resolve_roster_candidate(candidate).await;
            if resolved.is_some() {
                return resolved;
            }
            // The alias roster was rejected and no native roster is
            // cached; a native durable row may still sit behind it.
            return self.get_native_devices_from_registry(jid).await;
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
                return None;
            }
        };
        let Some(record) = records.first() else {
            return None;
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
        let resolved = self.resolve_roster_candidate(candidate).await;
        if resolved.is_some() {
            return resolved;
        }
        self.get_native_devices_from_registry(jid).await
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
