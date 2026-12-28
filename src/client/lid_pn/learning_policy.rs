use super::{
    Client, LearningSource, LidPnEntry, MappingLearningError, MappingStoreError, MigrationWork,
    RecordOutcome, mapping_to_entry,
};
use crate::lid_pn_cache::{LidPnMutationGuard, PicturePhoneOwner};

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

/// WA Web `S`: sources carrying known-stale data get `created_at = 0` so any
/// later live mapping for the same phone outranks them in the cache's
/// most-recent-wins (PN→LID) resolution. Only the forward direction is
/// timestamp-ordered; the LID→PN reverse map always takes the latest write (as
/// in WA Web), so this does not guard the reverse lookup.
pub(super) fn is_stale_source(source: LearningSource) -> bool {
    matches!(
        source,
        LearningSource::MigrationSyncOld | LearningSource::BlocklistInactive
    )
}

impl Client {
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
                return RecordOutcome::Failed(MappingLearningError::StoreRead(
                    MappingStoreError::new(error),
                ));
            }
        };
        if durable_reverse
            .as_ref()
            .is_some_and(|row| row.phone_number != phone)
        {
            return RecordOutcome::Skipped;
        }
        let forward = cache.get_entry_by_phone(phone).await;
        let stored_owner = durable_forward.as_ref().filter(|row| row.lid != lid);
        if let Some(stored_owner) = stored_owner
            && let Some(entry) = &forward
            && entry.lid.as_ref() == lid
            && entry.created_at > stored_owner.updated_at
            && matches!(
                cache.picture_phone_owner(stored_owner).await,
                Ok(PicturePhoneOwner::Cached { lid: owner, observed_at })
                    if owner.as_ref() == lid && observed_at == entry.created_at
            )
        {
            cache.rewarm_guarded(entry, guard).await;
            cache.set_migration_pending(phone, lid, true).await;
            return RecordOutcome::Written {
                entry: entry.clone(),
                work: MigrationWork::Full,
            };
        }
        let contested = forward
            .as_ref()
            .is_some_and(|entry| entry.lid.as_ref() != lid && entry.created_at != 0)
            || stored_owner.is_some()
            || cache.retained_phone_owner_conflicts(lid, phone);
        let already_saved = durable_reverse.is_some();
        let historical = || LidPnEntry::with_timestamp(lid, phone, 0, source);
        if contested {
            // The store indexes every LID row by phone, so a historical row
            // can only be reverse-only below an established durable owner.
            if stored_owner.is_none_or(|row| row.updated_at <= 0) {
                return RecordOutcome::NeedsUsync;
            }
            // A reverse-only historical alias can be saved without adopting
            // it as the current phone owner or rewriting a resident LID row.
            if reverse.is_none() {
                let entry = durable_reverse.map_or_else(historical, mapping_to_entry);
                cache.restore_reverse_guarded(&entry, guard).await;
            }
            return if already_saved {
                RecordOutcome::Skipped
            } else {
                RecordOutcome::Written {
                    entry: historical(),
                    work: MigrationWork::ReverseOnly,
                }
            };
        }

        let entry = forward
            .filter(|entry| entry.lid.as_ref() == lid)
            .or(reverse)
            .or_else(|| durable_reverse.map(mapping_to_entry))
            .unwrap_or_else(historical);
        cache.restore_guarded(&entry, guard).await;
        if already_saved {
            return RecordOutcome::Skipped;
        }
        cache.set_migration_pending(phone, lid, true).await;
        RecordOutcome::Written {
            entry,
            work: MigrationWork::Full,
        }
    }
}
