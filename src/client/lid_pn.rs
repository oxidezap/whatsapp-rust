//! LID-PN (Linked ID to Phone Number) mapping methods for Client.
//!
//! This module contains methods for managing the bidirectional mapping
//! between LIDs (Linked IDs) and phone numbers.
//!
//! Key features:
//! - Cache warm-up from persistent storage
//! - Adding new LID-PN mappings with automatic migration
//! - Resolving JIDs to their LID equivalents
//! - Bidirectional lookup (LID to PN and PN to LID)

use std::sync::Arc;
use std::sync::atomic::Ordering;

use log::debug;
use wacore::iq::usync::LidQuerySpec;
use wacore::store::traits::{LidPnMappingEntry, SignalStore};
use wacore_binary::Jid;

use super::Client;
use crate::lid_pn_cache::{LearningSource, LidPnEntry};

mod pair_verdict;
pub(crate) use pair_verdict::PairVerdict;

/// Failure while recording or persisting LID and phone-number mappings.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum MappingLearningError {
    #[error("client ownership unavailable during mapping persistence")]
    ClientUnavailable,
    #[error("owned mapping learning worker stopped")]
    WorkerStopped,
    #[error("single mapping persistence received multiple rows")]
    InvalidSingleBatch,
    #[error("persisting LID-PN mapping: {0}")]
    StoreSingle(#[source] MappingStoreError),
    #[error("persisting LID-PN mapping batch: {0}")]
    StoreBatch(#[source] MappingStoreError),
}

/// A scoped learn stopped at mutation admission because its scope moved
/// or retired before any side effect. Split from `Learn` so the scoped
/// caller (the cold DM lookup) can stop its send stale instead of
/// falling back on a verdict learned under a successor account.
#[derive(Debug)]
pub(crate) enum ScopedLearnError {
    Stale,
    Learn(MappingLearningError),
}

impl From<MappingLearningError> for ScopedLearnError {
    fn from(error: MappingLearningError) -> Self {
        ScopedLearnError::Learn(error)
    }
}

/// Storage failure while persisting a LID-to-phone-number mapping.
#[derive(Debug)]
pub struct MappingStoreError(Box<wacore::store::error::StoreError>);

impl MappingStoreError {
    pub(crate) fn new(error: wacore::store::error::StoreError) -> Self {
        Self(Box::new(error))
    }

    /// The backend error retained by the mapping operation.
    pub fn store_error(&self) -> &wacore::store::error::StoreError {
        self.0.as_ref()
    }
}

impl std::fmt::Display for MappingStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self.store_error(), f)
    }
}

impl std::error::Error for MappingStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.store_error())
    }
}

impl std::fmt::Debug for MappingLearningError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Exclusive upper bound for the device-id range we iterate when migrating
/// PN→LID. WhatsApp's protocol caps companion devices well below this, but
/// the conservative bound covers paired devices learned via offline syncs
/// without unbounded looping.
const MIGRATION_DEVICE_RANGE: u16 = 100;

/// Backend `LidPnMappingEntry` → in-memory `LidPnEntry`.
fn mapping_to_entry(m: LidPnMappingEntry) -> LidPnEntry {
    LidPnEntry::with_timestamp(
        m.lid,
        m.phone_number,
        m.created_at,
        LearningSource::parse(&m.learning_source),
    )
}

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
fn lid_pn_write_policy(source: LearningSource, lid_unseen: bool, exact: bool) -> (bool, bool) {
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
fn is_stale_source(source: LearningSource) -> bool {
    matches!(
        source,
        LearningSource::MigrationSyncOld | LearningSource::BlocklistInactive
    )
}

/// Outcome of recording one (lid, phone) pair against current cache state.
enum RecordOutcome {
    /// Already durable in both directions; nothing to do.
    Skipped,
    /// Written to (or re-affirmed in) the cache; the caller should persist it.
    /// `work` preserves the PN→LID migration until the mapping and
    /// its registry move are both durable.
    Written {
        entry: LidPnEntry,
        work: MigrationWork,
    },
    /// An observational source conflicted with a known LID; the phone should be
    /// re-resolved via a live LID query rather than trusting this pair.
    NeedsUsync,
}

/// Migration still owed for one recorded pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MigrationWork {
    None,
    RegistryOnly,
    /// Already durable; only the migration is owed, no storage rewrite.
    MigrationOnly,
    Full,
}

/// Outcome of recording a batch: entries to persist (with their migration
/// work) plus phones that need a live LID re-query.
struct BatchRecordOutcome {
    entries: Vec<LidPnEntry>,
    migration_work: Vec<MigrationWork>,
    usync_phones: Vec<String>,
}

#[derive(Default)]
struct PersistedMappingBatch {
    storage: Vec<LidPnMappingEntry>,
    migration_work: Vec<MigrationWork>,
    count: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MappingCardinality {
    Single,
    Batch,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenRepair {
    /// Explicit durable re-learns repair legacy token rows.
    RepairExisting,
    /// Background observations keep their no-I/O skip for
    /// already-persisted pairs.
    LeaveExisting,
}

/// Where device/session migration runs. Token repair only exists on the
/// worker path: a caller that defers migration to itself gets the batch
/// back and owns completion.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MigrationPlacement {
    Caller,
    Worker(TokenRepair),
}

/// Admission for one owned learn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LearningAdmission {
    Normal,
    /// Resume-only repair of a cached pair: admission is nonblocking and
    /// the pair must still be current and reciprocal under the mutation
    /// guard, so a cached alias is never replayed as a new observation
    /// over a newer mapping.
    ResumeOnly,
}

#[derive(Clone, Copy)]
struct MappingLearningMode {
    cardinality: MappingCardinality,
    migration: MigrationPlacement,
    admission: LearningAdmission,
    /// Captured at spawn: the detached worker loses the inbound
    /// durability hook's poll-scoped context.
    hook: crate::client::HookContext,
    kind: LearnKind,
}

/// What one owned learn may do with the pair it carries. The
/// non-fresh kinds revalidate under the mutation guard, so a
/// captured pair is never replayed over a newer mapping that
/// landed between selection and admission.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LearnKind {
    /// New observation from the server or a caller.
    Fresh,
    /// Repair of a cached pair: nonblocking admission, pair must
    /// still be current and reciprocal.
    ResumeCurrent,
    /// Adoption of a durable pair a verdict selected: the durable
    /// row must still name it and still outrank the cache.
    AdoptDurable,
}

impl MappingLearningMode {
    fn fast(cardinality: MappingCardinality) -> Self {
        Self {
            cardinality,
            migration: MigrationPlacement::Worker(TokenRepair::LeaveExisting),
            admission: LearningAdmission::Normal,
            hook: crate::client::HookContext::OutsideHook,
            kind: LearnKind::Fresh,
        }
    }

    fn durable(cardinality: MappingCardinality, migration: MigrationPlacement) -> Self {
        Self {
            cardinality,
            migration,
            admission: LearningAdmission::Normal,
            hook: crate::client::HookContext::OutsideHook,
            kind: LearnKind::Fresh,
        }
    }

    fn adopt_durable() -> Self {
        Self {
            cardinality: MappingCardinality::Single,
            migration: MigrationPlacement::Worker(TokenRepair::RepairExisting),
            admission: LearningAdmission::Normal,
            hook: crate::client::HookContext::OutsideHook,
            kind: LearnKind::AdoptDurable,
        }
    }

    fn resume_only() -> Self {
        Self {
            cardinality: MappingCardinality::Single,
            migration: MigrationPlacement::Worker(TokenRepair::RepairExisting),
            admission: LearningAdmission::ResumeOnly,
            hook: crate::client::HookContext::OutsideHook,
            kind: LearnKind::ResumeCurrent,
        }
    }

    fn is_resume_only(self) -> bool {
        self.admission == LearningAdmission::ResumeOnly
    }
}

/// How one address-family sweep ended. `Finished` reached the last
/// device. `Incomplete` stopped early on a transient failure or a
/// refused admission, so unvisited slots may still hold source state.
/// `Superseded` stopped because the captured pair no longer owns the
/// namespaces. Moving its remaining slots would touch a successor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MigrationSweepEnd {
    Finished,
    Incomplete,
    Superseded,
}

/// One family's public counts plus its sweep termination, kept apart so
/// completion is never inferred from the counts alone. An early stop
/// can leave every count at zero with work unvisited.
struct MigrationSweep {
    outcome: crate::features::SignalSessionMigration,
    end: MigrationSweepEnd,
}

impl MigrationSweep {
    /// Whether the sweep leaves nothing pending for this pair. It ran
    /// to the end or was superseded, and no lookup was skipped.
    fn pending_complete(self) -> bool {
        self.end != MigrationSweepEnd::Incomplete
            && self.outcome.skipped == 0
            && self.outcome.skipped_identities == 0
    }
}

/// Outcome of one migration iteration's identity-key step.
enum IdentityMigrationStep {
    Migrated,
    Discarded,
    Skipped,
    Absent,
    NotApplied,
}

impl Client {
    /// Warm up the LID-PN cache from persistent storage.
    /// This is called during client initialization to populate the in-memory cache
    /// with previously learned LID-PN mappings.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.warm_up_lid_pn_cache",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub(crate) async fn warm_up_lid_pn_cache(&self) -> wacore::store::error::Result<()> {
        let _startup = self.lid_pn_cache.warm_up_guard();
        let backend = self.persistence_manager.backend();
        let entries = backend.get_all_lid_mappings().await?;

        if entries.is_empty() {
            debug!("LID-PN cache warm-up: no entries found in storage");
            return Ok(());
        }

        // Reconcile durable registry evidence before the warm-up
        // installs persisted markers, in bounded borrowed chunks. A
        // failed read leaves every restored pair registry-pending
        // rather than falsely complete, so a later learn retries.
        let mut unmoved: std::collections::HashSet<Arc<str>> = std::collections::HashSet::new();
        let mut read_failed = false;
        for chunk in entries.chunks(256) {
            let pn_keys: Vec<&str> = chunk
                .iter()
                .map(|entry| entry.phone_number.as_str())
                .collect();
            match backend.get_devices_batch(&pn_keys).await {
                Ok(rows) => {
                    for row in rows {
                        unmoved.insert(row.user.clone());
                    }
                }
                Err(error) => {
                    log::warn!(
                        "warm-up registry reconciliation read failed: {}",
                        crate::client::device_registry::store_error_classification(&error)
                    );
                    read_failed = true;
                    break;
                }
            }
        }

        let pending = if read_failed {
            crate::lid_pn_cache::WarmPending::All
        } else if unmoved.is_empty() {
            crate::lid_pn_cache::WarmPending::Empty
        } else {
            crate::lid_pn_cache::WarmPending::Phones(&unmoved)
        };
        let count = entries.len();
        let pairs: Vec<(String, String)> = entries
            .iter()
            .map(|entry| (entry.phone_number.clone(), entry.lid.clone()))
            .collect();
        let start = self.runtime.monotonic_time();
        self.lid_pn_cache
            .warm_up_impl(entries.into_iter().map(mapping_to_entry), pending)
            .await;
        // The evidence above predates the install, whose custom-cache
        // writes can park while a concurrent writer recreates a PN
        // roster. Re-read under Mapping, ordered after pending
        // registry writes: a writer that resolved its key before the
        // install holds Registry through its durable write, so the
        // re-read either sees that PN row or the writer resolves
        // after the install and lands under LID. Registry is only
        // try-locked — waiting under Mapping could deadlock against
        // a writer paused in a host cache callback that reenters a
        // mapping learn — and contention demotes every pair to
        // registry-pending instead of leaving a false Persisted
        // marker behind.
        if !read_failed {
            let guard = self.lid_pn_cache.lock_mutation().await;
            let Some(_registry_guard) = self.device_topology.try_lock_registry() else {
                for (phone, lid) in &pairs {
                    self.lid_pn_cache
                        .transition_persisted_pair_state_guarded(
                            &guard,
                            phone,
                            lid,
                            crate::lid_pn_cache::PersistedPairState::Persisted,
                            crate::lid_pn_cache::PersistedPairState::RegistryPending,
                        )
                        .await;
                }
                debug!(
                    "LID-PN cache warmed up with {} entries in {:?}",
                    count,
                    self.runtime.monotonic_time() - start
                );
                return Ok(());
            };
            for chunk in pairs.chunks(256) {
                let phones: Vec<&str> = chunk.iter().map(|(phone, _)| phone.as_str()).collect();
                let present: std::collections::HashSet<Arc<str>> =
                    match backend.get_devices_batch(&phones).await {
                        Ok(rows) => rows.into_iter().map(|row| row.user).collect(),
                        Err(error) => {
                            log::warn!(
                                "warm-up registry revalidation read failed: {}",
                                crate::client::device_registry::store_error_classification(&error)
                            );
                            // Unknown evidence demotes the whole chunk:
                            // pending is retryable, falsely complete is not.
                            for (phone, lid) in chunk {
                                self.lid_pn_cache
                                    .transition_persisted_pair_state_guarded(
                                        &guard,
                                        phone,
                                        lid,
                                        crate::lid_pn_cache::PersistedPairState::Persisted,
                                        crate::lid_pn_cache::PersistedPairState::RegistryPending,
                                    )
                                    .await;
                            }
                            continue;
                        }
                    };
                for (phone, lid) in chunk {
                    if present.contains(phone.as_str()) {
                        self.lid_pn_cache
                            .transition_persisted_pair_state_guarded(
                                &guard,
                                phone,
                                lid,
                                crate::lid_pn_cache::PersistedPairState::Persisted,
                                crate::lid_pn_cache::PersistedPairState::RegistryPending,
                            )
                            .await;
                    }
                }
            }
        }
        debug!(
            "LID-PN cache warmed up with {} entries in {:?}",
            count,
            self.runtime.monotonic_time() - start
        );
        Ok(())
    }

    /// Awaits the persist + any device/session migrations. Hot paths should
    /// prefer `learn_lid_pn_mapping_fast`.
    ///
    /// Public so embedders can feed in pairs the library never observes
    /// itself — e.g. app-state `ContactAction` mutations, which carry
    /// `lidJid`/`pnJid` for the user's address-book contacts — instead of
    /// writing the backend mapping table behind the cache's back.
    ///
    /// `lid` and `phone_number` are bare user parts (no `@lid` /
    /// `@s.whatsapp.net` server, no device suffix). Pick the
    /// [`LearningSource`] that matches where the pair came from;
    /// [`LearningSource::Other`] covers sources without a dedicated variant.
    ///
    /// Cache warm-up precedes the storage ACK, as in WhatsApp Web. On error,
    /// the observation may remain readable, but durability is not confirmed;
    /// retry this API. The storage operation itself may have committed before
    /// returning an error. Cancelling the caller does not cancel its owned
    /// write or migrations. Mutations remain ordered behind pending write ACKs.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.add_lid_pn_mapping",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub async fn add_lid_pn_mapping(
        &self,
        lid: &str,
        phone_number: &str,
        source: LearningSource,
    ) -> Result<(), MappingLearningError> {
        self.learn_lid_pn_mappings_owned(
            vec![(lid.to_owned(), phone_number.to_owned())],
            source,
            MappingCardinality::Single,
            MigrationPlacement::Worker(TokenRepair::RepairExisting),
        )
        .await?;
        Ok(())
    }

    /// Durably add a batch of linked-identifier mappings and run the same
    /// registry/session migrations as the single-entry path.
    /// Error, cancellation and cache-visibility semantics match
    /// [`Self::add_lid_pn_mapping`].
    pub async fn add_lid_pn_mappings(
        &self,
        mappings: Vec<(String, String)>,
        source: LearningSource,
    ) -> Result<usize, MappingLearningError> {
        let batch = self
            .learn_lid_pn_mappings_owned(
                mappings,
                source,
                MappingCardinality::Batch,
                MigrationPlacement::Worker(TokenRepair::RepairExisting),
            )
            .await?;
        Ok(batch.count)
    }

    /// Hot-path variant: cache is updated synchronously (so a subsequent
    /// `resolve_encryption_jid` sees the mapping), DB write + migrations run
    /// in a detached task. Matches WA Web's `warmUpLidPnMapping` + the
    /// deferred `lidPnCacheDirtySet` flush in `WAWebDBCreateLidPnMappings`.
    ///
    /// `is_offline` mirrors WA Web's `flushImmediately = msgInfo.offline == null`:
    /// offline replays only warm the in-memory cache, so a burst of queued
    /// messages on reconnect doesn't fan out one persist task per message.
    /// Offline mappings are re-learned from the next live message or usync.
    ///
    /// Durability: if the spawned persist task fails (DB error, shutdown
    /// mid-write), the mapping is only in-memory and will be lost on restart.
    /// Use [`add_lid_pn_mapping`] when the caller needs a durable guarantee.
    ///
    /// The owned worker orders cache mutation and persistence through ACK.
    /// Migrations follow after releasing that guard, keeping registry and
    /// Signal lock acquisition outside the mapping mutation scope.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.learn_lid_pn_fast", level = "trace", skip_all, fields(is_offline = is_offline)))]
    pub(crate) async fn learn_lid_pn_mapping_fast(
        self: &Arc<Self>,
        lid: &str,
        phone_number: &str,
        source: LearningSource,
        is_offline: bool,
    ) {
        if is_offline {
            // Warm-up only; migration stays pending for the next
            // live learn or send to resume.
            if matches!(
                self.record_lid_pn_in_memory(lid, phone_number, source)
                    .await,
                RecordOutcome::NeedsUsync
            ) {
                self.spawn_lid_usync_reconcile(vec![phone_number.to_owned()]);
            }
            return;
        }
        // Preserve the existing allocation-free steady-state skip.
        if self.lid_pn_cache.can_skip_relearn(phone_number, lid).await {
            return;
        }
        let (recorded, visible) = futures::channel::oneshot::channel();
        drop(self.spawn_owned_lid_pn_learning(
            vec![(lid.to_owned(), phone_number.to_owned())],
            source,
            MappingLearningMode::fast(MappingCardinality::Single),
            Some(recorded),
            None,
        ));
        let _ = visible.await;
    }

    /// Batched variant of [`learn_lid_pn_mapping_fast`]. Updates the in-memory
    /// cache synchronously for every entry, then fires one detached task that
    /// persists the whole batch in a single backend transaction and runs the
    /// device/session migrations for newly discovered PN↔LID pairs.
    ///
    /// Mirrors WA Web's `createLidPnMappings({ mappings, flushImmediately, learningSource })`
    /// call shape: one backend write for N participants instead of N detached
    /// tasks racing each other. The savings are linear in batch size and
    /// matter most on first `routing_info` of large groups.
    ///
    /// `is_offline` mirrors the single-entry path: skip the persist task for
    /// offline replays; mappings are re-learned from the next live event.
    ///
    /// Takes owned `(lid, phone_number)` pairs. The record path borrows them,
    /// so each is copied once into the `Arc<str>` fields of the `LidPnEntry`
    /// stored in the cache. The entries stay alive across the backend write so
    /// the persisted markers share those `Arc<str>`s; the storage row copies
    /// them a second time into its own `String` fields.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.learn_lid_pn_batch", level = "debug", skip_all, fields(count = mappings.len(), is_offline = is_offline)))]
    pub(crate) async fn learn_lid_pn_mappings_batch(
        self: &Arc<Self>,
        mappings: Vec<(String, String)>,
        source: LearningSource,
        is_offline: bool,
    ) {
        if is_offline {
            let outcome = self.record_lid_pn_batch_in_memory(mappings, source).await;
            self.spawn_lid_usync_reconcile(outcome.usync_phones);
            return;
        }
        let (recorded, visible) = futures::channel::oneshot::channel();
        drop(self.spawn_owned_lid_pn_learning(
            mappings,
            source,
            MappingLearningMode::fast(MappingCardinality::Batch),
            Some(recorded),
            None,
        ));
        let _ = visible.await;
    }

    pub(crate) async fn learn_lid_pn_mappings_batch_guarded(
        self: &Arc<Self>,
        mappings: Vec<(String, String)>,
        source: LearningSource,
        is_offline: bool,
        guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> Result<(), MappingLearningError> {
        let outcome = self
            .record_lid_pn_batch_in_memory_guarded(mappings, source, guard)
            .await;
        let BatchRecordOutcome {
            entries,
            migration_work,
            usync_phones,
        } = outcome;

        // Conflicting observational pairs re-resolve live, independent of the
        // flush gate (WA Web fires syncContactListJob regardless of
        // flushImmediately).
        self.spawn_lid_usync_reconcile(usync_phones);

        if is_offline || entries.is_empty() {
            return Ok(());
        }
        // The response owner retains this borrowed guard through the ACK.
        // Never queue already-recorded entries for a later detached write.
        let storage = match self
            .persist_lid_pn_batch_guarded(
                entries.clone(),
                &migration_work,
                MappingCardinality::Batch,
                guard,
            )
            .await
        {
            Ok(storage) => storage,
            Err(error) => return Err(error),
        };
        let client = Arc::clone(self);
        self.runtime
            .spawn(Box::pin(async move {
                let completed = client
                    .migrate_lid_pn_batch(
                        storage,
                        migration_work,
                        crate::client::HookContext::OutsideHook,
                        None,
                    )
                    .await;
                client.clear_migration_pending(&entries, &completed).await;
            }))
            .detach();
        Ok(())
    }

    /// Fire-and-forget the WA Web `syncContactListJob({mode:"query"})` analog:
    /// one background LID usync for phones an observational source found in
    /// conflict with a known LID, learning the authoritative result under
    /// `LearningSource::Usync` (which cannot itself trigger another reconcile,
    /// so there is no query→learn→query loop). Best-effort: a failed query
    /// leaves the existing mapping untouched.
    fn spawn_lid_usync_reconcile(&self, phones: Vec<String>) {
        if phones.is_empty() {
            return;
        }
        let Some(client) = self.self_weak.get().and_then(|w| w.upgrade()) else {
            return;
        };
        let runtime = client.runtime.clone();
        runtime
            .spawn(Box::pin(async move {
                let jids = phones.iter().map(|p| Jid::pn(p.as_str())).collect();
                client.reconcile_lid_mappings_via_usync(jids).await;
            }))
            .detach();
    }

    /// Takes JIDs rather than bare numbers because a `refresh_lid` peer can be
    /// hosted, and usync validates `Hosted` as a server distinct from `Pn`.
    async fn reconcile_lid_mappings_via_usync(&self, jids: Vec<Jid>) {
        let sid = self.generate_request_id();
        match self.execute(LidQuerySpec::new(jids, sid)).await {
            Ok(resp) => {
                for mapping in &resp.lid_mappings {
                    if let Err(err) = self
                        .add_lid_pn_mapping(
                            &mapping.lid,
                            &mapping.phone_number,
                            LearningSource::Usync,
                        )
                        .await
                    {
                        log::warn!(
                            "LID reconcile persist failed for {} -> {}: {err}",
                            mapping.phone_number,
                            mapping.lid
                        );
                    }
                }
            }
            Err(err) => debug!("LID reconcile usync query failed: {err}"),
        }
    }

    /// Batch cache warm-up shared by the fire-and-forget learn path and the
    /// migration-sync handler (which awaits persistence instead). Each pair
    /// runs through [`Self::record_lid_pn_in_memory`] under the source's write
    /// policy. Dedups by phone_number (last lid wins) — otherwise the same
    /// phone appearing twice in one batch requests migration for the first
    /// (lid_A) but not the second (lid_B), so signal migration
    /// runs for lid_A while the persisted mapping ends up pointing at lid_B.
    /// (WA Web instead records the superseded entry with created_at=0; dropping
    /// it is equivalent for the resolved PN→LID mapping.)
    async fn record_lid_pn_batch_in_memory(
        &self,
        mappings: Vec<(String, String)>,
        source: LearningSource,
    ) -> BatchRecordOutcome {
        let guard = self.lid_pn_cache.lock_mutation().await;
        self.record_lid_pn_batch_in_memory_guarded(mappings, source, &guard)
            .await
    }

    /// Clear migration-pending marks for flagged entries whose
    /// migration completed. Callers pass only completed work:
    /// skipped, interrupted, or failed migration stays pending so
    /// a later send or re-learn resumes it.
    async fn clear_migration_pending(&self, entries: &[LidPnEntry], completed: &[bool]) {
        for (entry, completed) in entries.iter().zip(completed.iter()) {
            if *completed {
                self.lid_pn_cache
                    .set_migration_pending(&entry.phone_number, &entry.lid, false)
                    .await;
            }
        }
    }

    async fn record_lid_pn_batch_in_memory_guarded(
        &self,
        mappings: Vec<(String, String)>,
        source: LearningSource,
        guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> BatchRecordOutcome {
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
                .record_lid_pn_in_memory_guarded(&lid, &phone_number, source, guard)
                .await
            {
                RecordOutcome::Skipped => {}
                RecordOutcome::Written { entry, work } => {
                    entries.push(entry);
                    migration_work.push(work);
                }
                RecordOutcome::NeedsUsync => usync_phones.push(phone_number),
            }
        }
        BatchRecordOutcome {
            entries,
            migration_work,
            usync_phones,
        }
    }

    /// Record one pair in the in-memory cache under [`lid_pn_write_policy`].
    /// Does not persist — the caller drives persistence/migration from the
    /// returned [`RecordOutcome`].
    async fn record_lid_pn_in_memory(
        &self,
        lid: &str,
        phone_number: &str,
        source: LearningSource,
    ) -> RecordOutcome {
        // Answered before the mutation mutex: this runs for every message
        // whose sender carries a `sender_alt`, and in the steady state the pair
        // is already known both ways and persisted, so the answer is `Skipped`.
        // Taking the process-wide mutex first serialized every chat lane on
        // the receive path behind a lock that the common case never needed.
        // The guarded body re-checks under the lock, so a concurrent write
        // still sees a consistent view.
        if self.lid_pn_cache.can_skip_relearn(phone_number, lid).await {
            return RecordOutcome::Skipped;
        }
        let guard = self.lid_pn_cache.lock_mutation().await;
        self.record_lid_pn_in_memory_guarded(lid, phone_number, source, &guard)
            .await
    }

    async fn record_lid_pn_in_memory_guarded(
        &self,
        lid: &str,
        phone_number: &str,
        source: LearningSource,
        guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> RecordOutcome {
        // Fully durable and resolvable both ways: nothing to re-add or persist.
        if self.lid_pn_cache.can_skip_relearn(phone_number, lid).await {
            return RecordOutcome::Skipped;
        }

        let current_lid = self.lid_pn_cache.get_current_lid(phone_number).await;
        let reverse_pn = self.lid_pn_cache.get_phone_number(lid).await;
        let exact = current_lid.as_deref() == Some(lid);

        // Re-warm/re-affirm durability for a pair that is already the cached
        // mapping (exact, or reverse-only after a bounded-cache PN eviction).
        // Precedes the write/conflict branches so a self-consistent pair is
        // not re-queried as a conflict. A still-unpersisted pair retains its
        // pending discovery migration across retries.
        let same_pair_forward_evicted =
            current_lid.is_none() && reverse_pn.as_deref() == Some(phone_number);
        if exact || same_pair_forward_evicted {
            // The pair may only be cached because a prior batch write failed.
            // Preserve its discovery migration until persistence succeeds.
            let work = match self
                .lid_pn_cache
                .persisted_pair_state(phone_number, lid)
                .await
            {
                crate::lid_pn_cache::PersistedPairState::Unpersisted => MigrationWork::Full,
                crate::lid_pn_cache::PersistedPairState::RegistryPending => {
                    MigrationWork::RegistryOnly
                }
                crate::lid_pn_cache::PersistedPairState::Persisted => {
                    if self
                        .lid_pn_cache
                        .get_current_lid_and_persisted(phone_number)
                        .await
                        .is_some_and(|(current, _, pending)| current == lid && pending)
                    {
                        MigrationWork::MigrationOnly
                    } else {
                        MigrationWork::None
                    }
                }
            };
            let existing = match self.lid_pn_cache.get_entry_by_phone(phone_number).await {
                Some(entry) => Some(entry),
                None => self.lid_pn_cache.get_entry_by_lid(lid).await,
            };
            return match existing {
                Some(entry) => {
                    self.lid_pn_cache.add_guarded(&entry, guard).await;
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
        let lid_unseen = reverse_pn.is_none();
        let (write, needs_usync) = lid_pn_write_policy(source, lid_unseen, exact);

        if write {
            let created_at = if is_stale_source(source) {
                0
            } else {
                self.runtime.wall_time_secs()
            };
            let entry = LidPnEntry::with_timestamp(lid, phone_number, created_at, source);
            self.lid_pn_cache.add_guarded(&entry, guard).await;
            if current_lid.is_none() {
                self.lid_pn_cache
                    .set_migration_pending(phone_number, lid, true)
                    .await;
            }
            return RecordOutcome::Written {
                entry,
                work: if current_lid.is_none() {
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

    async fn learn_lid_pn_mappings_owned(
        &self,
        mappings: Vec<(String, String)>,
        source: LearningSource,
        cardinality: MappingCardinality,
        migration: MigrationPlacement,
    ) -> Result<PersistedMappingBatch, MappingLearningError> {
        // Durable callers must evaluate the skip under the same mutation scope
        // as record + ACK. Separate cache reads can straddle an ownership change.
        let client = self
            .self_weak
            .get()
            .and_then(|weak| weak.upgrade())
            .ok_or(MappingLearningError::ClientUnavailable)?;
        match client
            .spawn_owned_lid_pn_learning(
                mappings,
                source,
                MappingLearningMode::durable(cardinality, migration),
                None,
                None,
            )
            .await
        {
            Ok(Ok(batch)) => Ok(batch),
            Ok(Err(ScopedLearnError::Learn(error))) => Err(error),
            // Unscoped learns carry no scope to go stale under.
            Ok(Err(ScopedLearnError::Stale)) | Err(_) => Err(MappingLearningError::WorkerStopped),
        }
    }

    /// Scoped durable single learn for the cold DM lookup. The worker
    /// validates scope at mutation admission and before migrations.
    /// Once admitted, the write completes coherently even if the
    /// caller is cancelled. Unrelated paths pass no scope.
    pub(crate) async fn add_lid_pn_mapping_scoped(
        &self,
        lid: &str,
        phone_number: &str,
        source: LearningSource,
        scope: crate::send::ColdLidScope,
    ) -> Result<(), ScopedLearnError> {
        let client =
            self.self_weak
                .get()
                .and_then(|weak| weak.upgrade())
                .ok_or(ScopedLearnError::Learn(
                    MappingLearningError::ClientUnavailable,
                ))?;
        client
            .spawn_owned_lid_pn_learning(
                vec![(lid.to_owned(), phone_number.to_owned())],
                source,
                MappingLearningMode::durable(
                    MappingCardinality::Single,
                    MigrationPlacement::Worker(TokenRepair::RepairExisting),
                ),
                None,
                Some(scope),
            )
            .await
            .map_err(|_| ScopedLearnError::Learn(MappingLearningError::WorkerStopped))?
            .map(|_| ())
    }

    /// Adopt a durable pair a precedence verdict selected. The
    /// worker revalidates the durable row and its precedence under
    /// the mutation guard, so a mapping learned after the verdict
    /// is never overwritten by the captured selection.
    pub(crate) async fn adopt_durable_lid_pn_mapping_scoped(
        &self,
        lid: &str,
        phone_number: &str,
        scope: crate::send::ColdLidScope,
    ) -> Result<(), ScopedLearnError> {
        let client =
            self.self_weak
                .get()
                .and_then(|weak| weak.upgrade())
                .ok_or(ScopedLearnError::Learn(
                    MappingLearningError::ClientUnavailable,
                ))?;
        client
            .spawn_owned_lid_pn_learning(
                vec![(lid.to_owned(), phone_number.to_owned())],
                LearningSource::Usync,
                MappingLearningMode::adopt_durable(),
                None,
                Some(scope),
            )
            .await
            .map_err(|_| ScopedLearnError::Learn(MappingLearningError::WorkerStopped))?
            .map(|_| ())
    }

    /// Resume-only repair for a cached pair whose migration is
    /// pending or whose mapping is not yet durable. Admission is
    /// nonblocking: if another learn holds the mutation lock or
    /// device ownership, the pair stays pending and the caller
    /// proceeds on the cached mapping. The worker revalidates that
    /// the captured pair is still current and reciprocal before
    /// recording anything, so it never replays a stale alias over
    /// a newer mapping.
    pub(crate) async fn resume_lid_pn_migration_scoped(
        &self,
        lid: &str,
        phone_number: &str,
        scope: crate::send::ColdLidScope,
    ) -> Result<(), ScopedLearnError> {
        let client =
            self.self_weak
                .get()
                .and_then(|weak| weak.upgrade())
                .ok_or(ScopedLearnError::Learn(
                    MappingLearningError::ClientUnavailable,
                ))?;
        client
            .spawn_owned_lid_pn_learning(
                vec![(lid.to_owned(), phone_number.to_owned())],
                LearningSource::Usync,
                MappingLearningMode::resume_only(),
                None,
                Some(scope),
            )
            .await
            .map_err(|_| ScopedLearnError::Learn(MappingLearningError::WorkerStopped))?
            .map(|_| ())
    }

    /// Receive raw observations, not entries that were registered before the
    /// worker started. Record + persistence share one owned mutation scope.
    fn spawn_owned_lid_pn_learning(
        self: &Arc<Self>,
        mappings: Vec<(String, String)>,
        source: LearningSource,
        mode: MappingLearningMode,
        recorded: Option<futures::channel::oneshot::Sender<()>>,
        scope: Option<crate::send::ColdLidScope>,
    ) -> futures::channel::oneshot::Receiver<Result<PersistedMappingBatch, ScopedLearnError>> {
        let mut mode = mode;
        mode.hook = if matches!(
            self.ensure_signal_maintenance_context(),
            Err(crate::client::SignalMaintenanceError::InInboundDurabilityHook)
        ) {
            crate::client::HookContext::InHook
        } else {
            crate::client::HookContext::OutsideHook
        };
        let client = Arc::clone(self);
        let (finished, completion) = futures::channel::oneshot::channel();
        self.runtime.spawn_detached(Box::pin(async move {
            let result = client
                .learn_lid_pn_mappings_owned_inner(mappings, source, mode, recorded, scope)
                .await;
            if let Err(Err(error)) = finished.send(result) {
                log::warn!("Background LID-PN learning failed: {error:?}");
            }
        }));
        completion
    }

    /// Admission for one owned learn: mutation guard first, then —
    /// when scoped — device ownership under it, revalidating the
    /// scope with both held before any record or persist effect.
    /// Paired-identity commands serialize on device ownership, so it
    /// is held across record+persist. Follow the usync pattern:
    /// try-lock ownership under the mapping guard, and on busy
    /// release the mapping guard, touch-wait ownership holding
    /// nothing, then re-admit and revalidate. `None` is resume-only
    /// admission finding the locks busy: the pair stays pending for
    /// a later send instead of queueing.
    #[inline(never)]
    async fn admit_owned_learning(
        &self,
        mode: MappingLearningMode,
        scope: Option<&crate::send::ColdLidScope>,
    ) -> Result<
        Option<(
            crate::lid_pn_cache::LidPnMutationGuard<'_>,
            Option<crate::store::persistence_manager::DeviceOwnershipGuard<'_>>,
        )>,
        ScopedLearnError,
    > {
        let mut guard = if mode.is_resume_only() {
            match self.lid_pn_cache.try_lock_mutation() {
                Some(guard) => guard,
                None => return Ok(None),
            }
        } else {
            self.lid_pn_cache.lock_mutation().await
        };
        let mut ownership = None;
        if let Some(scope) = scope {
            loop {
                self.ensure_cold_lid_scope_current(scope)
                    .map_err(|_| ScopedLearnError::Stale)?;
                match self.persistence_manager.try_lock_device_ownership() {
                    Some(own) => {
                        // Recheck with both guards held: a paired command
                        // may have completed between the check above and
                        // this try-lock.
                        self.ensure_cold_lid_scope_current(scope)
                            .map_err(|_| ScopedLearnError::Stale)?;
                        ownership = Some(own);
                        break;
                    }
                    None if mode.is_resume_only() => return Ok(None),
                    None => {
                        drop(guard);
                        drop(self.persistence_manager.lock_device_ownership().await);
                        guard = self.lid_pn_cache.lock_mutation().await;
                    }
                }
            }
        }
        Ok(Some((guard, ownership)))
    }

    async fn learn_lid_pn_mappings_owned_inner(
        &self,
        mappings: Vec<(String, String)>,
        source: LearningSource,
        mode: MappingLearningMode,
        recorded: Option<futures::channel::oneshot::Sender<()>>,
        scope: Option<crate::send::ColdLidScope>,
    ) -> Result<PersistedMappingBatch, ScopedLearnError> {
        let Some((guard, ownership)) = self.admit_owned_learning(mode, scope.as_ref()).await?
        else {
            return Ok(PersistedMappingBatch::default());
        };
        if mode.kind == LearnKind::AdoptDurable {
            let [(lid, phone)] = mappings.as_slice() else {
                return Ok(PersistedMappingBatch::default());
            };
            let verdict = self.pair_verdict(phone, lid).await;
            let still_selected = match &verdict {
                PairVerdict::Current => true,
                PairVerdict::Superseded { lid: newer } => newer == lid,
                _ => false,
            };
            if !still_selected {
                return Ok(PersistedMappingBatch::default());
            }
        }
        if mode.is_resume_only() {
            // Repair only the still-current reciprocal pair; a
            // newer mapping owns the phone number now and the send
            // resolves it normally.
            let [(lid, phone)] = mappings.as_slice() else {
                return Ok(PersistedMappingBatch::default());
            };
            // A storage-only pair has neither direction cached yet;
            // recording it is the resume. A direction naming a
            // different counterpart means a newer mapping owns it.
            if self
                .lid_pn_cache
                .get_current_lid(phone)
                .await
                .is_some_and(|current| current != lid.as_str())
                || self
                    .lid_pn_cache
                    .get_phone_number(lid)
                    .await
                    .is_some_and(|current| current != phone.as_str())
            {
                return Ok(PersistedMappingBatch::default());
            }
            // Durable evidence outranks an unpersisted cached pair: a
            // stored row naming a newer number for this LID must not be
            // overwritten by resuming an old pair, however it was
            // cached. A failed remap write retries on its next live
            // learn, not through a send's resume.
            // A failed durable read confirms nothing: skip the
            // resume instead of treating the error as absence.
            let Ok(lid_row) = self
                .persistence_manager
                .backend()
                .get_lid_mapping(lid)
                .await
            else {
                return Ok(PersistedMappingBatch::default());
            };
            let Ok(pn_row) = self
                .persistence_manager
                .backend()
                .get_pn_mapping(phone)
                .await
            else {
                return Ok(PersistedMappingBatch::default());
            };
            // A LID row naming this phone confirms the pair; a PN row
            // naming another LID at a tied timestamp does not block it.
            let lid_confirms = lid_row.as_ref().is_some_and(|row| {
                row.phone_number == *phone
                    && pn_row
                        .as_ref()
                        .is_none_or(|pn| pn.updated_at <= row.updated_at)
            });
            let durable_conflict = [
                lid_row
                    .filter(|row| row.phone_number != *phone)
                    .map(|row| row.updated_at),
                pn_row
                    .as_ref()
                    .filter(|row| row.lid != *lid && !lid_confirms)
                    .map(|row| row.updated_at),
            ]
            .into_iter()
            .flatten()
            .max();
            if let Some(durable_updated_at) = durable_conflict {
                // An authoritative reciprocal remap learned no earlier
                // than the durable row, whose write failed, retries
                // here; an observational or delayed pair does not.
                let authoritative =
                    self.lid_pn_cache
                        .get_entry(phone, false)
                        .await
                        .is_some_and(|entry| {
                            entry.lid.as_ref() == lid.as_str()
                                && entry.created_at >= durable_updated_at
                                && matches!(
                                    entry.learning_source,
                                    LearningSource::Usync
                                        | LearningSource::RecipientLatestLid
                                        | LearningSource::MigrationSyncLatest
                                )
                        })
                        && self.lid_pn_cache.get_phone_number(lid).await.as_deref()
                            == Some(phone.as_str());
                if !authoritative {
                    return Ok(PersistedMappingBatch::default());
                }
            }
        }
        let mut token_repairs = Vec::new();
        if mode.migration == MigrationPlacement::Worker(TokenRepair::RepairExisting) {
            for (lid, phone) in &mappings {
                // A registry-pending pair is not skippable, but its
                // explicit relearn still owes token repair alongside
                // the registry-only retry.
                let repair = self.lid_pn_cache.can_skip_relearn(phone, lid).await
                    || self.lid_pn_cache.persisted_pair_state(phone, lid).await
                        == crate::lid_pn_cache::PersistedPairState::RegistryPending;
                if repair {
                    token_repairs.push((phone.clone(), lid.clone()));
                }
            }
        }
        let BatchRecordOutcome {
            entries,
            migration_work,
            usync_phones,
        } = self
            .record_lid_pn_batch_in_memory_guarded(mappings, source, &guard)
            .await;
        let count = entries.len();
        self.spawn_lid_usync_reconcile(usync_phones);
        if let Some(recorded) = recorded {
            let _ = recorded.send(());
        }
        let storage = match self
            .persist_lid_pn_batch_guarded(
                entries.clone(),
                &migration_work,
                mode.cardinality,
                &guard,
            )
            .await
        {
            Ok(storage) => storage,
            // Pending migration survives a failed persist: the
            // pair is neither durable nor migrated yet.
            Err(error) => return Err(error.into()),
        };
        let mut token_complete = vec![true; storage.len()];
        if let Some(scope) = &scope {
            // Complete admitted pairs' token repair inside the ownership
            // reservation: paired identity cannot change under it, so a
            // retirement during persistence cannot strand the token on
            // the PN key for the next connection to miss. Storage rows
            // cover newly written pairs and token_repairs the already
            // persisted ones, disjoint by construction.
            for (index, entry) in storage.iter().enumerate() {
                token_complete[index] = self
                    .migrate_tc_token_guarded(&entry.phone_number, &entry.lid, Some(scope), &guard)
                    .await;
            }
            for (phone, lid) in &token_repairs {
                self.migrate_tc_token_guarded(phone, lid, Some(scope), &guard)
                    .await;
            }
        }
        // Release ownership and mapping before acquiring registry or
        // session migration locks, so neither is held across those waits.
        drop(ownership);
        drop(guard);
        if matches!(mode.migration, MigrationPlacement::Worker(_)) {
            // Delayed migrations run after admission and after the
            // mapping guard is dropped. A scoped learn whose account or
            // connection moved in the meantime keeps its admitted write
            // but must not migrate sessions or registry records under
            // the successor scope.
            // Migration-pending is cleared only for work that
            // completed. A retired scope, a transient registry or
            // Signal failure, or a failed token move leaves the
            // pair pending — visible to the next send immediately,
            // without waiting for this worker to return — while
            // the mapping's durability marker stays untouched.
            let completed = if self.cold_lid_scope_valid(scope.as_ref()) {
                self.migrate_lid_pn_batch(
                    storage.clone(),
                    migration_work.clone(),
                    mode.hook,
                    scope.as_ref(),
                )
                .await
            } else {
                vec![false; storage.len()]
            };
            // Scoped pairs were already repaired inline, exactly once.
            // Only unscoped late repairs remain for this loop.
            if scope.is_none() {
                for (phone, lid) in token_repairs {
                    self.migrate_tc_token_on_lid_discovery(&phone, &lid).await;
                }
            }
            let completed: Vec<bool> = completed
                .iter()
                .zip(token_complete.iter())
                .map(|(migration, token)| *migration && *token)
                .collect();
            self.clear_migration_pending(&entries, &completed).await;
            return Ok(PersistedMappingBatch {
                count,
                ..Default::default()
            });
        }
        // The caller runs the migration from the returned batch and
        // clears pending for the entries it completes.
        let _ = token_complete;
        Ok(PersistedMappingBatch {
            storage,
            migration_work,
            count,
        })
    }

    /// Durable half of the batch learn: one backend transaction plus the
    /// cache persisted-markers, no migrations.
    async fn persist_lid_pn_batch_guarded(
        &self,
        entries: Vec<LidPnEntry>,
        migration_work: &[MigrationWork],
        cardinality: MappingCardinality,
        _guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> Result<Vec<LidPnMappingEntry>, MappingLearningError> {
        // The storage row copies `lid`/`phone_number` into `String`s because
        // `LidPnMappingEntry` is a `String` type; the cache's persisted marker
        // keeps sharing the entry's `Arc<str>` pair instead.
        let storage: Vec<LidPnMappingEntry> = entries
            .iter()
            .map(|entry| LidPnMappingEntry {
                lid: entry.lid.to_string(),
                phone_number: entry.phone_number.to_string(),
                created_at: entry.created_at,
                // Historical rows keep their ordering below live ones.
                updated_at: if entry.created_at == 0 || is_stale_source(entry.learning_source) {
                    entry.created_at
                } else {
                    entry.created_at.max(self.runtime.wall_time_secs())
                },
                learning_source: entry.learning_source.as_str().to_string(),
            })
            .collect();

        let writes: Vec<LidPnMappingEntry> = storage
            .iter()
            .zip(migration_work.iter())
            .filter(|(_, work)| **work != MigrationWork::MigrationOnly)
            .map(|(entry, _)| entry.clone())
            .collect();
        if writes.is_empty() {
            for entry in &entries {
                self.lid_pn_cache
                    .mark_persisted(&entry.phone_number, &entry.lid)
                    .await;
            }
            return Ok(storage);
        }
        let backend = self.persistence_manager.backend();
        if cardinality == MappingCardinality::Single {
            if writes.len() != 1 {
                return Err(MappingLearningError::InvalidSingleBatch);
            }
            backend.put_lid_mapping(&writes[0]).await.map_err(|error| {
                MappingLearningError::StoreSingle(MappingStoreError::new(error))
            })?;
        } else {
            backend
                .put_lid_mappings(&writes)
                .await
                .map_err(|error| MappingLearningError::StoreBatch(MappingStoreError::new(error)))?;
        }

        for entry in &entries {
            self.lid_pn_cache
                .mark_persisted(&entry.phone_number, &entry.lid)
                .await;
        }
        Ok(storage)
    }

    /// Registry, Signal-session and token migrations after releasing mapping.
    /// They use registry/session guards without acquiring the processing permit.
    /// Split from
    /// the persist so callers on the message pipeline can await durability but
    /// defer this part — each new mapping walks up to MIGRATION_DEVICE_RANGE
    /// per-address locks, which must not stall the global processing permit.
    /// Returns per-entry completion: registry, Signal, and (for
    /// unscoped batches) token migration all finished or had
    /// nothing to do. Incomplete entries stay migration-pending.
    async fn migrate_lid_pn_batch(
        &self,
        storage: Vec<LidPnMappingEntry>,
        migration_work: Vec<MigrationWork>,
        hook: crate::client::HookContext,
        scope: Option<&crate::send::ColdLidScope>,
    ) -> Vec<bool> {
        let mut completed = Vec::with_capacity(storage.len());
        for (entry, work) in storage.iter().zip(migration_work.iter()) {
            if *work == MigrationWork::None {
                completed.push(false);
                continue;
            }
            let registry = self
                .migrate_device_registry_on_lid_discovery_in_hook_scoped(
                    &entry.phone_number,
                    &entry.lid,
                    hook,
                    scope,
                )
                .await;
            let signal = if registry {
                self.migrate_signal_sessions_on_lid_discovery_scoped(
                    &entry.phone_number,
                    &entry.lid,
                    scope,
                )
                .await
                .0
            } else {
                false
            };
            // Scoped learns already repaired this pair inline under
            // ownership; only unscoped batch migrations run the
            // late token move here.
            let token = if scope.is_none() {
                self.migrate_tc_token_on_lid_discovery(&entry.phone_number, &entry.lid)
                    .await
            } else {
                true
            };
            completed.push(registry && signal && token);
        }
        completed
    }

    /// Move a received tc token from the PN key to the LID key.
    ///
    /// `resolve_tc_token_key` answers with the LID as soon as a mapping exists,
    /// so a token filed while the peer was still PN-only becomes unreachable
    /// the moment that mapping lands — the send path then behaves as if the
    /// token had never arrived. The registry and Signal sessions were already
    /// migrated here; the token was the one piece keyed the same way that was
    /// left behind.
    ///
    /// Carry the original sender timestamp too, preserving the issuance bucket.
    /// A sender-only placeholder must never overwrite received token bytes.
    async fn migrate_tc_token_on_lid_discovery(&self, pn: &str, lid: &str) -> bool {
        let guard = self.lid_pn_cache.lock_mutation().await;
        self.migrate_tc_token_guarded(pn, lid, None, &guard).await
    }

    /// Token move under an already-held mapping guard. The cold route
    /// calls this inline under device ownership, where admission plus
    /// ownership serialization is the protection and a retirement
    /// during persistence must not strand the admitted pair's token.
    /// The sender-timestamp touch completes with the token bytes as
    /// part of that admitted pair. Scope is still checked, together
    /// with a full re-read, before the PN delete.
    /// Whether the token move completed or had nothing to do.
    async fn migrate_tc_token_guarded(
        &self,
        pn: &str,
        lid: &str,
        scope: Option<&crate::send::ColdLidScope>,
        _guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> bool {
        use log::warn;

        if self.lid_pn_cache.get_current_lid(pn).await.as_deref() != Some(lid)
            || self.lid_pn_cache.get_phone_number(lid).await.as_deref() != Some(pn)
        {
            return true;
        }
        let backend = self.persistence_manager.backend();
        let entry = match backend.get_tc_token(pn).await {
            Ok(Some(entry)) => entry,
            Ok(None) => return true,
            Err(e) => {
                warn!("tc token migration: reading PN-keyed token failed: {e}");
                return false;
            }
        };

        // Newer-wins in the store, so a token already filed under the LID by a
        // later arrival is not regressed by the older PN-keyed one.
        if !entry.token.is_empty()
            && let Err(e) = backend
                .store_received_tc_token(lid, &entry.token, entry.token_timestamp)
                .await
        {
            warn!("tc token migration: writing LID-keyed token failed: {e}");
            return false;
        }
        if let Some(timestamp) = entry.sender_timestamp
            && let Err(e) = backend
                .touch_tc_token_sender_timestamp(lid, timestamp)
                .await
        {
            warn!("tc token migration: writing LID sender timestamp failed: {e}");
            return false;
        }
        // Only after the write succeeded: a failure here leaves a stale but
        // unreachable row, while deleting first could lose the token outright.
        // Final read, then recheck scope and full token identity right
        // before the delete: a replacement filed while the writes above
        // were in flight (including sender-timestamp-only changes) must
        // survive. This is not a storage CAS, so it only narrows the
        // window to writes landing after this read.
        match backend.get_tc_token(pn).await {
            Ok(Some(current))
                if current.token == entry.token
                    && current.token_timestamp == entry.token_timestamp
                    && current.sender_timestamp == entry.sender_timestamp => {}
            _ => return true,
        }
        if !self.cold_lid_scope_valid(scope) {
            return false;
        }
        if let Err(e) = backend.delete_tc_token(pn).await {
            warn!("tc token migration: dropping PN-keyed token failed: {e}");
            return false;
        }
        true
    }

    /// Ensure phone-to-LID mappings are resolved for the given JIDs.
    /// Matches WhatsApp Web's WAWebManagePhoneNumberMappingJob.ensurePhoneNumberToLidMapping().
    /// Should be called before establishing new E2E sessions to avoid duplicate sessions.
    ///
    /// This checks the local cache for existing mappings. For JIDs without cached mappings,
    /// the caller should consider fetching them via usync query if establishing sessions.
    pub(crate) async fn resolve_lid_mappings(&self, jids: &[Jid]) -> Vec<Jid> {
        let mut resolved = Vec::with_capacity(jids.len());

        for jid in jids {
            // Only resolve for user JIDs (not groups, status, etc.)
            if !jid.is_pn() && !jid.is_lid() {
                resolved.push(jid.clone());
                continue;
            }

            // If it's already a LID, use as-is
            if jid.is_lid() {
                resolved.push(jid.clone());
                continue;
            }

            // Try to resolve PN to LID from cache
            if let Some(lid_user) = self.lid_pn_cache.get_current_lid(&jid.user).await {
                resolved.push(Jid::lid_device(lid_user, jid.device));
            } else {
                // No cached mapping — use original JID. Mapping will be learned
                // organically from incoming messages or usync responses.
                resolved.push(jid.clone());
            }
        }

        resolved
    }

    /// Mirrors WA Web `SignalAddress.toString()` (`WAWeb/Signal/Address.js`):
    /// upgrade Pn → Lid and Hosted → HostedLid when a mapping is known, else
    /// preserve the input.
    ///
    /// Session-layer addressing only: outbound DM wire jids must go through
    /// [`Self::resolve_dm_wire_jid`] instead, which gates the namespace on
    /// the account's 1:1-LID-migration state (an unmigrated account's LID
    /// stanza is 400-nacked by the server).
    pub(crate) async fn resolve_encryption_jid(&self, target: &Jid) -> Jid {
        use wacore_binary::Server;
        let lid_server = match target.server {
            Server::Pn => Server::Lid,
            Server::Hosted => Server::HostedLid,
            _ => return target.clone(),
        };
        match self.lid_pn_cache.get_current_lid(&target.user).await {
            Some(lid_user) => Jid {
                user: lid_user,
                server: lid_server,
                device: target.device,
                agent: target.agent,
                integrator: target.integrator,
            },
            None => target.clone(),
        }
    }

    /// Mirrors WA Web `Lid1X1MigrationUtils.isLidMigrated()`: the pairing- or
    /// migration-persisted account flag, with the `lid_one_on_one_migration_enabled`
    /// ab prop covering sessions paired before the flag existed (the prop is
    /// what lets WA Web start the 1:1 migration on an already-linked client).
    pub async fn is_lid_migrated(&self) -> bool {
        if self.persistence_manager.get_device_snapshot().lid_migrated {
            return true;
        }
        self.ab_props()
            .is_enabled(wacore::iq::abprops::web::LID_ONE_ON_ONE_MIGRATION_ENABLED)
            .await
    }

    /// One-way latch run after every props fetch: the props cache is not
    /// persisted, so without this a prop-only-migrated account re-enters PN
    /// wire addressing on every process start until the fetch lands, flapping
    /// the DM namespace. Persisting the observation makes the state durable,
    /// like WA Web's pref outliving the prop.
    /// Persist the value captured with the accepted props response, even if
    /// the connection changes before the device command runs.
    pub(crate) async fn latch_lid_migrated_observation(&self, observed: bool) {
        if observed && !self.persistence_manager.get_device_snapshot().lid_migrated {
            log::info!("Account is 1:1-LID-migrated (ab prop observation)");
            self.persistence_manager
                .process_command(crate::store::commands::DeviceCommand::SetLidMigrated(true))
                .await;
        }
    }

    /// Wire namespace for a 1:1 recipient. WAWebSendMsgCreateFanoutStanza
    /// addresses the whole DM stanza from the chat wid, which is LID only once
    /// the account is 1:1-LID-migrated (WAWebMessageDestinationChat); an
    /// unmigrated account keeps 1:1 chats on PN even with a known mapping.
    /// Signal session addressing is NOT gated by this — WAWebSignalAddress
    /// upgrades PN to LID unconditionally.
    ///
    /// Known limit: a LID input with no cached PN mapping stays LID even on
    /// an unmigrated account (and may 400). There is no reverse LID-to-PN
    /// resolution to fall back on — WA Web has none either; its unmigrated
    /// accounts simply never hold LID 1:1 chats.
    pub(crate) async fn resolve_dm_wire_jid(&self, to: &Jid) -> Jid {
        if self.is_lid_migrated().await {
            let resolved = self.resolve_encryption_jid(to).await;
            if to.server.is_pn_family()
                && let Ok(Some(entry)) = self
                    .persistence_manager
                    .backend()
                    .get_pn_mapping(&to.user)
                    .await
                && (resolved.server.is_pn_family()
                    || (entry.lid != resolved.user.as_str()
                        && self
                            .lid_pn_cache
                            .get_entry(&to.user, false)
                            .await
                            .is_some_and(|cached| entry.updated_at > cached.created_at)))
            {
                // Retired caller phone, or durable evidence newer than
                // the cached pair: address the durable LID, in the
                // caller's hosting namespace. Read-only: cold
                // resolution owns recording and migrating the pair.
                return Jid::new(
                    &entry.lid,
                    wacore_binary::Server::Lid
                        .with_hosting(to.server == wacore_binary::Server::Hosted),
                );
            }
            return resolved.into_non_ad();
        }
        let bare = to.to_non_ad();
        if bare.is_lid() {
            self.swap_pn_lid_namespace(&bare).await.unwrap_or(bare)
        } else {
            bare
        }
    }

    /// Handle the primary's 1:1 LID-migration mapping push (WA Web
    /// HandleMsgProcess -> `setLidMigrationMappings`). Learns the PN-LID pairs
    /// and, once the migration ab prop allows it (WA Web's state machine only
    /// migrates past WAITING_PROP with the prop on), persists the account as
    /// migrated so DMs switch to LID wire addressing.
    pub(crate) async fn handle_lid_migration_mapping_sync(
        self: &Arc<Self>,
        sync: &waproto::whatsapp::LIDMigrationMappingSyncMessage,
    ) {
        let Some(payload_bytes) = sync.encoded_mapping_payload.as_deref() else {
            log::warn!("lid_migration_mapping_sync without payload");
            return;
        };
        let payload = match waproto::codec::lid_migration_mapping_sync_payload_decode(payload_bytes)
        {
            Ok(p) => p,
            Err(e) => {
                log::warn!("Failed to decode LID migration mapping payload: {e}");
                return;
            }
        };

        let mappings: Vec<(String, String)> = payload
            .pn_to_lid_mappings
            .iter()
            .filter_map(|mapping| {
                // Absent (or explicit-zero) scalar fields decode as 0; a "0"
                // user would poison the cache, and a zero latest_lid falls
                // back to the required assigned_lid instead of dropping the
                // whole mapping.
                let lid = mapping
                    .latest_lid
                    .filter(|&l| l != 0)
                    .unwrap_or(mapping.assigned_lid);
                if mapping.pn == 0 || lid == 0 {
                    log::warn!("Skipping migration mapping with zero pn/lid");
                    return None;
                }
                Some((lid.to_string(), mapping.pn.to_string()))
            })
            .collect();
        // The persist is awaited (unlike the fire-and-forget learn path) so
        // the mappings are durable before the migrated flag below is; a crash
        // in between must not leave a migrated account without its mapping
        // rows. The per-mapping registry/session migrations are deferred to a
        // detached task instead: this handler runs under the message
        // pipeline's processing permit, and a large first push walking
        // MIGRATION_DEVICE_RANGE locks per mapping would stall it.
        match self
            .learn_lid_pn_mappings_owned(
                mappings,
                LearningSource::MigrationSyncLatest,
                MappingCardinality::Batch,
                MigrationPlacement::Caller,
            )
            .await
        {
            Ok(PersistedMappingBatch {
                storage,
                migration_work,
                ..
            }) => {
                // A shutdown can drop this task with the migrations unrun;
                // that is accepted, not retried: both halves self-heal
                // lazily (decrypt-side session migration via
                // try_pn_to_lid_migration_decrypt, and a LID registry miss
                // just re-warms over the network on the next send).
                if !storage.is_empty() {
                    let client = Arc::clone(self);
                    self.runtime
                        .spawn(Box::pin(async move {
                            let entries: Vec<LidPnEntry> = storage
                                .iter()
                                .map(|entry| {
                                    LidPnEntry::new(
                                        entry.lid.clone(),
                                        entry.phone_number.clone(),
                                        LearningSource::MigrationSyncLatest,
                                    )
                                })
                                .collect();
                            let completed = client
                                .migrate_lid_pn_batch(
                                    storage,
                                    migration_work,
                                    crate::client::HookContext::OutsideHook,
                                    None,
                                )
                                .await;
                            client.clear_migration_pending(&entries, &completed).await;
                        }))
                        .detach();
                }
            }
            Err(e) => {
                // Do not advance migration state on a failed save (WA
                // Web's setLidMigrationMappings rethrows); the primary's
                // push is gone, but the ab prop keeps addressing correct
                // until re-pair.
                log::warn!("Failed to persist migration mappings: {e:?}");
                return;
            }
        }

        if !self.persistence_manager.get_device_snapshot().lid_migrated
            && self
                .ab_props()
                .is_enabled(wacore::iq::abprops::web::LID_ONE_ON_ONE_MIGRATION_ENABLED)
                .await
        {
            log::info!("Account is 1:1-LID-migrated (primary mapping sync)");
            self.persistence_manager
                .process_command(crate::store::commands::DeviceCommand::SetLidMigrated(true))
                .await;
        }
    }

    /// Swap a JID's namespace between PN and LID, preserving device/agent/integrator.
    /// Returns `None` if no mapping exists or the JID is neither PN nor LID.
    pub(crate) async fn swap_pn_lid_namespace(&self, jid: &Jid) -> Option<Jid> {
        if jid.server.is_lid_family() {
            let pn_user = self.lid_pn_cache.get_phone_number(&jid.user).await?;
            Some(Jid {
                user: pn_user.into(),
                server: if jid.server == wacore_binary::Server::HostedLid {
                    wacore_binary::Server::Hosted
                } else {
                    wacore_binary::Server::Pn
                },
                device: jid.device,
                agent: jid.agent,
                integrator: jid.integrator,
            })
        } else if jid.server.is_pn_family() {
            let lid_user = self.lid_pn_cache.get_current_lid(&jid.user).await?;
            Some(Jid {
                user: lid_user,
                server: if jid.server == wacore_binary::Server::Hosted {
                    wacore_binary::Server::HostedLid
                } else {
                    wacore_binary::Server::Lid
                },
                device: jid.device,
                agent: jid.agent,
                integrator: jid.integrator,
            })
        } else {
            None
        }
    }

    /// A captured discovery pair is not permission to overwrite a later owner.
    /// A durable conflict vetoes the current reciprocal live relation. Offline
    /// replay can learn that relation before its checkpoint persists it; absent
    /// cache directions instead require an explicit reciprocal durable pair.
    pub(super) async fn discovery_pair_is_current_guarded(
        &self,
        pn: &str,
        lid: &str,
        guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> wacore::store::error::Result<bool> {
        self.mapping_pair_is_current(pn, lid, false, Some(guard))
            .await
    }

    /// Unguarded currency check for callers that must resolve before
    /// acquiring Mapping: the lookups below await a custom mapping
    /// cache, and a host callback reentering a mapping learn would
    /// stall on the guard those callers are about to take. Callers
    /// revalidate with the device topology after acquiring it, as
    /// the registry migration does.
    pub(super) async fn discovery_pair_is_current(
        &self,
        pn: &str,
        lid: &str,
    ) -> wacore::store::error::Result<bool> {
        self.mapping_pair_is_current(pn, lid, false, None).await
    }

    #[inline(never)]
    pub(crate) async fn mapping_pair_is_current_guarded(
        &self,
        pn: &str,
        lid: &str,
        check_durable_pn_for_warm_pair: bool,
        guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> wacore::store::error::Result<bool> {
        self.mapping_pair_is_current(pn, lid, check_durable_pn_for_warm_pair, Some(guard))
            .await
    }

    #[inline(never)]
    async fn mapping_pair_is_current(
        &self,
        pn: &str,
        lid: &str,
        check_durable_pn_for_warm_pair: bool,
        _guard: Option<&crate::lid_pn_cache::LidPnMutationGuard<'_>>,
    ) -> wacore::store::error::Result<bool> {
        let forward = self.lid_pn_cache.get_current_lid(pn).await;
        let reverse = self.lid_pn_cache.get_phone_number(lid).await;
        if forward.as_deref().is_some_and(|current| current != lid)
            || reverse.as_deref().is_some_and(|current| current != pn)
        {
            return Ok(false);
        }
        let backend = self.persistence_manager.backend();
        let by_lid = backend.get_lid_mapping(lid).await?;
        if by_lid
            .as_ref()
            .is_some_and(|owner| owner.lid != lid || owner.phone_number != pn)
        {
            return Ok(false);
        }
        let live_pair = forward.as_deref() == Some(lid) && reverse.as_deref() == Some(pn);
        if live_pair && !check_durable_pn_for_warm_pair {
            // Historical LIDs may share the same PN timestamp. The live
            // reciprocal edge selects its current LID; the PN query alone
            // does not resolve that tie. A warm-only offline relation is valid
            // here, but never overrides a conflicting durable LID owner.
            return Ok(true);
        }
        if !live_pair && by_lid.is_none() {
            return Ok(false);
        }
        let by_phone = backend.get_pn_mapping(pn).await?;
        Ok(match by_phone {
            None => live_pair,
            Some(owner) => {
                owner.phone_number == pn
                    && (owner.lid == lid
                        || (live_pair
                            && by_lid.is_some_and(|row| row.updated_at == owner.updated_at)))
            }
        })
    }

    /// Migrate Signal sessions and identity keys from PN to LID address.
    ///
    /// All reads/writes go through `signal_cache` to avoid reading stale data
    /// from the backend when the cache has unflushed mutations (e.g., after
    /// SKDM encryption ratcheted the session).
    /// Read-modify-write of PN and LID Signal session/identity slots must
    /// hold the same per-address locks that encrypt/decrypt take, otherwise
    /// concurrent message_encrypt on LID can clobber the migrated session.
    ///
    /// Callers must NOT hold `session_lock_for(<lid_addr>)` for any device
    /// in [0, 100) — `async_lock::Mutex` is not reentrant. The decrypt path
    /// drops its address lock around the call (`try_pn_to_lid_migration_decrypt`).
    ///
    /// Returns whether anything moved into a LID slot. When `false`, decrypt
    /// state is unchanged, so a failed decrypt retried after this call is
    /// guaranteed to fail identically and callers can skip the retry.
    pub(crate) async fn migrate_signal_sessions_on_lid_discovery(
        &self,
        pn: &str,
        lid: &str,
    ) -> bool {
        self.migrate_signal_sessions_on_lid_discovery_scoped(pn, lid, None)
            .await
            .1
    }

    /// Scoped variant: `scope` is rechecked at each iteration's mutation
    /// points (after session and mapping guards are held, before any
    /// session or identity write) and before the final flush. The
    /// account can change while this waits on session guards.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.migrate_signal_sessions",
            level = "debug",
            skip_all
        )
    )]
    /// Returns `(complete, moved)`: completion gates clearing
    /// migration-pending, `moved` is the decrypt-retry signal.
    pub(crate) async fn migrate_signal_sessions_on_lid_discovery_scoped(
        &self,
        pn: &str,
        lid: &str,
        scope: Option<&crate::send::ColdLidScope>,
    ) -> (bool, bool) {
        use log::warn;

        let backend = self.persistence_manager.backend();
        if let Ok(false) = self
            .signal_cache
            .has_state_for_user(pn, backend.as_ref())
            .await
        {
            return (true, false);
        }

        let standard = self
            .migrate_signal_sessions_with_backend_inner(
                &Jid::pn(pn),
                &Jid::lid(lid),
                backend.as_ref(),
                true,
                scope,
            )
            .await;
        let hosted = self
            .migrate_signal_sessions_with_backend_inner(
                &Jid::new(pn, wacore_binary::Server::Hosted),
                &Jid::new(lid, wacore_binary::Server::HostedLid),
                backend.as_ref(),
                true,
                scope,
            )
            .await;
        let needs_flush = standard.outcome.has_state_changes()
            || hosted.outcome.has_state_changes()
            || self
                .signal_cache
                .has_pending_pairwise_writes_for_user(pn)
                .await;
        let moved = standard.outcome.migrated != 0 || hosted.outcome.migrated != 0;
        // Retirement during the scan leaves sessions unmoved with
        // zero skipped counts; that is not completion.
        if !self.cold_lid_scope_valid(scope) {
            return (false, moved);
        }
        if needs_flush {
            if !self.cold_lid_scope_valid(scope) {
                return (false, moved);
            }
            if let Err(error) = self.signal_cache.flush(backend.as_ref()).await {
                warn!("Failed to flush signal cache after migration: {error:?}");
                return (false, moved);
            }
        }
        (
            standard.pending_complete() && hosted.pending_complete(),
            moved,
        )
    }

    pub(crate) async fn migrate_signal_sessions(
        &self,
        from: &Jid,
        to: &Jid,
    ) -> crate::features::SignalSessionMigration {
        let backend = self.persistence_manager.backend();

        // Nothing to migrate unless the PN side has Signal state. For a freshly
        // resolved peer (e.g. every member of a large group on first send) this
        // skips MIGRATION_DEVICE_RANGE lock+lookup iterations that would all
        // find nothing. On a lookup error, fall through to the full scan.
        if let Ok(false) = self
            .signal_cache
            .has_state_for_user(&from.user, backend.as_ref())
            .await
        {
            return crate::features::SignalSessionMigration::default();
        }

        self.migrate_signal_sessions_with_backend(from, to, backend.as_ref())
            .await
    }

    /// Migrate one matching address-family pair after the caller has established
    /// that this user may have Signal state. Splitting the existence probe from
    /// the scan lets LID discovery cover both regular and hosted namespaces with
    /// one backend probe and one final flush.
    async fn migrate_signal_sessions_with_backend(
        &self,
        from: &Jid,
        to: &Jid,
        backend: &dyn SignalStore,
    ) -> crate::features::SignalSessionMigration {
        self.migrate_signal_sessions_with_backend_inner(from, to, backend, false, None)
            .await
            .outcome
    }

    /// One migration iteration's identity-key step, outlined from the
    /// scan loop. `NotApplied` means scope admission refused under
    /// the identities lock (retirement during the lock wait writes
    /// neither side); the caller stops the scan there.
    #[inline(never)]
    async fn migrate_identity_key_step(
        &self,
        (pn_proto, lid_proto): (
            &wacore::libsignal::protocol::ProtocolAddress,
            &wacore::libsignal::protocol::ProtocolAddress,
        ),
        (pn_jid, lid_jid): (&Jid, &Jid),
        backend: &dyn SignalStore,
        known_primary_alias: bool,
        scope: Option<&crate::send::ColdLidScope>,
    ) -> IdentityMigrationStep {
        use log::{info, warn};
        match self.signal_cache.get_identity(pn_proto, backend).await {
            Ok(Some(identity_data)) => {
                match self.signal_cache.get_identity(lid_proto, backend).await {
                    Ok(destination) => {
                        use wacore::store::signal_cache::GuardedIdentityMove;
                        // Both moves admit under the identities lock,
                        // after the reads above, and hold the snapshot
                        // guard through both entry changes, so a
                        // retirement during the lock wait writes
                        // neither side and a paired publication
                        // cannot land between check and mutation.
                        let expected = wacore::types::byte_roles::IdentityKeyBytes::try_from(
                            identity_data.as_ref(),
                        )
                        .ok();
                        enum Disposition {
                            Migrated,
                            Discarded,
                        }
                        // The known-alias branch keeps counting from the
                        // destination read. The fallback counts from the
                        // helper outcome, so a destination that appeared
                        // after the read counts as discarded.
                        let disposition = if known_primary_alias
                            && destination
                                .as_deref()
                                .is_none_or(|key| key == identity_data.as_ref())
                            && let Some(expected) = expected
                        {
                            match self
                                .signal_cache
                                .move_identity_to_known_alias_guarded(
                                    pn_proto,
                                    lid_proto,
                                    &expected,
                                    || self.cold_lid_scope_admission(scope),
                                )
                                .await
                            {
                                GuardedIdentityMove::Moved => {
                                    if destination.is_none() {
                                        Disposition::Migrated
                                    } else {
                                        Disposition::Discarded
                                    }
                                }
                                GuardedIdentityMove::NotApplied => {
                                    return IdentityMigrationStep::NotApplied;
                                }
                                _ => {
                                    return IdentityMigrationStep::Skipped;
                                }
                            }
                        } else {
                            match self
                                .signal_cache
                                .move_identity_guarded(
                                    pn_proto,
                                    lid_proto,
                                    &identity_data,
                                    destination.as_deref(),
                                    || self.cold_lid_scope_admission(scope),
                                )
                                .await
                            {
                                GuardedIdentityMove::Moved => Disposition::Migrated,
                                GuardedIdentityMove::Discarded => Disposition::Discarded,
                                _ => {
                                    return IdentityMigrationStep::NotApplied;
                                }
                            }
                        };
                        match disposition {
                            Disposition::Migrated => {
                                info!(
                                    "Migrated identity {} -> {}",
                                    pn_jid.observe(),
                                    lid_jid.observe()
                                );
                                IdentityMigrationStep::Migrated
                            }
                            Disposition::Discarded => IdentityMigrationStep::Discarded,
                        }
                    }
                    Err(e) => {
                        warn!(
                            "Skipping identity migration {} -> {}: \
                         failed to read LID identity: {e:?}",
                            pn_jid.observe(),
                            lid_jid.observe()
                        );
                        IdentityMigrationStep::Skipped
                    }
                }
            }
            Ok(None) => IdentityMigrationStep::Absent,
            Err(error) => {
                warn!(
                    "Skipping identity migration for {}: {error:?}",
                    pn_jid.observe()
                );
                IdentityMigrationStep::Skipped
            }
        }
    }

    /// Explicit migrations retain their caller-supplied target contract.
    /// Discovery additionally proves that the captured relation still owns
    /// both namespaces before checking out any session, on every iteration.
    async fn migrate_signal_sessions_with_backend_inner(
        &self,
        from: &Jid,
        to: &Jid,
        backend: &dyn SignalStore,
        discovery: bool,
        scope: Option<&crate::send::ColdLidScope>,
    ) -> MigrationSweep {
        use log::{info, warn};
        use wacore::types::jid::JidExt;

        let mut outcome = crate::features::SignalSessionMigration::default();

        // The alias changes both session namespaces. Reuse the same account,
        // device and mapping fences for each scope; never borrow an ordinary
        // ratchet when a status session is absent.
        for (device_id, status_scope) in
            (0..MIGRATION_DEVICE_RANGE).flat_map(|id| [(id, false), (id, true)])
        {
            let pn_jid = from.with_device(device_id);
            let lid_jid = to.with_device(device_id);

            let mut pn_proto = pn_jid.to_protocol_address();
            let mut lid_proto = lid_jid.to_protocol_address();
            if status_scope {
                let (Some(scoped_pn), Some(scoped_lid)) = (
                    wacore::types::jid::status_session_address(&pn_proto),
                    wacore::types::jid::status_session_address(&lid_proto),
                ) else {
                    // Hosted addresses have no status-session namespace.
                    continue;
                };
                pn_proto = scoped_pn;
                lid_proto = scoped_lid;
            }

            // Include both account anchors for companion writes: recovery
            // must not publish new trust while this iteration retains old
            // session material. Use the send path's order for the whole set.
            let mut keys = vec![
                wacore::types::jid::adv_account_jid(from),
                wacore::types::jid::adv_account_jid(to),
                pn_jid.clone(),
                lid_jid.clone(),
            ];
            keys.sort_unstable_by(wacore::types::jid::cmp_for_lock_order);
            keys.dedup_by(|a, b| wacore::types::jid::cmp_for_lock_order(a, b).is_eq());
            let _guards = self.session_guards_for(&keys).await;
            // Receive acquires account anchors before the selected scoped
            // ratchet. Keep that order, then order both alias ratchets alike
            // in either migration direction. Primary decrypts hold only these
            // scoped mutexes, so ordinary account guards cannot replace them.
            let mut scoped_guards = Vec::new();
            if status_scope {
                let mut addresses = vec![&pn_proto, &lid_proto];
                addresses.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
                addresses.dedup_by(|a, b| a.as_str() == b.as_str());
                for address in addresses {
                    let mutex = self.session_lock_for(address.as_str()).await;
                    scoped_guards.push(mutex.lock_arc().await);
                }
            }

            // Session -> mapping is publication's lock order. Hold ownership
            // through both the session and identity transfer, not just device0.
            let mapping_guard = if discovery || device_id == 0 {
                Some(self.lid_pn_cache.lock_mutation().await)
            } else {
                None
            };
            if discovery {
                // Empty source slots cannot transfer state. Probe without a
                // checkout before paying durable ownership I/O; read errors
                // fall through to the existing conservative migration path.
                if matches!(
                    self.signal_cache.has_session(&pn_proto, backend).await,
                    Ok(false)
                ) && matches!(
                    self.signal_cache.get_identity(&pn_proto, backend).await,
                    Ok(None)
                ) {
                    continue;
                }
                let Some(mapping_guard) = mapping_guard.as_ref() else {
                    return MigrationSweep {
                        outcome,
                        end: MigrationSweepEnd::Incomplete,
                    };
                };
                let current = self
                    .discovery_pair_is_current_guarded(&from.user, &to.user, mapping_guard)
                    .await;
                match current {
                    Ok(true) => {}
                    Ok(false) => {
                        return MigrationSweep {
                            outcome,
                            end: MigrationSweepEnd::Superseded,
                        };
                    }
                    Err(error) => {
                        warn!(
                            "Skipping discovery migration after ownership lookup failure: {error:#}"
                        );
                        return MigrationSweep {
                            outcome,
                            end: MigrationSweepEnd::Incomplete,
                        };
                    }
                }
                if !self.cold_lid_scope_valid(scope) {
                    return MigrationSweep {
                        outcome,
                        end: MigrationSweepEnd::Incomplete,
                    };
                }
            }

            // PN wins on conflict — mirrors whatsmeow's `MigratePNToLID`
            // (`ON CONFLICT DO UPDATE SET session=excluded.session`).
            match self.signal_cache.checkout_session(&pn_proto, backend).await {
                Ok((Some(session), checkout)) => {
                    // One sessions-lock acquisition moves the session.
                    // Admission runs inside that lock and its snapshot
                    // guard is held through the move, so retirement
                    // during the wait restores the donor checkout
                    // untouched and a paired publication cannot land
                    // between the scope check and the mutation.
                    let applied = self
                        .signal_cache
                        .move_checked_out_session_guarded(
                            &pn_proto,
                            &lid_proto,
                            session,
                            checkout,
                            || self.cold_lid_scope_admission(scope),
                        )
                        .await;
                    if !applied {
                        return MigrationSweep {
                            outcome,
                            end: MigrationSweepEnd::Incomplete,
                        };
                    }
                    outcome.total += 1;
                    outcome.migrated += 1;
                    info!(
                        "Migrated session {} -> {} (PN wins on conflict)",
                        pn_jid.observe(),
                        lid_jid.observe()
                    );
                }
                Ok((None, checkout)) => {
                    self.signal_cache
                        .cancel_session_checkout(&pn_proto, checkout);
                }
                Err(error) => {
                    outcome.total += 1;
                    outcome.skipped += 1;
                    warn!(
                        "Skipping session migration for {}: {error:?}",
                        pn_jid.observe()
                    );
                }
            }

            let known_primary_alias = device_id == 0
                && from.server.is_pn_family()
                && to.server.is_lid_family()
                && (discovery
                    || (self
                        .lid_pn_cache
                        .get_current_lid(&from.user)
                        .await
                        .as_deref()
                        == Some(to.user.as_str())
                        && self
                            .lid_pn_cache
                            .get_phone_number(&to.user)
                            .await
                            .as_deref()
                            == Some(from.user.as_str())));

            // Identity uses LID-wins (the inverse of session). For the same
            // physical device the identity_key is stable across PN/LID, so
            // either policy yields the same bytes in the steady state. The
            // asymmetry only matters if the peer re-paired between our PN
            // and LID identity captures — in that case the fresher LID
            // identity is on the namespace we're migrating *to*, and PN's
            // stale value should not clobber it.
            //
            // Match the LID lookup result explicitly so a transient read
            // failure isn't collapsed with `Ok(None)` and used as license
            // to overwrite a potentially-valid LID identity.
            match self
                .migrate_identity_key_step(
                    (&pn_proto, &lid_proto),
                    (&pn_jid, &lid_jid),
                    backend,
                    known_primary_alias,
                    scope,
                )
                .await
            {
                IdentityMigrationStep::Migrated => outcome.migrated_identities += 1,
                IdentityMigrationStep::Discarded => outcome.discarded_identities += 1,
                IdentityMigrationStep::Skipped => outcome.skipped_identities += 1,
                IdentityMigrationStep::Absent => {}
                IdentityMigrationStep::NotApplied => {
                    return MigrationSweep {
                        outcome,
                        end: MigrationSweepEnd::Incomplete,
                    };
                }
            }
        }

        MigrationSweep {
            outcome,
            end: MigrationSweepEnd::Finished,
        }
    }

    /// Look up the LID↔phone mapping for a JID. Cache-aside: falls back to
    /// the backend on cache miss so mappings survive cache eviction and any
    /// backend implementation gets the fallback without warm-up.
    ///
    /// Backend errors are propagated — callers can distinguish "no mapping"
    /// (`Ok(None)`) from "lookup failed" (`Err(_)`).
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.get_lid_pn_entry", level = "trace", skip_all, fields(peer = %jid.observe()), err(Debug)))]
    pub async fn get_lid_pn_entry(
        &self,
        jid: &Jid,
    ) -> wacore::store::error::Result<Option<LidPnEntry>> {
        let is_lid = if jid.server.is_lid_family() {
            true
        } else if jid.server.is_pn_family() {
            false
        } else {
            return Ok(None);
        };

        self.get_lid_pn_entry_by_user(&jid.user, is_lid).await
    }

    #[inline(never)]
    pub(crate) fn known_history_recipient_alias<'a>(
        &'a self,
        jid: &'a Jid,
    ) -> wacore::runtime::BoxFuture<'a, Option<Jid>> {
        Box::pin(async move {
            use wacore_binary::Server;

            let is_lid = match jid.server {
                Server::Lid | Server::HostedLid => true,
                Server::Pn | Server::Hosted => false,
                _ => return None,
            };
            let guard = self.lid_pn_cache.lock_mutation().await;
            let backend = self.persistence_manager.backend();
            let cached = if is_lid {
                self.lid_pn_cache.get_entry_by_lid(&jid.user).await
            } else {
                self.lid_pn_cache.get_entry_by_phone(&jid.user).await
            };
            // Historical reverse rows must not seed a cold forward cache.
            let entry = match cached {
                Some(entry) => entry,
                None if is_lid => mapping_to_entry(backend.get_lid_mapping(&jid.user).await.ok()??),
                None => mapping_to_entry(backend.get_pn_mapping(&jid.user).await.ok()??),
            };
            if !self
                .mapping_pair_is_current_guarded(&entry.phone_number, &entry.lid, true, &guard)
                .await
                .ok()?
            {
                return None;
            }
            let mut alias = jid.clone();
            let hosted = matches!(jid.server, Server::Hosted | Server::HostedLid);
            if is_lid {
                alias.user = entry.phone_number.as_ref().into();
                alias.server = Server::Pn.with_hosting(hosted);
            } else {
                alias.user = entry.lid.as_ref().into();
                alias.server = Server::Lid.with_hosting(hosted);
            }
            Some(alias)
        })
    }

    pub(crate) async fn get_lid_pn_entry_by_user(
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

        let Some(mapping) = mapping else {
            return Ok(None);
        };

        // A mapping learned while the backend read was in flight is newer
        // than the row it returned; never hand the stale row back (a DM
        // would address the retired LID) or let it overwrite the cache.
        if let Some(entry) = self.lid_pn_cache.get_entry(user, is_lid).await {
            return Ok(Some(entry));
        }

        let entry = mapping_to_entry(mapping);
        self.lid_pn_cache.add(&entry).await;
        // `add` keeps a newer PN row over this one; return what the cache
        // now holds for the queried direction, not the row just read.
        // The pair stays unpersisted in cache, so a later resume runs
        // its migration instead of treating hydration as completion.
        let current = self.lid_pn_cache.get_entry(user, is_lid).await;
        Ok(Some(current.unwrap_or(entry)))
    }

    /// Whether two user JIDs identify the same account, ignoring device
    /// suffixes and resolving PN/LID aliases through the canonical mapping
    /// cache-aside path. Hosted namespaces belong to their corresponding PN or
    /// LID family; unrelated namespaces only match exactly.
    pub(crate) async fn jids_share_user_identity(
        &self,
        left: &Jid,
        right: &Jid,
    ) -> wacore::store::error::Result<bool> {
        if left.is_same_chat_as(right) {
            return Ok(true);
        }

        let same_user_and_integrator =
            left.user == right.user && left.integrator == right.integrator;
        if same_user_and_integrator
            && ((left.server.is_pn_family() && right.server.is_pn_family())
                || (left.server.is_lid_family() && right.server.is_lid_family()))
        {
            return Ok(true);
        }

        let (lid, pn) = if left.server.is_lid_family() && right.server.is_pn_family() {
            (left, right)
        } else if right.server.is_lid_family() && left.server.is_pn_family() {
            (right, left)
        } else {
            return Ok(false);
        };
        if lid.integrator != pn.integrator {
            return Ok(false);
        }

        Ok(self
            .get_lid_pn_entry_by_user(&lid.user, true)
            .await?
            .is_some_and(|mapping| {
                &*mapping.lid == lid.user.as_str() && &*mapping.phone_number == pn.user.as_str()
            }))
    }

    /// Resolve any user JID to its bare LID form, or `None` when no LID is
    /// available. Mirrors WA Web's `WAWebLidMigrationUtils.toUserLid`: LID
    /// passes through, PN goes through the cache-aside mapping, anything
    /// else and any lookup failure returns `None`.
    ///
    /// Used by `send_status_message` to replicate WA Web's
    /// `compactMap(list, toUserLid)` skip-on-unresolvable semantics.
    pub(crate) async fn resolve_recipient_to_lid(&self, jid: &Jid) -> Option<Jid> {
        if jid.is_lid() {
            return Some(jid.to_non_ad());
        }
        if !jid.is_pn() {
            return None;
        }
        match self.get_lid_pn_entry(jid).await {
            Ok(Some(entry)) => Some(Jid::new(&*entry.lid, wacore_binary::Server::Lid)),
            Ok(None) => None,
            Err(e) => {
                log::warn!(
                    "resolve_recipient_to_lid: LID lookup for {} failed: {:?}",
                    jid.observe(),
                    e
                );
                None
            }
        }
    }

    /// Phone number a `refresh_lid` resolves under, or `None`: the server
    /// resolves from the PN side (WA Web `toPn`), and an unmapped peer has
    /// nothing stale to correct. PN namespace is carried, not flattened:
    /// usync treats `Hosted`/`Pn` as distinct identities.
    async fn refresh_lid_target(&self, peer: &Jid) -> Option<Jid> {
        use wacore_binary::Server;
        let bare = peer.to_non_ad();
        if bare.server.is_pn_family() {
            return Some(bare);
        }
        let pn_server = match bare.server {
            Server::Lid => Server::Pn,
            Server::HostedLid => Server::Hosted,
            _ => return None,
        };
        let user = self.lid_pn_cache.get_phone_number(&bare.user).await?;
        Some(Jid::new(user, pn_server))
    }

    /// Re-ask the server for a peer's LID after it flagged ours as stale.
    ///
    /// Goes through the same authoritative re-resolve an observational conflict
    /// uses ([`RecordOutcome::NeedsUsync`]), which asks for `<lid>` and nothing
    /// else. WA Web fires its contact-sync job here, but pins the two knobs that
    /// matter -- `mode: "query"` and `shouldSyncDevice: false` -- and
    /// [`LidQuerySpec`] is what carries those; the contact query would also
    /// request `<contact>` and `<business>`, whose result-level errors reject
    /// the whole response, so an unrelated failure would discard a mapping the
    /// server did return.
    ///
    /// One query per identity at a time, scoped to the connection that started
    /// it. A burst of sends to a stale peer is acked one message at a time and
    /// every ack repeats the flag, so the second onward would otherwise
    /// duplicate a query already in flight.
    ///
    /// The generation is what keeps that from becoming a suppression bug.
    /// Teardown does not await these detached tasks, so a refresh can still be
    /// parked on a dead socket's IQ while the next connection is already acking.
    /// Keyed on the number alone, that new ack would be dropped as a duplicate
    /// of a query that is about to fail, and nothing would refresh the mapping
    /// until some later ack happened to repeat the flag. Keyed by generation
    /// the new refresh is a different reservation, so it proceeds, and the old
    /// task can only ever release its own.
    pub(crate) async fn refresh_lid_mapping_for(&self, peer: Jid) {
        let Some(pn) = self.refresh_lid_target(&peer).await else {
            debug!(
                "refresh_lid: no phone number to refresh {} under",
                peer.observe()
            );
            return;
        };

        let key = (
            self.connection_generation.load(Ordering::SeqCst),
            pn.to_string(),
        );
        if !self
            .pending_lid_refreshes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.clone())
        {
            return;
        }
        let pending = Arc::clone(&self.pending_lid_refreshes);
        let _guard = scopeguard::guard((), move |()| {
            let mut pending = pending.lock().unwrap_or_else(|p| p.into_inner());
            pending.remove(&key);
            super::release_after_burst(&mut pending);
        });

        // Persists through `add_lid_pn_mapping`, so a corrected pair is durable
        // before the next send resolves an address from it. A failed query
        // leaves the mapping exactly as stale as it was: nothing to roll back,
        // and nothing to retry more cheaply than the next ack carrying the flag.
        self.reconcile_lid_mappings_via_usync(vec![pn]).await;
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::lid_pn_cache::LearningSource;
    use crate::test_utils::{create_test_client, create_test_client_with_backend};
    use std::sync::Arc;
    use wacore::store::in_memory::InMemoryBackend;
    use wacore::store::traits::SignalStore;
    use wacore_binary::Server;

    #[tokio::test]
    async fn adv_review_round2_mapping_ack_orders_mutation_without_blocking_cached_lookup() {
        use crate::store::release::tests::ProbeBackend;
        use crate::test_utils::create_iq_test_client_with_backend;
        use std::time::Duration;
        for fail_after_ack in [false, true] {
            let (mut probe, _) = ProbeBackend::new();
            let raw = probe.backend.clone();
            let (release, gate) = async_channel::unbounded();
            let (entered, arrived) = async_channel::unbounded();
            probe.gate_method = "after:put_lid_mappings";
            probe.gate = Some(gate);
            probe.entered = Some(entered);
            if fail_after_ack {
                probe.fail_after_method = Some("put_lid_mappings");
            }
            let (client, _) = create_iq_test_client_with_backend(Arc::new(probe)).await;
            let phone = "12025550174";
            let lid = "100000000000274";
            client
                .learn_lid_pn_mapping_fast(
                    "100000000000275",
                    "12025550175",
                    LearningSource::Other,
                    true,
                )
                .await;
            raw.store_received_tc_token(
                phone,
                &wacore::types::byte_roles::TcToken::from_vec(b"synthetic-ack-token".to_vec()),
                client.runtime.wall_time_secs(),
            )
            .await
            .unwrap();
            let write = {
                let client = client.clone();
                tokio::spawn(async move {
                    client
                        .add_lid_pn_mappings(
                            vec![(lid.into(), phone.into())],
                            LearningSource::Usync,
                        )
                        .await
                })
            };
            tokio::time::timeout(Duration::from_secs(5), arrived.recv())
                .await
                .unwrap()
                .unwrap();
            let mut mutation = Box::pin(client.lid_pn_cache.lock_mutation());
            assert!(futures::poll!(mutation.as_mut()).is_pending());
            assert_eq!(
                tokio::time::timeout(
                    Duration::from_secs(1),
                    client.lid_pn_cache.get_current_lid("12025550175")
                )
                .await
                .unwrap()
                .as_deref(),
                Some("100000000000275")
            );
            assert!(!client.lid_pn_cache.is_persisted(phone, lid).await);
            release.send(()).await.unwrap();
            let guard = tokio::time::timeout(Duration::from_secs(5), mutation)
                .await
                .unwrap();
            drop(guard);
            let result = tokio::time::timeout(Duration::from_secs(5), write)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.is_err(), fail_after_ack);
            if let Err(error) = &result {
                assert!(matches!(error, MappingLearningError::StoreBatch(_)));
                assert!(std::error::Error::source(error).is_some());
            }
            assert_eq!(
                client.lid_pn_cache.is_persisted(phone, lid).await,
                !fail_after_ack
            );
            assert_eq!(
                client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
                Some(lid)
            );
            assert!(raw.get_lid_mapping(lid).await.unwrap().is_some());
            assert_eq!(
                raw.get_tc_token(phone).await.unwrap().is_some(),
                fail_after_ack
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn adv_review_round2_cancelled_public_batch_still_migrates_the_received_token() {
        use crate::store::release::tests::ProbeBackend;
        use crate::test_utils::create_iq_test_client_with_backend;
        use std::time::Duration;
        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let (release, gate) = async_channel::unbounded();
        let (entered, arrived) = async_channel::unbounded();
        probe.gate_method = "after:put_lid_mappings";
        probe.gate = Some(gate);
        probe.entered = Some(entered);
        let (client, _) = create_iq_test_client_with_backend(Arc::new(probe)).await;
        let phone = "12025550163";
        let lid = "100000000000263";
        let token =
            wacore::types::byte_roles::TcToken::from_vec(b"synthetic-cancelled-migration".to_vec());
        raw.store_received_tc_token(phone, &token, client.runtime.wall_time_secs())
            .await
            .unwrap();
        let caller = {
            let client = client.clone();
            tokio::spawn(async move {
                client
                    .add_lid_pn_mappings(vec![(lid.into(), phone.into())], LearningSource::Usync)
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), arrived.recv())
            .await
            .unwrap()
            .unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        release.send(()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(entry) = raw.get_tc_token(lid).await.unwrap() {
                    assert_eq!(entry.token, token);
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelling a durable caller must not discard its migration batch");
        assert!(raw.get_tc_token(phone).await.unwrap().is_none());
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn adv_review_round2_single_public_mapping_migrates_the_received_token() {
        let client = create_test_client().await;
        let phone = "12025550164";
        let lid = "100000000000264";
        let token =
            wacore::types::byte_roles::TcToken::from_vec(b"synthetic-single-migration".to_vec());
        client
            .persistence_manager
            .backend()
            .store_received_tc_token(phone, &token, client.runtime.wall_time_secs())
            .await
            .unwrap();
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert_eq!(
            client.lookup_tc_token_for_jid(&Jid::lid(lid)).await,
            Some(token.clone())
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn adv_review_round2_token_repair_write_failure_retains_the_pn_row() {
        use crate::store::release::tests::ProbeBackend;
        use crate::test_utils::create_iq_test_client_with_backend;
        use std::sync::atomic::AtomicBool;
        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let failing = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("store_received_tc_token", failing.clone()));
        let (client, _) = create_iq_test_client_with_backend(Arc::new(probe)).await;
        let phone = "12025550176";
        let lid = "100000000000276";
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        raw.store_received_tc_token(
            phone,
            &wacore::types::byte_roles::TcToken::from_vec(b"synthetic-repair-error".to_vec()),
            client.runtime.wall_time_secs(),
        )
        .await
        .unwrap();
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert!(raw.get_tc_token(phone).await.unwrap().is_some());
        assert!(raw.get_tc_token(lid).await.unwrap().is_none());
        failing.store(false, Ordering::Relaxed);
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert!(raw.get_tc_token(phone).await.unwrap().is_none());
        assert_eq!(
            raw.get_tc_token(lid).await.unwrap().unwrap().token,
            wacore::types::byte_roles::TcToken::from_vec(b"synthetic-repair-error".to_vec())
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn adv_review_round2_cancelled_token_repair_keeps_ownership_through_ack() {
        use crate::store::release::tests::ProbeBackend;
        use crate::test_utils::create_iq_test_client_with_backend;
        use std::time::Duration;
        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let (release, gate) = async_channel::unbounded();
        let (entered, arrived) = async_channel::unbounded();
        probe.gate_method = "after:store_received_tc_token";
        probe.gate = Some(gate);
        probe.entered = Some(entered);
        let (client, _) = create_iq_test_client_with_backend(Arc::new(probe)).await;
        let phone = "12025550177";
        let lid = "100000000000277";
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        raw.store_received_tc_token(
            phone,
            &wacore::types::byte_roles::TcToken::from_vec(b"synthetic-repair-cancel".to_vec()),
            client.runtime.wall_time_secs(),
        )
        .await
        .unwrap();
        let repair = {
            let client = client.clone();
            tokio::spawn(async move {
                client
                    .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), arrived.recv())
            .await
            .unwrap()
            .unwrap();
        repair.abort();
        assert!(repair.await.unwrap_err().is_cancelled());
        assert!(raw.get_tc_token(lid).await.unwrap().is_some());
        assert!(raw.get_tc_token(phone).await.unwrap().is_some());
        assert!(client.lid_pn_cache.try_lock_mutation().is_none());
        release.send(()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while raw.get_tc_token(phone).await.unwrap().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            raw.get_tc_token(lid).await.unwrap().unwrap().token,
            wacore::types::byte_roles::TcToken::from_vec(b"synthetic-repair-cancel".to_vec())
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn adv_review_round2_durable_pair_repairs_only_its_current_token() {
        for single in [true, false] {
            for case in ["missing", "newer_lid", "expired_pn", "different_owner"] {
                let client = create_test_client().await;
                let phone = "12025550172";
                let lid = "100000000000272";
                client
                    .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
                    .await
                    .unwrap();
                let backend = client.persistence_manager.backend();
                let now = client.runtime.wall_time_secs();
                backend
                    .store_received_tc_token(
                        phone,
                        &wacore::types::byte_roles::TcToken::from_vec(
                            b"synthetic-legacy-pn".to_vec(),
                        ),
                        if case == "expired_pn" { 1 } else { now - 30 },
                    )
                    .await
                    .unwrap();
                if case == "newer_lid" {
                    backend
                        .store_received_tc_token(
                            lid,
                            &wacore::types::byte_roles::TcToken::from_vec(
                                b"synthetic-newer-lid".to_vec(),
                            ),
                            now,
                        )
                        .await
                        .unwrap();
                }
                if case == "different_owner" {
                    client
                        .learn_lid_pn_mapping_fast(lid, "12025550173", LearningSource::Usync, true)
                        .await;
                    client.migrate_tc_token_on_lid_discovery(phone, lid).await;
                    assert!(backend.get_tc_token(lid).await.unwrap().is_none());
                    assert!(backend.get_tc_token(phone).await.unwrap().is_some());
                } else {
                    if single {
                        client
                            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
                            .await
                            .unwrap();
                    } else {
                        assert_eq!(
                            client
                                .add_lid_pn_mappings(
                                    vec![(lid.into(), phone.into())],
                                    LearningSource::Usync
                                )
                                .await
                                .unwrap(),
                            0
                        );
                    }
                    let expected = match case {
                        "expired_pn" => None,
                        "newer_lid" => Some(wacore::types::byte_roles::TcToken::from_vec(
                            b"synthetic-newer-lid".to_vec(),
                        )),
                        _ => Some(wacore::types::byte_roles::TcToken::from_vec(
                            b"synthetic-legacy-pn".to_vec(),
                        )),
                    };
                    assert_eq!(
                        client.lookup_tc_token_for_jid(&Jid::lid(lid)).await,
                        expected
                    );
                    assert!(backend.get_tc_token(phone).await.unwrap().is_none());
                }
                client.signal_shutdown_sync();
            }
        }
    }

    #[cfg(feature = "bench-harness")]
    async fn startup_snapshot_preserves_usync(delayed: bool) {
        use crate::store::release::tests::ProbeBackend;
        use wacore::store::traits::ProtocolStore;

        let lid = "100000001";
        let old_pn = "12025550112";
        let new_pn = "12025550111";
        let (mut backend, _dropped) = ProbeBackend::new();
        backend
            .backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: old_pn.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: LearningSource::Other.as_str().into(),
            })
            .await
            .unwrap();
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        backend.gate_method = "after:get_all_lid_mappings";
        backend.gate = Some(parked);
        backend.entered = Some(entered);
        let backend = Arc::new(backend);
        let client = create_test_client_with_backend(backend.clone()).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), entry.recv())
            .await
            .unwrap()
            .unwrap();

        let update = client.add_lid_pn_mapping(lid, new_pn, LearningSource::Usync);
        tokio::pin!(update);
        // The backend has captured the old row but has not returned it.
        // Poll the live writer while that snapshot is parked, without sleeps.
        let completed = delayed
            && match futures::poll!(update.as_mut()) {
                std::task::Poll::Ready(result) => {
                    result.unwrap();
                    true
                }
                std::task::Poll::Pending => false,
            };
        unpark.send(()).await.unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.bench_startup.wait(),
        )
        .await
        .unwrap();
        if !delayed {
            assert_eq!(
                client.lid_pn_cache.get_phone_number(lid).await.as_deref(),
                Some(old_pn)
            );
        }
        if !completed {
            update.await.unwrap();
        }

        assert_eq!(
            client.lid_pn_cache.get_phone_number(lid).await.as_deref(),
            Some(new_pn)
        );
        assert_eq!(
            client.lid_pn_cache.get_current_lid(new_pn).await.as_deref(),
            Some(lid)
        );
        assert_eq!(
            backend
                .get_lid_mapping(lid)
                .await
                .unwrap()
                .unwrap()
                .phone_number,
            new_pn
        );
    }

    #[cfg(feature = "bench-harness")]
    #[tokio::test]
    async fn delayed_startup_snapshot_preserves_usync() {
        startup_snapshot_preserves_usync(true).await;
    }

    #[cfg(feature = "bench-harness")]
    #[tokio::test]
    async fn startup_snapshot_before_usync_control() {
        startup_snapshot_preserves_usync(false).await;
    }

    #[tokio::test]
    async fn lid_pn_batch_preserves_observation_order_after_phone_deduplication() {
        let client = create_test_client().await;
        let mappings: Vec<_> = (1..=32)
            .map(|n| (format!("100000{n:03}"), format!("1202555{n:04}")))
            .collect();
        let outcome = client
            .record_lid_pn_batch_in_memory(mappings.clone(), LearningSource::Other)
            .await;
        let observed: Vec<_> = outcome
            .entries
            .iter()
            .map(|e| (e.lid.to_string(), e.phone_number.to_string()))
            .collect();
        assert_eq!(observed, mappings);
    }

    #[tokio::test]
    async fn lid_pn_batch_does_not_replace_the_first_observation_of_a_lid() {
        let client = create_test_client().await;
        let outcome = client
            .record_lid_pn_batch_in_memory(
                vec![
                    ("100000001".into(), "12025550111".into()),
                    ("100000001".into(), "12025550112".into()),
                ],
                LearningSource::Other,
            )
            .await;
        assert_eq!(outcome.entries[0].phone_number.as_ref(), "12025550111");
        assert_eq!(outcome.usync_phones, ["12025550112"]);
    }

    /// Fixture: test client with one cached peer LID-PN mapping.
    async fn client_with_peer_mapping() -> (Arc<Client>, &'static str, &'static str) {
        let client = create_test_client().await;
        let pn = "5511987650001";
        let lid = "111000011112222";
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::PeerPnMessage)
            .await
            .unwrap();
        (client, pn, lid)
    }

    // ── WA Web `createLidPnMappings` switch(learningSource) parity ─────────

    /// Every non-default `LearningSource`, for the pure decision table below.
    const ALL_SOURCES: [LearningSource; 11] = [
        LearningSource::Usync,
        LearningSource::PeerPnMessage,
        LearningSource::PeerLidMessage,
        LearningSource::RecipientLatestLid,
        LearningSource::MigrationSyncLatest,
        LearningSource::MigrationSyncOld,
        LearningSource::BlocklistActive,
        LearningSource::BlocklistInactive,
        LearningSource::Pairing,
        LearningSource::DeviceNotification,
        LearningSource::Other,
    ];

    /// Pure decision table for [`lid_pn_write_policy`], mirroring WA Web's
    /// `createLidPnMappings` `switch (learningSource)`. Columns are
    /// `(lid_unseen, exact)`; `exact` implies the LID is already seen, so
    /// `(true, true)` is unreachable.
    #[test]
    fn test_lid_pn_write_policy_switch_matrix() {
        // Brand-new LID: every source writes it, none needs a re-query.
        for src in ALL_SOURCES {
            assert_eq!(
                lid_pn_write_policy(src, true, false),
                (true, false),
                "a brand-new LID must always be written, never re-queried ({src:?})"
            );
        }

        // Exact match already cached: no source rewrites, none re-queries.
        for src in ALL_SOURCES {
            assert_eq!(
                lid_pn_write_policy(src, false, true),
                (false, false),
                "an exact match is a no-op ({src:?})"
            );
        }

        // Known-LID conflict (WA Web `C`): directed sources overwrite;
        // observational sources refuse and request a live re-resolve.
        let directed = [
            LearningSource::Usync,
            LearningSource::RecipientLatestLid,
            LearningSource::MigrationSyncLatest,
            LearningSource::MigrationSyncOld,
            LearningSource::BlocklistActive,
            LearningSource::BlocklistInactive,
        ];
        for src in directed {
            assert_eq!(
                lid_pn_write_policy(src, false, false),
                (true, false),
                "a directed source overwrites a conflicting known LID ({src:?})"
            );
        }
        for src in [
            LearningSource::PeerPnMessage,
            LearningSource::PeerLidMessage,
        ] {
            assert_eq!(lid_pn_write_policy(src, false, false), (false, false));
        }
        for src in [
            LearningSource::Other,
            LearningSource::Pairing,
            LearningSource::DeviceNotification,
        ] {
            assert_eq!(
                lid_pn_write_policy(src, false, false),
                (false, true),
                "an observational source must not clobber; it re-queries ({src:?})"
            );
        }
    }

    #[test]
    fn test_is_stale_source() {
        assert!(is_stale_source(LearningSource::MigrationSyncOld));
        assert!(is_stale_source(LearningSource::BlocklistInactive));
        // Every other source must be non-stale. Iterates ALL_SOURCES, which
        // `all_sources_is_exhaustive` keeps in step with the enum.
        for src in ALL_SOURCES {
            if matches!(
                src,
                LearningSource::MigrationSyncOld | LearningSource::BlocklistInactive
            ) {
                continue;
            }
            assert!(!is_stale_source(src), "{src:?} is not stale");
        }
    }

    /// Keeps `ALL_SOURCES` (a hand-written array the policy tests iterate) in
    /// sync with the enum: the wildcard-free match below fails to compile when
    /// a `LearningSource` variant is added, and its arm count is asserted equal
    /// to `ALL_SOURCES.len()`, so a new variant must be appended to both.
    #[test]
    fn all_sources_is_exhaustive() {
        fn arm_count(s: LearningSource) -> usize {
            // Wildcard-free on purpose — a new variant breaks compilation here.
            match s {
                LearningSource::Usync
                | LearningSource::PeerPnMessage
                | LearningSource::PeerLidMessage
                | LearningSource::RecipientLatestLid
                | LearningSource::MigrationSyncLatest
                | LearningSource::MigrationSyncOld
                | LearningSource::BlocklistActive
                | LearningSource::BlocklistInactive
                | LearningSource::Pairing
                | LearningSource::DeviceNotification
                | LearningSource::Other => 11,
            }
        }
        assert_eq!(
            ALL_SOURCES.len(),
            arm_count(LearningSource::Other),
            "add the new LearningSource variant to ALL_SOURCES (and the match above)"
        );
        // Reject duplicates: a repeated entry could pad the length back to the
        // arm count while a variant is silently missing.
        for (idx, src) in ALL_SOURCES.iter().enumerate() {
            assert!(
                !ALL_SOURCES[..idx].contains(src),
                "ALL_SOURCES contains duplicate {src:?}"
            );
        }
    }

    /// An observational source (`Other`, e.g. the history-sync seed) must not
    /// overwrite a live-learned LID for the same phone; it returns
    /// `NeedsUsync` and leaves the cache untouched.
    #[tokio::test]
    async fn test_record_observational_preserves_conflicting_known_lid() {
        let client = create_test_client().await;
        let phone = "5511900000001";
        let lid_live = "200000000000001";
        let lid_other = "200000000000002";
        client
            .add_lid_pn_mapping(lid_live, phone, LearningSource::Usync)
            .await
            .unwrap();
        // Make lid_other a *known* LID (mapped to some other phone).
        client
            .add_lid_pn_mapping(lid_other, "5511900000099", LearningSource::Usync)
            .await
            .unwrap();

        let outcome = client
            .record_lid_pn_in_memory(lid_other, phone, LearningSource::Other)
            .await;

        assert!(
            matches!(outcome, RecordOutcome::NeedsUsync),
            "observational conflict must request a usync, not clobber"
        );
        assert_eq!(
            client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
            Some(lid_live),
            "the live mapping must survive an observational conflict"
        );
    }

    /// A latest-LID source can replace an existing mapping.
    #[tokio::test]
    async fn test_record_directed_overwrites_conflicting_known_lid() {
        let client = create_test_client().await;
        let phone = "5511900000010";
        let lid_old = "200000000000010";
        let lid_new = "200000000000020";
        client
            .add_lid_pn_mapping(lid_old, phone, LearningSource::Usync)
            .await
            .unwrap();
        client
            .add_lid_pn_mapping(lid_new, "5511900000098", LearningSource::Usync)
            .await
            .unwrap();

        let outcome = client
            .record_lid_pn_in_memory(lid_new, phone, LearningSource::RecipientLatestLid)
            .await;

        assert!(matches!(
            outcome,
            RecordOutcome::Written {
                work: MigrationWork::None,
                ..
            }
        ));
        assert_eq!(
            client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
            Some(lid_new),
            "a directed source must overwrite a conflicting known LID"
        );
    }

    #[tokio::test]
    async fn peer_message_mapping_preserves_known_lid_conflicts() {
        for source in [
            LearningSource::PeerPnMessage,
            LearningSource::PeerLidMessage,
        ] {
            let client = create_test_client().await;
            let lid = "100000000000071";
            let pn = "15550000071";
            client
                .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
                .await
                .unwrap();
            let outcome = client
                .record_lid_pn_in_memory(lid, "15550000072", source)
                .await;
            assert!(matches!(outcome, RecordOutcome::Skipped));
            assert_eq!(
                client.lid_pn_cache.get_phone_number(lid).await.as_deref(),
                Some(pn)
            );
            assert!(
                client
                    .lid_pn_cache
                    .get_current_lid("15550000072")
                    .await
                    .is_none()
            );
            assert_eq!(
                client
                    .persistence_manager
                    .backend()
                    .get_lid_mapping(lid)
                    .await
                    .unwrap()
                    .unwrap()
                    .phone_number,
                pn
            );
        }
    }

    /// Even an observational source seeds a *brand-new* LID for an existing
    /// phone (WA Web `c` is true), overwriting the prior mapping.
    #[tokio::test]
    async fn test_record_observational_seeds_new_lid_over_existing() {
        let client = create_test_client().await;
        let phone = "5511900000030";
        let lid_old = "200000000000030";
        let lid_brand_new = "200000000000031";
        client
            .add_lid_pn_mapping(lid_old, phone, LearningSource::Usync)
            .await
            .unwrap();

        let outcome = client
            .record_lid_pn_in_memory(lid_brand_new, phone, LearningSource::Other)
            .await;

        assert!(matches!(outcome, RecordOutcome::Written { .. }));
        assert_eq!(
            client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
            Some(lid_brand_new),
            "a brand-new LID is seeded even by an observational source"
        );
    }

    /// An exact re-learn of a not-yet-durable pair retains the migration work
    /// until its retry successfully persists the mapping.
    #[tokio::test]
    async fn test_record_exact_match_preserves_pending_migration() {
        let client = create_test_client().await;
        let phone = "5511900000040";
        let lid = "200000000000040";
        // Cache-only seed (never persisted), so can_skip_relearn stays false.
        let _ = client
            .record_lid_pn_in_memory(lid, phone, LearningSource::Other)
            .await;

        let outcome = client
            .record_lid_pn_in_memory(lid, phone, LearningSource::Other)
            .await;

        assert!(
            matches!(
                outcome,
                RecordOutcome::Written {
                    work: MigrationWork::Full,
                    ..
                }
            ),
            "an exact re-learn must retain its pending migration"
        );
        assert_eq!(
            client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
            Some(lid)
        );
    }

    /// A failed batch persist leaves the pair cached but not durable. Retrying
    /// the same batch must retain its discovery migration instead of treating
    /// the cached pair as old.
    #[tokio::test]
    async fn test_record_batch_retry_preserves_pending_migration() {
        let client = create_test_client().await;
        let phone = "5511900000041";
        let lid = "200000000000041";
        let mapping = || vec![(lid.to_string(), phone.to_string())];

        let first = client
            .record_lid_pn_batch_in_memory(mapping(), LearningSource::Other)
            .await;
        assert_eq!(first.migration_work, vec![MigrationWork::Full]);

        // Do not persist `first`: this models the failed batch write.
        let retry = client
            .record_lid_pn_batch_in_memory(mapping(), LearningSource::Other)
            .await;
        assert_eq!(retry.migration_work, vec![MigrationWork::Full]);

        client
            .lid_pn_cache
            .mark_persisted(&Arc::from(phone), &Arc::from(lid))
            .await;
        let durable = client
            .record_lid_pn_batch_in_memory(mapping(), LearningSource::Other)
            .await;
        assert_eq!(durable.entries.len(), 1);
        assert_eq!(durable.migration_work, vec![MigrationWork::MigrationOnly]);
    }

    /// A transient type-read failure during registry migration must
    /// keep the pair retryable after the mapping itself persisted.
    #[tokio::test]
    async fn test_registry_migration_retries_after_type_read_failure() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("get_device_account_type", failing.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let phone = "5511900000080";
        let lid = "200000000000080";
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: phone.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();

        let pn_session =
            wacore::types::jid::JidExt::to_protocol_address(&Jid::pn(phone).with_device(7));
        let lid_session =
            wacore::types::jid::JidExt::to_protocol_address(&Jid::lid(lid).with_device(7));
        client
            .signal_cache
            .put_session(
                &pn_session,
                wacore::libsignal::protocol::SessionRecord::new_fresh(),
            )
            .await;
        client.flush_signal_cache_batch_safe().await.unwrap();
        backend
            .store_received_tc_token(
                phone,
                &wacore::types::byte_roles::TcToken::from_vec(b"test-token".to_vec()),
                100,
            )
            .await
            .unwrap();

        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert!(
            backend.get_devices(phone).await.unwrap().is_some(),
            "the failed type read leaves the PN row in place"
        );
        assert!(backend.get_devices(lid).await.unwrap().is_none());
        assert_eq!(
            backend
                .get_tc_token(lid)
                .await
                .unwrap()
                .expect("token must move despite the registry failure")
                .token,
            wacore::types::byte_roles::TcToken::from_vec(b"test-token".to_vec())
        );
        assert!(
            client
                .signal_cache
                .has_session(&pn_session, backend.as_ref())
                .await
                .unwrap()
        );
        assert!(
            !client
                .signal_cache
                .has_session(&lid_session, backend.as_ref())
                .await
                .unwrap(),
            "a failed registry move must not migrate Signal sessions"
        );

        failing.store(false, Ordering::SeqCst);
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert!(
            backend.get_devices(lid).await.unwrap().is_some(),
            "a same-pair observation after the failure must retry the registry move"
        );
        assert_eq!(
            backend.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert!(backend.get_devices(phone).await.unwrap().is_none());
        client.signal_shutdown_sync();
    }

    /// Pending status is pair-scoped: re-persisting keeps it until
    /// confirmation, and a stale completion for a superseded LID
    /// cannot clear the current pair's pending status.
    #[tokio::test]
    async fn test_registry_pending_status_is_pair_scoped() {
        use crate::lid_pn_cache::PersistedPairState;

        let client = create_test_client().await;
        let phone = "5511900000082";
        let lid_a = "200000000000082";
        let lid_b = "200000000000083";
        let _ = client
            .record_lid_pn_in_memory(lid_a, phone, LearningSource::Other)
            .await;
        let cache = &client.lid_pn_cache;
        cache
            .mark_persisted(&Arc::from(phone), &Arc::from(lid_a))
            .await;
        assert_eq!(
            cache.persisted_pair_state(phone, lid_a).await,
            PersistedPairState::Persisted
        );
        {
            let _guard = cache.lock_mutation().await;
            cache
                .transition_persisted_pair_state_guarded(
                    &_guard,
                    phone,
                    lid_a,
                    PersistedPairState::Persisted,
                    PersistedPairState::RegistryPending,
                )
                .await;
        }
        assert_eq!(
            cache.persisted_pair_state(phone, lid_a).await,
            PersistedPairState::RegistryPending
        );
        cache
            .mark_persisted(&Arc::from(phone), &Arc::from(lid_a))
            .await;
        assert_eq!(
            cache.persisted_pair_state(phone, lid_a).await,
            PersistedPairState::RegistryPending,
            "re-persisting keeps pending status until confirmed"
        );

        let entry_b = LidPnEntry::new(lid_b.to_string(), phone.to_string(), LearningSource::Usync);
        cache.add(&entry_b).await;
        cache
            .mark_persisted(&Arc::from(phone), &Arc::from(lid_b))
            .await;
        assert_eq!(
            cache.persisted_pair_state(phone, lid_a).await,
            PersistedPairState::Unpersisted
        );
        {
            let _guard = cache.lock_mutation().await;
            cache
                .transition_persisted_pair_state_guarded(
                    &_guard,
                    phone,
                    lid_b,
                    PersistedPairState::Persisted,
                    PersistedPairState::RegistryPending,
                )
                .await;
            cache
                .transition_persisted_pair_state_guarded(
                    &_guard,
                    phone,
                    lid_a,
                    PersistedPairState::RegistryPending,
                    PersistedPairState::Persisted,
                )
                .await;
        }
        assert_eq!(
            cache.persisted_pair_state(phone, lid_b).await,
            PersistedPairState::RegistryPending,
            "a stale completion must not clear the current pair"
        );
        {
            let _guard = cache.lock_mutation().await;
            cache
                .transition_persisted_pair_state_guarded(
                    &_guard,
                    phone,
                    lid_b,
                    PersistedPairState::RegistryPending,
                    PersistedPairState::Persisted,
                )
                .await;
        }
        assert_eq!(
            cache.persisted_pair_state(phone, lid_b).await,
            PersistedPairState::Persisted
        );
        client.signal_shutdown_sync();
    }

    /// A failed PN delete after the canonical write still leaves the
    /// registry move unfinished, so the pair stays retryable.
    #[tokio::test]
    async fn test_registry_migration_retries_after_pn_delete_failure() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("delete_devices", failing.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let phone = "5511900000081";
        let lid = "200000000000081";
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: phone.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();

        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert!(
            backend.get_devices(lid).await.unwrap().is_some(),
            "the canonical write landed before the failed delete"
        );
        assert!(
            backend.get_devices(phone).await.unwrap().is_some(),
            "the failed delete leaves the PN row behind"
        );

        failing.store(false, Ordering::SeqCst);
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert!(
            backend.get_devices(phone).await.unwrap().is_none(),
            "a same-pair observation must retry the unfinished delete"
        );
        assert_eq!(
            backend.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED)
        );
        client.signal_shutdown_sync();
    }

    /// An explicit same-pair relearn after simultaneous registry and
    /// token failures finishes both moves without repeating the
    /// completed session migration.
    #[tokio::test]
    async fn test_explicit_relearn_repairs_token_when_registry_pending() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing_registry = Arc::new(AtomicBool::new(true));
        let failing_token = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("get_device_account_type", failing_registry.clone()));
        probe.fail_before_method_2 = Some(("store_received_tc_token", failing_token.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let phone = "5511900000090";
        let lid = "200000000000090";
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: phone.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();
        backend
            .store_received_tc_token(
                phone,
                &wacore::types::byte_roles::TcToken::from_vec(b"tok-secret".to_vec()),
                100,
            )
            .await
            .unwrap();

        failing_token.store(true, Ordering::SeqCst);
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert!(backend.get_devices(phone).await.unwrap().is_some());
        assert!(backend.get_tc_token(lid).await.unwrap().is_none());

        failing_registry.store(false, Ordering::SeqCst);
        failing_token.store(false, Ordering::SeqCst);
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert!(backend.get_devices(phone).await.unwrap().is_none());
        let token = backend
            .get_tc_token(lid)
            .await
            .unwrap()
            .expect("the explicit relearn must repair the token");
        assert_eq!(token.token.as_slice(), b"tok-secret");
        client.signal_shutdown_sync();
    }

    /// After restart, a persisted mapping beside an unmoved PN roster
    /// reconciles to registry-pending instead of complete.
    #[tokio::test]
    async fn test_warm_up_reconciles_unmoved_pn_roster() {
        use crate::lid_pn_cache::PersistedPairState;
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::AtomicBool;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = ProbeBackend::new();
        let raw_backend = probe.backend.clone();
        probe.fail_before_method = Some(("get_device_account_type", failing.clone()));
        let (client1, _transport1) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let phone = "5511900000091";
        let lid = "200000000000091";
        let backend1 = client1.persistence_manager.backend();
        backend1
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: phone.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();
        client1
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        client1.signal_shutdown_sync();

        let (client2, _transport2) =
            crate::test_utils::create_iq_test_client_with_backend(raw_backend.clone()).await;
        // Startup warming runs detached; drive it to completion here
        // so the restarted state is deterministic.
        client2.warm_up_lid_pn_cache().await.unwrap();
        assert_eq!(
            client2.lid_pn_cache.persisted_pair_state(phone, lid).await,
            PersistedPairState::RegistryPending,
            "warm-up must reconcile the unmoved PN roster as pending"
        );
        client2
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        let backend2 = client2.persistence_manager.backend();
        assert!(backend2.get_devices(lid).await.unwrap().is_some());
        assert!(backend2.get_devices(phone).await.unwrap().is_none());
        assert_eq!(
            client2.lid_pn_cache.persisted_pair_state(phone, lid).await,
            PersistedPairState::Persisted
        );
        client2.signal_shutdown_sync();

        // Clean control: a fully moved pair warms as complete.
        let (client3, _transport3) =
            crate::test_utils::create_iq_test_client_with_backend(raw_backend.clone()).await;
        client3.warm_up_lid_pn_cache().await.unwrap();
        assert_eq!(
            client3.lid_pn_cache.persisted_pair_state(phone, lid).await,
            PersistedPairState::Persisted
        );
        assert!(client3.lid_pn_cache.can_skip_relearn(phone, lid).await);
        client3.signal_shutdown_sync();
    }

    /// A transient roster-read failure during warm-up must not
    /// recreate false completion: the pair stays retryable and a
    /// same-pair learn after recovery finishes the move.
    #[tokio::test]
    async fn test_warm_up_read_failure_keeps_pair_retryable() {
        use crate::lid_pn_cache::PersistedPairState;
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (probe, _dropped) = ProbeBackend::new();
        let raw_backend = probe.backend.clone();
        let (client1, _transport1) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let phone = "5511900000092";
        let lid = "200000000000092";
        let backend1 = client1.persistence_manager.backend();
        backend1
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: phone.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                wacore::store::traits::DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();
        // Persist the mapping row directly, leaving the PN roster
        // unmoved: a client learn would await the registry move here
        // and the retry below would prove nothing.
        backend1
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.to_string(),
                phone_number: phone.to_string(),
                created_at: 100,
                updated_at: 100,
                learning_source: "usync".to_string(),
            })
            .await
            .unwrap();
        client1.signal_shutdown_sync();

        let failing = Arc::new(AtomicBool::new(true));
        let (mut probe2, _dropped2) = ProbeBackend::new();
        probe2.backend = raw_backend.clone();
        probe2.fail_before_method = Some(("get_devices_batch", failing.clone()));
        let (client2, _transport2) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe2)).await;
        client2.warm_up_lid_pn_cache().await.unwrap();
        assert_eq!(
            client2.lid_pn_cache.persisted_pair_state(phone, lid).await,
            PersistedPairState::RegistryPending,
            "a failed reconciliation read must not look complete"
        );
        let backend2 = client2.persistence_manager.backend();
        assert!(
            backend2.get_devices(phone).await.unwrap().is_some(),
            "setup: the roster must start unmoved under PN"
        );
        assert!(
            backend2.get_devices(lid).await.unwrap().is_none(),
            "setup: no LID row may exist before the retry"
        );
        failing.store(false, Ordering::SeqCst);
        client2
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert!(
            backend2.get_devices(phone).await.unwrap().is_none(),
            "the retry must move the roster off PN"
        );
        assert_eq!(
            backend2.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED),
            "the retry must land the roster at LID with its original type"
        );
        assert_eq!(
            client2.lid_pn_cache.persisted_pair_state(phone, lid).await,
            PersistedPairState::Persisted,
            "the retry must complete the persisted marker"
        );
        client2.signal_shutdown_sync();
    }

    /// Cache store that parks the first armed `set`, so warm-up's
    /// install can be interleaved with a concurrent roster write.
    struct ParkFirstSetCache {
        rows: std::sync::Mutex<std::collections::HashMap<(String, String), Vec<u8>>>,
        armed: std::sync::atomic::AtomicBool,
        taken: std::sync::atomic::AtomicBool,
        entered: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
    }

    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl wacore::store::CacheStore for ParkFirstSetCache {
        async fn get(
            &self,
            namespace: &str,
            key: &str,
        ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .get(&(namespace.into(), key.into()))
                .cloned())
        }

        async fn set(
            &self,
            namespace: &str,
            key: &str,
            value: &[u8],
            _ttl: Option<std::time::Duration>,
        ) -> crate::cache_store::CacheResult<()> {
            use std::sync::atomic::Ordering;
            if self.armed.load(Ordering::Acquire) && !self.taken.swap(true, Ordering::AcqRel) {
                self.entered.send(()).await.unwrap();
                self.release.recv().await.unwrap();
            }
            self.rows
                .lock()
                .unwrap()
                .insert((namespace.into(), key.into()), value.to_vec());
            Ok(())
        }

        async fn delete(&self, namespace: &str, key: &str) -> crate::cache_store::CacheResult<()> {
            self.rows
                .lock()
                .unwrap()
                .remove(&(namespace.into(), key.into()));
            Ok(())
        }

        async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
            self.rows
                .lock()
                .unwrap()
                .retain(|(stored, _), _| stored != namespace);
            Ok(())
        }
    }

    /// Roster evidence read before warm-up's install goes stale when a
    /// concurrent writer recreates the PN roster while a custom-cache
    /// set is parked mid-install. Post-install revalidation must demote
    /// the pair back to registry-pending rather than leaving the
    /// falsely complete marker the stale evidence produced.
    #[tokio::test]
    async fn test_warm_up_revalidates_roster_evidence_after_install() {
        use crate::cache_config::{CacheConfig, CacheStores};
        use crate::lid_pn_cache::PersistedPairState;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let backend = crate::test_utils::create_test_backend().await;
        let phone = "5511900000093";
        let lid = "200000000000093";
        let (entered_tx, entered_rx) = async_channel::unbounded();
        let (release_tx, release_rx) = async_channel::bounded(1);
        let store = Arc::new(ParkFirstSetCache {
            rows: std::sync::Mutex::new(Default::default()),
            armed: AtomicBool::new(false),
            taken: AtomicBool::new(false),
            entered: entered_tx,
            release: release_rx,
        });
        let config = CacheConfig::default().with_cache_stores(CacheStores {
            lid_pn_cache: Some(store.clone()),
            ..Default::default()
        });
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_runtime_and_config(
                backend.clone(),
                Arc::new(crate::runtime_impl::TokioRuntime),
                config,
            )
            .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !client.lid_pn_cache.startup_finished_for_tests() {
                tokio::task::yield_now().await;
            }
            drop(client.lid_pn_cache.lock_mutation().await);
        })
        .await
        .unwrap();
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.to_string(),
                phone_number: phone.to_string(),
                created_at: 100,
                updated_at: 100,
                learning_source: "usync".to_string(),
            })
            .await
            .unwrap();
        client.warm_up_lid_pn_cache().await.unwrap();
        assert_eq!(
            client.lid_pn_cache.persisted_pair_state(phone, lid).await,
            PersistedPairState::Persisted,
            "setup: with no PN roster the pair warms complete"
        );

        store.armed.store(true, Ordering::Release);
        let warm = {
            let client = client.clone();
            tokio::spawn(async move { client.warm_up_lid_pn_cache().await })
        };
        tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("warm-up install must park in the armed cache set")
            .unwrap();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: phone.into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();
        release_tx.send(()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), warm)
            .await
            .expect("warm-up must finish after release")
            .unwrap()
            .unwrap();
        assert_eq!(
            client.lid_pn_cache.persisted_pair_state(phone, lid).await,
            PersistedPairState::RegistryPending,
            "roster evidence recreated during install must revalidate to pending"
        );
        client
            .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
            .await
            .unwrap();
        assert!(backend.get_devices(phone).await.unwrap().is_none());
        assert_eq!(
            backend.get_device_account_type(lid).await.unwrap(),
            Some(Type::HOSTED),
            "the pending retry must land the roster at LID with its type"
        );
        assert_eq!(
            client.lid_pn_cache.persisted_pair_state(phone, lid).await,
            PersistedPairState::Persisted
        );
        client.signal_shutdown_sync();
    }

    /// A stale source (`MigrationSyncOld`) writes, but with `created_at = 0`,
    /// so the cache's most-recent-wins keeps a fresher mapping for the phone.
    #[tokio::test]
    async fn test_stale_source_does_not_outrank_fresh_mapping() {
        let client = create_test_client().await;
        let phone = "5511900000050";
        let lid_fresh = "200000000000050";
        let lid_stale = "200000000000051";
        client
            .add_lid_pn_mapping(lid_fresh, phone, LearningSource::Usync)
            .await
            .unwrap();

        let outcome = client
            .record_lid_pn_in_memory(lid_stale, phone, LearningSource::MigrationSyncOld)
            .await;

        assert!(matches!(outcome, RecordOutcome::Written { .. }));
        assert_eq!(
            client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
            Some(lid_fresh),
            "a created_at=0 stale mapping must not outrank a fresh one"
        );
        // The reverse LID→phone direction is still recorded.
        assert_eq!(
            client
                .lid_pn_cache
                .get_phone_number(lid_stale)
                .await
                .as_deref(),
            Some(phone)
        );
    }

    /// A stale source still seeds into an empty cache (no fresher mapping to
    /// lose to).
    #[tokio::test]
    async fn test_stale_source_seeds_empty_cache() {
        let client = create_test_client().await;
        let phone = "5511900000060";
        let lid = "200000000000060";

        let outcome = client
            .record_lid_pn_in_memory(lid, phone, LearningSource::MigrationSyncOld)
            .await;

        assert!(matches!(
            outcome,
            RecordOutcome::Written {
                work: MigrationWork::Full,
                ..
            }
        ));
        assert_eq!(
            client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
            Some(lid)
        );
    }

    /// The batch recorder routes a conflicting observational pair to
    /// `usync_phones` while still writing the non-conflicting new pair.
    #[tokio::test]
    async fn test_record_batch_splits_written_and_usync() {
        let client = create_test_client().await;
        let phone_conflict = "5511900000070";
        let lid_live = "200000000000070";
        let lid_known = "200000000000071";
        let phone_fresh = "5511900000072";
        let lid_fresh = "200000000000073";
        client
            .add_lid_pn_mapping(lid_live, phone_conflict, LearningSource::Usync)
            .await
            .unwrap();
        client
            .add_lid_pn_mapping(lid_known, "5511900000079", LearningSource::Usync)
            .await
            .unwrap();

        let outcome = client
            .record_lid_pn_batch_in_memory(
                vec![
                    (lid_known.to_string(), phone_conflict.to_string()),
                    (lid_fresh.to_string(), phone_fresh.to_string()),
                ],
                LearningSource::Other,
            )
            .await;

        assert_eq!(outcome.usync_phones, vec![phone_conflict.to_string()]);
        assert_eq!(outcome.entries.len(), 1);
        assert_eq!(&*outcome.entries[0].phone_number, phone_fresh);
        assert_eq!(
            client
                .lid_pn_cache
                .get_current_lid(phone_conflict)
                .await
                .as_deref(),
            Some(lid_live),
            "the conflicting phone must keep its live LID"
        );
    }

    /// End-to-end through the public batch learn: an `Other` (history-sync)
    /// seed must not overwrite a live-learned LID for the same phone.
    #[tokio::test]
    async fn test_learn_batch_other_preserves_live_mapping() {
        let client = create_test_client().await;
        let phone = "5511900000080";
        let lid_live = "200000000000080";
        let lid_hist = "200000000000081";
        client
            .add_lid_pn_mapping(lid_live, phone, LearningSource::Usync)
            .await
            .unwrap();
        client
            .add_lid_pn_mapping(lid_hist, "5511900000089", LearningSource::Usync)
            .await
            .unwrap();

        client
            .learn_lid_pn_mappings_batch(
                vec![(lid_hist.to_string(), phone.to_string())],
                LearningSource::Other,
                false,
            )
            .await;

        assert_eq!(
            client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
            Some(lid_live),
            "a history-sync seed must not clobber the live mapping"
        );
    }

    #[tokio::test]
    async fn test_latch_lid_migrated_from_props() {
        let client: Arc<Client> = create_test_client().await;

        // Prop absent: nothing latched.
        client.latch_lid_migrated_observation(false).await;
        assert!(
            !client
                .persistence_manager
                .get_device_snapshot()
                .lid_migrated
        );

        // Prop observed on: persisted, and it outlives the prop disappearing
        // from a later fetch.
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                std::iter::once((
                    wacore::iq::abprops::web::LID_ONE_ON_ONE_MIGRATION_ENABLED.code,
                    "1".into(),
                )),
            )
            .await;
        let observed = client
            .ab_props()
            .snapshot()
            .await
            .is_enabled(wacore::iq::abprops::web::LID_ONE_ON_ONE_MIGRATION_ENABLED);
        client.ab_props().begin_generation(1).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                std::iter::empty(),
            )
            .await;
        client.latch_lid_migrated_observation(observed).await;
        assert!(
            client
                .persistence_manager
                .get_device_snapshot()
                .lid_migrated
        );
        assert!(client.is_lid_migrated().await);
    }

    #[tokio::test]
    async fn test_resolve_encryption_jid_pn_to_lid() {
        let client: Arc<Client> = create_test_client().await;
        let pn = "55999999999";
        let lid = "100000012345678";

        // Add mapping to cache
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::PeerPnMessage)
            .await
            .unwrap();

        let pn_jid = Jid::pn(pn);
        let resolved = client.resolve_encryption_jid(&pn_jid).await;

        assert_eq!(resolved.user, lid);
        assert_eq!(resolved.server, Server::Lid);
    }

    #[tokio::test]
    async fn test_resolve_encryption_jid_preserves_lid() {
        let client: Arc<Client> = create_test_client().await;
        let lid = "100000012345678";
        let lid_jid = Jid::lid(lid);

        let resolved = client.resolve_encryption_jid(&lid_jid).await;

        assert_eq!(resolved, lid_jid);
    }

    #[tokio::test]
    async fn test_resolve_encryption_jid_no_mapping_returns_pn() {
        let client: Arc<Client> = create_test_client().await;
        let pn = "55999999999";
        let pn_jid = Jid::pn(pn);

        let resolved = client.resolve_encryption_jid(&pn_jid).await;

        assert_eq!(resolved, pn_jid);
    }

    #[tokio::test]
    async fn test_resolve_dm_wire_jid_unmigrated_keeps_pn() {
        let (client, pn, lid) = client_with_peer_mapping().await;

        // Unmigrated account: the wire jid stays PN even with a cached mapping.
        assert_eq!(client.resolve_dm_wire_jid(&Jid::pn(pn)).await, Jid::pn(pn));
        // A LID chat id maps back to the PN chat (WA Web keeps 1:1 chats on
        // PN until the account migrates).
        assert_eq!(
            client.resolve_dm_wire_jid(&Jid::lid(lid)).await,
            Jid::pn(pn)
        );
        // Signal session addressing is deliberately not gated.
        assert_eq!(client.resolve_encryption_jid(&Jid::pn(pn)).await.user, lid);
    }

    #[tokio::test]
    async fn test_resolve_dm_wire_jid_unmigrated_unmapped_lid_stays_lid() {
        let client: Arc<Client> = create_test_client().await;
        let lid_jid = Jid::lid("111000011112222");
        assert_eq!(client.resolve_dm_wire_jid(&lid_jid).await, lid_jid);
    }

    #[tokio::test]
    async fn test_resolve_dm_wire_jid_migrated_flag_upgrades_to_lid() {
        let (client, pn, lid) = client_with_peer_mapping().await;

        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLidMigrated(true))
            .await;

        assert!(client.is_lid_migrated().await);
        assert_eq!(
            client.resolve_dm_wire_jid(&Jid::pn(pn)).await,
            Jid::lid(lid)
        );
    }

    /// A hosted recipient whose mapping is only in storage keeps the
    /// hosted namespace on the LID wire address.
    #[tokio::test]
    async fn test_resolve_dm_wire_jid_hosted_storage_mapping_keeps_hosted_lid() {
        let client: Arc<Client> = create_test_client().await;
        let pn = "5511987650002";
        let lid = "111000011112223";
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.to_string(),
                phone_number: pn.to_string(),
                created_at: 100,
                updated_at: 100,
                learning_source: "usync".to_string(),
            })
            .await
            .unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLidMigrated(true))
            .await;

        let hosted = Jid::new(pn, Server::Hosted);
        assert_eq!(
            client.resolve_dm_wire_jid(&hosted).await,
            Jid::new(lid, Server::HostedLid)
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn test_resolve_dm_wire_jid_migration_prop_upgrades_to_lid() {
        let (client, pn, lid) = client_with_peer_mapping().await;

        assert!(!client.is_lid_migrated().await);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                std::iter::once((
                    wacore::iq::abprops::web::LID_ONE_ON_ONE_MIGRATION_ENABLED.code,
                    "1".into(),
                )),
            )
            .await;

        assert!(client.is_lid_migrated().await);
        assert_eq!(
            client.resolve_dm_wire_jid(&Jid::pn(pn)).await,
            Jid::lid(lid)
        );
    }

    #[tokio::test]
    async fn test_lid_migration_mapping_sync_learns_and_migrates_with_prop() {
        use waproto::protobuf::Message as _;
        use waproto::whatsapp as wa;

        let client: Arc<Client> = create_test_client().await;
        let payload = {
            let mut proto = wa::LIDMigrationMappingSyncPayload::default();
            proto.pn_to_lid_mappings = vec![{
                let mut proto = wa::LIDMigrationMapping::default();
                proto.pn = 5511987650001;
                proto.assigned_lid = 111000011112222;
                proto.latest_lid = None;
                proto
            }];
            proto.chat_db_migration_timestamp = None;
            proto
        };
        let sync = {
            let mut proto = wa::LIDMigrationMappingSyncMessage::default();
            proto.encoded_mapping_payload = Some(payload.encode_to_vec());
            proto
        };

        // Prop off: mappings are learned but the account stays unmigrated,
        // mirroring WA Web's state machine parking at WAITING_PROP.
        client.handle_lid_migration_mapping_sync(&sync).await;
        assert_eq!(
            client
                .resolve_encryption_jid(&Jid::pn("5511987650001"))
                .await
                .user,
            "111000011112222"
        );
        assert!(!client.is_lid_migrated().await);

        // Prop on: the same push persists the migrated flag...
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                std::iter::once((
                    wacore::iq::abprops::web::LID_ONE_ON_ONE_MIGRATION_ENABLED.code,
                    "1".into(),
                )),
            )
            .await;
        client.handle_lid_migration_mapping_sync(&sync).await;

        // ...which outlives the prop, like the WA Web pref.
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                std::iter::empty(),
            )
            .await;
        assert!(client.is_lid_migrated().await);
    }

    #[tokio::test]
    async fn test_is_lid_migrated_prop_zero_or_absent_is_false() {
        let client: Arc<Client> = create_test_client().await;
        assert!(!client.is_lid_migrated().await);

        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                std::iter::once((
                    wacore::iq::abprops::web::LID_ONE_ON_ONE_MIGRATION_ENABLED.code,
                    "0".into(),
                )),
            )
            .await;
        assert!(!client.is_lid_migrated().await);
    }

    #[tokio::test]
    async fn test_lid_migration_mapping_sync_missing_or_malformed_payload_is_ignored() {
        use waproto::whatsapp as wa;

        let client: Arc<Client> = create_test_client().await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                std::iter::once((
                    wacore::iq::abprops::web::LID_ONE_ON_ONE_MIGRATION_ENABLED.code,
                    "1".into(),
                )),
            )
            .await;

        // Missing payload: WA Web treats this as malformed; nothing is
        // learned and the account must not flip to migrated.
        let missing = {
            let mut proto = wa::LIDMigrationMappingSyncMessage::default();
            proto.encoded_mapping_payload = None;
            proto
        };
        client.handle_lid_migration_mapping_sync(&missing).await;
        assert!(
            !client
                .persistence_manager
                .get_device_snapshot()
                .lid_migrated
        );

        let malformed = {
            let mut proto = wa::LIDMigrationMappingSyncMessage::default();
            proto.encoded_mapping_payload = Some(vec![0xFF, 0xFF, 0xFF]);
            proto
        };
        client.handle_lid_migration_mapping_sync(&malformed).await;
        assert!(
            !client
                .persistence_manager
                .get_device_snapshot()
                .lid_migrated
        );
    }

    #[tokio::test]
    async fn test_lid_migration_mapping_sync_prefers_latest_lid() {
        use waproto::protobuf::Message as _;
        use waproto::whatsapp as wa;

        let client: Arc<Client> = create_test_client().await;
        let payload = {
            let mut proto = wa::LIDMigrationMappingSyncPayload::default();
            proto.pn_to_lid_mappings = vec![{
                let mut proto = wa::LIDMigrationMapping::default();
                proto.pn = 5511987650001;
                proto.assigned_lid = 111000011112222;
                proto.latest_lid = Some(999000099990000);
                proto
            }];
            proto.chat_db_migration_timestamp = None;
            proto
        };
        let sync = {
            let mut proto = wa::LIDMigrationMappingSyncMessage::default();
            proto.encoded_mapping_payload = Some(payload.encode_to_vec());
            proto
        };

        client.handle_lid_migration_mapping_sync(&sync).await;
        assert_eq!(
            client
                .resolve_encryption_jid(&Jid::pn("5511987650001"))
                .await
                .user,
            "999000099990000"
        );

        let mut mapping = wa::LIDMigrationMapping::default();
        mapping.pn = 15550000002;
        mapping.assigned_lid = 100000000000002;
        mapping.latest_lid = Some(0);
        let mut payload = wa::LIDMigrationMappingSyncPayload::default();
        payload.pn_to_lid_mappings.push(mapping);
        let mut sync = wa::LIDMigrationMappingSyncMessage::default();
        sync.encoded_mapping_payload = Some(payload.encode_to_vec());
        client.handle_lid_migration_mapping_sync(&sync).await;
        assert_eq!(
            client
                .resolve_encryption_jid(&Jid::pn("15550000002"))
                .await
                .user,
            "100000000000002"
        );
    }

    #[tokio::test]
    async fn test_resolve_encryption_jid_hosted_with_lid_upgrades_to_hosted_lid() {
        let client: Arc<Client> = create_test_client().await;
        let user = "55999999999";
        let lid = "100000012345678";

        client
            .add_lid_pn_mapping(lid, user, LearningSource::PeerPnMessage)
            .await
            .unwrap();

        for device in [99u16, 7] {
            let mut hosted = Jid::new(user, Server::Hosted);
            hosted.device = device;
            hosted.agent = 0xAB;
            hosted.integrator = 0xBEEF;
            let resolved = client.resolve_encryption_jid(&hosted).await;

            assert_eq!(resolved.user, lid);
            assert_eq!(resolved.server, Server::HostedLid);
            assert_eq!(
                resolved.device, device,
                "device must round-trip, not be coerced to 99"
            );
            assert_eq!(resolved.agent, hosted.agent);
            assert_eq!(resolved.integrator, hosted.integrator);
        }
    }

    #[tokio::test]
    async fn test_resolve_encryption_jid_hosted_no_mapping_keeps_hosted() {
        let client: Arc<Client> = create_test_client().await;
        let mut hosted = Jid::new("55999999999", Server::Hosted);
        hosted.device = 99;

        let resolved = client.resolve_encryption_jid(&hosted).await;

        assert_eq!(resolved, hosted);
    }

    #[tokio::test]
    async fn test_resolve_encryption_jid_preserves_hosted_lid() {
        let client: Arc<Client> = create_test_client().await;
        let mut hosted_lid = Jid::new("100000012345678", Server::HostedLid);
        hosted_lid.device = 99;

        let resolved = client.resolve_encryption_jid(&hosted_lid).await;

        assert_eq!(resolved, hosted_lid);
    }

    #[tokio::test]
    async fn test_get_lid_pn_entry_from_pn() {
        let client: Arc<Client> = create_test_client().await;
        let pn = "55999999999";
        let lid = "100000012345678";

        assert!(
            client
                .get_lid_pn_entry(&Jid::pn(pn))
                .await
                .unwrap()
                .is_none()
        );

        client
            .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
            .await
            .unwrap();

        let entry = client
            .get_lid_pn_entry(&Jid::pn(pn))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&*entry.lid, lid);
        assert_eq!(&*entry.phone_number, pn);
    }

    #[tokio::test]
    async fn test_get_lid_pn_entry_from_lid() {
        let client: Arc<Client> = create_test_client().await;
        let pn = "55999999999";
        let lid = "100000012345678";

        assert!(
            client
                .get_lid_pn_entry(&Jid::lid(lid))
                .await
                .unwrap()
                .is_none()
        );

        client
            .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
            .await
            .unwrap();

        let entry = client
            .get_lid_pn_entry(&Jid::lid(lid))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&*entry.lid, lid);
        assert_eq!(&*entry.phone_number, pn);
    }

    /// Cache-aside fallback: if the in-memory cache is missing an entry the
    /// backend has, the lookup should still succeed and re-populate the cache.
    #[tokio::test]
    async fn history_recipient_alias_rejects_a_stale_reverse_row_in_a_cold_cache() {
        let client = create_test_client().await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !client.lid_pn_cache.startup_finished_for_tests() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let backend = client.persistence_manager.backend();
        let pn = "15555550123";
        let old = "100000000000123";
        let current = "100000000000124";
        for (lid, timestamp) in [(old, 1), (current, 2)] {
            backend
                .put_lid_mapping(&LidPnMappingEntry {
                    lid: lid.into(),
                    phone_number: pn.into(),
                    created_at: timestamp,
                    updated_at: timestamp,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
        }
        assert!(backend.get_lid_mapping(old).await.unwrap().is_some());
        assert!(
            client
                .known_history_recipient_alias(&Jid::lid(old))
                .await
                .is_none()
        );
        assert!(client.lid_pn_cache.get_current_lid(pn).await.is_none());
        assert_eq!(
            client
                .known_history_recipient_alias(&Jid::lid(current))
                .await,
            Some(Jid::pn(pn))
        );
    }

    #[tokio::test]
    async fn history_recipient_alias_prefers_the_reciprocal_live_pair_on_a_durable_tie() {
        let client = create_test_client().await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !client.lid_pn_cache.startup_finished_for_tests() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let backend = client.persistence_manager.backend();
        let pn = "15555550125";
        let candidates = ["100000000000125", "100000000000126"];
        for lid in candidates {
            backend
                .put_lid_mapping(&LidPnMappingEntry {
                    lid: lid.into(),
                    phone_number: pn.into(),
                    created_at: 1,
                    updated_at: 1,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
        }
        let mut durable = backend.get_pn_mapping(pn).await.unwrap().unwrap();
        let live = candidates
            .into_iter()
            .find(|lid| *lid != durable.lid)
            .unwrap();
        client
            .learn_lid_pn_mapping_fast(live, pn, LearningSource::PeerLidMessage, true)
            .await;
        assert_eq!(
            client.known_history_recipient_alias(&Jid::lid(live)).await,
            Some(Jid::pn(pn))
        );
        assert!(
            client
                .known_history_recipient_alias(&Jid::lid(&durable.lid))
                .await
                .is_none()
        );
        durable.updated_at = 2;
        backend.put_lid_mapping(&durable).await.unwrap();
        assert!(
            client
                .known_history_recipient_alias(&Jid::lid(live))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn test_get_lid_pn_entry_falls_back_to_backend() {
        use wacore::store::traits::LidPnMappingEntry;

        let client: Arc<Client> = create_test_client().await;
        let pn = "15555550123";
        let lid = "100000000000123";

        let backend = client.persistence_manager.backend();
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: pn.into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();

        // Cache was never warmed from this backend write → cache miss path.
        let entry = client
            .get_lid_pn_entry(&Jid::lid(lid))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&*entry.lid, lid);
        assert_eq!(&*entry.phone_number, pn);

        // Subsequent lookup served from cache.
        let entry = client
            .get_lid_pn_entry(&Jid::pn(pn))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&*entry.lid, lid);
    }

    /// `learn_lid_pn_mapping_fast` must leave the in-memory cache populated
    /// by the time it returns — `resolve_encryption_jid` runs immediately
    /// after on the decrypt hot path and needs to find the LID.
    #[tokio::test]
    async fn test_learn_lid_pn_mapping_fast_populates_cache_synchronously() {
        let client: Arc<Client> = create_test_client().await;
        let pn = "5511999998877";
        let lid = "200000000007788";

        client
            .learn_lid_pn_mapping_fast(lid, pn, LearningSource::PeerPnMessage, false)
            .await;

        let resolved = client.resolve_encryption_jid(&Jid::pn(pn)).await;
        assert_eq!(resolved.user, lid, "cache must have the mapping on return");
        assert_eq!(resolved.server, Server::Lid);
    }

    /// A mapping first warmed memory-only by an offline replay must still be
    /// persisted on its first live message; the fast-path skip must not swallow
    /// it just because the cache already holds it.
    #[tokio::test]
    async fn learn_fast_offline_then_live_persists() {
        let client: Arc<Client> = create_test_client().await;
        let lid = "200000000012345";
        let pn = "5511988887777";
        let backend = client.persistence_manager.backend();

        client
            .learn_lid_pn_mapping_fast(lid, pn, LearningSource::PeerPnMessage, true)
            .await;
        assert_eq!(client.resolve_encryption_jid(&Jid::pn(pn)).await.user, lid);
        assert!(
            backend.get_lid_mapping(lid).await.unwrap().is_none(),
            "offline learn must not persist"
        );

        client
            .learn_lid_pn_mapping_fast(lid, pn, LearningSource::PeerPnMessage, false)
            .await;
        // Poll until persisted; tolerate the transient SQLite read/write lock
        // while the detached persist task is mid-write.
        let start = wacore::time::Instant::now();
        while !matches!(backend.get_lid_mapping(lid).await, Ok(Some(_))) {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(5),
                "live learn after an offline-only learn must persist"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// Batched variant must populate the in-memory cache synchronously for
    /// every entry before returning; WA Web parity for `createLidPnMappings`.
    #[tokio::test]
    async fn test_learn_lid_pn_mappings_batch_populates_cache_synchronously() {
        let client: Arc<Client> = create_test_client().await;
        let pairs = [
            ("200000000000001", "5511911111111"),
            ("200000000000002", "5511922222222"),
            ("200000000000003", "5511933333333"),
        ];

        let batch: Vec<(String, String)> = pairs
            .iter()
            .map(|(lid, pn)| ((*lid).to_string(), (*pn).to_string()))
            .collect();
        client
            .learn_lid_pn_mappings_batch(batch, LearningSource::Other, false)
            .await;

        for (lid, pn) in &pairs {
            let resolved = client.resolve_encryption_jid(&Jid::pn(*pn)).await;
            assert_eq!(resolved.user, *lid, "batch entry {pn} missing from cache");
            assert_eq!(resolved.server, Server::Lid);
        }
    }

    /// Empty batch is a no-op (no detached task, no panic).
    #[tokio::test]
    async fn test_learn_lid_pn_mappings_batch_empty_is_noop() {
        let client: Arc<Client> = create_test_client().await;
        client
            .learn_lid_pn_mappings_batch(Vec::new(), LearningSource::Other, false)
            .await;
        assert_eq!(client.lid_pn_cache.lid_count().await, 0);
    }

    #[tokio::test]
    async fn test_add_lid_pn_mappings_deduplicates_and_is_durable_on_return() {
        let client: Arc<Client> = create_test_client().await;
        let phone = "5511900012345";
        let stale_lid = "200000000001234";
        let current_lid = "200000000001235";

        let written = client
            .add_lid_pn_mappings(
                vec![
                    (stale_lid.to_owned(), phone.to_owned()),
                    (current_lid.to_owned(), phone.to_owned()),
                ],
                LearningSource::Other,
            )
            .await
            .unwrap();

        assert_eq!(written, 1);
        let persisted = client
            .persistence_manager
            .backend()
            .get_lid_mapping(current_lid)
            .await
            .unwrap()
            .expect("mapping must be durable when the call returns");
        assert_eq!(persisted.phone_number, phone);
        assert_eq!(
            client.resolve_encryption_jid(&Jid::pn(phone)).await.user,
            current_lid
        );
    }

    /// Online (`is_offline = false`) batch must persist the mapping to the
    /// backend AND run `migrate_device_registry_on_lid_discovery` for each
    /// newly learned PN. Polls until the detached task completes.
    #[tokio::test]
    async fn test_learn_lid_pn_mappings_batch_online_persists_and_migrates() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use wacore_binary::Jid;

        let client: Arc<Client> = create_test_client().await;
        let lid = "200000000077777";
        let pn = "5511955550000";
        let backend = client.persistence_manager.backend();

        // Seed a PN-keyed device registry row so the migration has something
        // to move when the mapping is learned. Without this, the migration
        // helper is a no-op and the test can't distinguish "migration ran"
        // from "migration never called".
        backend
            .update_device_list(DeviceListRecord {
                user: pn.into(),
                devices: [DeviceInfo::new(3, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        client
            .learn_lid_pn_mappings_batch(
                vec![(lid.to_string(), pn.to_string())],
                LearningSource::Other,
                false,
            )
            .await;

        // Poll for the end-of-chain migration effect (device row moved to
        // LID key). That strictly happens after both `put_lid_mappings` and
        // `migrate_device_registry_on_lid_discovery`, so observing it
        // guarantees both steps ran.
        let start = wacore::time::Instant::now();
        let deadline = std::time::Duration::from_secs(5);
        loop {
            if backend.get_devices(lid).await.unwrap().is_some() {
                break;
            }
            assert!(
                start.elapsed() < deadline,
                "timed out waiting for batch persist + migration"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        assert!(
            backend.get_lid_mapping(lid).await.unwrap().is_some(),
            "mapping must be persisted"
        );
        assert!(
            backend.get_devices(pn).await.unwrap().is_none(),
            "migration must delete the old PN-keyed device row"
        );
        let lid_row = backend.get_devices(lid).await.unwrap().unwrap();
        assert_eq!(lid_row.devices[0].device_id(), 3);
        // And the mapping resolves from both directions.
        assert_eq!(
            client
                .get_lid_pn_entry(&Jid::pn(pn))
                .await
                .unwrap()
                .unwrap()
                .lid,
            lid.into()
        );
    }

    /// Offline batch only warms the in-memory cache; the persist task never
    /// fires. Mirrors WA Web's `flushImmediately = false` semantics.
    #[tokio::test]
    async fn test_learn_lid_pn_mappings_batch_offline_skips_persist() {
        use wacore_binary::Jid;

        let client: Arc<Client> = create_test_client().await;
        let lid = "200000000009999";
        let pn = "5511900009999";

        client
            .learn_lid_pn_mappings_batch(
                vec![(lid.to_string(), pn.to_string())],
                LearningSource::Other,
                true,
            )
            .await;

        let resolved = client.resolve_encryption_jid(&Jid::pn(pn)).await;
        assert_eq!(resolved.user, lid);

        assert!(
            client
                .persistence_manager
                .backend()
                .get_lid_mapping(lid)
                .await
                .unwrap()
                .is_none(),
            "offline batch must not persist to DB"
        );
    }

    /// Duplicate phone_numbers in a single batch must collapse to one
    /// (lid, phone) → migration entry, and that entry must use the FINAL
    /// lid for the phone. Otherwise migration runs against the stale lid
    /// while the persisted mapping resolves to the fresh one.
    #[tokio::test]
    async fn test_learn_lid_pn_mappings_batch_dedups_duplicate_phones() {
        use wacore_binary::Jid;

        let client: Arc<Client> = create_test_client().await;
        let pn = "5511900000007";
        let lid_stale = "200000000007777";
        let lid_fresh = "200000000007999";

        client
            .learn_lid_pn_mappings_batch(
                vec![
                    (lid_stale.to_string(), pn.to_string()),
                    (lid_fresh.to_string(), pn.to_string()),
                ],
                LearningSource::Other,
                true, // offline → no spawned persist, no migration races
            )
            .await;

        // Final cache state must reflect the LAST mapping for this phone.
        let resolved = client.resolve_encryption_jid(&Jid::pn(pn)).await;
        assert_eq!(
            resolved.user, lid_fresh,
            "dedup must keep the last lid for a repeated phone_number"
        );
    }

    /// Produce a SessionRecord blob with a distinctive remote_registration_id
    /// so we can tell which side of a migration won by parsing the surviving
    /// session, not by raw-byte comparison.
    fn tagged_session_blob(remote_regid: u32) -> Vec<u8> {
        crate::test_utils::synthetic_serialized_session(remote_regid, None)
    }

    /// Detached discovery must revalidate ownership after waiting for registry publication.
    #[tokio::test]
    async fn adv_review_round6_discovery_rechecks_owner_before_registry_transfer() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        for rebind in [false, true] {
            let client: Arc<Client> = create_test_client().await;
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !client.lid_pn_cache.startup_finished_for_tests() {
                    tokio::task::yield_now().await;
                }
                drop(client.lid_pn_cache.lock_mutation().await);
            })
            .await
            .unwrap();
            let phone = "12025550193";
            let other = "12025550194";
            let lid = "100000000000193";
            client
                .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            for (user, raw_id, timestamp, companion) in [(phone, 11, 20, 7), (lid, 22, 10, 8)] {
                backend
                    .update_device_list(DeviceListRecord {
                        user: user.into(),
                        devices: [
                            DeviceInfo::new(0, None),
                            DeviceInfo::new(companion, Some(1)),
                        ]
                        .into(),
                        raw_id: Some(raw_id),
                        timestamp,
                        phash: None,
                    })
                    .await
                    .unwrap();
            }
            let registry = client.device_topology.lock_registry().await;
            let mut migration =
                Box::pin(client.migrate_device_registry_on_lid_discovery(phone, lid));
            assert!(futures::poll!(migration.as_mut()).is_pending());
            // Either a correct implementation already owns Map and orders the
            // migration first, or it must reject a rebind completed before
            // Registry admission. No sleep or assumed task scheduling.
            let rebind_before_transfer =
                rebind && client.lid_pn_cache.try_lock_mutation().is_some();
            let learning = rebind.then(|| {
                let client = client.clone();
                tokio::spawn(async move {
                    client
                        .add_lid_pn_mapping(lid, other, LearningSource::RecipientLatestLid)
                        .await
                })
            });
            if rebind_before_transfer {
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    loop {
                        if backend
                            .get_lid_mapping(lid)
                            .await
                            .unwrap()
                            .is_some_and(|owner| owner.phone_number == other)
                        {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                assert_eq!(
                    client.lid_pn_cache.get_phone_number(lid).await.as_deref(),
                    Some(other)
                );
                assert_eq!(
                    client.lid_pn_cache.get_current_lid(other).await.as_deref(),
                    Some(lid)
                );
                assert_eq!(
                    backend.get_pn_mapping(other).await.unwrap().unwrap().lid,
                    lid
                );
            }
            drop(registry);
            tokio::time::timeout(std::time::Duration::from_secs(5), migration)
                .await
                .unwrap();
            if let Some(learning) = learning {
                tokio::time::timeout(std::time::Duration::from_secs(5), learning)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
            }
            let source = backend.get_devices(phone).await.unwrap();
            assert_eq!(
                source.as_ref().and_then(|row| row.raw_id),
                rebind_before_transfer.then_some(11),
                "obsolete discovery must not delete another owner's PN registry"
            );
            let target = backend.get_devices(lid).await.unwrap().unwrap();
            assert_eq!(
                target.raw_id,
                Some(if rebind_before_transfer { 22 } else { 11 })
            );
            assert_eq!(
                target
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>(),
                if rebind_before_transfer {
                    vec![0, 8]
                } else {
                    vec![0, 7]
                }
            );
            client.signal_shutdown_sync();
        }
    }

    /// Offline alias evidence permits migration only when durable ownership remains compatible.
    #[tokio::test]
    async fn adv_review_round6_offline_alias_migrates_without_overriding_durable_conflicts() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::libsignal::protocol::SessionRecord;
        use wacore::types::jid::JidExt as _;
        for case in ["warm_only", "foreign", "read_error"] {
            let (mut probe, _) = ProbeBackend::new();
            let raw = probe.backend.clone();
            let fail = Arc::new(AtomicBool::new(false));
            probe.fail_before_method = Some(("get_lid_mapping", fail.clone()));
            let (client, _) =
                crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !client.lid_pn_cache.startup_finished_for_tests() {
                    tokio::task::yield_now().await;
                }
                drop(client.lid_pn_cache.lock_mutation().await);
            })
            .await
            .unwrap();
            let phone = Jid::pn("12025550198");
            let other = Jid::pn("12025550199");
            let lid = Jid::lid("100000000000198");
            // This is the real receive API's offline branch: visible mapping,
            // with no persistence task before the backlog checkpoint.
            client
                .learn_lid_pn_mapping_fast(
                    &lid.user,
                    &phone.user,
                    LearningSource::PeerLidMessage,
                    true,
                )
                .await;
            assert_eq!(
                client
                    .lid_pn_cache
                    .get_current_lid(&phone.user)
                    .await
                    .as_deref(),
                Some(lid.user.as_str())
            );
            assert_eq!(
                client
                    .lid_pn_cache
                    .get_phone_number(&lid.user)
                    .await
                    .as_deref(),
                Some(phone.user.as_str())
            );
            assert!(raw.get_lid_mapping(&lid.user).await.unwrap().is_none());
            let source = phone.to_protocol_address();
            let target = lid.to_protocol_address();
            for (address, registration) in [(&source, 101), (&target, 201)] {
                client
                    .signal_cache
                    .put_session(
                        address,
                        SessionRecord::deserialize(&tagged_session_blob(registration)).unwrap(),
                    )
                    .await;
            }
            let backend = client.persistence_manager.backend();
            client.signal_cache.flush(backend.as_ref()).await.unwrap();
            if case == "foreign" {
                raw.put_lid_mapping(&LidPnMappingEntry {
                    lid: lid.user.to_string(),
                    phone_number: other.user.to_string(),
                    created_at: client.runtime.wall_time_secs(),
                    updated_at: client.runtime.wall_time_secs(),
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
            }
            fail.store(case == "read_error", Ordering::Release);
            let moves = case == "warm_only";
            assert_eq!(
                client
                    .migrate_signal_sessions_on_lid_discovery(&phone.user, &lid.user)
                    .await,
                moves
            );
            assert_eq!(
                client
                    .signal_cache
                    .peek_session(&source, backend.as_ref())
                    .await
                    .unwrap()
                    .is_some(),
                !moves
            );
            assert_eq!(
                client
                    .signal_cache
                    .peek_session(&target, backend.as_ref())
                    .await
                    .unwrap()
                    .unwrap()
                    .remote_registration_id()
                    .unwrap(),
                if moves { 101 } else { 201 }
            );
            assert_eq!(
                raw.get_session(source.as_str()).await.unwrap().is_some(),
                !moves
            );
            assert_eq!(
                raw.get_lid_mapping(&lid.user).await.unwrap().is_some(),
                case == "foreign"
            );
            client.signal_shutdown_sync();
        }
    }

    /// A failed ownership read is transient, not a superseded pair. The
    /// sweep stops before moving anything either way, but only the
    /// foreign owner may report completion. A read error proves nothing
    /// about ownership and must leave the pair pending for a retry.
    #[tokio::test]
    async fn discovery_completion_distinguishes_ownership_error_from_foreign_owner() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::libsignal::protocol::SessionRecord;
        use wacore::types::jid::JidExt as _;

        for case in ["warm_only", "foreign", "read_error"] {
            let (mut probe, _) = ProbeBackend::new();
            let raw = probe.backend.clone();
            let fail = Arc::new(AtomicBool::new(false));
            probe.fail_before_method = Some(("get_lid_mapping", fail.clone()));
            let (client, _) =
                crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !client.lid_pn_cache.startup_finished_for_tests() {
                    tokio::task::yield_now().await;
                }
                drop(client.lid_pn_cache.lock_mutation().await);
            })
            .await
            .unwrap();
            let phone = Jid::pn("12025550201");
            let other = Jid::pn("12025550202");
            let lid = Jid::lid("100000000000201");
            // Offline warm pair: reciprocal in cache, nothing durable yet.
            client
                .learn_lid_pn_mapping_fast(
                    &lid.user,
                    &phone.user,
                    LearningSource::PeerLidMessage,
                    true,
                )
                .await;
            let source = phone.to_protocol_address();
            let target = lid.to_protocol_address();
            for (address, registration) in [(&source, 101), (&target, 201)] {
                client
                    .signal_cache
                    .put_session(
                        address,
                        SessionRecord::deserialize(&tagged_session_blob(registration)).unwrap(),
                    )
                    .await;
            }
            let backend = client.persistence_manager.backend();
            client.signal_cache.flush(backend.as_ref()).await.unwrap();
            if case == "foreign" {
                raw.put_lid_mapping(&LidPnMappingEntry {
                    lid: lid.user.to_string(),
                    phone_number: other.user.to_string(),
                    created_at: client.runtime.wall_time_secs(),
                    updated_at: client.runtime.wall_time_secs(),
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
            }
            fail.store(case == "read_error", Ordering::Release);
            let (complete, moved) = client
                .migrate_signal_sessions_on_lid_discovery_scoped(&phone.user, &lid.user, None)
                .await;
            assert_eq!(
                (complete, moved),
                match case {
                    "warm_only" => (true, true),
                    "foreign" => (true, false),
                    _ => (false, false),
                },
                "case {case}"
            );
            assert_eq!(
                client
                    .signal_cache
                    .peek_session(&target, backend.as_ref())
                    .await
                    .unwrap()
                    .unwrap()
                    .remote_registration_id()
                    .unwrap(),
                if case == "warm_only" { 101 } else { 201 },
                "case {case} must not move the session"
            );
            client.signal_shutdown_sync();
        }
    }

    /// A real `load_identity` failure during discovery migration keeps
    /// the pair migration-pending when it is the only family with work,
    /// in both the standard and the hosted namespace. The next learn of
    /// the cached pair completes the identity move and clears pending.
    #[tokio::test]
    async fn identity_load_failure_keeps_pending_until_the_next_learn() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::types::jid::JidExt as _;

        for (pn_server, lid_server, phone, lid) in [
            (Server::Pn, Server::Lid, "12025550211", "100000000000211"),
            (
                Server::Hosted,
                Server::HostedLid,
                "12025550212",
                "100000000000212",
            ),
        ] {
            let (mut probe, _) = ProbeBackend::new();
            let raw = probe.backend.clone();
            let fail = Arc::new(AtomicBool::new(false));
            probe.fail_before_method = Some(("load_identity", fail.clone()));
            let (client, _) =
                crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
            crate::test_utils::wait_for_lid_pn_startup(&client).await;
            let backend = client.persistence_manager.backend();
            let source = Jid::new(phone, pn_server)
                .with_device(0)
                .to_protocol_address();
            let destination = Jid::new(lid, lid_server)
                .with_device(0)
                .to_protocol_address();
            // Durable only: the migration must reach the backend read.
            raw.put_identity(
                source.as_str(),
                crate::IdentityKeyBytes::from_bytes([7; 32]),
            )
            .await
            .unwrap();
            // Warm the other family's absent slots while reads succeed,
            // so the armed failure is the only skip in the failing
            // family and cannot hide behind the other family's counts.
            let clean_server = if pn_server == Server::Hosted {
                Server::Pn
            } else {
                Server::Hosted
            };
            for device_id in 0..MIGRATION_DEVICE_RANGE {
                let clean = Jid::new(phone, clean_server)
                    .with_device(device_id)
                    .to_protocol_address();
                assert_eq!(
                    client
                        .signal_cache
                        .get_identity(&clean, backend.as_ref())
                        .await
                        .unwrap(),
                    None
                );
                if let Some(status) = wacore::types::jid::status_session_address(&clean) {
                    assert_eq!(
                        client
                            .signal_cache
                            .get_identity(&status, backend.as_ref())
                            .await
                            .unwrap(),
                        None
                    );
                }
            }

            fail.store(true, Ordering::Release);
            client
                .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
                .await
                .unwrap();
            assert_eq!(
                raw.load_identity(source.as_str()).await.unwrap(),
                Some(crate::IdentityKeyBytes::from_bytes([7; 32])),
                "the PN identity must stay put"
            );
            assert_eq!(raw.load_identity(destination.as_str()).await.unwrap(), None);
            let (current, persisted, pending) = client
                .lid_pn_cache
                .get_current_lid_and_persisted(phone)
                .await
                .expect("the pair is cached");
            assert_eq!(current.as_str(), lid);
            assert!(persisted, "the mapping itself is durable");
            assert!(pending, "the failed identity migration stays pending");

            fail.store(false, Ordering::Release);
            client
                .add_lid_pn_mapping(lid, phone, LearningSource::Usync)
                .await
                .unwrap();
            assert_eq!(
                raw.load_identity(destination.as_str()).await.unwrap(),
                Some(crate::IdentityKeyBytes::from_bytes([7; 32])),
                "the retry moves the identity"
            );
            assert_eq!(raw.load_identity(source.as_str()).await.unwrap(), None);
            let (_, _, pending) = client
                .lid_pn_cache
                .get_current_lid_and_persisted(phone)
                .await
                .expect("the pair is cached");
            assert!(!pending, "the completed retry clears pending");
            client.signal_shutdown_sync();
        }
    }

    /// Discovery requires reciprocal alias evidence without changing explicit migration semantics.
    #[tokio::test]
    async fn adv_review_round6_discovery_requires_alias_evidence_but_explicit_target_remains_supported()
     {
        use wacore::libsignal::protocol::SessionRecord;
        use wacore::types::jid::JidExt as _;
        let client: Arc<Client> = create_test_client().await;
        let phone = Jid::pn("12025550195");
        let lid = Jid::lid("100000000000195");
        let source = phone.to_protocol_address();
        let target = lid.to_protocol_address();
        let backend = client.persistence_manager.backend();
        client
            .signal_cache
            .put_session(
                &source,
                SessionRecord::deserialize(&tagged_session_blob(71)).unwrap(),
            )
            .await;
        assert!(
            !client
                .migrate_signal_sessions_on_lid_discovery(&phone.user, &lid.user)
                .await
        );
        assert_eq!(
            client
                .signal_cache
                .peek_session(&source, backend.as_ref())
                .await
                .unwrap()
                .unwrap()
                .remote_registration_id()
                .unwrap(),
            71
        );
        assert!(
            client
                .signal_cache
                .peek_session(&target, backend.as_ref())
                .await
                .unwrap()
                .is_none()
        );
        let explicit = client.migrate_signal_sessions(&phone, &lid).await;
        assert_eq!(explicit.migrated, 1);
        client.signal_cache.flush(backend.as_ref()).await.unwrap();
        assert!(
            backend
                .get_session(source.as_str())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            client
                .signal_cache
                .peek_session(&target, backend.as_ref())
                .await
                .unwrap()
                .unwrap()
                .remote_registration_id()
                .unwrap(),
            71
        );
        client.signal_shutdown_sync();
    }

    /// Cold or stale alias caches must not conceal a conflicting durable owner.
    #[tokio::test]
    async fn adv_review_round6_discovery_validates_durable_owner_when_cache_is_cold_or_stale() {
        use wacore::libsignal::protocol::SessionRecord;
        use wacore::types::jid::JidExt as _;
        for foreign_owner in [false, true] {
            let client: Arc<Client> = create_test_client().await;
            let phone = Jid::pn("12025550196");
            let other = Jid::pn("12025550197");
            let lid = Jid::lid("100000000000196");
            client
                .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
                .await
                .unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !client.lid_pn_cache.startup_finished_for_tests() {
                    tokio::task::yield_now().await;
                }
                drop(client.lid_pn_cache.lock_mutation().await);
            })
            .await
            .unwrap();
            let source = phone.to_protocol_address();
            let target = lid.to_protocol_address();
            let backend = client.persistence_manager.backend();
            for (address, registration) in [(&source, 81), (&target, 91)] {
                client
                    .signal_cache
                    .put_session(
                        address,
                        SessionRecord::deserialize(&tagged_session_blob(registration)).unwrap(),
                    )
                    .await;
            }
            client.signal_cache.flush(backend.as_ref()).await.unwrap();
            if foreign_owner {
                backend
                    .put_lid_mapping(&LidPnMappingEntry {
                        lid: lid.user.to_string(),
                        phone_number: other.user.to_string(),
                        created_at: client.runtime.wall_time_secs(),
                        updated_at: client.runtime.wall_time_secs(),
                        learning_source: "usync".into(),
                    })
                    .await
                    .unwrap();
                assert_eq!(
                    client
                        .lid_pn_cache
                        .get_phone_number(&lid.user)
                        .await
                        .as_deref(),
                    Some(phone.user.as_str())
                );
            } else {
                client.lid_pn_cache.evict_reverse_for_tests(&lid.user).await;
                assert!(
                    client
                        .lid_pn_cache
                        .get_phone_number(&lid.user)
                        .await
                        .is_none()
                );
            }
            assert_eq!(
                client
                    .migrate_signal_sessions_on_lid_discovery(&phone.user, &lid.user)
                    .await,
                !foreign_owner
            );
            assert_eq!(
                client
                    .signal_cache
                    .peek_session(&source, backend.as_ref())
                    .await
                    .unwrap()
                    .is_some(),
                foreign_owner
            );
            assert_eq!(
                client
                    .signal_cache
                    .peek_session(&target, backend.as_ref())
                    .await
                    .unwrap()
                    .unwrap()
                    .remote_registration_id()
                    .unwrap(),
                if foreign_owner { 91 } else { 81 }
            );
            client.signal_cache.flush(backend.as_ref()).await.unwrap();
            assert_eq!(
                backend
                    .get_session(source.as_str())
                    .await
                    .unwrap()
                    .is_some(),
                foreign_owner
            );
            client.signal_shutdown_sync();
        }
    }

    /// A queued discovery task must not transfer companion trust after its account changes owners.
    #[tokio::test]
    async fn adv_review_round6_discovery_rechecks_owner_before_companion_transfer() {
        use wacore::libsignal::protocol::SessionRecord;
        use wacore::types::jid::JidExt as _;

        for rebind in [false, true] {
            let client: Arc<Client> = create_test_client().await;
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !client.lid_pn_cache.startup_finished_for_tests() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let phone = Jid::pn("12025550189");
            let other = Jid::pn("12025550190");
            let lid = Jid::lid("100000000000189");
            client
                .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
                .await
                .unwrap();
            let source = phone.with_device(7).to_protocol_address();
            let target = lid.with_device(7).to_protocol_address();
            let a = tagged_session_blob(8181);
            let b = tagged_session_blob(9191);
            client
                .signal_cache
                .put_session(&source, SessionRecord::deserialize(&a).unwrap())
                .await;
            client
                .signal_cache
                .put_session(&target, SessionRecord::deserialize(&b).unwrap())
                .await;
            let backend = client.persistence_manager.backend();
            client.signal_cache.flush(backend.as_ref()).await.unwrap();
            // Signal serialization materializes an optional default field.
            // Compare the canonical stored fixtures, not the input encoder's
            // alternate-but-equivalent representation of that default.
            let a = backend
                .get_session(source.as_str())
                .await
                .unwrap()
                .unwrap()
                .to_vec();
            let b = backend
                .get_session(target.as_str())
                .await
                .unwrap()
                .unwrap()
                .to_vec();
            assert_ne!(a, b);
            let mutex = client.session_lock_for(source.as_str()).await;
            let source_guard = mutex.lock().await;
            let mut migration =
                Box::pin(client.migrate_signal_sessions_on_lid_discovery(&phone.user, &lid.user));
            assert!(futures::poll!(migration.as_mut()).is_pending());
            if rebind {
                // The first Pending can be an earlier durable read while
                // migration owns Map, rather than the held companion mutex.
                // Keep driving both operations so that read can release Map;
                // device7 still cannot move until source_guard is released.
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    tokio::select! {
                        result = client.add_lid_pn_mapping(
                            &lid.user,
                            &other.user,
                            LearningSource::RecipientLatestLid,
                        ) => result,
                        _ = migration.as_mut() => panic!(
                            "migration cannot finish while its source companion is locked"
                        ),
                    }
                })
                .await
                .unwrap()
                .unwrap();
                assert_eq!(
                    client
                        .lid_pn_cache
                        .get_phone_number(&lid.user)
                        .await
                        .as_deref(),
                    Some(other.user.as_str())
                );
                assert_eq!(
                    client
                        .lid_pn_cache
                        .get_current_lid(&other.user)
                        .await
                        .as_deref(),
                    Some(lid.user.as_str())
                );
                assert_eq!(
                    backend
                        .get_lid_mapping(&lid.user)
                        .await
                        .unwrap()
                        .unwrap()
                        .phone_number,
                    other.user.as_str()
                );
                assert_eq!(
                    backend
                        .get_pn_mapping(&other.user)
                        .await
                        .unwrap()
                        .unwrap()
                        .lid,
                    lid.user.as_str()
                );
            }
            drop(source_guard);
            tokio::time::timeout(std::time::Duration::from_secs(5), migration)
                .await
                .unwrap();
            let current_source = client
                .signal_cache
                .peek_session(&source, backend.as_ref())
                .await
                .unwrap();
            let current_target = client
                .signal_cache
                .peek_session(&target, backend.as_ref())
                .await
                .unwrap();
            assert_eq!(
                current_source
                    .as_ref()
                    .map(|record| record.serialize().unwrap()),
                rebind.then_some(a.clone()),
                "obsolete discovery must preserve the old owner's companion session"
            );
            let expected_target = if rebind { b } else { a.clone() };
            assert_eq!(
                current_target.unwrap().serialize().unwrap(),
                expected_target,
                "unchanged owner keeps PN-wins; changed owner must preserve destination"
            );
            client.signal_cache.flush(backend.as_ref()).await.unwrap();
            assert_eq!(
                backend
                    .get_session(source.as_str())
                    .await
                    .unwrap()
                    .as_deref(),
                rebind.then_some(a.as_slice())
            );
            assert_eq!(
                backend
                    .get_session(target.as_str())
                    .await
                    .unwrap()
                    .as_deref(),
                Some(expected_target.as_slice())
            );
            client.signal_shutdown_sync();
        }
    }

    /// After device 0 has migrated, a companion's retained old session must
    /// still exclude identity recovery under both primary account locks.
    #[tokio::test]
    async fn companion_migration_holds_both_primary_fences_while_retaining_old_state() {
        for status_scope in [false, true] {
            check_companion_migration_fences(status_scope).await;
        }
    }

    #[tokio::test]
    async fn primary_status_migration_waits_for_each_scoped_session_lock() {
        use wacore::types::jid::JidExt as _;
        for lock_source in [false, true] {
            let client =
                crate::test_utils::create_test_client_with_name("scoped_migration_lock").await;
            let phone = Jid::pn("12025550197");
            let lid = Jid::lid("100000000000197");
            let source =
                wacore::types::jid::status_session_address(&phone.to_protocol_address()).unwrap();
            let target =
                wacore::types::jid::status_session_address(&lid.to_protocol_address()).unwrap();
            let backend = client
                .persistence_manager
                .get_device_snapshot()
                .backend
                .clone();
            backend
                .put_session(source.as_str(), &tagged_session_blob(4242))
                .await
                .unwrap();
            let mutex = client
                .session_lock_for(if lock_source {
                    source.as_str()
                } else {
                    target.as_str()
                })
                .await;
            let guard = mutex.lock().await;
            let baseline = Arc::strong_count(&mutex);
            let mut migration = Box::pin(client.migrate_signal_sessions(&phone, &lid));
            tokio::select! {
                result = migration.as_mut() => panic!("migration bypassed a scoped lock: {result:?}"),
                () = crate::test_utils::wait_for_lock_waiter(&mutex, baseline) => {}
            }
            assert!(
                backend
                    .get_session(source.as_str())
                    .await
                    .unwrap()
                    .is_some()
            );
            assert!(
                backend
                    .get_session(target.as_str())
                    .await
                    .unwrap()
                    .is_none()
            );
            drop(guard);
            let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), migration)
                .await
                .unwrap();
            assert_eq!(outcome.migrated, 1);
            client.signal_cache.flush(backend.as_ref()).await.unwrap();
            assert!(
                backend
                    .get_session(source.as_str())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                backend
                    .get_session(target.as_str())
                    .await
                    .unwrap()
                    .is_some()
            );
            client.signal_shutdown_sync();
        }
    }

    async fn check_companion_migration_fences(status_scope: bool) {
        use crate::store::release::tests::ProbeBackend;
        use wacore::types::jid::JidExt as _;
        let (mut probe, _) = ProbeBackend::new();
        let (release, gate) = async_channel::unbounded();
        let (entered, arrived) = async_channel::unbounded();
        probe.gate = Some(gate);
        probe.entered = Some(entered);
        probe.gate_method = "after:get_session";
        let phone = Jid::pn("12025550198");
        let lid = Jid::lid("100000000000198");
        let ordinary = phone.with_device(1).to_protocol_address();
        let address = if status_scope {
            wacore::types::jid::status_session_address(&ordinary).unwrap()
        } else {
            ordinary
        };
        probe
            .backend
            .put_session(address.as_str(), &tagged_session_blob(4242))
            .await
            .unwrap();
        let (client, _) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let migration = {
            let client = client.clone();
            let phone = phone.clone();
            let lid = lid.clone();
            tokio::spawn(async move {
                let backend = client.persistence_manager.backend();
                client
                    .migrate_signal_sessions_with_backend(&phone, &lid, backend.as_ref())
                    .await
            })
        };
        // Pass both device-0 scopes, and the ordinary device-1 slot when
        // observing a scoped companion. Stop with its source record retained.
        for _ in 0..if status_scope { 3 } else { 2 } {
            tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
                .await
                .unwrap()
                .unwrap();
            release.send(()).await.unwrap();
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
            .await
            .unwrap()
            .unwrap();
        for primary in [&phone, &lid] {
            let mutex = client
                .session_lock_for(primary.to_protocol_address().as_str())
                .await;
            assert!(
                mutex.try_lock().is_none(),
                "recovery cannot publish while companion migration retains old state"
            );
        }
        for _ in 0..2 * MIGRATION_DEVICE_RANGE {
            release.send(()).await.unwrap();
        }
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), migration)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(outcome.migrated, 1);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn migration_preserves_working_session_when_both_namespaces_present() {
        use wacore::libsignal::protocol::SessionRecord;
        use wacore::types::jid::JidExt as _;

        let client: Arc<Client> = create_test_client().await;
        let pn = "5500000000000";
        let lid = "111111111111111";

        client
            .add_lid_pn_mapping(lid, pn, LearningSource::PeerPnMessage)
            .await
            .unwrap();

        let pn_addr = Jid::pn_device(pn.to_string(), 0).to_protocol_address();
        let lid_addr = Jid::lid_device(lid.to_string(), 0).to_protocol_address();

        // The working session — what Bob's outbound chain is actually
        // ratcheted against — lives in the PN slot. Tag it with a
        // distinctive registration id so post-migration we can prove
        // the surviving session is the SAME blob.
        const WORKING_REGID: u32 = 0xDEAD_BEEF;
        const FRESH_REGID: u32 = 0x0BAD_F00D;

        let backend = client.persistence_manager.backend();

        // Seed both slots through signal_cache so the cache holds Present
        // entries when migrate runs. Raw backend writes alone leave the
        // cache cold and migrate's `get_session` then races with whatever
        // populated Absent markers for unknown peers during test bring-up.
        client
            .signal_cache
            .put_session(
                &pn_addr,
                SessionRecord::deserialize(&tagged_session_blob(WORKING_REGID))
                    .expect("seed PN blob deserializes"),
            )
            .await;
        client
            .signal_cache
            .put_session(
                &lid_addr,
                SessionRecord::deserialize(&tagged_session_blob(FRESH_REGID))
                    .expect("seed LID blob deserializes"),
            )
            .await;
        client.signal_cache.flush(backend.as_ref()).await.unwrap();

        client
            .migrate_signal_sessions_on_lid_discovery(pn, lid)
            .await;

        // PN must be drained — future loads route to LID once the
        // mapping is known.
        assert!(
            backend
                .get_session(pn_addr.as_str())
                .await
                .unwrap()
                .is_none(),
            "PN address must be cleared post-migration"
        );

        let surviving_bytes = backend
            .get_session(lid_addr.as_str())
            .await
            .unwrap()
            .expect("LID slot must have a session after migration");
        let record = SessionRecord::deserialize(&surviving_bytes)
            .expect("surviving session blob must parse");
        let surviving_regid = record
            .remote_registration_id()
            .expect("surviving session must expose its remote reg id");

        assert_eq!(
            surviving_regid, WORKING_REGID,
            "LID slot held the FRESH (regid={:#x}) blob — that's the prod \
             deadlock: the working PN session ({:#x}) got discarded by the \
             'both exist' branch, leaving us pinned to a session that has no \
             link to the peer's outbound chain.",
            surviving_regid, WORKING_REGID
        );
    }

    #[tokio::test]
    async fn lid_discovery_migrates_standard_and_hosted_signal_namespaces() {
        use wacore::libsignal::protocol::SessionRecord;
        use wacore::types::jid::JidExt as _;

        let client: Arc<Client> = create_test_client().await;
        let pn = "13135550100";
        let lid = "100000000000100";
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
            .await
            .unwrap();
        let backend = client.persistence_manager.backend();
        let pairs = [
            (Server::Pn, Server::Lid, 11),
            (Server::Hosted, Server::HostedLid, 12),
        ];

        for (from_server, _, registration_id) in pairs {
            let source = Jid::new(pn, from_server).to_protocol_address();
            client
                .signal_cache
                .put_session(
                    &source,
                    SessionRecord::deserialize(&tagged_session_blob(registration_id)).unwrap(),
                )
                .await;
        }
        client.signal_cache.flush(backend.as_ref()).await.unwrap();

        assert!(
            client
                .migrate_signal_sessions_on_lid_discovery(pn, lid)
                .await
        );
        for (from_server, to_server, _) in pairs {
            let source = Jid::new(pn, from_server).to_protocol_address();
            let destination = Jid::new(lid, to_server).to_protocol_address();
            assert!(
                backend
                    .get_session(source.as_str())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                backend
                    .get_session(destination.as_str())
                    .await
                    .unwrap()
                    .is_some()
            );
        }
    }

    /// A freshly-resolved peer (no prior PN Signal state) must short-circuit the
    /// per-device migration scan: nothing to move, so no LID session appears and
    /// the MIGRATION_DEVICE_RANGE lock/lookup loop is skipped.
    #[tokio::test]
    async fn migrate_skips_when_no_pn_signal_state() {
        use wacore::types::jid::JidExt as _;

        let client: Arc<Client> = create_test_client().await;
        let pn = "5500000000777";
        let lid = "222222222222222";
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::PeerPnMessage)
            .await
            .unwrap();
        let backend = client.persistence_manager.backend();

        // Fresh peer: no PN session or identity anywhere, so the guard skips.
        assert!(
            !client
                .signal_cache
                .has_state_for_user(pn, backend.as_ref())
                .await
                .unwrap(),
            "fresh peer should have no PN Signal state"
        );

        client
            .migrate_signal_sessions_on_lid_discovery(pn, lid)
            .await;

        // No LID session was materialized (nothing was migrated).
        let lid_addr = Jid::lid_device(lid.to_string(), 0).to_protocol_address();
        assert!(
            client
                .signal_cache
                .get_session(&lid_addr, backend.as_ref())
                .await
                .unwrap()
                .is_none(),
            "migration of a stateless peer must not create a LID session"
        );
    }

    /// Migration must hold the same per-address session locks that
    /// encrypt/decrypt take. Otherwise a concurrent `message_encrypt`
    /// on the LID slot can clobber the just-migrated session (or read
    /// mid-update state). Externally hold the LID lock, kick off
    /// migration, and assert it blocks until the lock is released.
    #[tokio::test]
    async fn migration_blocks_on_per_address_session_lock() {
        use std::time::Duration;
        use wacore::types::jid::JidExt as _;

        let client: Arc<Client> = create_test_client().await;
        let pn = "5500000000000";
        let lid = "111111111111111";
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::PeerPnMessage)
            .await
            .unwrap();

        // Seed a PN session so the migration actually enters its per-device
        // loop. The existence guard skips when there is nothing to migrate, and
        // this test is about the lock the loop takes when migrating real state.
        let pn_addr = Jid::pn_device(pn.to_string(), 0).to_protocol_address();
        client
            .signal_cache
            .put_session(
                &pn_addr,
                wacore::libsignal::protocol::SessionRecord::deserialize(&tagged_session_blob(
                    0xDEAD_BEEF,
                ))
                .expect("seed PN blob deserializes"),
            )
            .await;

        let lid_addr = Jid::lid_device(lid.to_string(), 0).to_protocol_address();
        let lid_lock = client.session_lock_for(lid_addr.as_str()).await;
        let held = lid_lock.lock().await;

        let migrate_client = client.clone();
        let pn_s = pn.to_string();
        let lid_s = lid.to_string();
        let mut handle = tokio::spawn(async move {
            migrate_client
                .migrate_signal_sessions_on_lid_discovery(&pn_s, &lid_s)
                .await;
        });

        let blocked = tokio::time::timeout(Duration::from_millis(200), &mut handle).await;
        assert!(
            blocked.is_err(),
            "migration must block while another holder owns the LID address \
             session lock — otherwise concurrent encrypt/decrypt races"
        );

        // Release the lock; migration should now complete so the spawned task
        // doesn't outlive the test (and contaminate parallel test state).
        drop(held);
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("migration must complete once the lock is released")
            .expect("migration task must not panic");
    }

    /// Regression guard for the decrypt-path deadlock: `decrypt_message`
    /// holds `session_lock_for(<lid_addr>)` while invoking
    /// `try_pn_to_lid_migration_decrypt`, whose migration loop re-enters
    /// that same mutex. The fix is to drop the guard around the call.
    /// This test exercises the exact drop → migrate → reacquire dance the
    /// production code does, asserting it never deadlocks.
    #[tokio::test]
    async fn migration_lock_dance_completes_when_caller_drops_guard() {
        use std::time::Duration;
        use wacore::types::jid::JidExt as _;

        let client: Arc<Client> = create_test_client().await;
        let pn = "5500000000000";
        let lid = "111111111111111";
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::PeerPnMessage)
            .await
            .unwrap();

        let lid_addr = Jid::lid_device(lid.to_string(), 0).to_protocol_address();
        let session_mutex = client.session_lock_for(lid_addr.as_str()).await;
        let mut session_guard: Option<async_lock::MutexGuardArc<()>> =
            Some(session_mutex.lock_arc().await);

        // Exactly mirrors try_pn_to_lid_migration_decrypt: drop, migrate,
        // reacquire. If the migration's per-device lock loop ever re-enters
        // a held guard, this hangs and the timeout fires.
        let dance = async {
            session_guard = None;
            client
                .migrate_signal_sessions_on_lid_discovery(pn, lid)
                .await;
            session_guard = Some(session_mutex.lock_arc().await);
        };
        tokio::time::timeout(Duration::from_secs(5), dance)
            .await
            .expect("drop → migrate → reacquire must not deadlock");

        assert!(
            session_guard.is_some(),
            "guard must be re-held after the dance so the next batch payload \
             stays serialized on the address lock"
        );
    }

    /// `try_pn_to_lid_migration_decrypt` skips its retry decrypt when the
    /// migration reports nothing moved: with decrypt state unchanged, the
    /// retry would fail identically and log a second decrypt error for
    /// every redelivered copy of an undecryptable message.
    #[tokio::test]
    async fn migration_reports_whether_anything_moved() {
        use wacore::libsignal::protocol::SessionRecord;
        use wacore::types::jid::JidExt as _;

        let client: Arc<Client> = create_test_client().await;
        let pn = "5500000001111";
        let lid = "122222222222222";

        client
            .add_lid_pn_mapping(lid, pn, LearningSource::PeerPnMessage)
            .await
            .unwrap();

        assert!(
            !client
                .migrate_signal_sessions_on_lid_discovery(pn, lid)
                .await,
            "no PN signal state, so nothing can move"
        );

        let pn_addr = Jid::pn_device(pn.to_string(), 0).to_protocol_address();
        client
            .signal_cache
            .put_session(
                &pn_addr,
                SessionRecord::deserialize(&tagged_session_blob(7)).expect("blob deserializes"),
            )
            .await;
        let backend = client.persistence_manager.backend();
        client.signal_cache.flush(backend.as_ref()).await.unwrap();

        assert!(
            client
                .migrate_signal_sessions_on_lid_discovery(pn, lid)
                .await,
            "a PN session moved into the LID slot"
        );
        assert!(
            !client
                .migrate_signal_sessions_on_lid_discovery(pn, lid)
                .await,
            "second call finds the PN side already drained"
        );
    }

    /// A token filed while the peer was PN-only has to follow the key when the
    /// mapping lands, or `resolve_tc_token_key` starts asking for a LID row
    /// that does not exist and the send path behaves as if no token arrived.
    #[tokio::test]
    async fn tc_token_follows_the_key_when_the_lid_is_discovered() {
        let client: Arc<Client> = create_test_client().await;
        let pn = "5500000002222";
        let lid = "133333333333333";
        let token = wacore::types::byte_roles::TcToken::from_vec(b"tc-token-bytes".to_vec());
        client
            .learn_lid_pn_mapping_fast(lid, pn, LearningSource::Other, true)
            .await;

        let backend = client.persistence_manager.backend();
        backend
            .store_received_tc_token(pn, &token, 1_700_000_000)
            .await
            .unwrap();

        client.migrate_tc_token_on_lid_discovery(pn, lid).await;

        let moved = backend.get_tc_token(lid).await.unwrap().expect("LID row");
        assert_eq!(moved.token, token);
        assert_eq!(moved.token_timestamp, 1_700_000_000);
        assert!(
            backend.get_tc_token(pn).await.unwrap().is_none(),
            "the PN key is never consulted again once the mapping exists"
        );
    }

    /// Newer-wins: a token that arrived already correctly keyed must not be
    /// regressed by an older one being migrated off the PN key.
    #[tokio::test]
    async fn tc_token_migration_does_not_regress_a_newer_lid_token() {
        let client: Arc<Client> = create_test_client().await;
        let pn = "5500000003333";
        let lid = "144444444444444";
        client
            .learn_lid_pn_mapping_fast(lid, pn, LearningSource::Other, true)
            .await;

        let backend = client.persistence_manager.backend();
        backend
            .store_received_tc_token(
                pn,
                &wacore::types::byte_roles::TcToken::from_vec(b"older".to_vec()),
                1_700_000_000,
            )
            .await
            .unwrap();
        backend
            .store_received_tc_token(
                lid,
                &wacore::types::byte_roles::TcToken::from_vec(b"newer".to_vec()),
                1_700_000_500,
            )
            .await
            .unwrap();

        client.migrate_tc_token_on_lid_discovery(pn, lid).await;

        let kept = backend.get_tc_token(lid).await.unwrap().expect("LID row");
        assert_eq!(
            kept.token,
            wacore::types::byte_roles::TcToken::from_vec(b"newer".to_vec())
        );
        assert_eq!(kept.token_timestamp, 1_700_000_500);
    }

    /// Nothing to move must not fail, and must not invent a row.
    #[tokio::test]
    async fn tc_token_migration_is_a_no_op_without_a_pn_token() {
        let client: Arc<Client> = create_test_client().await;
        let pn = "5500000004444";
        let lid = "155555555555555";
        client
            .learn_lid_pn_mapping_fast(lid, pn, LearningSource::Other, true)
            .await;

        client.migrate_tc_token_on_lid_discovery(pn, lid).await;

        let backend = client.persistence_manager.backend();
        assert!(backend.get_tc_token(lid).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn identity_migration_logs_redact_phone_numbers() {
        use crate::test_utils::log_capture;
        use wacore::types::jid::JidExt as _;
        if log_capture::delegated_to_child(
            "client::lid_pn::tests::identity_migration_logs_redact_phone_numbers",
        ) {
            return;
        }
        let capture = log_capture::session();
        let client = create_test_client().await;
        let pn = "19990000004";
        let lid = "100000000000104";
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
            .await
            .unwrap();
        client
            .signal_cache
            .put_identity(&Jid::pn_device(pn, 0).to_protocol_address(), &[7; 32])
            .await;
        client
            .migrate_signal_sessions_on_lid_discovery(pn, lid)
            .await;
        let records = capture.records_for("whatsapp_rust::client::lid_pn");
        assert!(
            records
                .iter()
                .any(|(_, message)| message.contains("Migrated identity"))
        );
        for (_, message) in records {
            if !cfg!(feature = "tracing-pii") {
                assert!(
                    !message.contains(pn),
                    "phone number logged during identity migration"
                );
            }
        }
    }

    /// Identity cleanup still needs a durable flush, but cannot make a failed
    /// session decrypt succeed and must not request a retry.
    #[tokio::test]
    async fn identity_only_migration_flushes_without_requesting_decrypt_retry() {
        use wacore::types::jid::JidExt as _;

        let client: Arc<Client> = create_test_client().await;
        let pn = "5500000002222";
        let lid = "133333333333333";
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
            .await
            .unwrap();
        let pn_addr = Jid::pn_device(pn.to_string(), 0).to_protocol_address();
        let lid_addr = Jid::lid_device(lid.to_string(), 0).to_protocol_address();
        let backend = client.persistence_manager.backend();

        client.signal_cache.put_identity(&pn_addr, &[7; 32]).await;
        client.signal_cache.put_identity(&lid_addr, &[8; 32]).await;
        client.signal_cache.flush(backend.as_ref()).await.unwrap();

        assert!(
            !client
                .migrate_signal_sessions_on_lid_discovery(pn, lid)
                .await,
            "discarding only the stale PN identity cannot help a decrypt retry"
        );
        assert_eq!(backend.load_identity(pn_addr.as_str()).await.unwrap(), None);
        assert_eq!(
            backend.load_identity(lid_addr.as_str()).await.unwrap(),
            Some(crate::IdentityKeyBytes::from_bytes([8; 32])),
            "the destination identity must win and the cleanup must be durable"
        );
    }

    #[tokio::test]
    async fn lid_discovery_retries_pending_migration_flush() {
        use wacore::libsignal::protocol::SessionRecord;
        use wacore::types::jid::JidExt as _;

        let backend = Arc::new(InMemoryBackend::new());
        let client = create_test_client_with_backend(backend.clone()).await;
        let pn = "5500000003333";
        let lid = "144444444444444";
        client
            .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
            .await
            .unwrap();
        let pn_addr = Jid::pn_device(pn, 0).to_protocol_address();
        let lid_addr = Jid::lid_device(lid, 0).to_protocol_address();
        client
            .signal_cache
            .put_session(
                &pn_addr,
                SessionRecord::deserialize(&tagged_session_blob(9)).unwrap(),
            )
            .await;
        client.signal_cache.flush(backend.as_ref()).await.unwrap();

        backend.set_fail_session_writes(true);
        assert!(
            client
                .migrate_signal_sessions_on_lid_discovery(pn, lid)
                .await,
            "the first pass moved a session in memory"
        );
        backend.set_fail_session_writes(false);
        let attempts_before_retry = backend.session_batch_write_count();

        assert!(
            !client
                .migrate_signal_sessions_on_lid_discovery(pn, lid)
                .await,
            "a durability retry must not request another decrypt attempt"
        );
        assert!(backend.session_batch_write_count() > attempts_before_retry);
        assert!(
            backend
                .get_session(pn_addr.as_str())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_session(lid_addr.as_str())
                .await
                .unwrap()
                .is_some()
        );
    }

    // ── `<ack refresh_lid="true">` ────────────────────────────────────────

    /// The refresh is answered under the phone number, so a flagged LID peer
    /// is mapped through the cache first. The device suffix goes with it: the
    /// mapping is per user, not per device.
    #[tokio::test]
    async fn refresh_lid_target_maps_a_lid_peer_to_its_phone_number() {
        let (client, pn, lid) = client_with_peer_mapping().await;

        let peer = Jid::new(lid, Server::Lid).with_device(7);
        assert_eq!(
            client.refresh_lid_target(&peer).await,
            Some(Jid::new(pn, Server::Pn))
        );
    }

    /// A LID we have never resolved has nothing stale to correct, so the flag
    /// must not turn into a usync for a peer we know nothing about.
    #[tokio::test]
    async fn refresh_lid_target_drops_a_lid_peer_with_no_mapping() {
        let client = create_test_client().await;

        let peer = Jid::new("111000099998888", Server::Lid);
        assert_eq!(client.refresh_lid_target(&peer).await, None);
    }

    /// A phone-number peer is already the side the server resolves from, so it
    /// is queried as-is rather than mapped to the LID under suspicion.
    #[tokio::test]
    async fn refresh_lid_target_queries_a_phone_number_peer_directly() {
        let (client, pn, _lid) = client_with_peer_mapping().await;

        let peer = Jid::new(pn, Server::Pn).with_device(2);
        assert_eq!(
            client.refresh_lid_target(&peer).await,
            Some(Jid::new(pn, Server::Pn))
        );
    }

    /// A hosted peer resolves its Signal address from this same cache, so a
    /// hosted ack has to reach the same refresh; the strict `is_lid`/`is_pn`
    /// pair would drop it and leave the mapping stale forever.
    ///
    /// The query keeps `@hosted` rather than flattening to `@s.whatsapp.net`:
    /// usync validates the two as separate servers, so the identity asked about
    /// has to be the one the ack arrived under.
    #[tokio::test]
    async fn refresh_lid_target_keeps_the_hosted_namespace() {
        let (client, pn, lid) = client_with_peer_mapping().await;

        for peer in [
            Jid::new(lid, Server::HostedLid),
            Jid::new(pn, Server::Hosted).with_device(4),
        ] {
            assert_eq!(
                client.refresh_lid_target(&peer).await,
                Some(Jid::new(pn, Server::Hosted)),
                "{peer} must refresh as a hosted identity"
            );
        }
    }

    /// Groups, newsletters and status broadcast carry no LID-PN pair.
    #[tokio::test]
    async fn refresh_lid_target_ignores_non_user_peers() {
        let client = create_test_client().await;

        for peer in [
            Jid::new("120363098765432100", Server::Group),
            Jid::new("120363298765432100", Server::Newsletter),
            Jid::new("status", Server::Broadcast),
        ] {
            assert_eq!(
                client.refresh_lid_target(&peer).await,
                None,
                "{peer} carries no LID-PN pair"
            );
        }
    }

    /// The reservation key for `pn` on the connection the test is running on.
    fn reservation(client: &Client, pn: &str) -> (u64, String) {
        (
            client.connection_generation.load(Ordering::SeqCst),
            Jid::new(pn, Server::Pn).to_string(),
        )
    }

    /// A second ack for an identity already being refreshed must not duplicate
    /// the query. The guard releases on completion, so a later ack still
    /// refreshes.
    #[tokio::test]
    async fn a_refresh_already_in_flight_is_not_started_twice() {
        let (client, pn, _lid) = client_with_peer_mapping().await;
        let key = reservation(&client, pn);

        assert!(
            client
                .pending_lid_refreshes
                .lock()
                .unwrap()
                .insert(key.clone()),
            "the fixture starts with no refresh in flight"
        );

        // Not connected, so a query that got past the guard would fail out
        // rather than hang; what is asserted is that the key survives, i.e.
        // this call did not run the guarded body and drop the key on the way.
        client
            .refresh_lid_mapping_for(Jid::new(pn, Server::Pn))
            .await;
        assert!(
            client.pending_lid_refreshes.lock().unwrap().contains(&key),
            "a coalesced call must leave the in-flight key for its owner to clear"
        );

        client.pending_lid_refreshes.lock().unwrap().remove(&key);
        client
            .refresh_lid_mapping_for(Jid::new(pn, Server::Pn))
            .await;
        assert!(
            !client.pending_lid_refreshes.lock().unwrap().contains(&key),
            "the owning call must clear its key even when the query fails"
        );
    }

    /// A refresh still parked on the old connection's IQ must not suppress the
    /// new connection's. Teardown does not await these detached tasks, so
    /// keyed on the number alone the new ack would be dropped as a duplicate of
    /// a query that is about to fail, and nothing would refresh the mapping.
    #[tokio::test]
    async fn a_stale_reservation_does_not_suppress_the_next_connection() {
        let (client, pn, _lid) = client_with_peer_mapping().await;

        let stale = reservation(&client, pn);
        client
            .pending_lid_refreshes
            .lock()
            .unwrap()
            .insert(stale.clone());

        // What a reconnect does to the generation.
        client.advance_generation_for_test(1, Ordering::SeqCst);

        client
            .refresh_lid_mapping_for(Jid::new(pn, Server::Pn))
            .await;

        assert!(
            client
                .pending_lid_refreshes
                .lock()
                .unwrap()
                .contains(&stale),
            "the new refresh must not touch the old connection's reservation"
        );
        assert!(
            !client
                .pending_lid_refreshes
                .lock()
                .unwrap()
                .contains(&reservation(&client, pn)),
            "the new refresh ran and released its own reservation"
        );
    }

    /// A reservation outlives a disconnect: it belongs to the task that took
    /// it, and only that task releases it. `cleanup_connection_state_inner`
    /// carries why the set is not swept there.
    #[tokio::test]
    async fn a_disconnect_does_not_release_a_live_reservation() {
        let (client, pn, _lid) = client_with_peer_mapping().await;

        let key = reservation(&client, pn);
        client
            .pending_lid_refreshes
            .lock()
            .unwrap()
            .insert(key.clone());

        let _ = client.shutdown().await;

        assert!(
            client.pending_lid_refreshes.lock().unwrap().contains(&key),
            "teardown must leave a live reservation to its owner"
        );
    }
}
