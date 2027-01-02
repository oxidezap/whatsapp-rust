use super::{
    BatchRecordOutcome, Client, LearnKind, LearningAdmission, LearningSource, LidPnEntry,
    LidPnMappingEntry, MappingCardinality, MappingLearningError, MappingLearningMode,
    MappingStoreError, MigrationPlacement, MigrationWork, RecordOutcome, RecordReadFailure,
    ScopedLearnError, TokenRepair, mapping_to_entry,
};
use crate::lid_pn_cache::{
    LidPnMutationGuard, PersistedPairState, is_historical_mapping, is_stale_source,
};
use wacore::store::lid_pn_changes::phone_owner_rank;
use wacore::store::traits::LidPnMappingSnapshot;

/// Per-mapping write policy, mirroring WhatsApp Web's `createLidPnMappings`
/// `switch (learningSource)` (`WAWebDBCreateLidPnMappings`). The learning
/// source is not mere provenance: it decides whether an incoming pair may
/// overwrite what the cache already holds.
///
/// Inputs (WA Web `c`/`y`/`C`):
/// - `lid_unseen`: the LID has no phone number cached yet (`c`).
/// - `exact`: the phone already resolves to this exact LID (`y`).
/// - derived `lid_known_mismatch = !lid_unseen && !exact` (`C`): the LID is
///   already known but the phone currently resolves elsewhere.
///
/// Returns `(write, needs_usync)`:
/// - `write` (WA Web `v`): update the cache/DB with this pair.
/// - `needs_usync` (WA Web `b`): a conservative source hit a conflicting LID;
///   re-resolve the phone authoritatively via a live LID query instead of
///   trusting the observational pair. Only ever set when `write` is false.
pub(super) fn lid_pn_write_policy(
    source: LearningSource,
    lid_unseen: bool,
    exact: bool,
) -> (bool, bool) {
    let lid_known_mismatch = !lid_unseen && !exact;
    match source {
        // Device-list usync: authoritative for a new LID and for correcting a
        // known LID whose phone drifted.
        LearningSource::Usync => (lid_unseen || lid_known_mismatch, false),
        // A peer-device message may carry an old association. WA Web seeds
        // only unseen LIDs for these sources, without querying on conflicts.
        LearningSource::PeerPnMessage | LearningSource::PeerLidMessage => (lid_unseen, false),
        // Directed sources: overwrite on any difference from what's cached.
        LearningSource::RecipientLatestLid
        | LearningSource::MigrationSyncLatest
        | LearningSource::MigrationSyncOld
        | LearningSource::BlocklistActive
        | LearningSource::BlocklistInactive => (!exact, false),
        // Observational bulk sources (WA Web `default`, i.e. `learningSource:
        // "other"`): only seed genuinely new LIDs; on a conflict with an
        // already-known LID, don't clobber — request a live re-resolve. WA Web
        // tags history sync, group/participant seeds, device- and
        // contact-notifications, status/voip, etc. all as "other".
        LearningSource::Other | LearningSource::Pairing | LearningSource::DeviceNotification => {
            (lid_unseen, lid_known_mismatch)
        }
        // A source added after this policy was written is observational
        // until its write policy is decided here.
        _ => (lid_unseen, lid_known_mismatch),
    }
}

impl Client {
    /// Boxed: the steady-state skip answers before this runs, so the
    /// allocation lands only on an actual record; one outlined poll
    /// keeps the record state machine out of its two callers.
    #[inline(never)]
    pub(super) fn record_lid_pn_in_memory_guarded<'a>(
        &'a self,
        lid: &'a str,
        phone_number: &'a str,
        source: LearningSource,
        kind: LearnKind,
        guard: &'a LidPnMutationGuard<'a>,
    ) -> wacore::runtime::BoxFuture<'a, RecordOutcome> {
        Box::pin(self.record_lid_pn_in_memory_guarded_inner(lid, phone_number, source, kind, guard))
    }

    async fn record_lid_pn_in_memory_guarded_inner(
        &self,
        lid: &str,
        phone_number: &str,
        source: LearningSource,
        kind: LearnKind,
        guard: &LidPnMutationGuard<'_>,
    ) -> RecordOutcome {
        // Fully durable and resolvable both ways: nothing to re-add or persist.
        let fresh_authority =
            kind == LearnKind::Fresh && crate::lid_pn_cache::is_live_phone_authority(source);
        if self
            .lid_pn_cache
            .can_skip_mapping_learn(phone_number, lid, fresh_authority)
            .await
        {
            return RecordOutcome::Skipped;
        }

        if kind == LearnKind::AdoptDurable {
            return self.record_durable_adoption(lid, phone_number, guard).await;
        }
        if is_stale_source(source) {
            return self
                .record_historical_phone_mapping(lid, phone_number, source, guard)
                .await;
        }
        if kind == LearnKind::ResumeCurrent {
            match self.durable_phone_owner_for_resume(lid, phone_number).await {
                Ok(Some(row)) => return self.stage_durable_phone_owner(row, guard).await,
                Err(error) => return RecordOutcome::Failed(error),
                Ok(None) => {}
            }
            if self
                .lid_pn_cache
                .get_current_lid(phone_number)
                .await
                .is_none()
                && self.lid_pn_cache.get_phone_number(lid).await.is_none()
            {
                return RecordOutcome::Skipped;
            }
        }
        let current_entry = self.lid_pn_cache.get_entry_by_phone(phone_number).await;
        let current_lid = current_entry.as_ref().map(|entry| entry.lid.as_ref());
        if kind == LearnKind::ProvenSender && current_lid.is_some_and(|current| current != lid) {
            return RecordOutcome::NeedsUsync;
        }
        if !fresh_authority
            && ((current_lid.is_none()
                && self
                    .lid_pn_cache
                    .retained_phone_owner_conflicts(lid, phone_number))
                || match self
                    .lid_pn_cache
                    .is_retired_phone_pair(phone_number, lid)
                    .await
                {
                    Ok(retired) => retired,
                    Err(error) => return RecordOutcome::Failed(mapping_read_error(error)),
                })
        {
            return if lid_pn_write_policy(source, false, false).1 {
                RecordOutcome::NeedsUsync
            } else {
                RecordOutcome::Skipped
            };
        }
        let reverse_pn = self.lid_pn_cache.get_phone_number(lid).await;
        let retained_conflict = self
            .lid_pn_cache
            .retained_phone_conflicts(lid, phone_number);
        let exact = current_lid == Some(lid)
            && reverse_pn.as_deref().is_none_or(|pn| pn == phone_number)
            && !retained_conflict;

        // Re-warm/re-affirm durability for a pair that is already the cached
        // mapping (exact, or reverse-only after a bounded-cache PN eviction).
        // Precedes the write/conflict branches so a self-consistent pair is
        // not re-queried as a conflict. A still-unpersisted pair retains its
        // pending discovery migration across retries.
        let same_pair_forward_evicted = current_lid.is_none()
            && reverse_pn.as_deref() == Some(phone_number)
            && !retained_conflict;
        if same_pair_forward_evicted && !fresh_authority {
            match self
                .record_evicted_forward_retry(lid, phone_number, source, guard)
                .await
            {
                Ok(Some(outcome)) => return outcome,
                Err(error) => return RecordOutcome::Failed(error),
                Ok(None) => {}
            }
        }
        if exact || same_pair_forward_evicted {
            // The pair may only be cached because a prior batch write failed.
            // Preserve its discovery migration until persistence succeeds.
            let persisted = self
                .lid_pn_cache
                .persisted_pair_state(phone_number, lid)
                .await;
            let mut work = match persisted {
                PersistedPairState::Unpersisted => MigrationWork::Full,
                PersistedPairState::RegistryPending => MigrationWork::RegistryOnly,
                PersistedPairState::Persisted => {
                    if self
                        .lid_pn_cache
                        .has_pending_migration_work(phone_number, lid)
                        .await
                    {
                        MigrationWork::MigrationOnly
                    } else {
                        MigrationWork::None
                    }
                }
            };
            let existing = match current_entry {
                Some(entry) => Some(entry),
                None => self.lid_pn_cache.get_entry_by_lid(lid).await,
            };
            return match existing {
                Some(mut entry) => {
                    if fresh_authority {
                        // A restored historical route selected a session but never
                        // moved the phone roster. Its first confirmation owes both.
                        if work == MigrationWork::MigrationOnly
                            || crate::lid_pn_cache::is_ranked_historical_alias(
                                entry.learning_source,
                                entry.created_at,
                            )
                        {
                            work = MigrationWork::Full;
                        }
                        entry.learning_source = source;
                        entry.created_at = match self
                            .rank_fresh_phone_owner(
                                lid,
                                phone_number,
                                self.runtime.wall_time_secs().max(entry.created_at),
                            )
                            .await
                        {
                            Ok(rank) => rank,
                            Err(error) => return RecordOutcome::Failed(error),
                        };
                        self.lid_pn_cache.add_guarded(&entry, guard).await;
                        self.lid_pn_cache
                            .transition_persisted_pair_state_guarded(
                                guard,
                                phone_number,
                                lid,
                                persisted,
                                PersistedPairState::Unpersisted,
                            )
                            .await;
                    } else {
                        self.lid_pn_cache.rewarm_guarded(&entry, guard).await;
                    }
                    if work != MigrationWork::None {
                        self.lid_pn_cache
                            .set_migration_pending(phone_number, lid, true)
                            .await;
                    }
                    RecordOutcome::Written { entry, work }
                }
                None => RecordOutcome::Skipped,
            };
        }

        // Not a self-consistent pair: apply the source's write policy.
        let lid_unseen = reverse_pn.is_none() && !retained_conflict;
        let (write, needs_usync) = lid_pn_write_policy(source, lid_unseen, exact);

        if write {
            let wall_time = self.runtime.wall_time_secs();
            let created_at = if fresh_authority {
                match self
                    .rank_fresh_phone_owner(lid, phone_number, wall_time)
                    .await
                {
                    Ok(rank) => rank,
                    Err(error) => return RecordOutcome::Failed(error),
                }
            } else {
                wall_time
            };
            let wins_phone = current_entry.as_ref().is_none_or(|current| {
                phone_owner_rank(created_at, lid)
                    >= phone_owner_rank(current.created_at, &current.lid)
            });
            let discovery = current_lid.is_none()
                && !(fresh_authority && self.lid_pn_cache.phone_is_suppressed(phone_number))
                && match self
                    .lid_pn_cache
                    .retired_phone_owner_checked(phone_number)
                    .await
                {
                    Ok(owner) => owner.is_none(),
                    Err(error) => return RecordOutcome::Failed(mapping_read_error(error)),
                };
            let migration_owed = discovery
                || match current_lid {
                    Some(current) => {
                        self.lid_pn_cache
                            .has_pending_migration_work(phone_number, current)
                            .await
                    }
                    None => false,
                };
            if wins_phone
                && !migration_owed
                && (current_lid.is_some_and(|current| current != lid)
                    || (current_lid.is_none() && !discovery))
                && let Err(error) = self
                    .drop_ambiguous_pn_token(phone_number, current_lid)
                    .await
            {
                return RecordOutcome::Failed(error);
            }
            let entry = LidPnEntry::with_timestamp(lid, phone_number, created_at, source);
            if kind == LearnKind::Fresh {
                self.lid_pn_cache.add_guarded(&entry, guard).await;
            } else {
                self.lid_pn_cache
                    .restore_observation_guarded(&entry, guard)
                    .await;
            }
            let migration_owed = migration_owed
                && self
                    .lid_pn_cache
                    .get_current_lid(phone_number)
                    .await
                    .as_deref()
                    == Some(lid);
            if migration_owed {
                self.lid_pn_cache
                    .set_migration_pending(phone_number, lid, true)
                    .await;
            }
            return RecordOutcome::Written {
                entry,
                work: if !wins_phone {
                    MigrationWork::ReverseOnly
                } else if migration_owed {
                    MigrationWork::Full
                } else {
                    MigrationWork::None
                },
            };
        }

        // A genuine observational conflict with a different known LID: leave the
        // live mapping in place and request an authoritative live re-resolve.
        if needs_usync {
            return RecordOutcome::NeedsUsync;
        }
        RecordOutcome::Skipped
    }

    /// A remap with no migration owed leaves the PN token row's
    /// provenance ambiguous (former owner's legacy row vs the new
    /// owner's): delete it rather than let a later hydration mark the
    /// new pair legacy-pending and reuse the former token. The token
    /// is refreshable via privacy notification. Boxed: remap-only
    /// cleanup stays out of the record state machine.
    #[inline(never)]
    fn drop_ambiguous_pn_token<'a>(
        &'a self,
        phone_number: &'a str,
        current_lid: Option<&'a str>,
    ) -> wacore::runtime::BoxFuture<'a, Result<(), MappingLearningError>> {
        Box::pin(async move {
            // Bare-digit key: a same-digit LID of another contact
            // owns this row; never delete theirs. Cached owner
            // decides first, tokenless remap never blocks its batch
            // on storage, stored owner checked only if a row exists.
            let backend = self.persistence_manager.backend();
            let cached_owner = self.lid_pn_cache.get_phone_number(phone_number).await;
            let has_token_row = if cached_owner
                .as_deref()
                .is_some_and(|owner| owner != phone_number)
            {
                false
            } else {
                match backend.get_tc_token(phone_number).await {
                    Ok(row) => row.is_some(),
                    Err(error) => return Err(mapping_read_error(error)),
                }
            };
            let digit_owner = match cached_owner {
                Some(owner) => Some(owner),
                None if !has_token_row => None,
                None => match self.digit_lid_owner(phone_number).await {
                    Ok(owner) => owner,
                    // Provenance undecidable: fail the learn so it
                    // retries instead of committing past the row.
                    Err(error) => return Err(mapping_read_error(error)),
                },
            };
            if has_token_row
                && digit_owner.is_none_or(|owner| owner == phone_number)
                && let Err(error) = backend.delete_tc_token(phone_number).await
            {
                log::warn!("dropping ambiguous PN tc token on remap failed: {error}");
            }
            if let Some(current) = current_lid {
                self.lid_pn_cache
                    .set_legacy_token_pending(phone_number, current, false)
                    .await;
            }
            Ok(())
        })
    }

    pub(super) async fn rank_fresh_phone_owner(
        &self,
        lid: &str,
        phone: &str,
        wall_time: i64,
    ) -> Result<i64, MappingLearningError> {
        let (cached, retirement) = self
            .lid_pn_cache
            .phone_routing_evidence(phone, lid)
            .await
            .map_err(mapping_read_error)?;
        let retained = self.lid_pn_cache.retained_phone_owner_rank(phone);
        let cached_reverse = self.lid_pn_cache.get_entry_by_lid(lid).await;
        let retained_reverse = self.lid_pn_cache.retained_lid_phone_rank(lid);
        let backend = self.persistence_manager.backend();
        let LidPnMappingSnapshot {
            by_phone: durable,
            by_lid: durable_reverse,
        } = backend
            .get_lid_pn_mapping_snapshot(phone, lid)
            .await
            .map_err(mapping_read_error)?;
        // A same-second retry can already be ahead of wall time. A fresh
        // replacement must outrank it in both the cache and the durable index.
        let mut rank = wall_time;
        for (replaced, previous) in [
            cached
                .as_ref()
                .map(|row| (row.lid.as_ref() != lid, row.created_at)),
            retained
                .as_ref()
                .map(|(owner, rank)| (owner.as_ref() != lid, *rank)),
            retirement
                .filter(|(owner, _)| owner.as_ref() == lid)
                .map(|(_, rank)| (true, rank)),
            durable.as_ref().map(|row| (row.lid != lid, row.updated_at)),
            cached_reverse
                .as_ref()
                .map(|row| (row.phone_number.as_ref() != phone, row.created_at)),
            retained_reverse
                .as_ref()
                .map(|(previous, rank)| (previous.as_ref() != phone, *rank)),
            durable_reverse
                .as_ref()
                .map(|row| (row.phone_number != phone, row.updated_at)),
        ]
        .into_iter()
        .flatten()
        {
            let floor = previous
                .checked_add(i64::from(replaced))
                .ok_or(MappingLearningError::OrderingExhausted)?;
            rank = rank.max(floor);
        }
        Ok(rank)
    }

    async fn durable_phone_owner_for_resume(
        &self,
        lid: &str,
        phone: &str,
    ) -> Result<Option<LidPnMappingEntry>, MappingLearningError> {
        let backend = self.persistence_manager.backend();
        let LidPnMappingSnapshot {
            by_phone: forward,
            by_lid: reverse,
        } = backend
            .get_lid_pn_mapping_snapshot(phone, lid)
            .await
            .map_err(mapping_read_error)?;
        Ok(forward.filter(|owner| {
            owner.lid == lid
                && reverse.as_ref().is_some_and(|row| {
                    row.phone_number == phone && owner.updated_at == row.updated_at
                })
                && self
                    .lid_pn_cache
                    .retained_phone_owner_rank(phone)
                    .is_none_or(|(retained, at)| retained.as_ref() == lid || at < owner.updated_at)
        }))
    }

    #[cfg(test)]
    pub(super) async fn record_lid_pn_batch_in_memory(
        &self,
        mappings: Vec<(String, String)>,
        source: LearningSource,
    ) -> BatchRecordOutcome {
        let guard = self.lid_pn_cache.lock_mutation().await;
        self.record_lid_pn_batch_in_memory_guarded(
            mappings,
            source,
            LearnKind::Fresh,
            RecordReadFailure::SkipPair,
            &guard,
        )
        .await
        .unwrap_or_else(|error| {
            log::warn!("Could not record offline LID-PN mappings: {error}");
            BatchRecordOutcome::default()
        })
    }

    pub(super) async fn record_lid_pn_batch_in_memory_guarded(
        &self,
        mappings: Vec<(String, String)>,
        source: LearningSource,
        kind: LearnKind,
        read_failure: RecordReadFailure,
        guard: &LidPnMutationGuard<'_>,
    ) -> Result<BatchRecordOutcome, MappingLearningError> {
        let cap = mappings.len();
        let mut deduped = std::collections::HashMap::with_capacity(cap);
        for (position, (lid, phone_number)) in mappings.into_iter().enumerate() {
            deduped.insert(phone_number, (position, lid));
        }
        // Retain the existing last-LID-per-phone policy, but apply retained
        // observations in their input order. Other must never choose a LID's
        // first PN through randomized HashMap iteration.
        let mut deduped: Vec<_> = deduped.into_iter().collect();
        deduped.sort_unstable_by_key(|(_, (position, _))| *position);

        let mut entries: Vec<LidPnEntry> = Vec::with_capacity(deduped.len());
        let mut migration_work: Vec<MigrationWork> = Vec::with_capacity(deduped.len());
        let mut usync_phones: Vec<String> = Vec::new();
        for (phone_number, (_, lid)) in deduped {
            match self
                .record_lid_pn_in_memory_guarded(&lid, &phone_number, source, kind, guard)
                .await
            {
                RecordOutcome::Failed(error) if read_failure == RecordReadFailure::SkipPair => {
                    log::warn!("Could not record a best-effort LID-PN pair: {error}");
                }
                RecordOutcome::Failed(error) => return Err(error),
                RecordOutcome::Skipped => {}
                RecordOutcome::Written { entry, work } => {
                    entries.push(entry);
                    migration_work.push(work);
                }
                RecordOutcome::NeedsUsync => usync_phones.push(phone_number),
            }
        }
        Ok(BatchRecordOutcome {
            entries,
            migration_work,
            usync_phones,
        })
    }

    async fn retry_confirmed_phone_owner(
        &self,
        mut entry: LidPnEntry,
        incumbent: &LidPnMappingEntry,
        saved: Option<&LidPnMappingEntry>,
        guard: &LidPnMutationGuard<'_>,
    ) -> Option<RecordOutcome> {
        let cache = &self.lid_pn_cache;
        if entry.created_at < incumbent.updated_at
            || (entry.created_at == incumbent.updated_at && saved.is_some())
        {
            return None;
        }
        if entry.created_at == incumbent.updated_at {
            // A confirmed but unsaved correction can break the tie. Keep
            // the effective ordering stable across cache clear and restart.
            let Some(next_rank) = incumbent
                .created_at
                .max(incumbent.updated_at)
                .checked_add(1)
            else {
                return Some(RecordOutcome::NeedsUsync);
            };
            entry.created_at = next_rank;
        }
        cache.add_guarded(&entry, guard).await;
        cache
            .set_migration_pending(&entry.phone_number, &entry.lid, true)
            .await;
        Some(RecordOutcome::Written {
            entry,
            work: MigrationWork::Full,
        })
    }

    pub(super) async fn record_evicted_forward_retry(
        &self,
        lid: &str,
        phone: &str,
        source: LearningSource,
        guard: &LidPnMutationGuard<'_>,
    ) -> Result<Option<RecordOutcome>, MappingLearningError> {
        let backend = self.persistence_manager.backend();
        let Some(incumbent) = backend
            .get_pn_mapping(phone)
            .await
            .map_err(mapping_read_error)?
        else {
            return Ok(None);
        };
        if incumbent.lid == lid {
            return Ok(None);
        }
        let by_lid = backend
            .get_lid_mapping(lid)
            .await
            .map_err(mapping_read_error)?;
        if let Some(entry) = self
            .newer_confirmed_phone_entry(lid, phone, by_lid.as_ref())
            .await?
            && let Some(outcome) = self
                .retry_confirmed_phone_owner(entry, &incumbent, by_lid.as_ref(), guard)
                .await
        {
            return Ok(Some(outcome));
        }
        Ok(Some(if lid_pn_write_policy(source, false, false).1 {
            RecordOutcome::NeedsUsync
        } else {
            RecordOutcome::Skipped
        }))
    }

    pub(super) async fn record_historical_phone_mapping(
        &self,
        lid: &str,
        phone: &str,
        source: LearningSource,
        guard: &LidPnMutationGuard<'_>,
    ) -> RecordOutcome {
        let cache = &self.lid_pn_cache;
        let reverse = cache.get_entry_by_lid(lid).await;
        if reverse
            .as_ref()
            .is_some_and(|entry| entry.phone_number.as_ref() != phone)
            || cache.retained_phone_conflicts(lid, phone)
            || match cache.is_retired_phone_pair(phone, lid).await {
                Ok(retired) => retired,
                Err(error) => return RecordOutcome::Failed(mapping_read_error(error)),
            }
        {
            return RecordOutcome::Skipped;
        }
        let backend = self.persistence_manager.backend();
        let LidPnMappingSnapshot {
            by_phone: durable_forward,
            by_lid: durable_reverse,
        } = match backend.get_lid_pn_mapping_snapshot(phone, lid).await {
            Ok(rows) => rows,
            Err(error) => {
                return RecordOutcome::Failed(mapping_read_error(error));
            }
        };
        let reverse_mismatch = durable_reverse
            .as_ref()
            .is_some_and(|row| row.phone_number != phone);
        let retry = match self
            .newer_confirmed_phone_entry(lid, phone, durable_reverse.as_ref())
            .await
        {
            Ok(entry) => entry,
            Err(error) => return RecordOutcome::Failed(error),
        };
        if reverse_mismatch && retry.is_none() {
            return RecordOutcome::Skipped;
        }
        let forward = cache.get_entry_by_phone(phone).await;
        let stored_owner = durable_forward.as_ref().filter(|row| row.lid != lid);
        if let Some(stored_owner) = stored_owner
            && let Some(entry) = &retry
            && let Some(outcome) = self
                .retry_confirmed_phone_owner(
                    entry.clone(),
                    stored_owner,
                    durable_reverse.as_ref(),
                    guard,
                )
                .await
        {
            return outcome;
        }
        let contested = forward
            .as_ref()
            .is_some_and(|entry| entry.lid.as_ref() != lid && entry.created_at != 0)
            || stored_owner.is_some()
            || cache.retained_phone_owner_conflicts(lid, phone);
        let already_saved = durable_reverse.is_some();
        if contested {
            if reverse_mismatch {
                return RecordOutcome::NeedsUsync;
            }
            // Every stored LID row can win a phone lookup. Rank a reverse
            // alias below the durable owner in both storage and cache order.
            let Some(rank) = stored_owner
                .and_then(|row| row.created_at.min(row.updated_at).min(0).checked_sub(1))
            else {
                return RecordOutcome::NeedsUsync;
            };
            let alias = || LidPnEntry::with_timestamp(lid, phone, rank, source);
            if reverse.is_none() {
                let entry = durable_reverse.map_or_else(alias, mapping_to_entry);
                cache.restore_reverse_guarded(&entry, guard).await;
            }
            return if already_saved {
                RecordOutcome::Skipped
            } else {
                RecordOutcome::Written {
                    entry: alias(),
                    work: MigrationWork::ReverseOnly,
                }
            };
        }

        let durable_owner = durable_forward.filter(|forward| {
            forward.lid == lid
                && forward.phone_number == phone
                && durable_reverse.as_ref().is_some_and(|reverse| {
                    reverse.lid == lid
                        && reverse.phone_number == phone
                        && reverse.updated_at == forward.updated_at
                })
        });
        if retry.is_none() && durable_owner.as_ref().is_some_and(is_historical_mapping) {
            return RecordOutcome::Skipped;
        }
        let verified_owner = durable_owner.is_some();
        let resume_migration = verified_owner
            && (cache.persisted_pair_state(phone, lid).await != PersistedPairState::Persisted
                || cache.has_pending_discovery_migration(phone, lid).await);
        let retry_confirmation = retry.is_some();
        let entry = retry
            .or_else(|| {
                durable_owner.map(|mut row| {
                    row.created_at = row.updated_at;
                    mapping_to_entry(row)
                })
            })
            .or_else(|| {
                forward
                    .filter(|entry| entry.lid.as_ref() == lid)
                    .or(reverse)
            })
            .or_else(|| durable_reverse.map(mapping_to_entry))
            .unwrap_or_else(|| LidPnEntry::with_timestamp(lid, phone, 0, source));
        let work = match (already_saved, retry_confirmation, resume_migration) {
            (false, _, _) | (_, true, _) => MigrationWork::Full,
            (true, false, true) => MigrationWork::MigrationOnly,
            (true, false, false) => MigrationWork::None,
        };
        if retry_confirmation {
            cache.add_guarded(&entry, guard).await;
        } else if verified_owner {
            cache.restore_guarded(&entry, guard).await;
        } else {
            cache.restore_observation_guarded(&entry, guard).await;
        }
        if work == MigrationWork::None {
            return RecordOutcome::Skipped;
        }
        cache.set_migration_pending(phone, lid, true).await;
        RecordOutcome::Written { entry, work }
    }
}

impl Client {
    /// Learn a pair proven by a privacy-token notification's sender
    /// LID, durably, without ever replacing a different current LID
    /// (see [`LearnKind::ProvenSender`]).
    pub(crate) async fn learn_proven_sender_mapping(
        &self,
        lid: &str,
        phone_number: &str,
    ) -> Result<(), MappingLearningError> {
        let client = self
            .self_weak
            .get()
            .and_then(|weak| weak.upgrade())
            .ok_or(MappingLearningError::ClientUnavailable)?;
        let mode = MappingLearningMode {
            cardinality: MappingCardinality::Single,
            migration: MigrationPlacement::Worker(TokenRepair::RepairExisting),
            admission: LearningAdmission::Normal,
            hook: crate::client::HookContext::OutsideHook,
            kind: LearnKind::ProvenSender,
        };
        match client
            .spawn_owned_lid_pn_learning(
                vec![(lid.to_owned(), phone_number.to_owned())],
                LearningSource::Other,
                mode,
                None,
                None,
            )
            .await
        {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(ScopedLearnError::Learn(error))) => Err(error),
            Ok(Err(ScopedLearnError::Stale)) | Err(_) => Err(MappingLearningError::WorkerStopped),
        }
    }
}

pub(super) fn mapping_read_error(error: wacore::store::error::StoreError) -> MappingLearningError {
    MappingLearningError::StoreRead(MappingStoreError::new(error))
}
