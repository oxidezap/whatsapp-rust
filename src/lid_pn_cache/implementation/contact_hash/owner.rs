use super::retirement::{REPAIR_BUDGET, RetirementQuery};
use super::*;
use crate::lid_pn_cache::ContactMapping;
use std::future::Future;
use wacore::store::error::{Result as StoreResult, StoreError};

enum ReversePhoneEvidence {
    Matching,
    Partial,
    Retired,
    Conflicting,
    Missing,
}

enum DeviceFallback<'a> {
    Lookup(Option<&'a str>),
    Indexed(&'a Arc<CachedMapping>),
}

pub(crate) struct ContactCandidate<'a> {
    cache: &'a LidPnCache,
    lid: &'a str,
    phone: &'a str,
    owner: Option<LidPnEntry>,
    retired: Option<Arc<CachedMapping>>,
    reciprocal: bool,
}

fn revision(entry: &LidPnEntry) -> (i64, wacore::types::LearningSource) {
    (entry.created_at, entry.learning_source)
}

// Either write can outlive the other. Compare confirmed revisions only
// after both directions have been checked against the requested pair.
fn strongest_confirmation<'a>(
    forward: Option<&'a Arc<CachedMapping>>,
    reverse: Option<&'a Arc<CachedMapping>>,
) -> (Option<&'a Arc<CachedMapping>>, bool) {
    let live = |row: &&Arc<CachedMapping>| {
        !row.is_retired_phone_observation()
            && crate::lid_pn_cache::is_live_phone_authority(row.learning_source)
    };
    match (forward.filter(live), reverse.filter(live)) {
        (Some(a), Some(b)) if b.created_at > a.created_at => (Some(b), false),
        (Some(a), Some(b)) => (Some(a), a.created_at == b.created_at),
        (a, b) => (a.or(b), false),
    }
}

impl ContactCandidate<'_> {
    pub(crate) async fn still_current(&self) -> StoreResult<bool> {
        // The guard orders this client only. Recheck shared ownership after
        // the durable snapshot and any retirement reads, before publication.
        if !self.cache.has_custom_store() {
            return Ok(true);
        }
        let Some(current) = self.cache.contact_candidate(self.lid, self.phone).await? else {
            return Ok(false);
        };
        fn retired(entry: &CachedMapping) -> (&str, i64) {
            (&entry.lid, entry.created_at)
        }
        Ok(
            self.owner.as_ref().map(revision) == current.owner.as_ref().map(revision)
                && self.retired.as_deref().map(retired) == current.retired.as_deref().map(retired),
        )
    }

    pub(crate) async fn resolve(self, rank: i64) -> StoreResult<ContactMapping> {
        if self
            .owner
            .as_ref()
            .is_some_and(|entry| entry.created_at <= rank)
            || !self.permits_restore().await?
        {
            return Ok(ContactMapping::Conflict);
        }
        Ok(self
            .owner
            .map_or(ContactMapping::Compatible, ContactMapping::Owner))
    }

    async fn permits_restore(&self) -> StoreResult<bool> {
        // History needs a vacant number. A newer confirmation need only
        // outrank the exclusions for its own pair, including partial writes.
        let query = match &self.owner {
            Some(_) => RetirementQuery::Ownership(Some(self.lid)),
            None => RetirementQuery::Historical(self.lid),
        };
        let excludes = |retired: &CachedMapping| {
            self.owner
                .as_ref()
                .is_none_or(|live| retired.lid == live.lid && retired.created_at >= live.created_at)
        };
        if self.retired.as_deref().is_some_and(excludes)
            || self
                .cache
                .retained_retirement(self.phone, query)
                .await
                .map_err(alias_cache_read_error)?
                .as_deref()
                .is_some_and(excludes)
        {
            return Ok(false);
        }
        self.still_current().await
    }
}

impl LidPnCache {
    pub(in super::super) async fn warm_pair_allowed(
        &self,
        entry: &LidPnEntry,
        (forward, reverse): (Option<&CachedMapping>, Option<&CachedMapping>),
    ) -> bool {
        if crate::lid_pn_cache::is_ranked_historical_alias(entry.learning_source, entry.created_at)
        {
            return true;
        }
        if let Some(row) = reverse
            && row.phone_number != entry.phone_number
            && row.reverse_owner()
            && row.created_at > entry.created_at
        {
            return false;
        }
        let exact = forward.filter(|row| row.lid == entry.lid);
        if let (Some(phone), Some(lid)) = (exact, reverse)
            && lid.phone_number == entry.phone_number
            && lid.created_at == phone.created_at
            && !phone.is_retired_phone_observation()
        {
            return true;
        }
        // Restoring a missing direction would make a stale pair look reciprocal
        // and let later lookups skip its retirement history.
        let rank = exact.map_or(entry.created_at, |row| row.created_at.max(entry.created_at));
        let marker = self
            .retained_retirement(
                &entry.phone_number,
                RetirementQuery::Ownership(Some(&entry.lid)),
            )
            .await;
        // A concurrent move can retire the forward row in place without
        // writing a marker. Both inputs to the repair must still match.
        marker.is_ok_and(|retired| retired.is_none_or(|row| row.created_at < rank))
            && self
                .shared_rows(&entry.lid, &entry.phone_number)
                .await
                .is_ok_and(|(lid, phone)| {
                    unchanged(reverse, lid.as_deref()) && unchanged(forward, phone.as_deref())
                })
    }

    pub(in super::super) async fn index_surviving_owners(
        &self,
        entry: &LidPnEntry,
        reverse: Option<&CachedMapping>,
        guard: &LidPnMutationGuard<'_>,
    ) {
        // A move identifies a phone to look up, not its current owner. Keep
        // that phone for retry even if its next host read times out.
        let moved = async {
            let moved = |row: &&CachedMapping| {
                row.reverse_owner() && row.phone_number != entry.phone_number
            };
            let known = reverse.filter(moved);
            let latest = self
                .host_io(REPAIR_BUDGET, self.lid_to_entry.get_checked(&*entry.lid))
                .await;
            let current = latest.and_then(Result::ok).flatten();
            let updated = current.as_deref().filter(moved);
            let previous =
                known.filter(|old| updated.is_some_and(|new| new.phone_number != old.phone_number));
            let intermediate = async {
                if let Some(old) = previous {
                    self.invalidate_moved_phone(old).await;
                    self.index_device_phone(&old.phone_number, None, guard)
                        .await;
                }
            };
            let latest = async {
                if let Some(row) = updated.or(known) {
                    self.index_device_phone(&row.phone_number, Some(&entry.lid), guard)
                        .await;
                }
            };
            futures::future::join(intermediate, latest).await;
        };
        // Erase the nested joins here so callers spawning Client::run can
        // prove Send within the default trait recursion limit.
        let recovery: wacore::runtime::BoxFuture<'_, _> = Box::pin(futures::future::join(
            moved,
            self.index_device_phone(&entry.phone_number, None, guard),
        ));
        recovery.await;
        self.remember_recovered_lid_hash(&entry.lid, guard).await;
    }

    #[inline(never)]
    async fn index_device_phone(
        &self,
        phone: &Arc<str>,
        fallback: Option<&str>,
        guard: &LidPnMutationGuard<'_>,
    ) {
        if let Some(Ok(Some(row))) = self
            .host_io(
                REPAIR_BUDGET,
                self.shared_device_owner(phone, DeviceFallback::Lookup(fallback)),
            )
            .await
        {
            self.remember_lid_hash(&row).await;
            self.remember_device_phone(&row).await;
        } else {
            self.remember_unresolved_phone(phone.clone(), guard).await;
        }
    }

    pub(super) fn recheck_colliding_phone<'a>(
        &'a self,
        phone: &'a str,
        indexed: Option<&'a Arc<CachedMapping>>,
    ) -> wacore::runtime::BoxFuture<'a, Option<Arc<CachedMapping>>> {
        Box::pin(async move {
            let fallback = indexed.map_or(DeviceFallback::Lookup(None), DeviceFallback::Indexed);
            let check = self.shared_device_owner(phone, fallback);
            match self.host_io(REPAIR_BUDGET, check).await {
                Some(Ok(owner)) => owner,
                // An unavailable store supplies no evidence of a move.
                Some(Err(_)) | None => indexed.cloned(),
            }
        })
    }

    // A durable owner can receive device updates without being a live
    // correction for pictures or migration. Never infer either from a hint.
    #[inline(never)]
    async fn shared_device_owner(
        &self,
        phone: &str,
        fallback: DeviceFallback<'_>,
    ) -> CacheResult<Option<Arc<CachedMapping>>> {
        let (fallback, indexed) = match fallback {
            DeviceFallback::Lookup(lid) => (lid, None),
            DeviceFallback::Indexed(row) => (Some(row.lid.as_ref()), Some(row)),
        };
        for _ in 0..2 {
            let forward = self.pn_to_entry.get_checked(phone).await?;
            let Some(lid) = forward.as_ref().map(|row| row.lid.as_ref()).or(fallback) else {
                return Ok(None);
            };
            let reverse = self.lid_to_entry.get_checked(lid).await?;
            if forward
                .iter()
                .chain(reverse.iter())
                .any(|row| row.phone_number.as_ref() != phone || row.lid.as_ref() != lid)
            {
                return Ok(None);
            }
            let (confirmed, _) = strongest_confirmation(forward.as_ref(), reverse.as_ref());
            let Some(owner) = confirmed
                .or(forward.as_ref())
                .or(reverse.as_ref())
                .or(indexed)
            else {
                return Ok(None);
            };
            let reciprocal = unchanged(forward.as_deref(), reverse.as_deref());
            let observed = !owner.reverse_owner();
            if owner.is_retired_phone_observation()
                || (observed
                    && (!reciprocal || crate::lid_pn_cache::is_stale_source(owner.learning_source)))
                || forward.as_ref().is_some_and(|row| {
                    row.is_retired_phone_observation() && row.created_at >= owner.created_at
                })
            {
                return Ok(None);
            }
            if observed || !reciprocal || forward.is_none() {
                let retired = self
                    .retained_retirement(phone, RetirementQuery::Ownership(Some(lid)))
                    .await?;
                if retired.is_some_and(|row| observed || row.created_at >= owner.created_at) {
                    return Ok(None);
                }
                let current = self.lid_to_entry.get_checked(lid).await?;
                if !unchanged(reverse.as_deref(), current.as_deref()) {
                    continue;
                }
            }
            // Reassignment may leave the old reverse row intact. Validate
            // the phone last and allow one change within the same deadline.
            let current = self.pn_to_entry.get_checked(phone).await?;
            if unchanged(forward.as_deref(), current.as_deref()) {
                return Ok(Some(Arc::clone(owner)));
            }
        }
        Ok(None)
    }

    pub(crate) async fn shared_device_route(&self, phone: &str) -> Option<LidPnEntry> {
        self.shared_device_owner(phone, DeviceFallback::Lookup(None))
            .await
            .ok()?
            .map(|row| row.to_entry())
    }

    pub(in super::super) fn current_phone_entry<'a>(
        &'a self,
        phone: &'a str,
    ) -> impl Future<Output = Option<Arc<CachedMapping>>> + 'a {
        use futures::FutureExt;
        self.phone_entry_checked(phone).map(|result| {
            result
                .ok()?
                .filter(|entry| !entry.is_retired_phone_observation())
        })
    }

    pub(super) async fn phone_entry_checked(
        &self,
        phone: &str,
    ) -> CacheResult<Option<Arc<CachedMapping>>> {
        if let Some(local) = self.pn_to_entry.as_local() {
            return Ok(local.get(phone).await);
        }
        Box::pin(self.host_phone_entry(phone, None)).await
    }

    #[inline(never)]
    pub(super) async fn host_phone_entry(
        &self,
        phone: &str,
        durable: Option<&LidPnMappingEntry>,
    ) -> CacheResult<Option<Arc<CachedMapping>>> {
        let Some(entry) = self.pn_to_entry.get_checked(phone).await? else {
            return Ok(None);
        };
        // An older competing owner has already had its chance to supply
        // a newer reverse revision. Only the stored pair's exclusions remain.
        if entry.is_retired_phone_observation()
            || durable.is_some_and(|row| {
                row.lid != entry.lid.as_ref() && row.updated_at > entry.created_at
            })
        {
            return Ok(Some(entry));
        }
        match self
            .reverse_phone_evidence(&entry.lid, phone, entry.created_at)
            .await
        {
            Ok(ReversePhoneEvidence::Matching) => {}
            Ok(ReversePhoneEvidence::Retired) => entry.retire_phone_observation(),
            Ok(
                ReversePhoneEvidence::Partial
                | ReversePhoneEvidence::Conflicting
                | ReversePhoneEvidence::Missing,
            )
            | Err(_) => {
                return Ok(self
                    .retained_retirement(phone, RetirementQuery::Session(&entry))
                    .await?
                    .or(Some(entry)));
            }
        }
        Ok(Some(entry))
    }

    async fn shared_rows(
        &self,
        lid: &str,
        phone: &str,
    ) -> CacheResult<(Option<Arc<CachedMapping>>, Option<Arc<CachedMapping>>)> {
        futures::future::try_join(
            self.lid_to_entry.get_checked(lid),
            self.pn_to_entry.get_checked(phone),
        )
        .await
    }

    #[inline(never)]
    pub(crate) async fn contact_candidate<'a>(
        &'a self,
        lid: &'a str,
        phone: &'a str,
    ) -> StoreResult<Option<ContactCandidate<'a>>> {
        let (by_lid, by_phone) = self
            .shared_rows(lid, phone)
            .await
            .map_err(alias_cache_read_error)?;
        if by_lid
            .as_ref()
            .is_some_and(|entry| entry.phone_number.as_ref() != phone || entry.lid.as_ref() != lid)
            || by_phone.as_ref().is_some_and(|entry| {
                entry.phone_number.as_ref() != phone
                    || (entry.lid.as_ref() != lid && !entry.is_retired_phone_observation())
            })
            || self.retained_phone_conflicts(lid, phone)
            || self.retained_phone_owner_conflicts(lid, phone)
        {
            return Ok(None);
        }
        let (owner, reciprocal) = strongest_confirmation(by_phone.as_ref(), by_lid.as_ref());
        Ok(Some(ContactCandidate {
            cache: self,
            lid,
            phone,
            reciprocal,
            owner: owner.map(|row| row.to_entry()),
            retired: by_phone.filter(|row| row.is_retired_phone_observation()),
        }))
    }

    pub(crate) async fn live_device_owner_matches(&self, entry: &LidPnEntry) -> StoreResult<bool> {
        let Some(candidate) = self
            .contact_candidate(&entry.lid, &entry.phone_number)
            .await?
        else {
            return Ok(false);
        };
        if candidate.owner.as_ref().map(revision) != Some(revision(entry)) {
            return Ok(false);
        }
        Ok(candidate.reciprocal || candidate.permits_restore().await?)
    }

    async fn historical_contact(
        &self,
        lid: &str,
        phone: &str,
        rank: i64,
    ) -> StoreResult<ContactMapping> {
        let Some(candidate) = self.contact_candidate(lid, phone).await? else {
            return Ok(ContactMapping::Conflict);
        };
        candidate.resolve(rank).await
    }

    pub(in super::super) async fn warm_historical_owner(
        &self,
        entry: &LidPnEntry,
        guard: &LidPnMutationGuard<'_>,
    ) -> bool {
        match self
            .historical_contact(&entry.lid, &entry.phone_number, entry.created_at)
            .await
        {
            Ok(ContactMapping::Compatible) => return true,
            Ok(ContactMapping::Owner(live)) => self.index_device_pair(&live, guard).await,
            Ok(ContactMapping::Conflict) => {}
            Err(_) => {
                self.remember_recovered_lid_hash(&entry.lid, guard).await;
                self.remember_unresolved_phone(entry.phone_number.clone(), guard)
                    .await;
            }
        }
        false
    }

    #[inline(never)]
    pub(crate) async fn phone_restoration(
        &self,
        durable: &LidPnMappingEntry,
    ) -> StoreResult<ContactMapping> {
        if crate::lid_pn_cache::is_historical_mapping(durable) {
            return Box::pin(self.historical_contact(
                &durable.lid,
                &durable.phone_number,
                durable.updated_at,
            ))
            .await;
        }
        Ok(if self.phone_alias_retired(durable).await? {
            ContactMapping::Conflict
        } else {
            ContactMapping::Compatible
        })
    }

    pub(crate) async fn can_restore_phone_owner(
        &self,
        durable: &LidPnMappingEntry,
    ) -> StoreResult<bool> {
        Ok(!matches!(
            self.phone_restoration(durable).await?,
            ContactMapping::Conflict
        ))
    }

    pub(crate) fn append_retained_picture_phones(&self, hash: [u8; 3], phones: &mut Vec<String>) {
        if let Some(state) = self.picture_state_if_initialized() {
            state
                .witnesses
                .append_phones_with_hash(pack_contact_hash(hash), phones);
        }
    }

    async fn reverse_phone_evidence(
        &self,
        lid: &str,
        phone: &str,
        observed_at: i64,
    ) -> CacheResult<ReversePhoneEvidence> {
        let retained = (!self.has_custom_store())
            .then(|| self.picture_state_if_initialized())
            .flatten();
        if retained
            .as_ref()
            .is_some_and(|state| state.witnesses.supersedes(lid, phone, observed_at))
        {
            return Ok(ReversePhoneEvidence::Retired);
        }
        if let Some(reverse) = self.lid_to_entry.get_checked(lid).await? {
            return Ok(
                if reverse.phone_number.as_ref() == phone
                    && self.has_custom_store()
                    && reverse.created_at != observed_at
                {
                    ReversePhoneEvidence::Partial
                } else if reverse.phone_number.as_ref() == phone {
                    ReversePhoneEvidence::Matching
                } else if self
                    .cached_correction_time(&reverse)
                    .max(reverse.reverse_owner().then_some(reverse.created_at))
                    .is_some_and(|at| at >= observed_at)
                {
                    ReversePhoneEvidence::Retired
                } else {
                    ReversePhoneEvidence::Conflicting
                },
            );
        }
        Ok(
            match retained.and_then(|state| state.witnesses.phone(lid)) {
                Some(reverse) if reverse.as_ref() == phone => ReversePhoneEvidence::Matching,
                Some(_) => ReversePhoneEvidence::Conflicting,
                None => ReversePhoneEvidence::Missing,
            },
        )
    }

    pub(crate) async fn phone_alias_retired(
        &self,
        durable: &LidPnMappingEntry,
    ) -> StoreResult<bool> {
        if self
            .durable_retirement(durable)
            .await?
            .is_some_and(|(lid, rank)| lid.as_ref() == durable.lid && rank >= durable.updated_at)
        {
            return Ok(true);
        }
        self.reverse_phone_evidence(&durable.lid, &durable.phone_number, durable.updated_at)
            .await
            .map(|evidence| matches!(evidence, ReversePhoneEvidence::Retired))
            .map_err(alias_cache_read_error)
    }

    async fn confirmed_phone_observation(
        &self,
        phone: &str,
        bound: i64,
    ) -> CacheResult<Option<(Arc<str>, LivePhoneObservation)>> {
        let cached = self.pn_to_entry.get_checked(phone).await?;
        let published = self
            .picture_state_if_initialized()
            .and_then(|state| state.witnesses.phone_owner(phone, bound));
        let forward = cached.as_ref().and_then(|entry| {
            entry
                .live_phone_observation()
                .map(|observation| (Arc::clone(&entry.lid), observation))
        });
        let published = published.and_then(|(lid, mut prior)| {
            if self.has_custom_store() {
                let row = cached
                    .as_ref()
                    .filter(|entry| entry.lid == lid && !entry.is_retired_phone_observation())?;
                if row.created_at >= prior.at
                    && crate::lid_pn_cache::is_live_phone_authority(row.learning_source)
                {
                    prior = LivePhoneObservation {
                        at: row.created_at,
                        source: row.learning_source,
                    };
                }
            }
            Some((lid, prior))
        });
        Ok(match forward {
            Some((lid, live))
                if live.at >= bound
                    && published
                        .as_ref()
                        .is_none_or(|(_, prior)| prior.at <= live.at) =>
            {
                Some((lid, live))
            }
            _ => published,
        })
    }

    async fn observation_evidence(
        &self,
        lid: &str,
        phone: &str,
        observation: &mut LivePhoneObservation,
    ) -> StoreResult<ReversePhoneEvidence> {
        let reverse = self
            .reverse_phone_evidence(lid, phone, observation.at)
            .await
            .map_err(alias_cache_read_error)?;
        if !matches!(
            reverse,
            ReversePhoneEvidence::Partial | ReversePhoneEvidence::Missing
        ) {
            return Ok(reverse);
        }
        // A partial refresh can leave either direction ahead. Validate the
        // strongest exact revision and recheck both keys after marker I/O.
        if self.has_custom_store() {
            let Some(updated) =
                Box::pin(self.shared_confirmation(lid, phone, observation.at)).await?
            else {
                return Ok(ReversePhoneEvidence::Retired);
            };
            *observation = updated;
        } else if self
            .retained_retirement(phone, RetirementQuery::Ownership(Some(lid)))
            .await
            .map_err(alias_cache_read_error)?
            .is_some_and(|retired| retired.created_at >= observation.at)
        {
            return Ok(ReversePhoneEvidence::Retired);
        }
        Ok(reverse)
    }

    async fn shared_confirmation(
        &self,
        lid: &str,
        phone: &str,
        bound: i64,
    ) -> StoreResult<Option<LivePhoneObservation>> {
        let Some(pair) = self.contact_candidate(lid, phone).await? else {
            return Ok(None);
        };
        let Some(owner) = &pair.owner else {
            return Ok(None);
        };
        if owner.created_at < bound || !pair.permits_restore().await? {
            return Ok(None);
        }
        Ok(Some(LivePhoneObservation {
            at: owner.created_at,
            source: owner.learning_source,
        }))
    }

    pub(crate) async fn confirmed_phone_entry(
        &self,
        lid: &str,
        phone: &str,
        durable_reverse: impl Future<Output = StoreResult<Option<LidPnMappingEntry>>>,
    ) -> StoreResult<Option<LidPnEntry>> {
        let Some((owner, mut observation)) = self
            .confirmed_phone_observation(phone, i64::MIN)
            .await
            .map_err(alias_cache_read_error)?
            .filter(|(owner, _)| owner.as_ref() == lid)
        else {
            return Ok(None);
        };
        let matches = match self
            .observation_evidence(lid, phone, &mut observation)
            .await?
        {
            ReversePhoneEvidence::Matching | ReversePhoneEvidence::Partial => true,
            ReversePhoneEvidence::Retired | ReversePhoneEvidence::Conflicting => false,
            ReversePhoneEvidence::Missing => durable_reverse.await?.is_some_and(|row| {
                row.lid == lid && row.phone_number == phone && row.updated_at <= observation.at
            }),
        };
        Ok(matches
            .then(|| LidPnEntry::with_timestamp(owner, phone, observation.at, observation.source)))
    }

    pub(crate) async fn picture_phone_owner(
        &self,
        phone: &str,
        durable: Option<&LidPnMappingEntry>,
    ) -> StoreResult<PicturePhoneOwner> {
        let Some((replacement, mut observation)) = self
            .confirmed_phone_observation(phone, i64::MIN)
            .await
            .map_err(alias_cache_read_error)?
            .filter(|(lid, _)| {
                durable.is_none_or(|row| {
                    lid.as_ref() != row.lid || crate::lid_pn_cache::is_historical_mapping(row)
                })
            })
        else {
            return Ok(PicturePhoneOwner::Durable);
        };
        let evidence = self
            .observation_evidence(&replacement, phone, &mut observation)
            .await;
        // Only a verified refresh can displace a newer stored owner. An
        // unreadable older candidate cannot veto the durable lookup.
        if durable.is_some_and(|row| row.updated_at > observation.at) {
            return Ok(PicturePhoneOwner::Durable);
        }
        Ok(match evidence? {
            ReversePhoneEvidence::Retired => PicturePhoneOwner::Durable,
            ReversePhoneEvidence::Conflicting => PicturePhoneOwner::Contradicted(replacement),
            evidence @ (ReversePhoneEvidence::Matching
            | ReversePhoneEvidence::Partial
            | ReversePhoneEvidence::Missing) => PicturePhoneOwner::Cached {
                entry: LidPnEntry::with_timestamp(
                    replacement,
                    phone,
                    observation.at,
                    observation.source,
                ),
                reverse_cached: !matches!(evidence, ReversePhoneEvidence::Missing),
            },
        })
    }
}

fn unchanged(before: Option<&CachedMapping>, after: Option<&CachedMapping>) -> bool {
    match (before, after) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            super::super::same_entry(a, b)
                && a.is_retired_phone_observation() == b.is_retired_phone_observation()
                && a.reverse_owner() == b.reverse_owner()
        }
        _ => false,
    }
}

pub(super) fn alias_cache_read_error(_: crate::cache_store::CacheError) -> StoreError {
    StoreError::Io(std::io::Error::other("contact alias cache read failed"))
}
