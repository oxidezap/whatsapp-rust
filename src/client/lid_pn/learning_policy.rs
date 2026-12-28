use super::{
    Client, LearningSource, LidPnEntry, MappingLearningError, MappingStoreError, MigrationWork,
    RecordOutcome,
};
use crate::lid_pn_cache::LidPnMutationGuard;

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
        let durable = match self
            .persistence_manager
            .backend()
            .get_lid_mapping(lid)
            .await
        {
            Ok(row) => row,
            Err(error) => {
                return RecordOutcome::Failed(MappingLearningError::StoreRead(
                    MappingStoreError::new(error),
                ));
            }
        };
        if durable
            .as_ref()
            .is_some_and(|row| row.phone_number != phone)
        {
            return RecordOutcome::Skipped;
        }
        let forward = cache.get_entry_by_phone(phone).await;
        let has_owner = forward
            .as_ref()
            .is_some_and(|entry| entry.lid.as_ref() != lid)
            || cache.retained_phone_owner_conflicts(lid, phone);
        let entry = if has_owner {
            None
        } else {
            forward
                .filter(|entry| entry.lid.as_ref() == lid)
                .or(reverse)
        }
        .unwrap_or_else(|| LidPnEntry::with_timestamp(lid, phone, 0, source));
        cache.restore_guarded(&entry, guard).await;
        if durable.is_some() {
            return RecordOutcome::Skipped;
        }
        let work = if !has_owner {
            cache.set_migration_pending(phone, lid, true).await;
            MigrationWork::Full
        } else {
            MigrationWork::None
        };
        RecordOutcome::Written { entry, work }
    }
}
