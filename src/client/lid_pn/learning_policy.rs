use super::{
    BatchRecordOutcome, Client, LearnKind, LearningSource, LidPnEntry, LidPnMappingEntry,
    MappingLearningError, MappingStoreError, MigrationWork, RecordOutcome, RecordReadFailure,
    mapping_to_entry,
};
use crate::lid_pn_cache::{LidPnMutationGuard, PersistedPairState, PicturePhoneOwner};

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
    }
}

impl Client {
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
        lid: &str,
        incumbent: &LidPnMappingEntry,
        saved: Option<&LidPnMappingEntry>,
        guard: &LidPnMutationGuard<'_>,
    ) -> Option<RecordOutcome> {
        let cache = &self.lid_pn_cache;
        let Ok(PicturePhoneOwner::Cached {
            lid: owner,
            observed_at,
            source,
        }) = cache.picture_phone_owner(incumbent).await
        else {
            return None;
        };
        if owner.as_ref() != lid
            || (observed_at == incumbent.updated_at && saved.is_some())
            || saved.is_some_and(|row| {
                row.updated_at > observed_at
                    || (row.updated_at == observed_at && row.phone_number != incumbent.phone_number)
            })
        {
            return None;
        }
        let mut rank = observed_at;
        if rank == incumbent.updated_at {
            // A confirmed but unsaved correction can break the tie. Keep
            // the effective ordering stable across cache clear and restart.
            let Some(next_rank) = incumbent
                .created_at
                .max(incumbent.updated_at)
                .checked_add(1)
            else {
                return Some(RecordOutcome::NeedsUsync);
            };
            rank = next_rank;
        }
        let entry =
            LidPnEntry::with_timestamp(owner, incumbent.phone_number.as_str(), rank, source);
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
        let saved = backend
            .get_lid_mapping(lid)
            .await
            .map_err(mapping_read_error)?;
        if let Some(outcome) = self
            .retry_confirmed_phone_owner(lid, &incumbent, saved.as_ref(), guard)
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
        {
            return RecordOutcome::Skipped;
        }
        let backend = self.persistence_manager.backend();
        let (durable_reverse, durable_forward) = match futures::try_join!(
            backend.get_lid_mapping(lid),
            backend.get_pn_mapping(phone),
        ) {
            Ok(rows) => rows,
            Err(error) => {
                return RecordOutcome::Failed(mapping_read_error(error));
            }
        };
        let reverse_mismatch = durable_reverse
            .as_ref()
            .is_some_and(|row| row.phone_number != phone);
        let retry = cache
            .confirmed_phone_entry(lid, phone)
            .await
            .filter(|entry| {
                durable_reverse.as_ref().is_none_or(|stored| {
                    entry.created_at > stored.updated_at
                        || (!reverse_mismatch
                            && entry.created_at == stored.updated_at
                            && entry.learning_source.as_str() != stored.learning_source)
                })
            });
        if reverse_mismatch && retry.is_none() {
            return RecordOutcome::Skipped;
        }
        let forward = cache.get_entry_by_phone(phone).await;
        let stored_owner = durable_forward.as_ref().filter(|row| row.lid != lid);
        if let Some(stored_owner) = stored_owner
            && let Some(outcome) = self
                .retry_confirmed_phone_owner(lid, stored_owner, durable_reverse.as_ref(), guard)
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

        let resume_migration = already_saved
            && durable_forward.is_some_and(|row| row.lid == lid)
            && (cache.persisted_pair_state(phone, lid).await
                == PersistedPairState::RegistryPending
                || cache.has_pending_discovery_migration(phone, lid).await);
        let retry_confirmation = retry.is_some();
        let entry = retry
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
        } else {
            cache.restore_guarded(&entry, guard).await;
        }
        if work == MigrationWork::None {
            return RecordOutcome::Skipped;
        }
        cache.set_migration_pending(phone, lid, true).await;
        RecordOutcome::Written { entry, work }
    }
}

fn mapping_read_error(error: wacore::store::error::StoreError) -> MappingLearningError {
    MappingLearningError::StoreRead(MappingStoreError::new(error))
}
