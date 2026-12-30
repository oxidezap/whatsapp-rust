use super::owner::alias_cache_read_error;
use super::retirement::RetirementQuery;
use super::*;
use wacore::store::error::Result as StoreResult;

enum PhoneLookup<'a> {
    Confirm(&'a str),
    Check(Option<&'a str>),
    Durable(&'a LidPnMappingEntry),
}

enum DeviceUpdate<'a> {
    Bind(DeviceRoute),
    RecoveredLid(&'a Arc<CachedMapping>),
    ReverseLid(&'a CachedMapping),
    Publish(&'a Arc<CachedMapping>),
}

impl LidPnCache {
    pub(crate) fn phone_is_suppressed(&self, phone: &str) -> bool {
        self.pn_to_entry.is_key_suppressed(phone)
    }

    pub(crate) async fn phone_routing_evidence(
        &self,
        phone: &str,
        lid: &str,
    ) -> StoreResult<(Option<LidPnEntry>, Option<(Arc<str>, i64)>)> {
        let (active, retired) = self
            .phone_evidence(phone, PhoneLookup::Confirm(lid))
            .await?;
        Ok((active.map(|entry| entry.to_entry()), retired))
    }

    #[inline(never)]
    pub(crate) async fn get_pair_entries_checked(
        &self,
        phone: &str,
        lid: &str,
    ) -> CacheResult<(Option<LidPnEntry>, Option<Arc<str>>, Option<i64>)> {
        let (forward, reverse) = futures::future::try_join(
            self.pn_to_entry.get_checked(phone),
            self.get_phone_number_checked(lid),
        )
        .await?;
        let forward = match forward {
            Some(row) => Some(row),
            None => {
                self.retained_retirement(phone, RetirementQuery::Ownership(Some(lid)))
                    .await?
            }
        };
        if let Some(entry) = &forward
            && entry.is_retired_phone_observation()
        {
            let mut historical = entry.to_entry();
            historical.created_at = entry.last_active().unwrap_or(entry.created_at);
            return Ok((Some(historical), reverse, Some(entry.created_at)));
        }
        Ok((forward.map(|entry| entry.to_entry()), reverse, None))
    }

    pub(crate) async fn retired_phone_owner(&self, phone: &str) -> Option<Arc<str>> {
        self.retired_phone_owner_checked(phone).await.ok().flatten()
    }

    pub(crate) async fn retired_phone_owner_checked(
        &self,
        phone: &str,
    ) -> StoreResult<Option<Arc<str>>> {
        Ok(self
            .retired_phone_evidence(phone, None)
            .await?
            .map(|(lid, _)| lid))
    }

    pub(crate) async fn is_retired_phone_pair(&self, phone: &str, lid: &str) -> StoreResult<bool> {
        Ok(self
            .retired_phone_evidence(phone, Some(lid))
            .await?
            .is_some_and(|(owner, _)| owner.as_ref() == lid))
    }

    pub(super) async fn durable_retirement(
        &self,
        row: &LidPnMappingEntry,
    ) -> StoreResult<Option<(Arc<str>, i64)>> {
        Ok(self
            .phone_evidence(&row.phone_number, PhoneLookup::Durable(row))
            .await?
            .1)
    }

    async fn retired_phone_evidence(
        &self,
        phone: &str,
        lid: Option<&str>,
    ) -> StoreResult<Option<(Arc<str>, i64)>> {
        Ok(self.phone_evidence(phone, PhoneLookup::Check(lid)).await?.1)
    }

    async fn phone_evidence(
        &self,
        phone: &str,
        lookup: PhoneLookup<'_>,
    ) -> StoreResult<(Option<Arc<CachedMapping>>, Option<(Arc<str>, i64)>)> {
        // A fresh confirmation can replace suppressed bytes. Other callers
        // must still see a failed read until that write succeeds.
        let (lid, suppressed) = match lookup {
            PhoneLookup::Confirm(lid) => (Some(lid), self.phone_is_suppressed(phone)),
            PhoneLookup::Check(lid) => (lid, false),
            PhoneLookup::Durable(row) => (Some(row.lid.as_str()), false),
        };
        let entry = if suppressed {
            None
        } else if let PhoneLookup::Durable(requested) = lookup
            && self.has_custom_store()
        {
            Box::pin(self.host_phone_entry(phone, Some(requested)))
                .await
                .map_err(alias_cache_read_error)?
        } else {
            self.phone_entry_checked(phone)
                .await
                .map_err(alias_cache_read_error)?
        };
        // Another LID can own this number while the requested pair still
        // has a higher retirement rank. A fresh claim must outrank both.
        let retired = match entry.as_deref() {
            Some(row) if lid.is_none_or(|id| row.lid.as_ref() == id) => retirement(row),
            _ => self
                .retained_retirement(phone, RetirementQuery::Ownership(lid))
                .await
                .map_err(alias_cache_read_error)?
                .as_deref()
                .and_then(retirement),
        };
        Ok((
            entry.filter(|row| !row.is_retired_phone_observation()),
            retired,
        ))
    }

    // An idle or bounded direction can disappear before the device hash.
    // Only an exact phone match is evidence, never the hash itself.
    pub(super) async fn device_phone_entry(&self, phone: &str) -> Option<Arc<CachedMapping>> {
        if self.is_unbounded_local() {
            return None;
        }
        let entry = self
            .contact_hash_to_lid
            .get(&contact_hash_key(phone))
            .await?;
        match entry.device()? {
            DeviceRoute::Phone(row) if row.phone_number.as_ref() == phone => Some(row.clone()),
            _ => None,
        }
    }

    pub(super) async fn retire_forward_confirmation(&self, current: &CachedMapping, phone: &str) {
        let previous = match self.pn_to_entry.get_checked(phone).await {
            Ok(Some(row)) => Some(row),
            Ok(None) => self.device_phone_entry(phone).await,
            Err(_) => {
                // We cannot replace an unreadable row that might belong to another
                // LID. Keep the exclusion under a separate key with the same TTL.
                let _change = self.mapping_writes.changing([phone]);
                let previous = self
                    .device_phone_entry(phone)
                    .await
                    .filter(|row| row.lid == current.lid && row.created_at <= current.created_at);
                let retired = Arc::new(CachedMapping::new(
                    LidPnEntry::with_timestamp(
                        current.lid.clone(),
                        phone,
                        current.created_at,
                        current.learning_source,
                    ),
                    super::super::FLAG_RETIRED_PHONE_OBSERVATION,
                    None,
                    previous.as_deref(),
                ));
                if previous.is_some() {
                    self.remember_hydrated_phone(&retired).await;
                }
                self.save_retirement(retired).await;
                if let Some(topology) = self.topology.get() {
                    topology.record([phone]);
                }
                return;
            }
        };
        if let Some(previous) = previous
            && previous.lid == current.lid
            && !previous.is_retired_phone_observation()
            && previous.created_at <= current.created_at
            && self
                .cached_correction_time(&previous)
                .is_none_or(|at| at <= current.created_at)
        {
            // Keep the former owner for migration admission. Its observation
            // can no longer attest current ownership or be retried as a write.
            let _identity_change = self.mapping_writes.changing([phone]);
            self.invalidate_persisted(phone, Some(&previous)).await;
            previous.retire_phone_observation();
            let mut entry = previous.to_entry();
            entry.created_at = current.created_at;
            let retired = Arc::new(CachedMapping::new(
                entry,
                super::super::FLAG_RETIRED_PHONE_OBSERVATION,
                Some(&previous),
                Some(&previous),
            ));
            if self
                .pn_to_entry
                .try_insert(retired.phone_number.clone(), retired.clone())
                .await
                .is_err()
                && self.pn_to_entry.try_invalidate(phone).await.is_err()
            {
                self.pn_to_entry.suppress_key(phone);
                self.save_retirement(retired.clone()).await;
            }
            self.remember_hydrated_phone(&retired).await;
            if let Some(topology) = self.topology.get() {
                topology.record([phone]);
            }
        }
    }

    pub(super) async fn remember_device_hash(&self, key: u32, lid: &Arc<str>) {
        self.remember_device_route(key, DeviceRoute::Lid(Arc::clone(lid)))
            .await;
    }

    pub(in super::super) async fn remember_hydrated_phone(&self, mapping: &Arc<CachedMapping>) {
        let key = mapping.phone_hash_key();
        self.remember_device_route(key, DeviceRoute::Phone(Arc::clone(mapping)))
            .await;
        self.release_phone_hint(mapping).await;
    }

    #[inline(never)]
    pub(super) async fn release_phone_hint(&self, mapping: &CachedMapping) {
        // Only an evictable route needs a fallback. A hash collision must
        // not consume a different phone's hint.
        if !mapping.is_retired_phone_observation()
            && !self.contact_hash_to_lid.can_evict()
            && let Some(phones) = self.unresolved_device_phones()
        {
            phones
                .remove_if(&mapping.phone_hash_key(), &|phone| {
                    *phone == mapping.phone_number
                })
                .await;
        }
    }

    pub(super) fn remember_device_route(
        &self,
        key: u32,
        route: DeviceRoute,
    ) -> impl Future<Output = ()> {
        self.update_device_route(key, DeviceUpdate::Bind(route))
    }

    pub(super) async fn invalidate_moved_phone(&self, old: &CachedMapping) {
        let key = old.phone_hash_key();
        let superseded = |route: &DeviceRoute| {
            !matches!(route, DeviceRoute::Phone(row)
                if row.lid == old.lid && row.phone_number == old.phone_number
                    && row.created_at <= old.created_at)
        };
        if self
            .contact_hash_to_lid
            .get(&key)
            .await
            .as_ref()
            .and_then(ContactHashEntry::device)
            .is_some_and(superseded)
        {
            return;
        }
        let hints = self.phone_hints();
        // Readers need the hint before removal. A sibling can publish a
        // replacement during that wait, so match and edit under one lock.
        // The route may have outlived a different or nearly expired hint.
        hints.insert(key, old.phone_number.clone()).await;
        let evictable = self.contact_hash_to_lid.can_evict();
        let mut replacement = None;
        self.contact_hash_to_lid
            .take_if(&key, &mut |entry| {
                let Some(route) = entry.device() else {
                    return false;
                };
                if superseded(route) {
                    replacement = Some(route.clone());
                    return false;
                }
                let ContactHashEntry::Picture(details) = entry else {
                    return true;
                };
                let details = Arc::make_mut(details);
                details.remove_phone(&old.lid, &old.phone_number);
                details.device = None;
                details.first.is_none()
            })
            .await;
        if let Some(route) = replacement {
            // An evictable winner still needs its own fallback. Leave a
            // hint published by a later writer alone.
            hints
                .take_if(&key, &mut |phone| {
                    if *phone != old.phone_number {
                        return false;
                    }
                    if evictable
                        && let DeviceRoute::Phone(row) = &route
                        && row.phone_hash_key() == key
                        && !row.is_retired_phone_observation()
                    {
                        *phone = row.phone_number.clone();
                        return false;
                    }
                    true
                })
                .await;
        }
    }

    pub(super) fn index_recovered_lid(&self, row: &Arc<CachedMapping>) -> impl Future<Output = ()> {
        self.update_device_route(row.lid_hash_key(), DeviceUpdate::RecoveredLid(row))
    }

    pub(super) fn remember_mapped_lid(&self, row: &CachedMapping) -> impl Future<Output = ()> {
        self.update_device_route(row.lid_hash_key(), DeviceUpdate::ReverseLid(row))
    }

    pub(super) async fn remember_device_phone(&self, mapping: &Arc<CachedMapping>) {
        let update = if mapping.is_retired_phone_observation() {
            DeviceUpdate::Bind(DeviceRoute::Phone(mapping.clone()))
        } else {
            DeviceUpdate::Publish(mapping)
        };
        self.update_device_route(mapping.phone_hash_key(), update)
            .await;
        self.release_phone_hint(mapping).await;
    }

    #[inline(never)]
    async fn update_device_route(&self, key: u32, update: DeviceUpdate<'_>) {
        let mut existing = self.contact_hash_to_lid.get(&key).await;
        let current = existing.as_ref().and_then(ContactHashEntry::device);
        let route = match update {
            DeviceUpdate::ReverseLid(row) => {
                if current.is_some_and(|route| route.retains_pair(row)) {
                    return;
                }
                DeviceRoute::Lid(row.lid.clone())
            }
            DeviceUpdate::Bind(DeviceRoute::Lid(_)) if current.is_some() => return,
            DeviceUpdate::RecoveredLid(row) => {
                // Backfill can enrich the same LID, but cannot redirect another
                // contact or replace a phone indexed under its own hash.
                if current.is_some_and(|route| match route {
                    DeviceRoute::Lid(lid) => *lid != row.lid,
                    DeviceRoute::Phone(active) => {
                        !active.is_retired_phone_observation()
                            && (active.lid != row.lid || active.phone_hash_key() == key)
                    }
                }) {
                    return;
                }
                DeviceRoute::Phone(row.clone())
            }
            DeviceUpdate::Bind(DeviceRoute::Phone(row))
                if row.is_retired_phone_observation()
                    && current.is_some_and(|known| {
                        !known.names_phone(&row.phone_number) || known.lid() != &row.lid
                    }) =>
            {
                return;
            }
            DeviceUpdate::Bind(route) => route,
            DeviceUpdate::Publish(row) => {
                if let Some(ContactHashEntry::Picture(details)) = &mut existing {
                    Arc::make_mut(details).remove_bindings(|binding| {
                        binding.lid != row.lid && binding.phone() == Some(row.phone_number.as_ref())
                    });
                }
                DeviceRoute::Phone(row.clone())
            }
        };
        self.store_device_route(key, existing, route).await;
    }

    async fn store_device_route(
        &self,
        key: u32,
        existing: Option<ContactHashEntry>,
        route: DeviceRoute,
    ) {
        let entry = match existing {
            Some(ContactHashEntry::Picture(mut details)) => {
                Arc::make_mut(&mut details).device = Some(route);
                ContactHashEntry::Picture(details)
            }
            _ => ContactHashEntry::Device(route),
        };
        self.contact_hash_to_lid.insert(key, entry).await;
    }

    async fn restore_forward_lid(&self, row: &CachedMapping) {
        let key = row.lid_hash_key();
        let existing = self.contact_hash_to_lid.get(&key).await;
        let current = existing.as_ref().and_then(ContactHashEntry::device);
        if current.is_some() && row.is_retired_phone_observation() {
            return;
        }

        // The LID can occupy the slot while a colliding phone is vacant.
        // Retain the number for the next warm-up, never as proof of ownership.
        if let Some(DeviceRoute::Phone(active)) = current
            && !active.is_retired_phone_observation()
            && active.phone_hash_key() == key
        {
            if !self.has_custom_store() {
                return;
            }
            let Ok(owner) = self
                .recheck_colliding_phone(&active.phone_number, Some(active))
                .await
            else {
                return;
            };
            if let Some(owner) = owner {
                if super::super::same_entry(&owner, active) {
                    self.index_recovered_lid(&owner).await;
                } else {
                    self.index_recovered_pair(&owner).await;
                }
                return;
            }
            self.store_phone_hint(key, active.phone_number.clone())
                .await;
        } else {
            if self.has_custom_store()
                && let Some(hints) = self.unresolved_device_phones()
                && let Some(phone) = hints.get(&key).await
                && let Ok(Some(owner)) = self.recheck_colliding_phone(&phone, None).await
            {
                self.index_recovered_pair(&owner).await;
                return;
            }
            if current.is_some_and(|route| route.lid() == &row.lid) {
                return;
            }
        }
        self.store_device_route(key, existing, DeviceRoute::Lid(row.lid.clone()))
            .await;
    }

    pub(in super::super) async fn restore_warm_hashes(
        &self,
        durable: &LidPnEntry,
        previous_lid: Option<Arc<CachedMapping>>,
        previous_pn: Option<Arc<CachedMapping>>,
    ) {
        if let Some(existing) = previous_lid {
            self.remember_mapped_lid(&existing).await;
            if let Some(owner) = self.pn_to_entry.get(&*existing.phone_number).await {
                self.remember_device_phone(&owner).await;
            } else if self
                .contact_hash_to_lid
                .get(&existing.phone_hash_key())
                .await
                .as_ref()
                .and_then(ContactHashEntry::device)
                .is_none_or(|route| !route.names_phone(&existing.phone_number))
            {
                self.remember_hydrated_phone(&existing).await;
            }
        }
        if let Some(existing) = previous_pn {
            if self.has_custom_store()
                && existing.lid != durable.lid
                && self
                    .lid_to_entry
                    .get(&*existing.lid)
                    .await
                    .is_some_and(|reverse| reverse.phone_number == existing.phone_number)
            {
                self.remember_lid_hash(&existing).await;
                self.remember_phone_hash(&existing).await;
            } else {
                self.restore_forward_lid(&existing).await;
                self.remember_device_phone(&existing).await;
            }
        }
    }

    pub(crate) fn retained_phone_owner_conflicts(&self, lid: &str, phone: &str) -> bool {
        self.retained_phone_owner_rank(phone)
            .is_some_and(|(owner, _)| owner.as_ref() != lid)
    }

    pub(crate) fn retained_phone_owner_rank(&self, phone: &str) -> Option<(Arc<str>, i64)> {
        if self.has_custom_store() {
            return None;
        }
        self.picture_state_if_initialized()?
            .witnesses
            .phone_owner(phone, i64::MIN)
            .map(|(owner, observation)| (owner, observation.at))
    }

    pub(crate) fn retained_lid_phone_rank(&self, lid: &str) -> Option<(Arc<str>, i64)> {
        if self.has_custom_store() {
            return None;
        }
        let state = self.picture_state_if_initialized()?;
        let phone = state.witnesses.phone(lid)?;
        let at = state.witnesses.correction_time_for(lid, &phone)?;
        Some((phone, at))
    }

    pub(crate) async fn picture_aliases_agree(
        &self,
        hash: [u8; 3],
        lid: &str,
        phone: Option<&str>,
        rejected: &[String],
    ) -> bool {
        let Some(ContactHashEntry::Picture(details)) =
            self.contact_hash_to_lid.get(&pack_contact_hash(hash)).await
        else {
            return false;
        };
        details
            .first
            .iter()
            .chain(details.others.iter().flat_map(|other| other.iter()))
            .filter(|binding| binding.survives(rejected))
            .all(|binding| match binding.phone() {
                Some(alias) => Some(alias) == phone,
                None => binding.lid.as_ref() == lid,
            })
    }
}

fn retirement(entry: &CachedMapping) -> Option<(Arc<str>, i64)> {
    entry
        .is_retired_phone_observation()
        .then(|| (entry.lid.clone(), entry.created_at))
}
