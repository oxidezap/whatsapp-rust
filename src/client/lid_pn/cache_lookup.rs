use super::learning_policy::mapping_read_error;
use super::{
    Client, Jid, LidPnEntry, LidPnMappingEntry, MigrationWork, RecordOutcome, mapping_to_entry,
};
use crate::client::NotificationScope;
use crate::lid_pn_cache::{ContactMapping, LidPnMutationGuard, PicturePhoneOwner, WarmPending};
use std::{collections::HashSet, sync::Arc, time::Duration};
use wacore::store::error::Result as StoreResult;

pub(crate) enum DurablePhoneMatch {
    Stored(LidPnMappingEntry),
    Live(LidPnEntry),
    RejectedHistorical,
    Rejected,
    Missing,
    Unsettled,
}

impl Client {
    pub(crate) async fn read_durable_phone_hash_owner(
        &self,
        phone: &str,
    ) -> StoreResult<DurablePhoneMatch> {
        let mapping = self
            .persistence_manager
            .backend()
            .get_pn_mapping(phone)
            .await?;
        self.select_phone_owner(phone, mapping).await
    }

    async fn select_phone_owner(
        &self,
        phone: &str,
        mapping: Option<LidPnMappingEntry>,
    ) -> StoreResult<DurablePhoneMatch> {
        let backend = self.persistence_manager.backend();
        let cache = &self.lid_pn_cache;
        let owner = cache.picture_phone_owner(phone, mapping.as_ref()).await?;
        let (cached, prefer_durable) = match owner {
            PicturePhoneOwner::Cached {
                entry,
                reverse_cached,
            } => {
                let lid = &entry.lid;
                let observed_at = entry.created_at;
                let reverse = backend.get_lid_mapping(lid.as_ref()).await?;
                match reverse.as_ref() {
                    Some(row) if row.phone_number != phone && row.updated_at > observed_at => {
                        (None, true)
                    }
                    _ if !reverse_cached
                        && !reverse.as_ref().is_some_and(|row| {
                            row.lid == lid.as_ref()
                                && row.phone_number == phone
                                && row.updated_at <= observed_at
                        }) =>
                    {
                        return Ok(DurablePhoneMatch::Unsettled);
                    }
                    Some(row)
                        if row.phone_number == phone
                            && row.updated_at == observed_at
                            && mapping
                                .as_ref()
                                .is_some_and(|stored| stored.updated_at == observed_at) =>
                    {
                        (Some(entry), true)
                    }
                    _ => (Some(entry), false),
                }
            }
            PicturePhoneOwner::Contradicted(lid) => {
                if backend
                    .get_lid_mapping(lid.as_ref())
                    .await?
                    .is_none_or(|row| row.phone_number == phone)
                {
                    return Ok(DurablePhoneMatch::Unsettled);
                }
                (None, true)
            }
            PicturePhoneOwner::Durable if mapping.is_none() => {
                return Ok(DurablePhoneMatch::Missing);
            }
            PicturePhoneOwner::Durable => (None, true),
        };
        if prefer_durable && let Some(mapping) = mapping {
            match cache.phone_restoration(&mapping).await? {
                ContactMapping::Owner(entry) => return Ok(DurablePhoneMatch::Live(entry)),
                ContactMapping::Compatible => return Ok(DurablePhoneMatch::Stored(mapping)),
                ContactMapping::Conflict => {}
            }
            if cached.is_none() && crate::lid_pn_cache::is_historical_mapping(&mapping) {
                return Ok(DurablePhoneMatch::RejectedHistorical);
            }
        }
        Ok(cached.map_or(DurablePhoneMatch::Rejected, DurablePhoneMatch::Live))
    }

    pub(super) async fn restore_warm_snapshot(
        &self,
        mut rows: Vec<LidPnMappingEntry>,
        pending: WarmPending<'_>,
    ) {
        let (aliases, unresolved) = self.snapshot_phone_aliases(&mut rows).await;
        let entries = rows.into_iter().map(|mut row| {
            let owner = !aliases.contains(&row.lid);
            if owner {
                row.created_at = row.updated_at;
            }
            (mapping_to_entry(row), owner)
        });
        self.lid_pn_cache.warm_up_impl(entries, pending).await;
        if !unresolved.is_empty() {
            let guard = self.lid_pn_cache.lock_mutation().await;
            for phone in unresolved {
                self.lid_pn_cache
                    .remember_unresolved_phone(phone.into(), &guard)
                    .await;
            }
        }
    }

    async fn snapshot_phone_aliases(
        &self,
        rows: &mut [LidPnMappingEntry],
    ) -> (HashSet<String>, Vec<String>) {
        // Both built-in stores order phone claims by updated_at. Ask the
        // backend itself for a winner only when the latest claims tie.
        rows.sort_unstable_by(|a, b| {
            a.phone_number
                .cmp(&b.phone_number)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });
        let mut aliases = HashSet::new();
        let mut unresolved = Vec::new();
        for group in rows.chunk_by(|a, b| a.phone_number == b.phone_number) {
            let first = &group[0];
            let tied = group
                .get(1)
                .is_some_and(|next| next.updated_at == first.updated_at);
            let canonical = if tied {
                self.persistence_manager
                    .backend()
                    .get_pn_mapping(&first.phone_number)
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            let owner = if tied {
                canonical
                    .as_ref()
                    .filter(|row| row.updated_at == first.updated_at)
                    .map(|row| row.lid.as_str())
            } else {
                Some(first.lid.as_str())
            };
            if owner.is_none() {
                unresolved.push(first.phone_number.clone());
            }
            aliases.extend(
                group
                    .iter()
                    .filter(|row| Some(row.lid.as_str()) != owner)
                    .map(|row| row.lid.clone()),
            );
        }
        (aliases, unresolved)
    }

    #[cfg(test)]
    pub(crate) async fn resolve_device_contact_hash(&self, hash: [u8; 3]) -> Option<Arc<str>> {
        use crate::lid_pn_cache::DeviceHashTarget;
        let phone = match self.lid_pn_cache.device_hash_target(hash).await? {
            DeviceHashTarget::Lid(lid, _) => return Some(lid),
            DeviceHashTarget::PhoneHint(phone) => phone,
        };
        let shutdown = self.connection_shutdown_signal();
        let generation = self
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        self.recover_device_phone_hash(
            &phone,
            NotificationScope::new(generation, &shutdown),
            &self.device_sync_account_and_revision(),
        )
        .await
        .ok()
        .flatten()
    }

    pub(crate) fn schedule_device_phone_hash_recovery(
        self: &Arc<Self>,
        scope: NotificationScope<'_>,
        phone: Arc<str>,
        is_offline: bool,
        binding: (Option<Jid>, u64),
    ) {
        let shutdown = scope.shutdown();
        let generation = scope.generation();
        let client = self.clone();
        self.runtime.spawn_detached(Box::pin(async move {
            let scope = NotificationScope::new(generation, &shutdown);
            let jid = match client
                .recover_device_phone_hash(&phone, scope, &binding)
                .await
            {
                Ok(Some(lid)) => Jid::lid(lid.as_ref()),
                // A known phone hash can still be resolved by the server
                // on the account-bound offline retry path.
                Err(()) if is_offline => Jid::pn(phone.as_ref()),
                Ok(None) | Err(()) => return,
            };
            client
                .queue_hashed_device_update(
                    jid,
                    client.lid_pn_cache.has_custom_store().then_some(phone),
                    scope,
                    binding,
                    is_offline,
                )
                .await;
        }));
    }

    pub(crate) async fn queue_hashed_device_update(
        self: &Arc<Self>,
        jid: Jid,
        recovered_phone: Option<Arc<str>>,
        scope: NotificationScope<'_>,
        binding: (Option<Jid>, u64),
        is_offline: bool,
    ) {
        if is_offline && jid.is_pn() {
            // The notification makes replies already in flight stale even
            // when owner recovery fails. Record that evidence before queueing
            // without waiting on a registry operation that may be stalled.
            if scope.is_current(self) && self.device_sync_account_and_revision() == binding {
                self.device_topology.record([jid.user.as_str()]);
                self.forget_group_identity_miss(&jid);
            }
            self.schedule_unknown_device_sync_bound(jid, true, binding.0, binding.1)
                .await;
            return;
        }
        if self.device_sync_account_and_revision() != binding {
            return;
        }
        scope
            .run(self, async {
                let (alias, recovered) = if jid.is_lid() {
                    let alias = self.device_list_identity_alias(&jid).await;
                    let recovered = recovered_phone
                        .filter(|phone| {
                            alias
                                .as_ref()
                                .is_none_or(|jid| jid.user.as_str() != phone.as_ref())
                        })
                        .map(|phone| Jid::pn(phone.as_ref()));
                    (alias, recovered)
                } else {
                    (None, None)
                };
                let guard = self.device_topology.lock_registry().await;
                if !scope.is_current(self) || self.device_sync_account_and_revision() != binding {
                    return;
                }
                // Stamp the notification before enqueueing so a group lookup
                // that started earlier cannot publish a miss over it.
                let subjects = std::iter::once(&jid)
                    .chain(alias.as_ref())
                    .chain(recovered.as_ref());
                for contact in subjects.clone() {
                    self.forget_group_identity_miss(contact);
                }
                self.device_topology
                    .record_registry(&guard, subjects.map(|contact| contact.user.as_str()));
            })
            .await;
        if is_offline || scope.is_current(self) {
            self.schedule_unknown_device_sync_bound(jid, is_offline, binding.0, binding.1)
                .await;
        }
    }

    pub(super) async fn recover_device_phone_hash(
        &self,
        phone: &str,
        scope: NotificationScope<'_>,
        binding: &(Option<Jid>, u64),
    ) -> Result<Option<Arc<str>>, ()> {
        let cache = &self.lid_pn_cache;
        // A timeout or disconnect can abandon a read. Once admitted, the
        // recovery worker must finish both local mapping writes under the guard.
        let admission = async {
            let mut retried_owner = false;
            loop {
                let snapshot = cache.await_picture_mapping_snapshot().await;
                let mut owner = self
                    .read_durable_phone_hash_owner(phone)
                    .await
                    .map_err(|_| ())?;
                // A shared device route can fill an empty index only. Check
                // its durable reverse before taking the local mutation guard.
                let fallback = if matches!(owner, DurablePhoneMatch::Missing)
                    && cache.has_custom_store()
                    && let Some(lid) = cache
                        .get_forward_candidate_checked(phone)
                        .await
                        .map_err(|_| ())?
                {
                    let reverse = self
                        .persistence_manager
                        .backend_ref()
                        .get_lid_mapping(&lid)
                        .await
                        .map_err(|_| ())?;
                    Some((lid, reverse))
                } else {
                    None
                };
                let guard = cache.lock_mutation().await;
                if snapshot
                    == (
                        cache.mutation_generation(),
                        cache.durable_mapping_generation(),
                    )
                {
                    // Another client can remap the shared keys without advancing
                    // our generation. Keep this last read inside the admission deadline.
                    if let DurablePhoneMatch::Live(entry) = &owner
                        && cache.has_custom_store()
                        && !cache
                            .live_device_owner_matches(entry)
                            .await
                            .map_err(|_| ())?
                    {
                        return Err(());
                    }
                    if let Some((lid, reverse)) = fallback {
                        let entry = Box::pin(cache.shared_device_route(phone)).await.ok_or(())?;
                        // A replacement needs its own durable read. Retry once
                        // under this deadline, then leave offline recovery to USync.
                        if entry.lid.as_ref() != lid.as_str() {
                            if retried_owner {
                                return Err(());
                            }
                            retried_owner = true;
                            continue;
                        }
                        if reverse.is_none_or(|row| {
                            row.phone_number == phone
                                || (row.updated_at < entry.created_at
                                    && crate::lid_pn_cache::is_live_phone_authority(
                                        entry.learning_source,
                                    ))
                        }) {
                            owner = DurablePhoneMatch::Live(entry);
                        }
                    }
                    return Ok::<_, ()>((guard, owner));
                }
                drop(guard);
                crate::lid_pn_cache::yield_once().await;
            }
        };
        let (guard, owner) = scope
            .run(
                self,
                wacore::runtime::timeout(&*self.runtime, Duration::from_secs(5), admission),
            )
            .await
            .ok_or(())?
            .map_err(|_| ())??;
        if !scope.is_current(self) || &self.device_sync_account_and_revision() != binding {
            return Err(());
        }
        let restore = matches!(owner, DurablePhoneMatch::Stored(_)) && !cache.has_custom_store();
        let entry = match owner {
            DurablePhoneMatch::Stored(mut row) => {
                row.created_at = row.updated_at;
                mapping_to_entry(row)
            }
            DurablePhoneMatch::Live(entry) => entry,
            DurablePhoneMatch::Missing
            | DurablePhoneMatch::Rejected
            | DurablePhoneMatch::RejectedHistorical => return Ok(None),
            DurablePhoneMatch::Unsettled => return Err(()),
        };
        // A remote write may commit after cancellation. Recovery only
        // restores the mapping itself when both directions are local.
        if restore {
            cache.restore_guarded(&entry, &guard).await;
        } else {
            cache.index_device_pair(&entry, &guard).await;
        }
        if scope.is_current(self) && &self.device_sync_account_and_revision() == binding {
            Ok(Some(entry.lid))
        } else {
            Err(())
        }
    }

    pub(super) async fn record_durable_adoption(
        &self,
        lid: &str,
        phone: &str,
        guard: &LidPnMutationGuard<'_>,
    ) -> RecordOutcome {
        let row = match self
            .persistence_manager
            .backend()
            .get_pn_mapping(phone)
            .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return RecordOutcome::Skipped,
            Err(error) => return RecordOutcome::Failed(mapping_read_error(error)),
        };
        if row.lid != lid {
            return RecordOutcome::Skipped;
        }
        self.stage_durable_phone_owner(row, guard).await
    }

    #[inline(never)]
    pub(super) async fn stage_durable_phone_owner(
        &self,
        mut row: LidPnMappingEntry,
        guard: &LidPnMutationGuard<'_>,
    ) -> RecordOutcome {
        let retry = match self.lid_pn_cache.phone_restoration(&row).await {
            Ok(ContactMapping::Conflict) => return RecordOutcome::Skipped,
            Err(error) => return RecordOutcome::Failed(mapping_read_error(error)),
            Ok(ContactMapping::Owner(entry)) => Some(entry),
            Ok(ContactMapping::Compatible) if crate::lid_pn_cache::is_historical_mapping(&row) => {
                self.restore_historical_route(row, guard).await;
                return RecordOutcome::Skipped;
            }
            Ok(ContactMapping::Compatible) => match self
                .newer_confirmed_phone_entry(&row.lid, &row.phone_number, Some(&row))
                .await
            {
                Ok(entry) => entry,
                Err(error) => return RecordOutcome::Failed(error),
            },
        };
        let (entry, work) = if let Some(live) = retry {
            self.lid_pn_cache.add_guarded(&live, guard).await;
            (live, MigrationWork::Full)
        } else {
            row.created_at = row.updated_at;
            let entry = mapping_to_entry(row);
            self.lid_pn_cache.restore_guarded(&entry, guard).await;
            (entry, MigrationWork::MigrationOnly)
        };
        self.lid_pn_cache
            .set_migration_pending(&entry.phone_number, &entry.lid, true)
            .await;
        RecordOutcome::Written { entry, work }
    }

    // A promoted alias can select an existing LID session, as at startup,
    // but cannot authorize moving a phone's device roster.
    pub(crate) async fn restore_historical_route(
        &self,
        mut row: LidPnMappingEntry,
        guard: &LidPnMutationGuard<'_>,
    ) {
        row.created_at = row.updated_at;
        let entry = mapping_to_entry(row);
        self.lid_pn_cache.restore_guarded(&entry, guard).await;
        self.lid_pn_cache
            .mark_persisted(&entry.phone_number, &entry.lid)
            .await;
    }

    pub(super) async fn newer_confirmed_phone_entry(
        &self,
        lid: &str,
        phone: &str,
        stored: Option<&LidPnMappingEntry>,
    ) -> Result<Option<LidPnEntry>, super::MappingLearningError> {
        Ok(self
            .confirmed_phone_entry(lid, phone)
            .await
            .map_err(mapping_read_error)?
            .filter(|entry| {
                stored.is_none_or(|row| {
                    entry.created_at > row.updated_at
                        || (entry.created_at == row.updated_at
                            && row.phone_number == phone
                            && entry.learning_source.as_str() != row.learning_source)
                })
            }))
    }

    pub(crate) async fn confirmed_phone_entry(
        &self,
        lid: &str,
        phone: &str,
    ) -> StoreResult<Option<LidPnEntry>> {
        self.lid_pn_cache
            .confirmed_phone_entry(lid, phone, async {
                self.persistence_manager
                    .backend()
                    .get_lid_mapping(lid)
                    .await
            })
            .await
    }

    /// Phone owning the LID spelled by `phone`'s digits, cached or
    /// stored: bare-digit tcToken rows belong to that contact.
    /// Boxed: token-migration and legacy-row checks only.
    #[inline(never)]
    pub(crate) fn digit_lid_owner<'a>(
        &'a self,
        phone: &'a str,
    ) -> wacore::runtime::BoxFuture<'a, StoreResult<Option<String>>> {
        Box::pin(self.digit_lid_owner_inner(phone))
    }

    async fn digit_lid_owner_inner(&self, phone: &str) -> StoreResult<Option<String>> {
        if let Some(owner) = self.lid_pn_cache.get_phone_number(phone).await {
            return Ok(Some(owner));
        }
        Ok(self
            .persistence_manager
            .backend()
            .get_lid_mapping(phone)
            .await?
            .map(|row| row.phone_number))
    }

    /// Boxed: hydration is awaited from dozens of callers; one
    /// outlined poll keeps its state machine out of each of them.
    /// Hot paths that must not allocate on a cache hit check
    /// `lid_pn_cache.get_entry` first (secret-envelope alias lookup).
    #[inline(never)]
    pub(crate) fn get_lid_pn_entry_by_user<'a>(
        &'a self,
        user: &'a str,
        is_lid: bool,
    ) -> wacore::runtime::BoxFuture<'a, wacore::store::error::Result<Option<LidPnEntry>>> {
        Box::pin(self.get_lid_pn_entry_by_user_inner(user, is_lid))
    }

    #[inline(never)]
    async fn get_lid_pn_entry_by_user_inner(
        &self,
        user: &str,
        is_lid: bool,
    ) -> wacore::store::error::Result<Option<LidPnEntry>> {
        if let Some(entry) = self.lid_pn_cache.get_entry(user, is_lid).await {
            return Ok(Some(entry));
        }
        let backend = self.persistence_manager.backend();
        let mapping = if is_lid {
            backend.get_lid_mapping(user).await?
        } else {
            backend.get_pn_mapping(user).await?
        };

        let Some(mut mapping) = mapping else {
            return Ok(None);
        };

        let mut owner = if is_lid {
            backend
                .get_pn_mapping(&mapping.phone_number)
                .await
                .map(|row| {
                    row.is_some_and(|row| {
                        row.lid == mapping.lid && row.updated_at == mapping.updated_at
                    })
                })
                .ok()
        } else {
            Some(true)
        };
        let guard = self.lid_pn_cache.lock_mutation().await;
        if let Some(entry) = self.lid_pn_cache.get_entry(user, is_lid).await {
            return Ok(Some(entry));
        }
        if owner == Some(true)
            && let Some((current, at)) = self
                .lid_pn_cache
                .retained_phone_owner_rank(&mapping.phone_number)
            && current.as_ref() != mapping.lid
            && at >= mapping.updated_at
        {
            let phone = mapping.phone_number.as_str();
            match self
                .select_phone_owner(phone, Some(mapping.clone()))
                .await?
            {
                DurablePhoneMatch::Stored(_) => {}
                DurablePhoneMatch::Live(entry) if !is_lid => {
                    return self.confirmed_phone_entry(&entry.lid, phone).await;
                }
                _ if is_lid => owner = Some(false),
                _ => return Ok(None),
            }
        }
        let rejected = match owner {
            Some(true) => match self.lid_pn_cache.phone_restoration(&mapping).await? {
                ContactMapping::Owner(entry) => return Ok(Some(entry)),
                ContactMapping::Conflict => true,
                ContactMapping::Compatible => false,
            },
            _ => self.lid_pn_cache.phone_alias_retired(&mapping).await?,
        };
        if rejected {
            return Ok(if is_lid {
                self.lid_pn_cache.reciprocal_retained_mapping(user).await
            } else {
                None
            });
        }
        let Some(owner) = owner else {
            let entry = mapping_to_entry(mapping);
            self.lid_pn_cache
                .remember_recovered_lid_hash(&entry.lid, &guard)
                .await;
            self.lid_pn_cache
                .remember_unresolved_phone(entry.phone_number.clone(), &guard)
                .await;
            return Ok(Some(entry));
        };
        if owner {
            mapping.created_at = mapping.updated_at;
        }
        let historical = crate::lid_pn_cache::is_historical_mapping(&mapping);
        let entry = mapping_to_entry(mapping);
        if owner {
            self.lid_pn_cache.restore_guarded(&entry, &guard).await;
            // A hydrated pair may still have its tcToken on the legacy
            // PN row; mark only that, not the full discovery migration:
            // a read must not make a later remap inherit moving the
            // phone's device/session records. Historical aliases defer
            // until a live confirmation, as in record_durable_adoption.
            if !historical {
                self.lid_pn_cache
                    .set_legacy_token_pending(&entry.phone_number, &entry.lid, true)
                    .await;
            }
        } else {
            self.lid_pn_cache
                .restore_reverse_guarded(&entry, &guard)
                .await;
        }
        // Hydration preserves a newer PN winner.
        let current = self.lid_pn_cache.get_entry(user, is_lid).await;
        Ok(Some(current.unwrap_or(entry)))
    }
}
