//! App-state collection sync and mutation dispatch.

#[cfg(feature = "bench-harness")]
pub(crate) mod prefetch_bench;

#[cfg(test)]
mod guarded_labels_tests;

use super::*;
pub(crate) use wacore::sync_engine::app_state::{
    BatchedSyncOutcome, BatchedSyncRequest, BootstrapState, CollectionDisposition,
    CollectionRetryState, CriticalSyncPlan, MAX_SYNC_PAGES, Pagination, RETRY_BACKOFF_MAX,
    RecoveryCollection, RecoveryRequest, ReservationSkip, ReservationWait, RetryBudget,
    RetryProgress, ScopeLost, StandDown, SyncHolder, SyncOutcome, SyncScope, SyncSettles,
    Unaccounted, initial_key_retry as initial_app_state_key_retry, next_key_retry,
};

use crate::features::{AppStateError, AppStateResyncMode, AppStateResyncReport};
use crate::request::DEFAULT_IQ_TIMEOUT;
use std::borrow::Cow;
use wacore::appstate::processor::{is_known_app_state_command, sanitize_command};
use wacore::appstate_sync::{AppStateMutationPersistence, MetadataValidatedPatchList};

pub(crate) struct AppStateSyncFailure(Box<AppStateSyncFailureKind>);

impl AppStateSyncFailure {
    fn new(kind: AppStateSyncFailureKind) -> Self {
        Self(Box::new(kind))
    }

    fn kind(&self) -> &AppStateSyncFailureKind {
        &self.0
    }

    pub(crate) fn is_stale_connection(&self) -> bool {
        match self.kind() {
            AppStateSyncFailureKind::StaleConnection => true,
            AppStateSyncFailureKind::PatchConflictRecoveryFailed { source, .. } => {
                source.is_stale_connection()
            }
            _ => false,
        }
    }
}

impl std::fmt::Display for AppStateSyncFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&*self.0, f)
    }
}

impl std::fmt::Debug for AppStateSyncFailure {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for AppStateSyncFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.0)
    }
}

#[derive(thiserror::Error)]
pub(crate) enum AppStateSyncFailureKind {
    #[error("{0}")]
    Store(#[from] wacore::store::error::StoreError),
    #[error("{0}")]
    Sync(#[from] crate::appstate_sync::AppStateSyncError),
    #[error("{0}")]
    AppState(#[from] wacore::appstate::AppStateError),
    #[error("{0}")]
    Processing(#[from] wacore::appstate_sync::AppStateProcessingError),
    #[error("{0}")]
    Preparation(#[from] wacore::appstate_sync::AppStatePreparationError),
    #[error("{0}: {1}")]
    SnapshotIntegrity(
        wacore::appstate::AppStateError,
        #[source] wacore::appstate::validation::ValidationError,
    ),
    #[error("{0}")]
    Validation(#[from] wacore::appstate::validation::ValidationError),
    #[error("{0}")]
    PatchDecode(#[from] wacore::appstate::patch_decode::PatchDecodeError),
    #[error("{0}")]
    Iq(#[from] crate::request::IqError),
    #[error("{0}")]
    Client(#[from] ClientError),
    #[error("{0}")]
    Send(#[from] crate::send::SendError),
    #[error("{0}")]
    SessionEnsure(#[from] SessionEnsureError),
    #[error("{0}")]
    DeviceSync(#[from] crate::usync::DeviceSyncError),
    #[error("{0}")]
    Decode(#[from] waproto::protobuf::DecodeError),
    #[cfg(feature = "mobile-core")]
    #[error("{0}")]
    MobilePrimary(#[from] crate::mobile_primary::PrimaryManagementError),
    #[cfg(feature = "mobile-core")]
    #[error("{0}")]
    MobileSession(#[from] wacore::mobile::MobileSessionError),
    #[error("app-state key request failed for all {peer_count} peer device(s): {failures}")]
    KeyRequestFailedAll { peer_count: usize, failures: String },
    #[error("no peer devices available for app-state key request")]
    NoPeerDevicesForKeyRequest,
    #[error("no own JID available for app-state key request")]
    NoOwnJidForKeyRequest,
    #[error("{0}")]
    PolicyRequired(&'static str),
    #[error("authoritative primary app-state cannot restore a server snapshot")]
    AuthoritativeCannotRestoreSnapshot,
    #[error("app-state decode key(s) for {0:?} still missing after re-request; deferring sync")]
    DecodeKeysMissing(WAPatchName),
    #[error("app-state sync for {name:?} refused fatally by the server ({code}): {text}")]
    SyncRefusedFatal {
        name: WAPatchName,
        code: u16,
        text: String,
    },
    #[error("app-state sync for {name:?} was refused by the server and advanced nothing: {error}")]
    SyncRefusedRetryable {
        name: WAPatchName,
        error: wacore::appstate::patch_decode::CollectionSyncError,
    },
    #[error("app-state patch for {0} not attempted: its bootstrap has not completed")]
    BootstrapIncomplete(String),
    #[error("the connection bound to the app-state request has retired")]
    StaleConnection,
    #[error("unreadable app-state patch response for {collection}: {source}")]
    UnreadablePatchResponse {
        collection: String,
        #[source]
        source: wacore::appstate::patch_decode::PatchDecodeError,
    },
    #[error("app-state patch response collection mismatch: requested {requested}, got {got}")]
    PatchCollectionMismatch {
        requested: String,
        got: &'static str,
    },
    #[error(
        "app-state patch for {collection} conflicted on v{version} and the collection could not be recovered: {source}"
    )]
    PatchConflictRecoveryFailed {
        collection: String,
        version: u64,
        #[source]
        source: AppStateSyncFailure,
    },
    #[error("app-state patch for {collection} rejected: {error}")]
    PatchRejected {
        collection: String,
        error: wacore::appstate::patch_decode::CollectionSyncError,
    },
    #[error("app-state patch for {collection} still conflicting after {attempts} attempts")]
    PatchStillConflicting { collection: String, attempts: usize },
    #[error("{0} is not a known collection, so its conflict cannot be resolved")]
    UnknownConflictCollection(String),
    #[error("re-sync of {0} was deferred to a later connection")]
    ConflictResyncDeferred(String),
    #[error("recovering {collection} did not move it past v{version}")]
    ConflictRecoveryDidNotAdvance { collection: String, version: u64 },
}

impl std::fmt::Debug for AppStateSyncFailureKind {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl<T: Into<AppStateSyncFailureKind>> From<T> for AppStateSyncFailure {
    fn from(value: T) -> Self {
        Self::new(value.into())
    }
}

fn from_processing_error(
    error: wacore::appstate_sync::AppStateProcessingError,
) -> AppStateSyncFailure {
    use wacore::appstate_sync::{
        AppStatePreparationError, AppStatePreparationErrorKind, AppStateProcessingError,
        AppStateProcessingErrorKind,
    };
    match error.into_kind() {
        AppStateProcessingErrorKind::Preparation(error) => match error.into_kind() {
            AppStatePreparationErrorKind::SnapshotIntegrity(error) => {
                AppStateSyncFailure::new(AppStateSyncFailureKind::SnapshotIntegrity(
                    wacore::appstate::AppStateError::SnapshotMACMissing,
                    error,
                ))
            }
            AppStatePreparationErrorKind::Validation(error) => error.into(),
            other => AppStatePreparationError::new(other).into(),
        },
        AppStateProcessingErrorKind::Store(error) => error.into(),
        AppStateProcessingErrorKind::Sync(error) => error.into(),
        AppStateProcessingErrorKind::AppState(error) => error.into(),
        other => AppStateProcessingError::new(other).into(),
    }
}

/// What a global app-state IQ refusal asks the retry schedulers to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlobalIqOutcome {
    /// Web maps these codes to its fatal syncd error. The affected work ends
    /// for this trigger instead of spending the retry budget on it.
    Fatal,
    /// Retryable, with the server-directed delay as a floor under the local
    /// budget delay. Zero when the server sent no hint.
    RetryAfter(Duration),
}

/// Classify a failure that came from the sync IQ itself, before any
/// per-collection buckets exist.
///
/// Only a direct [`AppStateSyncFailureKind::Iq`] counts. A nested refusal
/// (media, store, conflict recovery) has its own handling.
///
/// Backoff is seconds here by SDK contract. Web syncd never sees its hint:
/// the error stores `backoff`, the mapping reads `errorBackoff`, and the
/// timer falls back to zero. The one-hour cap bounds the hint.
pub(crate) fn global_iq_outcome(error: &AppStateSyncFailure) -> Option<GlobalIqOutcome> {
    let (code, backoff) = match error.kind() {
        AppStateSyncFailureKind::Iq(crate::request::IqError::ServerError {
            code, backoff, ..
        }) => (*code, *backoff),
        AppStateSyncFailureKind::Iq(crate::request::IqError::Unclassified(
            wacore::request::IqError::ServerError { code, backoff, .. },
        )) => (*code, *backoff),
        _ => return None,
    };
    if matches!(code, 400 | 404 | 405 | 406) {
        return Some(GlobalIqOutcome::Fatal);
    }
    let floor = backoff
        .map(|secs| Duration::from_secs(u64::from(secs)).min(RETRY_BACKOFF_MAX))
        .unwrap_or_default();
    Some(GlobalIqOutcome::RetryAfter(floor))
}

/// Parks the first fatally classified batched sync outcome after the
/// classification and before the caller acts on it. Tests use it to fire
/// connection retirement in that window with certainty instead of racing
/// the answer against the signal.
#[cfg(test)]
pub(crate) struct FatalSyncOutcomeGate {
    claimed: AtomicBool,
    arrived: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
}

#[cfg(test)]
impl FatalSyncOutcomeGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            claimed: AtomicBool::new(false),
            arrived: tokio::sync::Semaphore::new(0),
            release: tokio::sync::Semaphore::new(0),
        })
    }

    async fn park(&self) {
        if self.claimed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.arrived.add_permits(1);
        self.release
            .acquire()
            .await
            .expect("the classification gate semaphore is never closed")
            .forget();
    }

    pub(crate) async fn wait_until_classified(&self) {
        self.arrived
            .acquire()
            .await
            .expect("the classification gate semaphore is never closed")
            .forget();
    }

    pub(crate) fn release_worker(&self) {
        self.release.add_permits(1);
    }
}

fn global_fatal_outcome(collections: &[WAPatchName]) -> BatchedSyncOutcome {
    BatchedSyncOutcome {
        fatal: collections.to_vec(),
        ..Default::default()
    }
}

fn app_state_error_marker(error: &AppStateSyncFailure) -> Option<&wacore::appstate::AppStateError> {
    if let AppStateSyncFailureKind::SnapshotIntegrity(marker, _) = error.kind() {
        return Some(marker);
    }
    crate::error::ErrorChainExt::sources(error)
        .find_map(|source| source.downcast_ref::<wacore::appstate::AppStateError>())
}

pub(crate) struct AppStateDownloads {
    config: crate::AppStateDownloadConfig,
    budget: std::sync::OnceLock<crate::download::memory::MemoryBudget>,
}

impl AppStateDownloads {
    pub(crate) fn new(config: crate::AppStateDownloadConfig) -> Self {
        Self {
            config,
            budget: std::sync::OnceLock::new(),
        }
    }

    fn budget(&self) -> &crate::download::memory::MemoryBudget {
        self.budget
            .get_or_init(|| crate::download::memory::MemoryBudget::new(self.config.max_bytes()))
    }
}

enum BlobKind {
    Snapshot(WAPatchName),
    Mutation(u64),
}

// Release builds can admit download metadata only through the owned validation
// token. Resource tests have a separate view for their intentionally raw fixtures.
enum PrefetchMetadata<'a> {
    Checked(&'a MetadataValidatedPatchList),
    #[cfg(test)]
    ResourceTest(&'a wacore::appstate::patch_decode::PatchList),
}
impl<'a> PrefetchMetadata<'a> {
    fn list(self) -> Option<&'a wacore::appstate::patch_decode::PatchList> {
        match self {
            Self::Checked(checked) => checked.can_download().then_some(checked.list()),
            #[cfg(test)]
            Self::ResourceTest(list) => Some(list),
        }
    }
}

type PrefetchedBlobs =
    HashMap<String, Result<bytes::Bytes, Arc<crate::download::ClientDownloadError>>>;

#[derive(Debug)]
struct BlobDownloadFailure(Arc<crate::download::ClientDownloadError>);

impl std::fmt::Display for BlobDownloadFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self.0.as_ref(), formatter)
    }
}

impl std::error::Error for BlobDownloadFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        // Arc delegates source() past the concrete error. Preserve its type so
        // the collection caller can recover the download classification too.
        Some(self.0.as_ref())
    }
}

fn external_blob_resolver(
    blobs: &PrefetchedBlobs,
) -> impl Fn(
    &wa::ExternalBlobReference,
) -> Result<bytes::Bytes, wacore::appstate_sync::ExternalBlobError>
+ '_ {
    use wacore::appstate_sync::ExternalBlobError;
    move |ext| {
        let path = ext
            .direct_path
            .as_ref()
            .ok_or(ExternalBlobError::MissingDirectPath)?;
        match blobs.get(path) {
            Some(Ok(blob)) => Ok(blob.clone()),
            Some(Err(error)) => Err(ExternalBlobError::download(BlobDownloadFailure(
                error.clone(),
            ))),
            None => Err(ExternalBlobError::NotPrefetched(path.clone())),
        }
    }
}

struct AppStateClientPersistence {
    client: std::sync::Weak<Client>,
    persistence: Arc<PersistenceManager>,
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl AppStateMutationPersistence for AppStateClientPersistence {
    async fn persist_status_privacy(
        &self,
        action: &wa::sync_action_value::StatusPrivacyAction,
    ) -> wacore::store::error::Result<()> {
        self.persistence.persist_status_privacy(action).await
    }

    async fn persist_lid_pn_mappings(
        &self,
        mappings: Vec<(String, String)>,
    ) -> wacore::store::error::Result<()> {
        let client = self.client.upgrade().ok_or_else(|| {
            wacore::store::error::StoreError::Io(std::io::Error::other(
                "app-state client dropped before mapping persistence",
            ))
        })?;
        client
            .add_lid_pn_mappings(mappings, crate::lid_pn_cache::LearningSource::Other)
            .await
            .map(|_| ())
            .map_err(|error| {
                wacore::store::error::StoreError::Io(std::io::Error::other(error.to_string()))
            })
    }

    async fn persist_wasa_root_secrets(
        &self,
        updates: Vec<wacore::appstate_sync::WasaRootMutation>,
    ) -> wacore::store::error::Result<()> {
        let client = self.client.upgrade().ok_or_else(|| {
            wacore::store::error::StoreError::Io(std::io::Error::other(
                "app-state client dropped before WASA root persistence",
            ))
        })?;
        if !client.cache_config.msg_secret_policy.persists() {
            return Ok(());
        }
        let Some(own_lid) = client.lid().map(|j| j.to_non_ad()) else {
            return Ok(());
        };
        use wa::sync_action_value::wasa_root_secret_action::root_secret_entry::Status;
        let now = client.runtime.wall_time_secs();
        let backend = self.persistence.backend();
        let sender_jid = own_lid.to_string();

        for update in updates {
            let bot = update.bot.to_non_ad();
            let mut entries = Vec::with_capacity(update.action.secrets.len());
            for entry in &update.action.secrets {
                let (Some(id), Some(secret_bytes)) =
                    (entry.id.as_deref(), entry.root_secret.as_deref())
                else {
                    continue;
                };
                if id.is_empty() {
                    continue;
                }
                let Ok(secret) = wacore::store::traits::MessageSecret::try_from(secret_bytes)
                else {
                    continue;
                };
                entries.push(wacore::store::traits::WasaAppStateRootEntry {
                    id: id.to_owned(),
                    secret,
                    epoch: entry.epoch.unwrap_or(0),
                    is_active: entry.status == Some(Status::ACTIVE),
                });
            }
            let update = wacore::store::traits::WasaRootUpdate::AppState {
                revision: update.revision,
                sender_jid: sender_jid.clone(),
                entries,
            };
            client
                .wasa()
                .apply_update(backend.as_ref(), &bot.to_string(), update, now)
                .await?;
        }
        Ok(())
    }
}

const APP_STATE_KEY_REQUEST_DEDUP: Duration = Duration::from_secs(24 * 3600);
const APP_STATE_KEY_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const APP_STATE_KEY_PARTIAL_RETRY: Duration = Duration::from_secs(10);
/// How many times an outgoing patch is rebuilt against a newer base before the
/// send gives up. WA Web's `serverSync` runs the same resolve-and-retry loop
/// with `y = 5` (`WAWebSyncdServerSync`).
const APP_STATE_PATCH_SEND_ATTEMPTS: usize = 5;
/// How long a sync waits for another writer to release a collection.
///
/// A holder's honest worst case is not derivable: a patch send keeps the
/// reservation across `fetch_app_state_with_retry_inner`, which may page up to
/// `MAX_SYNC_PAGES` IQs, so any bound short enough to be useful can
/// expire on healthy work. What makes the bound safe is not its size but that
/// running out is never lossy — the collection comes back `retryable` and the
/// retry scheduler picks it up. This value covers the common case
/// ([`APP_STATE_PATCH_SEND_ATTEMPTS`] attempts of [`DEFAULT_IQ_TIMEOUT`], plus
/// one) so the scheduler is the exception rather than the rule. The bound exists
/// because the sync worker's intake loop runs non-history tasks inline, so a
/// reservation that never releases would stall everything queued behind it.
const APP_STATE_RESERVATION_WAIT: Duration =
    Duration::from_secs(DEFAULT_IQ_TIMEOUT.as_secs() * (APP_STATE_PATCH_SEND_ATTEMPTS as u64 + 1));
use wacore::sync_engine::app_state::RETRY_MAX_ATTEMPTS as APP_STATE_RETRY_MAX_ROUNDS;
#[cfg(test)]
use wacore::sync_engine::app_state::{
    RETRY_BACKOFF_MAX as APP_STATE_RETRY_BACKOFF_MAX,
    RETRY_BACKOFF_MIN as APP_STATE_RETRY_BACKOFF_MIN, retry_backoff as app_state_retry_backoff,
};

/// Whether an attempt that ended this way leaves the collection still owed a
/// sync.
///
/// One function rather than a condition rewritten at each caller, and phrased
/// so that only [`SyncOutcome::Completed`] discharges the request: a deferral,
/// an error, a variant added later — all keep it. The alternative is to
/// enumerate the ways to fail, and the ways to fail is exactly the list that
/// kept turning out to be one short.
fn sync_still_owed<E>(outcome: &Result<SyncOutcome, E>) -> bool {
    !matches!(outcome, Ok(SyncOutcome::Completed))
}

/// The initial-bootstrap flag, tagged with the connection that last wrote it.
///
/// A plain flag cannot be settled safely. Deciding whether the writer still owns
/// the connection and then writing are two operations, and every attempt to
/// bridge them failed a different way: checking first missed a retirement in the
/// gap, and rolling back afterwards clobbered whatever the replacement had
/// written in the meantime. Packing the generation into the same word makes the
/// pair a single compare-and-swap, so a writer from a retired connection simply
/// loses — there is no window left to lose in.
#[derive(Debug)]
pub(crate) struct BootstrapGate(AtomicU64);

impl BootstrapGate {
    /// Armed by pairing before any connection exists, so generation zero owns
    /// the first write and every later connection outranks it.
    pub(crate) fn new(outstanding: bool) -> Self {
        Self(AtomicU64::new(BootstrapState::new(outstanding).word()))
    }

    /// Whether the bootstrap still owes work, whoever last said so.
    pub(crate) fn is_armed(&self) -> bool {
        BootstrapState::from_word(self.0.load(Ordering::Acquire)).is_armed()
    }

    /// Arm for a fresh pairing, above every connection that already exists.
    ///
    /// Both bounds matter, and each was wrong on its own:
    ///
    /// Tagging above *every* generation made the gate unclearable. A freshly
    /// paired client re-ran the 180s critical bootstrap on every connect for the
    /// life of the session, however many times that bootstrap succeeded.
    ///
    /// Tagging at zero made it clearable by anything, including a scope opened
    /// on the connection that is live when `pair-success` arrives. Its
    /// `settle_bootstrap(scope, false)` would clear the arm before the pairing
    /// reconnect ever happens, and the replacement connection would find nothing
    /// owed and skip the sync pairing exists to request.
    ///
    /// One past the current generation is the bound that says what is meant:
    /// nothing already in flight can clear this, and the next connection — the
    /// one the forced 515 brings up — can.
    ///
    /// A floor rather than an assignment, because `current_generation` is a
    /// sample and the tag is shared with [`Self::settle`]. An unconditional
    /// store can lower a tag a newer connection already set — the one case where
    /// arming would make the gate *easier* to clear — and it broke the rule
    /// `settle_bootstrap` relies on, that the tag only ever moves forward. Both
    /// writers now obey it.
    pub(crate) fn arm_for_pairing(&self, current_generation: u64) {
        let mut current = self.0.load(Ordering::Acquire);
        loop {
            // One past *both*, not just past the sample. `settle` admits an
            // equal generation — that is a connection revising its own answer,
            // which it is entitled to do — so a tag merely level with an
            // existing one still lets that connection clear the arm.
            let next = BootstrapState::from_word(current).arm_for_pairing(current_generation);
            match self.0.compare_exchange_weak(
                current,
                next.word(),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(observed) => current = observed,
            }
        }
    }

    /// Record `outstanding` on behalf of `generation`, unless a newer connection
    /// has already had its say.
    ///
    /// Returns whether the write took. A stale writer losing here is the point,
    /// not a failure.
    pub(crate) fn settle(&self, generation: u64, outstanding: bool) -> bool {
        let mut current = self.0.load(Ordering::Acquire);
        loop {
            // Strictly newer wins. Equal is the same connection revising its own
            // answer, which it is entitled to do.
            let Some(next) = BootstrapState::from_word(current).settle(generation, outstanding)
            else {
                return false;
            };
            match self.0.compare_exchange_weak(
                current,
                next.word(),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }
}

const RECOVERY_HOLDER: SyncHolder = SyncHolder::PatchSend;

/// What a pending retry scheduler is responsible for.
///
/// Claims are per collection, so an unrelated collection never waits behind
/// a scheduler that does not cover it, and a subset report merges into the
/// owner that already covers it instead of asking again. The two scheduler
/// kinds stay apart: merging a full-sync task into an incremental one would
/// lose the snapshot it asked for, and a batched fetch is not a task fetch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RetryClaimKey {
    Batched(WAPatchName),
    Task { name: WAPatchName, full_sync: bool },
}

/// Settlement for one bootstrap report that split across several retry
/// owners. Created only for such a report, so an idle registry carries none
/// of it. Each participant slice resolves once, clean or dirty. The gate is
/// stood down only when every participant resolved cleanly on the report's
/// generation; any dirty slice, any refusal to participate, or a generation
/// move leaves it armed.
#[derive(Debug)]
pub(crate) struct SplitSettlement {
    generation: u64,
    id: u64,
    state: std::sync::Mutex<SplitSettlementState>,
}

static NEXT_SPLIT_SETTLEMENT_ID: AtomicU64 = AtomicU64::new(1);

/// One owner's participation in a split settlement. The generation whose
/// bootstrap it may settle rides on the obligation itself. A newer
/// obligation replaces an older slot; an older one never displaces a newer
/// slot.
pub(crate) type SplitSettlementAttach = Arc<SplitSettlement>;

fn attach_settlement(
    obligation: &mut Option<SplitSettlementAttach>,
    pending: SplitSettlementAttach,
) -> bool {
    match obligation {
        None => {
            *obligation = Some(pending);
            true
        }
        Some(current) if pending.generation() > current.generation() => {
            *obligation = Some(pending);
            true
        }
        Some(_) => false,
    }
}

/// Decision from the scheduler admission step, taken after holders were
/// waited out and reservations held, immediately before the fetch starts.
#[derive(Debug)]
pub(crate) enum AdmissionStep {
    /// Start the fetch with the reserved names.
    Admitted,
    /// A merged floor still stands. Nothing was sent or sealed.
    Floored,
    /// New names joined during the holder wait. Release the reservations,
    /// wait those holders out guard-free, and admit again.
    Joined(Vec<WAPatchName>),
    /// Nothing is sendable and nothing new joined. Seal nothing.
    HeldOnly,
}

/// Outcome of trying to start a fetch attempt under the owner lock.
#[derive(Debug)]
enum BeginAttempt {
    /// The attempt starts now. Merged extras were taken with it.
    Started,
    /// A merged floor still stands. Nothing was marked or taken.
    Floored,
}

#[derive(Debug)]
struct SplitSettlementState {
    outstanding: usize,
    poisoned: bool,
    /// Forwarding to the surviving root after a same-generation union.
    /// Union only ever forwards a higher id to a lower id root, so
    /// chains strictly decrease and cannot cycle.
    forward: Option<Arc<SplitSettlement>>,
}

impl SplitSettlement {
    fn new(generation: u64, outstanding: usize) -> Arc<Self> {
        Arc::new(Self {
            generation,
            id: NEXT_SPLIT_SETTLEMENT_ID.fetch_add(1, Ordering::Relaxed),
            state: std::sync::Mutex::new(SplitSettlementState {
                outstanding,
                poisoned: false,
                forward: None,
            }),
        })
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// The surviving root for this settlement after any unions.
    pub(crate) fn resolve(self: &Arc<Self>) -> Arc<Self> {
        let mut current = Arc::clone(self);
        loop {
            let next = {
                let state = current.state.lock().unwrap_or_else(|p| p.into_inner());
                state.forward.clone()
            };
            match next {
                None => return current,
                Some(forward) if Arc::ptr_eq(&forward, &current) => return current,
                Some(forward) => current = forward,
            }
        }
    }

    /// Union two same-generation settlements into one completion
    /// relationship. The smaller-id root survives; the victim's
    /// outstanding count and poisoned flag fold into it exactly once
    /// under both locks, and every later vote on either obligation
    /// resolves to the survivor. Callers hold the registry lock, so
    /// unions are serialized against each other, and reports lock only
    /// the resolved root, so the merged counts can neither lose nor
    /// double-count a slice. The survivor settles the gate exactly
    /// once, when its merged outstanding count reaches zero.
    pub(crate) fn union_roots(first: Arc<Self>, second: Arc<Self>) -> Arc<Self> {
        let first = first.resolve();
        let second = second.resolve();
        if Arc::ptr_eq(&first, &second) {
            return first;
        }
        let (survivor, victim) = if first.id < second.id {
            (first, second)
        } else {
            (second, first)
        };
        let mut survivor_state = survivor.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut victim_state = victim.state.lock().unwrap_or_else(|p| p.into_inner());
        survivor_state.outstanding = survivor_state
            .outstanding
            .saturating_add(victim_state.outstanding);
        survivor_state.poisoned |= victim_state.poisoned;
        victim_state.outstanding = 0;
        victim_state.forward = Some(Arc::clone(&survivor));
        drop(survivor_state);
        drop(victim_state);
        survivor
    }

    /// Resolve one slice. Returns the value to settle the gate with when this
    /// was the last slice on the report's generation, and nothing while
    /// slices remain or once the generation has retired.
    pub(crate) fn report(self: &Arc<Self>, dirty: bool, generation: u64) -> Option<bool> {
        let mut root = self.resolve();
        loop {
            let forward = {
                let mut state = root.state.lock().unwrap_or_else(|p| p.into_inner());
                if state.forward.is_none() {
                    if root.generation != generation {
                        return None;
                    }
                    if dirty {
                        state.poisoned = true;
                    }
                    state.outstanding = state.outstanding.saturating_sub(1);
                    return (state.outstanding == 0).then_some(state.poisoned);
                }
                state.forward.clone().expect("forward was just checked")
            };
            if Arc::ptr_eq(&forward, &root) {
                return None;
            }
            // The root moved under the first lock attempt. Follow the
            // forward chain instead of decrementing the old root, whose
            // count the union already folded into the survivor.
            root = forward.resolve();
        }
    }

    /// Add slices that were not counted at creation. Callers hold the
    /// registry lock and attach the obligation, or extend it as the one
    /// governing obligation, before any of the new slices can resolve,
    /// so no report can observe the count short-handed in between.
    pub(crate) fn add_participants(self: &Arc<Self>, count: usize) {
        if count == 0 {
            return;
        }
        let mut root = self.resolve();
        loop {
            let forward = {
                let mut state = root.state.lock().unwrap_or_else(|p| p.into_inner());
                if state.forward.is_none() {
                    state.outstanding = state.outstanding.saturating_add(count);
                    return;
                }
                state.forward.clone().expect("forward was just checked")
            };
            if Arc::ptr_eq(&forward, &root) {
                return;
            }
            root = forward.resolve();
        }
    }

    /// A would-be participant refused its slot, so the report can never
    /// prove every slice clean. Its slot is given up and the rest still
    /// resolve, ending armed.
    fn exclude(self: &Arc<Self>) {
        let mut root = self.resolve();
        loop {
            let forward = {
                let mut state = root.state.lock().unwrap_or_else(|p| p.into_inner());
                if state.forward.is_none() {
                    state.poisoned = true;
                    state.outstanding = state.outstanding.saturating_sub(1);
                    return;
                }
                state.forward.clone().expect("forward was just checked")
            };
            if Arc::ptr_eq(&forward, &root) {
                return;
            }
            root = forward.resolve();
        }
    }
}

/// Work merged into a live retry scheduler by a duplicate schedule call.
///
/// `accepting` is the handshake that keeps a merge from being swallowed:
/// the owner flips it under this lock only when no merged work is left
/// unapplied, and a schedule call that finds it flipped spawns a fresh
/// scheduler instead of recording into a finishing one.
#[derive(Debug)]
struct RetryMergeState {
    accepting: bool,
    extra: Vec<WAPatchName>,
    /// Generation of the newest merged stranded fact. Facts count only for
    /// that generation's settlement evidence, so a retired generation's
    /// fatal sibling cannot poison a replacement bootstrap, and a fresh
    /// generation's fact survives the rebind discard.
    stranded_generation: Option<u64>,
    settles: Option<(SyncSettles, u64)>,
    /// Earliest instant the next send may leave, from the longest delay
    /// floor any merged report carried. A fixed deadline, never a duration
    /// restarted at each wake: successive merges can only push it out.
    not_before: Option<wacore::time::Instant>,
    /// Whether this owner has already made a fetch attempt. A name first
    /// covered after that point must not ride the older budget.
    attempted: bool,
    /// Split-settlement participation waiting for the owner to attach it at
    /// its next completed round.
    settlement: Option<SplitSettlementAttach>,
    /// Names this owner's pending settlement slice covers, recorded
    /// with the obligation. Closure coverage is decided against these,
    /// never by generation alone.
    settlement_mask: CollectionSet,
    /// Names the pending settles upgrade covers, accumulated per
    /// generation in apply_merge.
    settles_mask: CollectionSet,
    /// Last settles upgrade taken by a drain, kept so the next
    /// admission can fold authority absorbed after the previous seal
    /// into the admitted snapshot instead of losing sight of it.
    drained_settles: Option<(SyncSettles, u64)>,
    drained_settles_mask: CollectionSet,
    /// Last settlement taken by a drain, kept likewise.
    drained_settlement: Option<u64>,
    /// Authority admissions have actually covered, folded at each seal
    /// from pending and drained slots. Authority arriving after a seal
    /// is absent here until a later admission covers it.
    admitted: AdmittedAuthority,
    /// Generation of the obligation this owner most recently attached, so a
    /// replacement from a newer generation can take the slot while an older
    /// report arriving late cannot displace it.
    obligation_attached: Option<u64>,
    /// The attached obligation itself, retained beside its generation so a
    /// later schedule can still join it (and count its new slices) after
    /// the pending slot has been taken into the owner's local attach.
    attached_obligation: Option<SplitSettlementAttach>,
}

/// Shared state for one retry scheduler and every duplicate report that
/// merged into it. Held by the scheduler task and by the claim registry in
/// [`SyncInFlight`]; it never holds the client, so a sleeping scheduler
/// stays weakly owned exactly as it was before coalescing.
struct RetrySchedulerShared {
    state: std::sync::Mutex<RetryMergeState>,
}

/// Upgrades taken by one drain, including the names the drained
/// settlement slice covers.
struct DrainedUpgrades {
    stranded_generation: Option<u64>,
    settles: Option<(SyncSettles, u64)>,
    settlement: Option<SplitSettlementAttach>,
    settlement_mask: CollectionSet,
    admitted: AdmittedAuthority,
    drained_settles_mask: CollectionSet,
}

/// Authority an admission seal has covered, with the exact name set
/// each slot covered at the seals that folded it in.
#[derive(Clone, Copy, Debug, Default)]
struct AdmittedAuthority {
    settles: Option<(SyncSettles, u64)>,
    settles_mask: CollectionSet,
    settlement: Option<u64>,
}

impl RetrySchedulerShared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: std::sync::Mutex::new(RetryMergeState {
                accepting: true,
                extra: Vec::new(),
                stranded_generation: None,
                settles: None,
                not_before: None,
                attempted: false,
                settlement: None,
                settlement_mask: CollectionSet::default(),
                settles_mask: CollectionSet::default(),
                drained_settles: None,
                drained_settles_mask: CollectionSet::default(),
                drained_settlement: None,
                admitted: AdmittedAuthority::default(),
                obligation_attached: None,
                attached_obligation: None,
            }),
        })
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, RetryMergeState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn apply_merge(
        state: &mut RetryMergeState,
        extra: &[WAPatchName],
        stranded: Option<u64>,
        settles: Option<(SyncSettles, u64)>,
        not_before: Option<wacore::time::Instant>,
    ) {
        // Deduped at the door: a stream of duplicate reports for one
        // collection must not grow this vec without bound.
        for &name in extra {
            if !state.extra.contains(&name) {
                state.extra.push(name);
            }
        }
        if let Some(generation) = stranded {
            state.stranded_generation = Some(match state.stranded_generation {
                Some(existing) => existing.max(generation),
                None => generation,
            });
        }
        if let Some((SyncSettles::InitialSync, generation)) = settles
            && match state.settles {
                Some((_, existing)) => generation >= existing,
                None => true,
            }
        {
            let same_authority = state.settles == settles;
            state.settles = settles;
            let merged_mask: CollectionSet = extra.iter().copied().collect();
            if same_authority {
                state.settles_mask = state.settles_mask.union(merged_mask);
            } else {
                state.settles_mask = merged_mask;
            }
        }
        if let Some(not_before) = not_before {
            state.not_before = Some(match state.not_before {
                Some(existing) => existing.max(not_before),
                None => not_before,
            });
        }
    }

    /// Record duplicate work. Returns false when the owner is finishing, in
    /// which case the caller treats the collection as unclaimed.
    fn merge(
        &self,
        extra: &[WAPatchName],
        stranded: Option<u64>,
        settles: Option<(SyncSettles, u64)>,
        not_before: Option<wacore::time::Instant>,
    ) -> bool {
        let mut state = self.lock_state();
        if !state.accepting {
            return false;
        }
        Self::apply_merge(&mut state, extra, stranded, settles, not_before);
        true
    }

    /// Fold a newly covered name into this owner only while it has made no
    /// attempt yet, checked and recorded under the same lock. After a first
    /// attempt the caller gives the name its own scheduler instead, so it
    /// never inherits this owner's remaining delay or budget.
    fn merge_if_unattempted(
        &self,
        extra: &[WAPatchName],
        stranded: Option<u64>,
        settles: Option<(SyncSettles, u64)>,
        not_before: Option<wacore::time::Instant>,
    ) -> bool {
        let mut state = self.lock_state();
        if !state.accepting || state.attempted {
            return false;
        }
        Self::apply_merge(&mut state, extra, stranded, settles, not_before);
        true
    }

    /// Prepare one fetch attempt: test the merged floor against `now` and
    /// take the merged extras in the same lock acquisition. Marking the
    /// attempt started is separate, at the point the fetch actually
    /// reaches the server, so a name joining while this owner waits out a
    /// holder still finds the fold window open.
    fn begin_attempt(&self, now: wacore::time::Instant) -> BeginAttempt {
        let mut state = self.lock_state();
        if let Some(deadline) = state.not_before
            && deadline > now
        {
            return BeginAttempt::Floored;
        }
        let _ = std::mem::take(&mut state.extra);
        BeginAttempt::Started
    }

    /// The scheduler's admission step, taken under this lock with the
    /// reservations already held: validate the final floor against the
    /// full set under consideration, and seal only when a fetch is
    /// actually going to start. New names go back as Joined for the caller
    /// to wait and reserve before admitting again, with the attempt still
    /// unmarked and the extras still recorded here, so an error return or
    /// a dropped round re-offers them on the next attempt instead of
    /// losing them inside the failed fetch.
    fn admit_for_fetch(
        &self,
        collections: &[WAPatchName],
        sendable: bool,
        now: wacore::time::Instant,
    ) -> AdmissionStep {
        let mut state = self.lock_state();
        if let Some(deadline) = state.not_before
            && deadline > now
        {
            return AdmissionStep::Floored;
        }
        let new_names: Vec<WAPatchName> = state
            .extra
            .iter()
            .filter(|name| !collections.contains(name))
            .copied()
            .collect();
        if !new_names.is_empty() {
            return AdmissionStep::Joined(new_names);
        }
        if !sendable {
            return AdmissionStep::HeldOnly;
        }
        // Fold pending and drained authority into the admitted snapshot
        // in one pass, under the same lock: newer generations replace,
        // equal generations union masks, older slots are ignored.
        // Authority absorbed after an earlier seal is seen by this
        // covering admission; authority arriving after this seal stays
        // distinguishable.
        for (slot, mask) in [
            (state.settles, state.settles_mask),
            (state.drained_settles, state.drained_settles_mask),
        ] {
            if let Some((settles_kind, generation)) = slot {
                match state.admitted.settles {
                    Some((_, admitted_generation)) if generation < admitted_generation => {}
                    Some((_, admitted_generation)) if generation == admitted_generation => {
                        state.admitted.settles_mask = state.admitted.settles_mask.union(mask);
                    }
                    _ => {
                        state.admitted.settles = Some((settles_kind, generation));
                        state.admitted.settles_mask = mask;
                    }
                }
            }
        }
        let best_settlement_generation = [
            state.settlement.as_ref().map(|arc| arc.generation()),
            state.drained_settlement,
        ]
        .into_iter()
        .flatten()
        .max();
        if let Some(generation) = best_settlement_generation
            && state
                .admitted
                .settlement
                .is_none_or(|admitted| generation >= admitted)
        {
            state.admitted.settlement = Some(generation);
        }
        state.extra.clear();
        state.attempted = true;
        AdmissionStep::Admitted
    }

    /// Register split-settlement participation. Returns false when this
    /// owner already carries an obligation from this or a newer generation,
    /// in which case the caller counts the slice as unresolved rather than
    /// displacing it. A newer generation replaces the pending slot and
    /// clears the attachment record, leaving the retired obligation
    /// unresolved behind it.
    fn merge_settlement(&self, obligation: Arc<SplitSettlement>, names: CollectionSet) -> bool {
        let generation = obligation.generation();
        let mut state = self.lock_state();
        if !state.accepting {
            return false;
        }
        if let Some(attached) = state.obligation_attached
            && attached >= generation
        {
            return false;
        }
        if let Some(pending) = &state.settlement
            && pending.generation() >= generation
        {
            return false;
        }
        state.settlement = Some(obligation);
        state.settlement_mask = names;
        state.obligation_attached = None;
        state.attached_obligation = None;
        true
    }

    /// The obligation this owner already carries for `generation`, from
    /// either its pending slot or its last local attachment.
    fn carried_obligation(&self, generation: u64) -> Option<SplitSettlementAttach> {
        let state = self.lock_state();
        state
            .settlement
            .clone()
            .filter(|arc| arc.generation() == generation)
            .or_else(|| {
                state
                    .attached_obligation
                    .clone()
                    .filter(|arc| arc.generation() == generation)
            })
    }

    /// Take the pending settlement only when it is not newer than the
    /// consuming generation. A newer obligation stays pending for the
    /// drain that runs on its own generation.
    fn take_settlement(&self, generation: u64) -> Option<(SplitSettlementAttach, CollectionSet)> {
        let mut state = self.lock_state();
        if let Some(pending) = &state.settlement
            && pending.generation() > generation
        {
            return None;
        }
        let settlement = state.settlement.take()?;
        let mask = std::mem::take(&mut state.settlement_mask);
        state.obligation_attached = Some(settlement.generation());
        state.attached_obligation = Some(Arc::clone(&settlement));
        Some((settlement, mask))
    }

    fn is_accepting(&self) -> bool {
        self.lock_state().accepting
    }

    /// Fold merged extras into the caller's authoritative set, in place
    /// and under this lock, so no cloned snapshot is taken before the
    /// holder waits. Extras stay recorded here until admission seals.
    fn merge_extra_into(&self, collections: &mut Vec<WAPatchName>) {
        let state = self.lock_state();
        for &name in &state.extra {
            if !collections.contains(&name) {
                collections.push(name);
            }
        }
    }

    /// Take merged upgrades at or before `generation`, preserving newer
    /// ones in place for the drain that runs on their generation. Taking
    /// and filtering them here would spend a fresh report's authority and
    /// stranded evidence on a round from the generation before it.
    fn drain_upgrades(&self, generation: u64) -> DrainedUpgrades {
        let mut state = self.lock_state();
        let stranded_generation = match state.stranded_generation {
            Some(seen) if seen <= generation => state.stranded_generation.take(),
            _ => None,
        };
        let settles = match state.settles {
            Some((_, seen)) if seen <= generation => {
                let taken = state.settles.take();
                state.drained_settles = taken;
                state.drained_settles_mask = std::mem::take(&mut state.settles_mask);
                taken
            }
            _ => None,
        };
        let settlement = match &state.settlement {
            Some(pending) if pending.generation() <= generation => state.settlement.take(),
            _ => None,
        };
        let settlement_mask = if let Some(arc) = &settlement {
            state.obligation_attached = Some(arc.generation());
            state.attached_obligation = Some(Arc::clone(arc));
            state.drained_settlement = Some(arc.generation());
            let mask = state.settlement_mask;
            state.settlement_mask = CollectionSet::default();
            mask
        } else {
            CollectionSet::default()
        };
        DrainedUpgrades {
            stranded_generation,
            settles,
            settlement,
            settlement_mask,
            admitted: state.admitted,
            drained_settles_mask: state.drained_settles_mask,
        }
    }

    fn admitted_snapshot(&self) -> AdmittedAuthority {
        self.lock_state().admitted
    }

    fn not_before(&self) -> Option<wacore::time::Instant> {
        self.lock_state().not_before
    }

    /// Whether this owner carries bootstrap settlement authority for
    /// `generation` in any slot: a pending, drained or admitted settles
    /// upgrade, or a split-settlement obligation pending or attached.
    fn carries_bootstrap_authority(&self, generation: u64) -> bool {
        let state = self.lock_state();
        let settles =
            |slot: Option<(SyncSettles, u64)>| slot == Some((SyncSettles::InitialSync, generation));
        settles(state.settles)
            || settles(state.drained_settles)
            || settles(state.admitted.settles)
            || state
                .settlement
                .as_ref()
                .is_some_and(|arc| arc.generation() == generation)
            || state
                .attached_obligation
                .as_ref()
                .is_some_and(|arc| arc.generation() == generation)
    }

    /// Stop accepting merges when none is left unapplied. The owner calls
    /// this at every exit that is not a cancellation: merged collections
    /// are fetched by continuing the loop, never by dropping them here.
    fn try_close(&self) -> bool {
        let mut state = self.lock_state();
        if state.extra.is_empty() {
            state.accepting = false;
            true
        } else {
            false
        }
    }
}

/// Removes one scheduler's claims when its task ends, by identity rather
/// than by key lookup, so a replacement scheduler that claimed a collection
/// in the meantime is never evicted by its predecessor. When the last claim
/// leaves an empty registry the map is replaced, releasing its buckets:
/// claim storage is lazy and fully returned on completion or cancellation.
struct RetryClaimGuard {
    registry: Arc<SyncInFlight>,
    shared: Arc<RetrySchedulerShared>,
}

impl Drop for RetryClaimGuard {
    fn drop(&mut self) {
        let mut state = self
            .registry
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut any_claim_remaining = false;
        state.entries.retain(|_, entry| match entry {
            SyncRegistryEntry::Claim(shared) => {
                let keep = !Arc::ptr_eq(shared, &self.shared);
                any_claim_remaining |= keep;
                keep
            }
            SyncRegistryEntry::Reservation(..) => true,
        });
        if state.entries.is_empty() {
            state.entries = HashMap::new();
        } else if !any_claim_remaining {
            // That was the last claim. Hand back any bucket capacity the
            // claims forced beyond what the surviving reservations need, so
            // neither release order leaves claim-grown capacity retained.
            // This runs only on claim departure, never on the ordinary
            // reservation path, and shrink_to_fit allocates nothing when
            // capacity already fits.
            state.entries.shrink_to_fit();
        }
    }
}

/// Reservations and retry claims share the one entries map under distinct
/// keys, inside `SyncInFlightState`. The map allocates lazily on first use
/// of either kind and holds nothing at idle, so a client that never retries
/// pays no retained byte for coalescing.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SyncRegistryKey {
    Reservation(WAPatchName),
    Claim(RetryClaimKey),
}

enum SyncRegistryEntry {
    Reservation(u64, SyncHolder),
    Claim(Arc<RetrySchedulerShared>),
}

/// How much of the merged floor is still owed at this instant.
fn retry_floor_remaining(runtime: &Arc<dyn Runtime>, shared: &RetrySchedulerShared) -> Duration {
    shared
        .not_before()
        .map(|deadline| deadline.saturating_duration_since(runtime.monotonic_time()))
        .unwrap_or(Duration::ZERO)
}

/// Wait the merged floor out, re-reading it after every sleep.
///
/// A duplicate can only push the floor deadline out, never pull it in, so
/// nothing here wakes early: the backoff sleep runs its course, the floor
/// is re-read before admission and after the connection wait, and a floor
/// raised during any of those waits is picked up at the next re-read. The
/// wait holds only the runtime and the shared state, never the client.
async fn wait_for_retry_floor(runtime: &Arc<dyn Runtime>, shared: &RetrySchedulerShared) {
    loop {
        let remaining = retry_floor_remaining(runtime, shared);
        if remaining.is_zero() {
            return;
        }
        runtime.sleep(remaining).await;
    }
}

/// The absolute instant a delay floor forbids sending before. Computed
/// once per schedule call from that call's arrival, so a later duplicate
/// with a shorter floor cannot pull an earlier deadline in.
fn retry_not_before(
    runtime: &Arc<dyn Runtime>,
    delay_floor: Duration,
) -> Option<wacore::time::Instant> {
    (!delay_floor.is_zero()).then(|| runtime.monotonic_time() + delay_floor)
}

/// The later of two floor deadlines; either may be absent.
fn later_floor(
    first: Option<wacore::time::Instant>,
    second: Option<wacore::time::Instant>,
) -> Option<wacore::time::Instant> {
    match (first, second) {
        (Some(first), Some(second)) => Some(first.max(second)),
        (only, None) | (None, only) => only,
    }
}

/// In-flight dedup registry for app-state collection syncs.
///
/// Reservations carry a per-begin token so a release can only ever remove the
/// reservation it belongs to: a stale task finishing after a reconnect cleared
/// the registry cannot evict the newer generation's reservation for the same
/// collection. Releases run from the guard's `Drop`, so a cancelled sync
/// (timeout, abort, teardown) can never strand a collection as "in flight".
/// The mutex is synchronous and never held across an await.
pub(crate) struct SyncInFlight {
    state: std::sync::Mutex<SyncInFlightState>,
    /// Notified whenever a reservation is released, so [`SyncInFlight::begin`]
    /// can wait for one instead of spinning.
    pub(crate) released: event_listener::Event,
}

/// The locked half of the registry. Marks live behind a pointer that stays
/// `None` until a `server_sync` task actually skips behind a holder, and is
/// taken back when the last mark clears, so an idle registry allocates no
/// mark storage at all. Sharing this lock with the reservation entries also
/// keeps claim validation and the entries on one critical section.
#[allow(clippy::box_collection)]
struct SyncInFlightState {
    entries: HashMap<SyncRegistryKey, SyncRegistryEntry>,
    /// Announced versions a `server_sync` task still owes a recheck for, one
    /// mark per collection. Duplicate announcements raise the mark and share
    /// the one active runner instead of each becoming a waiter that syncs.
    server_sync_marks: Option<Box<HashMap<WAPatchName, ServerSyncMark>>>,
}

#[inline(never)]
fn insert_retry_claim(
    entries: &mut HashMap<SyncRegistryKey, SyncRegistryEntry>,
    name: WAPatchName,
    shared: &Arc<RetrySchedulerShared>,
) {
    entries.insert(
        SyncRegistryKey::Claim(RetryClaimKey::Batched(name)),
        SyncRegistryEntry::Claim(Arc::clone(shared)),
    );
}

/// Reservation tokens only have to differ within one registry, because that
/// is the map they are compared against. One process-wide counter keeps the
/// registry itself free of a counter field while staying unique per begin.
static NEXT_SYNC_TOKEN: AtomicU64 = AtomicU64::new(0);

/// The highest version one connection has announced for a collection while a
/// sync was already fetching it, plus whether a task on that connection owns
/// the recheck. A mark from another generation never discharges work for
/// this one, and finishing one only ever touches a mark of the caller's own
/// generation.
struct ServerSyncMark {
    version: u64,
    generation: u64,
    runner_active: bool,
}

impl SyncInFlight {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: std::sync::Mutex::new(SyncInFlightState {
                entries: HashMap::new(),
                server_sync_marks: None,
            }),
            released: event_listener::Event::new(),
        })
    }

    /// Whether anything holds `name` right now.
    ///
    /// A question, not a claim: reserving in order to find out would make this
    /// briefly the holder, and a concurrent [`ReservationWait::SkipBehindSync`]
    /// sync that looked in that window would stand down and report a collection
    /// skipped that nothing was actually doing.
    pub(crate) fn is_held(&self, name: WAPatchName) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entries
            .contains_key(&SyncRegistryKey::Reservation(name))
    }

    /// Release one name's batched retry claim, but only while the entry
    /// still points at `shared` and no late work for the name is owed
    /// in that owner's extras. Called at the point a round syncs the
    /// name while siblings remain owed: a fresh notification for the
    /// completed name then claims a scheduler of its own instead of
    /// merging into the siblings' remaining budget.
    ///
    /// Both protections matter. Identity means a successor that
    /// already claimed the name under a different shared state is
    /// never evicted by this release. The extras check means a
    /// duplicate that merged during the fetch keeps this owner: the
    /// registry lock is held across the check and the removal, in the
    /// established registry-then-shared lock order, so a merge either
    /// landed first (and the claim stays for its fetch) or lands after
    /// (and finds no claim, spawning the fresh owner instead — never
    /// a second owner beside a still-recorded duplicate).
    fn release_batched_retry_claim(&self, name: WAPatchName, shared: &Arc<RetrySchedulerShared>) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let key = SyncRegistryKey::Claim(RetryClaimKey::Batched(name));
        if !matches!(
            state.entries.get(&key),
            Some(SyncRegistryEntry::Claim(owner)) if Arc::ptr_eq(owner, shared)
        ) {
            return;
        }
        if shared.lock_state().extra.contains(&name) {
            return;
        }
        state.entries.remove(&key);
    }

    /// Reserve `name` for `holder`, or report what already holds it.
    pub(crate) fn try_begin_as(
        self: &Arc<Self>,
        name: WAPatchName,
        holder: SyncHolder,
    ) -> Result<SyncInFlightGuard, SyncHolder> {
        let token = NEXT_SYNC_TOKEN.fetch_add(1, Ordering::Relaxed);
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let key = SyncRegistryKey::Reservation(name);
        if let Some(SyncRegistryEntry::Reservation(_, current)) = state.entries.get(&key) {
            return Err(*current);
        }
        state
            .entries
            .insert(key, SyncRegistryEntry::Reservation(token, holder));
        Ok(SyncInFlightGuard {
            registry: Arc::clone(self),
            name,
            token,
        })
    }

    /// Reserve `name` for a sync, or `None` when anything already holds it.
    ///
    /// Test-only: production callers go through
    /// [`Client::reserve_for_sync`](crate::client::Client::reserve_for_sync),
    /// which has to tell an equivalent sync apart from a patch send. Keeping the
    /// shorthand here lets the registry's own tests stay about the token and
    /// wake-up rules rather than repeating a holder kind they do not exercise.
    #[cfg(test)]
    pub(crate) fn try_begin(self: &Arc<Self>, name: WAPatchName) -> Option<SyncInFlightGuard> {
        self.try_begin_as(name, SyncHolder::Sync).ok()
    }

    /// Reserve `name`, waiting for the current holder to finish.
    ///
    /// A patch send cannot skip: it must not write the collection's version and
    /// mutation MACs while a sync is writing them, and it needs the base a
    /// concurrent sync is about to move. Cancelling this future simply stops
    /// waiting; nothing is reserved until the guard is returned.
    pub(crate) async fn begin(
        self: &Arc<Self>,
        name: WAPatchName,
        holder: SyncHolder,
    ) -> SyncInFlightGuard {
        loop {
            // Register the listener before re-checking, so a release landing
            // between the check and the wait cannot be missed.
            let released = self.released.listen();
            if let Ok(guard) = self.try_begin_as(name, holder) {
                return guard;
            }
            released.await;
        }
    }

    /// Record that `generation` announced `name` at `version` while another
    /// sync held it. Returns the effective mark version when the caller became
    /// the runner, or `None` when the announcement rides on an existing
    /// runner or the caller is no longer the live generation.
    ///
    /// The live generation is read inside the lock, after any clear, so a
    /// task from a retired connection that reaches this claim late cannot
    /// displace the live runner. A mark from a newer generation is likewise
    /// never replaced or raised by an older claim, because its runner stops
    /// at its next scope check for reasons of its own and must not take the
    /// newer runner's ownership with it. Only a mark from an older
    /// generation is replaced, since that runner is the retired one.
    pub(crate) fn claim_server_sync_recheck(
        &self,
        name: WAPatchName,
        version: u64,
        generation: u64,
        live_generation: &AtomicU64,
    ) -> Option<u64> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if live_generation.load(Ordering::SeqCst) != generation {
            return None;
        }
        let marks = state
            .server_sync_marks
            .get_or_insert_with(|| Box::new(HashMap::new()));
        match marks.get_mut(&name) {
            Some(mark) if mark.generation == generation => {
                mark.version = mark.version.max(version);
                if mark.runner_active {
                    return None;
                }
                mark.runner_active = true;
                Some(mark.version)
            }
            Some(mark) if mark.generation > generation => None,
            _ => {
                marks.insert(
                    name,
                    ServerSyncMark {
                        version,
                        generation,
                        runner_active: true,
                    },
                );
                Some(version)
            }
        }
    }

    /// The mark version `generation` has registered for `name`, if any.
    pub(crate) fn server_sync_recheck_version(
        &self,
        name: WAPatchName,
        generation: u64,
    ) -> Option<u64> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .server_sync_marks
            .as_deref()?
            .get(&name)
            .filter(|mark| mark.generation == generation)
            .map(|mark| mark.version)
    }

    /// Discharge one runner attempt at `discharged_version`. Returns a higher
    /// version announced while the attempt ran, which the caller keeps owning,
    /// or `None` when nothing newer is owed. Passing `u64::MAX` hands the
    /// collection to the retry scheduler wholesale, leftover included. The
    /// mark storage itself is handed back when the last mark clears.
    pub(crate) fn finish_server_sync_recheck(
        &self,
        name: WAPatchName,
        generation: u64,
        discharged_version: u64,
    ) -> Option<u64> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let leftover = {
            let marks = state.server_sync_marks.as_mut()?;
            let mark = marks.get(&name)?;
            if mark.generation != generation {
                return None;
            }
            (mark.version > discharged_version).then_some(mark.version)
        };
        if leftover.is_none()
            && let Some(marks) = state.server_sync_marks.as_mut()
        {
            marks.remove(&name);
            if marks.is_empty() {
                state.server_sync_marks = None;
            }
        }
        leftover
    }

    /// Give up ownership without discharging, for a runner stopped by its
    /// scope or shutdown. The mark stays for the next claim on this
    /// generation, and a mark from a newer generation is left alone.
    pub(crate) fn abandon_server_sync_recheck(&self, name: WAPatchName, generation: u64) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(marks) = state.server_sync_marks.as_mut()
            && let Some(mark) = marks.get_mut(&name)
            && mark.generation == generation
        {
            mark.runner_active = false;
        }
    }

    #[cfg(test)]
    pub(crate) fn has_active_server_sync_runner(&self, name: WAPatchName) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .server_sync_marks
            .as_deref()
            .is_some_and(|marks| marks.get(&name).is_some_and(|mark| mark.runner_active))
    }

    #[cfg(test)]
    pub(crate) fn has_server_sync_mark(&self, name: WAPatchName) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .server_sync_marks
            .as_deref()
            .is_some_and(|marks| marks.contains_key(&name))
    }

    /// Drop every reservation and server-sync mark, releasing backing
    /// storage. Guards from before the clear become no-ops thanks to the
    /// token check. Retry claims deliberately survive: their schedulers
    /// wait out the reconnect and rebind, and dropping a claim here would
    /// let a duplicate spawn beside the sleeper it was merged into.
    pub(crate) fn clear(&self) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state
            .entries
            .retain(|_, entry| matches!(entry, SyncRegistryEntry::Claim(_)));
        if state.entries.is_empty() {
            state.entries = HashMap::new();
        }
        state.server_sync_marks = None;
        drop(state);
        self.released.notify(usize::MAX);
    }

    pub(crate) fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entries
            .values()
            .filter(|entry| matches!(entry, SyncRegistryEntry::Reservation(..)))
            .count()
    }

    /// Close a finishing scheduler atomically against concurrent merges.
    /// Schedule calls hold the state lock across their whole partition and
    /// merge pass, so taking it here means a merge either landed before the
    /// close (and `try_close` sees it) or lands after it (and the caller
    /// spawns a fresh scheduler instead of recording into this one).
    fn close_retry_scheduler(&self, shared: &RetrySchedulerShared) -> bool {
        let _state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        shared.try_close()
    }

    /// Close a scheduler and take its last merged names in the same atomic
    /// step, in the established state-lock-then-shared-lock order. Exhausted
    /// owners call this once instead of draining and closing in a retry
    /// loop: merges either landed before it (and are in the returned vec)
    /// or land after it (and spawn a fresh scheduler).
    fn close_retry_and_take_extra(&self, shared: &RetrySchedulerShared) -> Vec<WAPatchName> {
        let _state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut state = shared.lock_state();
        state.accepting = false;
        std::mem::take(&mut state.extra)
    }
}

/// Output of the atomic closure. The successor shared state, when
/// present, already carries its claims, floor, undrained authority, and
/// exact split obligation. `pending_obligation` is set only when no
/// successor took it, for the tail to resolve. `live_generation` is the
/// single snapshot sampled under the registry lock, and
/// `stranded_generation` surfaces that snapshot's undrained stranded
/// fact, if any, for the tail's evidence.
struct PreparedClosure {
    late_names: Vec<WAPatchName>,
    pending_obligation: Option<SplitSettlementAttach>,
    local_obligation: Option<SplitSettlementAttach>,
    successor_shared: Option<Arc<RetrySchedulerShared>>,
    successor_settles: SyncSettles,
    successor_seed: bool,
    live_generation: u64,
    stranded_generation: Option<u64>,
    authority_transferred: bool,
    omitted_owed: bool,
    admitted_authority: bool,
}

pub(crate) struct SyncInFlightGuard {
    registry: Arc<SyncInFlight>,
    name: WAPatchName,
    token: u64,
}

impl Drop for SyncInFlightGuard {
    fn drop(&mut self) {
        let mut state = self
            .registry
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let key = SyncRegistryKey::Reservation(self.name);
        if state.entries.get(&key).is_some_and(
            |entry| matches!(entry, SyncRegistryEntry::Reservation(t, _) if *t == self.token),
        ) {
            state.entries.remove(&key);
        }
        drop(state);
        // Waiters are keyed by nothing, so wake all of them and let each
        // re-check its own collection.
        self.registry.released.notify(usize::MAX);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AppStateKeyRequestDelivery {
    AllPeers,
    SomePeers,
}

struct AppStateKeyRequestSchedule {
    retry_at: wacore::time::Instant,
    sent: bool,
}

enum AppStateKeyRequestProgress {
    Scheduled(AppStateKeyRequestSchedule),
    KeysReady,
    TimedOut,
}

#[cold]
#[inline(never)]
fn classify_app_state_key_request_failures(
    peer_count: usize,
    failure_count: usize,
    failures: &str,
) -> Result<AppStateKeyRequestDelivery, AppStateSyncFailure> {
    if failure_count == peer_count {
        return Err(AppStateSyncFailureKind::KeyRequestFailedAll {
            peer_count,
            failures: failures.to_owned(),
        }
        .into());
    }
    warn!(
        "App-state key request failed for {failure_count}/{peer_count} peer device(s): {failures}"
    );
    Ok(AppStateKeyRequestDelivery::SomePeers)
}

#[cold]
#[inline(never)]
fn append_app_state_key_request_failure(
    failures: &mut Option<String>,
    message: std::fmt::Arguments<'_>,
) {
    let failures = failures.get_or_insert_with(String::new);
    if !failures.is_empty() {
        failures.push_str(", ");
    }
    let _ = std::fmt::Write::write_fmt(failures, message);
}

async fn collect_app_state_key_request_results<F, E>(
    runtime: &dyn Runtime,
    mut requests: futures::stream::FuturesUnordered<F>,
    timeout: Duration,
) -> Result<AppStateKeyRequestDelivery, AppStateSyncFailure>
where
    F: Future<Output = (u16, Result<(), E>)>,
    E: std::fmt::Display,
{
    use futures::StreamExt;
    use futures::future::Either;

    let peer_count = requests.len();
    let mut failure_count = 0;
    let mut failures = None;
    let mut deadline = runtime.sleep(timeout);
    while !requests.is_empty() {
        match futures::future::select(requests.next(), deadline.as_mut()).await {
            Either::Left((Some((device, result)), _)) => {
                if let Err(error) = result {
                    failure_count += 1;
                    append_app_state_key_request_failure(
                        &mut failures,
                        format_args!("device {device}: {error}"),
                    );
                }
            }
            Either::Left((None, _)) => break,
            Either::Right(((), _)) => {
                let timed_out = requests.len();
                failure_count += timed_out;
                append_app_state_key_request_failure(
                    &mut failures,
                    format_args!("{timed_out} peer request(s) timed out"),
                );
                break;
            }
        }
    }

    if failure_count != 0 {
        return classify_app_state_key_request_failures(
            peer_count,
            failure_count,
            failures.as_deref().unwrap_or_default(),
        );
    }
    Ok(AppStateKeyRequestDelivery::AllPeers)
}

async fn app_state_keys_available(
    backend: &dyn crate::store::traits::Backend,
    key_ids: &[Vec<u8>],
) -> bool {
    for key_id in key_ids {
        if backend.get_sync_key(key_id).await.ok().flatten().is_none() {
            return false;
        }
    }
    true
}

async fn remove_available_app_state_keys(
    backend: &dyn crate::store::traits::Backend,
    missing: &mut Vec<Vec<u8>>,
) {
    let mut index = 0;
    while index < missing.len() {
        if backend
            .get_sync_key(&missing[index])
            .await
            .ok()
            .flatten()
            .is_some()
        {
            missing.swap_remove(index);
        } else {
            index += 1;
        }
    }
}

fn finalize_app_state_key_request_peers(
    mut peers: Vec<Jid>,
    current_device: u16,
    primary: Jid,
) -> Result<Vec<Jid>, AppStateSyncFailure> {
    // WA Web derives every sibling address from the account's PN namespace.
    for peer in &mut peers {
        peer.user.clone_from(&primary.user);
        peer.server = primary.server;
        peer.agent = primary.agent;
        peer.integrator = primary.integrator;
    }
    peers.retain(|jid| jid.device != current_device);
    wacore::types::jid::sort_dedup_by_device(&mut peers);
    if peers.is_empty() && current_device != primary.device {
        peers.push(primary);
    }
    if peers.is_empty() {
        return Err(AppStateSyncFailureKind::NoPeerDevicesForKeyRequest.into());
    }
    Ok(peers)
}

/// Whether a 409's conflicting patches left the collection somewhere new.
///
/// A rebuild is only worth re-sending if the base moved. When the recovery
/// itself failed, the next attempt builds the same patch on the same base and
/// earns the same refusal -- which in production meant five identical round
/// trips, holding the collection reservation throughout, before the mutation was
/// reported lost.
enum Recovery {
    Recovered,
    Failed(AppStateSyncFailure),
}

pub(crate) struct PatchSendOutcome {
    pub(crate) sync: SyncOutcome,
    pub(crate) base_version: u64,
}

async fn wait_for_connection_scope<T>(
    guard: Option<&BoundConnection<'_>>,
    future: impl Future<Output = T>,
) -> Result<T, AppStateSyncFailure> {
    let Some(guard) = guard else {
        return Ok(future.await);
    };
    guard
        .ensure_current()
        .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
    let shutdown = wacore::runtime::wait_for_shutdown(&guard.shutdown);
    futures::pin_mut!(future, shutdown);
    let value = futures::select_biased! {
        _ = shutdown.fuse() => return Err(AppStateSyncFailureKind::StaleConnection.into()),
        value = future.fuse() => value,
    };
    guard
        .ensure_current()
        .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
    Ok(value)
}

#[derive(Clone, Copy, Debug, Default)]
struct CollectionSet(u8);

impl CollectionSet {
    fn insert(&mut self, name: WAPatchName) -> bool {
        let mask = 1 << name.reservation_rank();
        let inserted = self.0 & mask == 0;
        self.0 |= mask;
        inserted
    }

    fn contains(self, name: WAPatchName) -> bool {
        self.0 & (1 << name.reservation_rank()) != 0
    }

    fn remove(&mut self, name: WAPatchName) {
        self.0 &= !(1 << name.reservation_rank());
    }

    fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    fn is_subset_of(self, other: Self) -> bool {
        self.0 & !other.0 == 0
    }

    fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl FromIterator<WAPatchName> for CollectionSet {
    fn from_iter<T: IntoIterator<Item = WAPatchName>>(iter: T) -> Self {
        let mut set = Self::default();
        for name in iter {
            set.insert(name);
        }
        set
    }
}

fn unaccounted_for(
    name: WAPatchName,
    responded: CollectionSet,
    answered: CollectionSet,
) -> Option<Unaccounted> {
    wacore::sync_engine::app_state::unaccounted_for(
        responded.contains(name),
        answered.contains(name),
    )
}

#[inline(never)]
fn app_state_sync_query(
    collections: Vec<Node>,
    authoritative: bool,
    timeout: Option<Duration>,
) -> crate::request::InfoQuery<'static> {
    let builder = NodeBuilder::new("sync").children(collections);
    let sync = if authoritative {
        builder.attr("data_namespace", "3").build()
    } else {
        builder.build()
    };
    let mut iq = crate::request::InfoQuery::set(
        "w:sync:app:state",
        server_jid().clone(),
        Some(wacore_binary::NodeContent::Nodes(vec![sync])),
    );
    iq.timeout = timeout;
    iq
}
fn discard_authoritative_snapshot(
    list: &mut wacore::appstate::patch_decode::PatchList,
    authoritative: bool,
) {
    if authoritative {
        list.snapshot = None;
        list.snapshot_ref = None;
    }
}

#[inline(never)]
fn mark_unserved_nonzero_snapshot(
    list: &mut wacore::appstate::patch_decode::PatchList,
    server_version: Option<u64>,
    remembered: &mut Option<NonZeroU64>,
) {
    *remembered = server_version.and_then(NonZeroU64::new).or(*remembered);
    if !list.has_more_patches
        && let Some(version) = *remembered
    {
        list.error = Some(wacore::appstate::patch_decode::CollectionSyncError::Retry {
            code: 0,
            text: format!(
                "snapshot requested for {:?} at server v{version} but none was served",
                list.name
            ),
        });
    }
}

async fn regular_labels_are_partial(
    backend: &dyn wacore::store::traits::Backend,
) -> Result<bool, AppStateSyncFailure> {
    Ok(matches!(
        backend.read_chat_labels().await?.sync_state,
        wacore::types::labels::ChatLabelsSyncState::Partial { .. }
    ))
}

async fn has_complete_conflict_baseline(
    backend: &dyn wacore::store::traits::Backend,
    name: WAPatchName,
    replaying_snapshot: bool,
) -> Result<bool, AppStateSyncFailure> {
    let state = backend.get_version(name.as_str()).await?;
    if replaying_snapshot {
        return Ok(state.is_some_and(|s| s.bootstrapped));
    }
    if name == WAPatchName::Regular && regular_labels_are_partial(backend).await? {
        return Ok(false);
    }
    Ok(state.is_some_and(|s| s.has_baseline()))
}

async fn has_complete_task_conflict_baseline(
    backend: &dyn wacore::store::traits::Backend,
    name: WAPatchName,
    full_sync: bool,
    baseline_established: bool,
    new_state: &wacore::appstate::hash::HashState,
) -> Result<bool, AppStateSyncFailure> {
    if full_sync {
        return Ok(baseline_established && new_state.bootstrapped);
    }
    if name == WAPatchName::Regular && regular_labels_are_partial(backend).await? {
        return Ok(false);
    }
    Ok(true)
}

/// How work opened on one scope binds to a connection. See
/// [`Client::bind_scope`].
enum ScopeBinding<'a> {
    Bound(BoundConnection<'a>),
    Unavailable,
}

impl Client {
    // Request policy is independent of platform. Pinned Zapo bceb268c846763a2cd0b494da830a54aacdc3818
    // WaAppStateSyncClient.ts:598-665/744 uses authoritative local state, namespace 3
    // and ignores server snapshots. Cobalt MutationRequestBuilder and whalibmob
    // retain snapshot bootstrap, so the host must select a profile explicitly.
    fn authoritative_app_state(&self) -> Result<bool, AppStateSyncFailure> {
        #[cfg(feature = "mobile-core")]
        if let Some(session) = self.primary_mobile_session() {
            session.validate_device(&self.persistence_manager.get_device_snapshot())?;
            return match session.app_state_policy() {
                Some(crate::MobileAppStatePolicy::AuthoritativeZapo) => Ok(true),
                Some(crate::MobileAppStatePolicy::SnapshotCompatible) => Ok(false),
                None => Err(AppStateSyncFailureKind::PolicyRequired(
                    "primary app-state requires an explicit policy",
                )
                .into()),
            };
        }
        if self
            .persistence_manager
            .get_device_snapshot()
            .mobile_session
            .as_ref()
            .is_some_and(|binding| binding.role == wacore::store::StoredMobileRole::Primary)
        {
            return Err(AppStateSyncFailureKind::PolicyRequired(
                "primary app-state requires a configured mobile session",
            )
            .into());
        }
        Ok(false)
    }

    pub(crate) fn get_app_state_processor(&self) -> &Arc<AppStateProcessor> {
        self.app_state_processor.get_or_init(|| {
            debug!("Initializing AppStateProcessor for the first time.");
            Arc::new(
                AppStateProcessor::new(self.persistence_manager.backend(), self.runtime.clone())
                    .with_mutation_persistence(Arc::new(AppStateClientPersistence {
                        client: self.self_weak.get().cloned().unwrap_or_default(),
                        persistence: self.persistence_manager.clone(),
                    })),
            )
        })
    }

    fn external_blob_job<'a>(
        &'a self,
        ext: &'a wa::ExternalBlobReference,
        kind: BlobKind,
    ) -> impl Future<
        Output = (
            Option<String>,
            BlobKind,
            Result<bytes::Bytes, crate::download::ClientDownloadError>,
        ),
    > + 'a {
        let prepared = self
            .prepare_memory_download(ext, self.cache_config.app_state_downloads.budget().clone());
        async move {
            let result = match prepared {
                Ok(writer) => Box::pin(self.download_prepared_memory(ext, writer)).await,
                Err(error) => Err(error),
            };
            (ext.direct_path.clone(), kind, result)
        }
    }

    /// Pre-download every external blob (snapshots + patch external mutations)
    /// referenced by `patch_lists`, keyed by directPath, fetching concurrently
    /// under the configured concurrency and shared capacity budget. Failures
    /// retain their source for the collection processor.
    fn pre_download_external_blobs(
        &self,
        patch_lists: impl Into<Vec<wacore::appstate::patch_decode::PatchList>>,
    ) -> impl Future<Output = (Vec<MetadataValidatedPatchList>, PrefetchedBlobs)> + '_ {
        self.pre_download_owned_external_blobs(patch_lists.into())
    }

    async fn pre_download_owned_external_blobs(
        &self,
        patch_lists: Vec<wacore::appstate::patch_decode::PatchList>,
    ) -> (Vec<MetadataValidatedPatchList>, PrefetchedBlobs) {
        let patch_lists = wacore::runtime::blocking(&*self.runtime, move || {
            patch_lists
                .into_iter()
                .map(MetadataValidatedPatchList::validate)
                .collect::<Vec<_>>()
        })
        .await;
        let blobs = self
            .pre_download_metadata_lists(patch_lists.iter().map(PrefetchMetadata::Checked))
            .await;
        (patch_lists, blobs)
    }

    fn pre_download_one_external_blobs(
        &self,
        patch_list: wacore::appstate::patch_decode::PatchList,
    ) -> impl Future<Output = (MetadataValidatedPatchList, PrefetchedBlobs)> + '_ {
        // Convert the owned input before constructing a future, so its large
        // protobuf header does not overlap the prefetch future's async storage.
        FutureExt::map(
            self.pre_download_external_blobs([patch_list]),
            |(mut lists, blobs)| {
                let Some(list) = lists.pop() else {
                    unreachable!("metadata validation preserves the single input collection");
                };
                (list, blobs)
            },
        )
    }

    // Resource tests isolate admission after metadata preflight; production only
    // reaches the iterator below through immutable owned validation tokens.
    #[cfg(test)]
    async fn pre_download_validated_metadata(
        &self,
        patch_lists: &[wacore::appstate::patch_decode::PatchList],
        eligible: &[bool],
    ) -> PrefetchedBlobs {
        self.pre_download_metadata_lists(patch_lists.iter().zip(eligible).filter_map(
            |(list, eligible)| eligible.then_some(PrefetchMetadata::ResourceTest(list)),
        ))
        .await
    }

    async fn pre_download_metadata_lists<'a>(
        &self,
        patch_lists: impl Iterator<Item = PrefetchMetadata<'a>>,
    ) -> PrefetchedBlobs {
        use futures::StreamExt;

        // Patch lists outlive all jobs, so metadata need not be cloned before
        // admission. Shared paths still produce a single retained allocation.
        let jobs = {
            let mut jobs = Vec::new();
            let mut seen_paths: HashSet<&str> = HashSet::new();
            for metadata in patch_lists {
                let Some(pl) = metadata.list() else {
                    continue;
                };
                if pl.snapshot.is_none()
                    && let Some(ext) = &pl.snapshot_ref
                    && let Some(path) = ext.direct_path.as_deref()
                    && seen_paths.insert(path)
                {
                    jobs.push((ext, BlobKind::Snapshot(pl.name)));
                }
                for patch in &pl.patches {
                    if let Some(ext) = patch.external_mutations.as_option()
                        && let Some(path) = ext.direct_path.as_deref()
                        && seen_paths.insert(path)
                    {
                        let v = patch
                            .version
                            .as_option()
                            .and_then(|v| v.version)
                            .unwrap_or(0);
                        jobs.push((ext, BlobKind::Mutation(v)));
                    }
                }
            }
            jobs
        };

        if jobs.is_empty() {
            return HashMap::new();
        }

        let policy = &self.cache_config.app_state_downloads;
        let mut pre_downloaded = HashMap::with_capacity(jobs.len());
        let mut jobs = jobs.into_iter();
        let mut in_flight = futures::stream::FuturesUnordered::new();
        loop {
            while in_flight.len() < policy.config.concurrency().get() {
                let Some((ext, kind)) = jobs.next() else {
                    break;
                };
                in_flight.push(self.external_blob_job(ext, kind));
            }
            let Some((path, kind, result)) = in_flight.next().await else {
                break;
            };
            match &result {
                Ok(bytes) => match kind {
                    BlobKind::Mutation(version) => {
                        debug!(target: "Client/AppState", "Downloaded external mutations for patch v{} ({} bytes)", version, bytes.len())
                    }
                    BlobKind::Snapshot(_) => {
                        debug!(target: "Client/AppState", "Downloaded external snapshot ({} bytes)", bytes.len())
                    }
                },
                Err(error) => match kind {
                    BlobKind::Snapshot(name) => {
                        warn!("Failed to download external snapshot for {name:?}: {error}")
                    }
                    BlobKind::Mutation(version) => {
                        warn!("Failed to download external mutations for patch v{version}: {error}")
                    }
                },
            }
            if let Some(path) = path {
                pre_downloaded.insert(path, result.map_err(Arc::new));
            }
        }

        pre_downloaded
    }

    pub(crate) fn start_sync_task_worker(
        self: &Arc<Self>,
        receiver: async_channel::Receiver<MajorSyncTask>,
    ) {
        self.runtime
            .spawn(Box::pin(Self::run_sync_task_worker(
                Arc::downgrade(self),
                receiver,
            )))
            .detach();
    }

    async fn run_sync_task_worker(
        worker_client: std::sync::Weak<Self>,
        receiver: async_channel::Receiver<MajorSyncTask>,
    ) {
        while let Ok(task) = receiver.recv().await {
            let Some(worker_client) = worker_client.upgrade() else {
                break;
            };

            if let MajorSyncTask::HistorySync {
                message_id,
                notification,
                mut tracker,
            } = task
            {
                let Some(permit) = worker_client.acquire_history_sync_permit().await else {
                    continue;
                };
                let task_client = worker_client.clone();
                worker_client
                    .runtime
                    .spawn(Box::pin(async move {
                        task_client
                            .process_history_sync_task_with_permit(
                                message_id,
                                *notification,
                                &mut tracker,
                                permit,
                            )
                            .await;
                    }))
                    .detach();
            } else {
                // The worker lives for the session. Only reserve the sync frame while running it.
                Box::pin(worker_client.process_sync_task(task)).await;
            }
        }
        info!(
            "Sync worker intake loop finished (detached history-sync tasks may still be running)."
        );
    }

    /// Replays one collection from the beginning.
    pub async fn resync_app_state_collection(
        &self,
        name: WAPatchName,
    ) -> Result<AppStateResyncReport, AppStateError> {
        self.resync_app_state([name], AppStateResyncMode::Snapshot)
            .await
    }

    /// Public entry point for processing [`MajorSyncTask`] from the sync channel.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.appstate.sync_task", level = "debug", skip_all)
    )]
    pub async fn process_sync_task(self: &Arc<Self>, task: MajorSyncTask) {
        match task {
            MajorSyncTask::HistorySync {
                message_id,
                notification,
                mut tracker,
            } => {
                self.process_history_sync_task_tracked(message_id, *notification, &mut tracker)
                    .await;
            }
            MajorSyncTask::AppStateSync { name, full_sync } => {
                // Reserve the collection like every other sync path does.
                // Unreserved, this writes the same version and mutation-MAC
                // rows as a concurrent `sync_collections_batched`, leaving the
                // ltHash disagreeing with the MAC store.
                //
                // Waits for any holder: this is a consumer asking for one named
                // collection, and a sync already in flight is not necessarily
                // fetching what it asked for.
                // Kept so the answer can be revalidated against the asking
                // connection below.
                let scope = self.sync_scope(None);
                let _guard = match self
                    .reserve_for_sync(name, ReservationWait::Always, scope)
                    .await
                {
                    Ok(guard) => guard,
                    Err(ReservationSkip::EquivalentSyncInFlight) => {
                        debug!(target: "Client/AppState", "Skipping app state sync task {name:?}: an equivalent sync holds it");
                        return;
                    }
                    // The bound ran out, so nobody is covering this collection
                    // and the consumer asked for it. Retried as the task it was,
                    // not as a plain collection sync: the batched path asks for a
                    // snapshot only when the persisted version is zero, so
                    // rescheduling a `full_sync` request that way would quietly
                    // downgrade it to incremental and the snapshot would never
                    // happen.
                    Err(ReservationSkip::WaitTimedOut) => {
                        warn!(target: "Client/AppState", "Gave up waiting to sync {name:?}; scheduling a retry");
                        self.schedule_app_state_task_retry(name, full_sync);
                        return;
                    }
                };
                // Bind the send to the scope reserved on. The reservation
                // wait above is an await, so the connection can retire
                // across it: a bound connection captured for a different
                // generation than the reserved scope spends no attempt
                // here and the request rides the retry below to the
                // replacement instead.
                let binding = self.bind_scope(scope.generation());
                let bound_guard = match &binding {
                    ScopeBinding::Bound(bound) => Some(bound),
                    ScopeBinding::Unavailable => {
                        self.schedule_app_state_task_retry(name, full_sync);
                        return;
                    }
                };
                // The consumer asked once and nothing else will ask again, so
                // this is the point that has to keep the request alive — for
                // every way of not having synced, not just the ones the guards
                // catch. A connection lost while the collection IQ is in flight
                // is reported by `send_iq` as an error rather than as a
                // deferral, and an error here used to be logged and dropped.
                let attempted = AtomicBool::new(false);
                let attempt_signal = bound_guard.map(|bound| bound.shutdown.clone());
                let outcome = self
                    .process_app_state_sync_task_in_scope(
                        name,
                        full_sync,
                        bound_guard,
                        Some(&attempted),
                        true,
                    )
                    .await;
                match &outcome {
                    Err(e) => self.log_sync_error(&format!("app state sync for {name:?}"), e),
                    Ok(SyncOutcome::Deferred) => {
                        debug!(target: "Client/AppState", "App state sync for {name:?} was deferred")
                    }
                    Ok(SyncOutcome::Completed) => {}
                }
                let global = outcome.as_ref().err().and_then(global_iq_outcome);
                // A retired or finished connection's refusal takes the
                // owed-retry path below, not a fatal dispatch. The bound
                // attempt's own signal is asked too: a same-generation
                // retirement fires it without moving the scope generation.
                let current = self.admits(scope).is_ok()
                    && !self.is_terminal()
                    && !attempt_signal.is_some_and(|signal| signal.is_fired());
                if current && matches!(global, Some(GlobalIqOutcome::Fatal)) {
                    drop(_guard);
                    self.dispatch_app_state_sync_failed(
                        &global_fatal_outcome(&[name]),
                        self.session_ready_reached(Ordering::Relaxed),
                    );
                } else if sync_still_owed(&outcome) {
                    let floor = match global {
                        Some(GlobalIqOutcome::RetryAfter(floor)) if current => floor,
                        _ => Duration::ZERO,
                    };
                    self.schedule_app_state_task_retry_with_delay_floor(name, full_sync, floor);
                }
            }
        }
    }

    /// Sync one collection, retrying a missing decode key and a locked DB.
    ///
    /// Takes no in-flight reservation of its own: the only caller is the patch
    /// send, which already holds the collection's reservation for the whole
    /// build-send-resolve cycle and would deadlock on its own guard. The
    /// batched path reserves its collections in
    /// [`sync_collections_batched`](Self::sync_collections_batched).
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.appstate.fetch", level = "debug", skip_all, fields(name = ?name), err(Debug)))]
    async fn fetch_app_state_with_retry_inner(
        &self,
        name: WAPatchName,
        guard: Option<&BoundConnection<'_>>,
    ) -> Result<SyncOutcome, AppStateSyncFailure> {
        let _t = wacore::telemetry::timer(wacore::telemetry::APPSTATE_SYNC_DURATION);
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            // full_sync=false lets process_app_state_sync_task auto-detect:
            // version 0 → snapshot (full sync), version > 0 → incremental patches.
            // Matches WA Web which only requests snapshot when version is undefined.
            if let Some(guard) = guard {
                guard
                    .ensure_current()
                    .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
            }
            let res = self
                .process_app_state_sync_task_in_scope(name, false, guard, None, guard.is_none())
                .await;
            match res {
                Ok(SyncOutcome::Completed) => {
                    wacore::telemetry::appstate_sync("ok");
                    return Ok(SyncOutcome::Completed);
                }
                // The send succeeded and the collection is now behind its own
                // head, which is precisely the state this re-sync exists to
                // repair. Counting it as `ok` reported a repair that did not
                // happen; the retry is what actually carries it to the
                // replacement connection.
                Ok(SyncOutcome::Deferred) => {
                    wacore::telemetry::appstate_sync("deferred");
                    if guard.is_none()
                        && let Some(client) = self.self_weak.get().and_then(|w| w.upgrade())
                    {
                        client.schedule_app_state_task_retry(name, false);
                    }
                    return Ok(SyncOutcome::Deferred);
                }
                Err(e) => {
                    if crate::error::ErrorChainExt::sources(&e)
                        .find_map(|source| {
                            source.downcast_ref::<crate::appstate_sync::AppStateSyncError>()
                        })
                        .is_some_and(|ase| {
                            matches!(ase, crate::appstate_sync::AppStateSyncError::KeyNotFound(_))
                        })
                        && attempt == 1
                    {
                        if !self.initial_app_state_keys_received.load(Ordering::Relaxed) {
                            debug!(target: "Client/AppState", "App state key missing for {:?}; waiting up to 10s for key share then retrying", name);
                            if rt_timeout(
                                &*self.runtime,
                                Duration::from_secs(10),
                                self.initial_keys_synced_notifier.listen(),
                            )
                            .await
                            .is_err()
                            {
                                warn!(target: "Client/AppState", "Timeout waiting for key share for {:?}; retrying anyway", name);
                            }
                        }
                        continue;
                    }
                    let is_db_locked = crate::error::ErrorChainExt::sources(&e).any(|cause| {
                        cause
                            .downcast_ref::<wacore::store::error::StoreError>()
                            .is_some_and(|se| se.is_database_busy_or_locked())
                            || cause
                                .downcast_ref::<crate::appstate_sync::AppStateSyncError>()
                                .is_some_and(|ase| {
                                    matches!(
                                        ase,
                                        crate::appstate_sync::AppStateSyncError::Store(se)
                                            if se.is_database_busy_or_locked()
                                    )
                                })
                    });
                    if is_db_locked && attempt < APP_STATE_RETRY_MAX_ATTEMPTS {
                        let backoff = Duration::from_millis(200 * attempt as u64 + 150);
                        warn!(target: "Client/AppState", "Attempt {} for {:?} failed due to locked DB; backing off {:?} and retrying", attempt, name, backoff);
                        self.runtime.sleep(backoff).await;
                        continue;
                    }
                    wacore::telemetry::appstate_sync("fail");
                    return Err(e);
                }
            }
        }
    }

    /// Log and surface a sync whose caller has no decision to make.
    ///
    /// The initial bootstrap is the only path that changes what it does based on
    /// the outcome. Every other caller just needs an incomplete sync to be
    /// visible instead of swallowed, which is how a collection could stop
    /// syncing without anything saying so.
    ///
    /// Readiness is read, not assumed: a `syncd_app_state` dirty bit can start a
    /// sync while offline stanzas are still being processed, so this can run
    /// before the connection ever reaches `Connected`.
    ///
    /// `generation` is the connection the sync was started on. Checking it here
    /// rather than at each call site is deliberate: every caller awaits a round
    /// trip before reporting, and one that forgot would publish a retired
    /// socket's refusal to a consumer whose documented response is to log out or
    /// force a recovery — on the live session.
    ///
    /// `requested` is what the sync was asked to cover. It is only needed for
    /// a failure with no global classification: such an error carries no
    /// per-collection buckets to retry from, and for a dirty-bit request the
    /// trigger is already consumed — nothing would ask again.
    pub(crate) fn report_background_attempt(
        self: &Arc<Self>,
        label: &str,
        scope: SyncScope,
        settles: SyncSettles,
        requested: &[WAPatchName],
        attempt: (BatchedSyncOutcome, Option<AppStateSyncFailure>),
    ) -> bool {
        self.report_background_attempt_stranded(
            label, scope, settles, requested, false, None, attempt,
        )
    }

    /// [`report_background_attempt`](Self::report_background_attempt) for a
    /// caller that already knows something is unrecoverable outside this run.
    ///
    /// A collection the server refused is not in `requested` — retrying it is
    /// pointless — but it is still why the bootstrap is unfinished, and a later
    /// clean round would otherwise settle the gate on its behalf.
    /// Returns whether the outcome was admitted at all. A caller retiring
    /// marks on the assumption that this report registered retry work must
    /// only discharge when this returns true.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn report_background_attempt_stranded(
        self: &Arc<Self>,
        label: &str,
        scope: SyncScope,
        settles: SyncSettles,
        requested: &[WAPatchName],
        stranded_elsewhere: bool,
        join_obligation: Option<SplitSettlementAttach>,
        attempt: (BatchedSyncOutcome, Option<AppStateSyncFailure>),
    ) -> bool {
        let (outcome, error) = attempt;
        if let Err(lost) = self.admits(scope) {
            debug!(target: "Client/AppState", "{label}: outcome dropped ({lost:?})");
            return false;
        }
        // Finished on this generation mid-flight: publish and schedule
        // nothing, whatever shape the outcome took.
        if self.is_terminal() {
            debug!(target: "Client/AppState", "{label}: outcome dropped (client finished)");
            return false;
        }
        let Some(error) = error else {
            if !outcome.all_synced() {
                warn!(
                    target: "Client/AppState",
                    "{label}: incomplete (fatal={:?} retryable={:?} skipped={:?})",
                    outcome.fatal, outcome.retryable, outcome.skipped
                );
                self.dispatch_app_state_sync_failed(
                    &outcome,
                    self.session_ready_reached(Ordering::Relaxed),
                );
                // Seeded with what this outcome already stranded. A fatal or
                // skipped collection here is not in the retryable list the
                // scheduler carries, so without this the scheduler would start
                // clean and let a later successful round settle the bootstrap
                // for collections that never synced and will not be retried.
                let already_stranded =
                    stranded_elsewhere || !outcome.fatal.is_empty() || !outcome.skipped.is_empty();
                let _ = self.schedule_app_state_retry_with_floor_and_obligation(
                    outcome.retryable,
                    scope,
                    settles,
                    already_stranded,
                    Duration::ZERO,
                    false,
                    join_obligation.clone(),
                );
            }
            return true;
        };

        self.log_sync_error(label, &error);
        // A global refusal is classified before the retry question. Web ends
        // the affected collections on the fatal codes instead of spending
        // its retry budget on them, and the bootstrap stays armed either
        // way because they never synced. The outcome already carries the
        // refusal in the right bucket, placed there by the attempt that
        // produced it. Siblings the refusal did not touch keep the bucket
        // they earned: an earlier retryable sibling is still scheduled
        // here, on the ordinary budget, seeded with what the outcome
        // stranded.
        match global_iq_outcome(&error) {
            Some(GlobalIqOutcome::Fatal) => {
                let mut recovery = CollectionRetryState::new(settles, stranded_elsewhere);
                recovery.observe(&outcome);
                if settles == SyncSettles::InitialSync {
                    self.settle_bootstrap(scope, recovery.stranded());
                }
                if !outcome.all_synced() {
                    self.dispatch_app_state_sync_failed(
                        &outcome,
                        self.session_ready_reached(Ordering::Relaxed),
                    );
                }
                if !outcome.retryable.is_empty() {
                    let _ = self.schedule_app_state_retry_with_floor_and_obligation(
                        outcome.retryable,
                        scope,
                        settles,
                        recovery.stranded(),
                        Duration::ZERO,
                        false,
                        join_obligation.clone(),
                    );
                }
            }
            Some(GlobalIqOutcome::RetryAfter(floor)) => {
                // An earlier per-collection fatal must not hide behind a
                // later global refusal. Pure retryable outcomes keep the
                // established shape: no dispatch at report time, the retry
                // rounds report for themselves.
                if !outcome.fatal.is_empty() || !outcome.skipped.is_empty() {
                    self.dispatch_app_state_sync_failed(
                        &outcome,
                        self.session_ready_reached(Ordering::Relaxed),
                    );
                }
                let mut recovery = CollectionRetryState::new(settles, stranded_elsewhere);
                recovery.observe(&outcome);
                // Only the refused page waits out the floor; a sibling
                // an earlier page left retryable keeps its ordinary
                // schedule, in its own owner when unclaimed.
                let (floored, ordinary): (Vec<WAPatchName>, Vec<WAPatchName>) = outcome
                    .retryable
                    .iter()
                    .partition(|name| outcome.retry_floored.contains(name));
                if !floored.is_empty() {
                    let _ = self.schedule_app_state_retry_with_floor_and_obligation(
                        floored,
                        scope,
                        settles,
                        recovery.stranded(),
                        floor,
                        false,
                        join_obligation.clone(),
                    );
                }
                if !ordinary.is_empty() {
                    let _ = self.schedule_app_state_retry_with_floor_and_obligation(
                        ordinary,
                        scope,
                        settles,
                        recovery.stranded(),
                        Duration::ZERO,
                        false,
                        join_obligation.clone(),
                    );
                }
            }
            None => {
                // An IQ timeout, a malformed response, a failed blob fetch
                // or a store error takes the whole batch down. Retry what
                // was asked for: the collections are no less stale for the
                // failure having been global, and the request that prompted
                // it is not coming back.
                let _ = self.schedule_app_state_retry_with_floor_and_obligation(
                    requested.to_vec(),
                    scope,
                    settles,
                    stranded_elsewhere,
                    Duration::ZERO,
                    false,
                    join_obligation.clone(),
                );
            }
        }
        true
    }

    /// Register owed retry work without publishing a failure event for it.
    /// For a report whose scope retired or whose connection signal fired
    /// while its fetch was in flight: the work still hands over to the
    /// scheduler under the live scope and waits there for the replacement
    /// connection, but nothing is dispatched to consumers about the
    /// retired socket's outcome. Returns whether the work was admitted.
    pub(crate) fn retain_background_retry_quiet(
        self: &Arc<Self>,
        scope: SyncScope,
        settles: SyncSettles,
        requested: &[WAPatchName],
        outcome: &BatchedSyncOutcome,
        error: &Option<AppStateSyncFailure>,
    ) -> bool {
        if self.admits(scope).is_err() {
            return false;
        }
        // Skipped names are still owed here. The equivalent sync that
        // covered them belonged to the retired scope, so unlike a live
        // report they cannot be left to it. Hand them over beside the
        // retryable names, deduped. Only a refusal stays behind as
        // stranded evidence, since everything skipped now has a scheduler
        // round of its own. A classified refusal from the retired socket
        // proves nothing on this generation: its names carry beside the
        // retryable ones, with no floor. An unclassified failure keeps
        // the whole-batch fallback.
        let classified = error
            .as_ref()
            .is_some_and(|error| global_iq_outcome(error).is_some());
        if error.is_none() || classified {
            let mut owed = outcome.retryable.clone();
            if classified {
                for &name in &outcome.fatal {
                    if !owed.contains(&name) {
                        owed.push(name);
                    }
                }
            }
            for &name in &outcome.skipped {
                if !owed.contains(&name) {
                    owed.push(name);
                }
            }
            let already_stranded = !outcome.fatal.is_empty();
            self.schedule_app_state_retry(owed, scope, settles, already_stranded);
        } else {
            self.schedule_app_state_retry(requested.to_vec(), scope, settles, false);
        }
        true
    }

    /// [`retain_background_retry_quiet`](Self::retain_background_retry_quiet)
    /// for a bootstrap slice whose fetch outlived its connection signal.
    /// Every name the fetch did not sync is owed again, fatal buckets
    /// included: their classification came from the retiring socket, so
    /// they re-ask on the replacement and reclassify there. No floor
    /// crosses over. `already_stranded` is the caller's to seed from
    /// evidence outside this fetch, never from its discarded buckets.
    /// A joined obligation counts the recovery slices into the same
    /// split settlement, so the gate moves only when they resolve.
    pub(crate) fn retain_background_retry_quiet_with_obligation(
        self: &Arc<Self>,
        scope: SyncScope,
        requested: &[WAPatchName],
        outcome: &BatchedSyncOutcome,
        error: &Option<AppStateSyncFailure>,
        join_obligation: Option<SplitSettlementAttach>,
        already_stranded: bool,
    ) -> bool {
        if self.admits(scope).is_err() {
            return false;
        }
        let classified = error
            .as_ref()
            .is_some_and(|error| global_iq_outcome(error).is_some());
        let owed: Vec<WAPatchName> = if error.is_none() || classified {
            let mut owed = outcome.retryable.clone();
            for &name in outcome.fatal.iter().chain(outcome.skipped.iter()) {
                if !owed.contains(&name) {
                    owed.push(name);
                }
            }
            owed
        } else {
            requested
                .iter()
                .filter(|name| !outcome.synced.contains(name))
                .copied()
                .collect()
        };
        let _ = self.schedule_app_state_retry_with_floor_and_obligation(
            owed,
            scope,
            SyncSettles::InitialSync,
            already_stranded,
            Duration::ZERO,
            false,
            join_obligation,
        );
        true
    }

    /// Wait until there is a connection to work on, or the client is finished.
    ///
    /// Returns whether one arrived. The internal half of
    /// [`Client::wait_until_reachable`], differing only in sitting through a
    /// pause: nothing on the next connection re-issues a consumer's task, so
    /// giving up there would drop a full-sync request outright rather than
    /// defer it, and a pause is the same shape as the backoff this already
    /// waits out — offline now, connected later.
    ///
    /// Waits for `can_reach_server`, not for `Connected`: the caller's question
    /// is whether its IQ can be sent and answered, and the `Connected` notifier
    /// additionally waits for the critical sync, so a retry would sit through a
    /// bootstrap it may itself be part of.
    pub(crate) async fn await_connection(&self) -> bool {
        self.wait_for_reachability(true).await.is_reachable()
    }

    /// Open a scope for work starting now on the live connection.
    pub(crate) fn sync_scope(&self, deadline: Option<wacore::time::Instant>) -> SyncScope {
        SyncScope {
            generation: self.connection_generation.load(Ordering::SeqCst),
            deadline,
        }
    }

    /// Whether `scope`'s work may still proceed.
    ///
    /// The single place either question is asked. Call it at every boundary that
    /// follows an await and precedes something observable — a write, a dispatch,
    /// a scheduled retry — and nowhere else, so there is one answer per boundary
    /// rather than one per author.
    pub(crate) fn admits(&self, scope: SyncScope) -> Result<(), ScopeLost> {
        scope.admits(self.connection_generation.load(Ordering::SeqCst), || {
            self.runtime.monotonic_time()
        })
    }

    fn admits_bound_sync(
        &self,
        scope: SyncScope,
        guard: Option<&BoundConnection<'_>>,
    ) -> Result<(), ScopeLost> {
        self.admits(scope)?;
        if let Some(guard) = guard {
            guard.ensure_current().map_err(|_| ScopeLost::Retired)?;
        }
        Ok(())
    }

    /// Bind work opened on `generation` to the connection that scope was
    /// reserved on. The bound connection is the only form that can prove
    /// its send stayed on that connection, so there is no unbound
    /// production path: any capture failure or generation mismatch is
    /// `Unavailable`, and the caller reserves nothing, sends nothing,
    /// and carries the work to a scheduler that waits for a usable
    /// connection. Synthetic clients that drive sends authenticate
    /// their fixture (see `create_iq_test_client`) exactly like a live
    /// connection does.
    fn bind_scope(&self, generation: u64) -> ScopeBinding<'_> {
        match self.capture_connection_scope() {
            Ok(bound) if bound.generation == generation => ScopeBinding::Bound(bound),
            _ => ScopeBinding::Unavailable,
        }
    }

    /// Record whether the initial bootstrap still has work outstanding.
    ///
    /// The gate is shared across connections, so a task from a retired one must
    /// not touch it: clearing would let the live connection skip a bootstrap it
    /// still needs, and arming would cost it one it does not. Routing every
    /// write through here is what keeps that check from being the caller's job —
    /// it was forgotten twice when it was.
    pub(crate) fn settle_bootstrap(&self, scope: SyncScope, outstanding: bool) {
        // Two guards, closing two different holes, which is why neither alone
        // was enough on the previous attempts.
        //
        // The admission check keeps a writer whose connection is already gone
        // from having a say at all. The compare-and-swap keeps any write from
        // clobbering one made on behalf of a newer connection. Between them the
        // worst case is a stale write that slips through the check and lands
        // before the replacement settles — and the replacement's own settle then
        // outranks it permanently, because the tag only ever moves forward.
        //
        // Expiry is deliberately not consulted: running out of time is exactly
        // when the bootstrap has to stay armed, and that is a write this
        // connection is still entitled to make.
        if self.admits(scope) == Err(ScopeLost::Retired) {
            debug!(
                target: "Client/AppState",
                "Bootstrap gate left alone: connection {} retired", scope.generation
            );
            return;
        }
        if !self
            .needs_initial_full_sync
            .settle(scope.generation, outstanding)
        {
            debug!(
                target: "Client/AppState",
                "Bootstrap gate left to a newer connection than {}", scope.generation
            );
            return;
        }
        if outstanding {
            warn!(target: "Client/AppState", "Initial App State Sync incomplete; bootstrap stays armed");
        } else {
            debug!(target: "Client/AppState", "Initial App State Sync completed.");
            #[cfg(feature = "mobile-core")]
            self.checkpoint_mobile_companion_bootstrap(scope);
        }
    }

    #[cfg(feature = "mobile-core")]
    fn checkpoint_mobile_companion_bootstrap(&self, scope: SyncScope) {
        if self.mobile_companion_session().is_none() {
            return;
        }
        let expected = self.persistence_manager.get_device_snapshot();
        if expected
            .mobile_session
            .as_ref()
            .is_none_or(|binding| binding.companion_bootstrap_complete)
        {
            return;
        }
        let manager = self.persistence_manager.clone();
        let generation = self.connection_generation.clone();
        let gate = self.needs_initial_full_sync.clone();
        // A lost checkpoint may repeat sync after restart. It must never make a
        // retired completion clear a newer pairing's durable bootstrap intent.
        self.runtime.spawn_detached(Box::pin(async move {
            if let Err(error) = manager.complete_mobile_companion_bootstrap_if(expected, move || {
                generation.load(Ordering::SeqCst) == scope.generation && !gate.is_armed()
            }).await {
                warn!(target: "Client/AppState", "Failed to persist companion bootstrap completion: {}", wacore::diagnostics::ErrorSummary(&error));
            }
        }));
    }

    /// Whether `scope`'s connection is still the live one, ignoring its deadline.
    ///
    /// Distinct from [`admits`](Self::admits), which the bootstrap cannot use
    /// past the sync itself: the critical scope carries the watchdog's deadline,
    /// and running out of it is not a reason to withhold what the connection has
    /// already earned.
    pub(crate) fn scope_is_current(&self, scope: SyncScope) -> bool {
        self.admits(scope) != Err(ScopeLost::Retired)
    }

    /// Announce a connection whose critical bootstrap has an answer, and report
    /// what the answer left unsynced.
    ///
    /// Returns whether the generation survived, which is not the same question as
    /// whether `Connected` went out: [`dispatch_connected`](Self::dispatch_connected)
    /// also declines for a paused or lifecycle-cancelled connection, and this
    /// still returns true for those. Deliberately, because the caller uses the
    /// answer to decide whether to hand the leftovers to the background sync, and
    /// a pause is precisely when that work must survive: the sync parks until the
    /// client resumes rather than being dropped. The report stays honest either
    /// way, since its `connected` flag is read from `session_ready_reached`, which only the
    /// publication sets.
    pub(crate) async fn finish_critical_bootstrap(
        self: &Arc<Self>,
        scope: SyncScope,
        plan: &CriticalSyncPlan,
        outcome: &BatchedSyncOutcome,
    ) -> bool {
        // Armed first, before anything a consumer handler can interrupt.
        // Everything below (resubscribe, `Connected`, the failure report) can
        // retire this generation and take the decision with it, leaving the gate
        // clear with the push name already populated so the replacement connection
        // skips what it still owes. Clearing is never done here: on the happy path
        // the bootstrap still owes the non-critical collections, and the background
        // sync that fetches them is what stands the gate down.
        if plan.outstanding() {
            self.settle_bootstrap(scope, true);
        }
        if !self.scope_is_current(scope) {
            return false;
        }
        self.resubscribe_presence_subscriptions(scope.generation)
            .await;
        if !self.scope_is_current(scope) {
            return false;
        }
        // Presence is NOT sent here. WhatsApp Web sends presence from the
        // setting_pushName mutation handler (WAWebPushNameSync), not from
        // criticalSyncDone. Our setting_pushName handler already does this.
        //
        // Whether the connection is still worth announcing is asked inside, at
        // the point of publication, and not duplicated here: this scope check
        // sits on the near side of a lifecycle readiness hook it would be
        // answering across.
        self.dispatch_connected(scope.generation).await;
        // After the readiness transition, not before: the report claims the
        // session is usable, and until `Connected` is actually published that
        // claim can still be falsified by a disconnect during the resubscribe
        // above. Re-checked once more because publishing runs consumer handlers,
        // and one of them disconnecting would retire this generation between the
        // two dispatches, long enough to hand the next session a failure it never
        // earned.
        if !self.scope_is_current(scope) {
            return false;
        }
        if plan.outstanding() {
            self.dispatch_app_state_sync_failed(
                outcome,
                self.session_ready_reached(Ordering::Relaxed),
            );
        }
        true
    }

    /// Report an incomplete batched sync to consumers.
    ///
    /// `connected` says whether the client went on to dispatch `Connected`
    /// anyway, which is the difference between "degraded but usable" and "still
    /// retrying", and is the only part a consumer cannot infer from the buckets.
    pub(crate) fn dispatch_app_state_sync_failed(
        &self,
        outcome: &BatchedSyncOutcome,
        connected: bool,
    ) {
        let names = |v: &[WAPatchName]| v.iter().map(|n| n.as_str().to_string()).collect();
        self.core.event_bus.dispatch(Event::AppStateSyncFailed(
            crate::types::events::AppStateSyncFailed::builder()
                .fatal(names(&outcome.fatal))
                .retryable(names(&outcome.retryable))
                .skipped(names(&outcome.skipped))
                .connected(connected)
                .build(),
        ));
    }

    /// Syncs `collections` again after a recovery for them was dropped
    /// unapplied, so that dropping it does not strand them.
    ///
    /// Through the task retry scheduler rather than one batched sync, because
    /// a batched sync is bound to the connection current now, does nothing
    /// without one, and only logs what it could not do -- and an ordinary
    /// reconnect runs no app-state sync of its own to make up for it. The
    /// scheduler waits for a usable connection, rebinds to it, waits for any
    /// writer holding the collection rather than skipping behind it, and keeps
    /// what is still owed across reconnects with backoff, bounded by its
    /// rounds. A collection that is fine syncs incrementally; one with no
    /// baseline is fetched as a snapshot; one whose snapshot still will not
    /// validate fails as before and asks the primary again.
    pub(crate) fn converge_after_dropped_recovery(self: &Arc<Self>, collections: &[WAPatchName]) {
        for &name in collections {
            info!(
                target: "Client/AppState",
                "Scheduling a sync of {name:?}: a recovery for it may have been dropped unapplied"
            );
            self.schedule_app_state_task_retry(name, false);
        }
    }

    /// [`Self::converge_after_dropped_recovery`] for one collection, from a
    /// caller holding `&self`.
    fn converge_after_dropped_recovery_weak(&self, name: WAPatchName) {
        match self.self_weak.get().and_then(|w| w.upgrade()) {
            Some(client) => client.converge_after_dropped_recovery(&[name]),
            None => debug!(
                target: "Client/AppState",
                "Not scheduling a sync of {name:?}: the client is going away"
            ),
        }
    }

    /// Retry one consumer-issued sync task, preserving the mode it asked for.
    ///
    /// Separate from [`schedule_app_state_retry`](Self::schedule_app_state_retry)
    /// because a task carries `full_sync`, and the batched path cannot express
    /// it: that one requests a snapshot only when the persisted version is zero,
    /// so a full sync routed through it becomes incremental and the caller's
    /// snapshot silently never happens.
    fn schedule_app_state_task_retry(self: &Arc<Self>, name: WAPatchName, full_sync: bool) {
        self.schedule_app_state_task_retry_with_delay_floor(name, full_sync, Duration::ZERO);
    }

    /// [`schedule_app_state_task_retry`](Self::schedule_app_state_task_retry)
    /// with a floor under the first send. A duplicate for the same
    /// `(name, full_sync)` merges into the pending scheduler and only raises
    /// that floor: full and incremental tasks never merge, so neither
    /// request is silently downgraded into the other's shape. Production
    /// callers pass no floor yet.
    fn schedule_app_state_task_retry_with_delay_floor(
        self: &Arc<Self>,
        name: WAPatchName,
        full_sync: bool,
        delay_floor: Duration,
    ) {
        let key = SyncRegistryKey::Claim(RetryClaimKey::Task { name, full_sync });
        let not_before = retry_not_before(&self.runtime, delay_floor);
        let mut claims = self
            .app_state_syncing
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        // A floor earned here binds the overlapping owners too: the
        // batched claim and the sibling task claim for this name.
        // Budgets and sync modes stay with their owners.
        if let Some(not_before) = not_before {
            for sibling_key in [
                SyncRegistryKey::Claim(RetryClaimKey::Batched(name)),
                SyncRegistryKey::Claim(RetryClaimKey::Task {
                    name,
                    full_sync: !full_sync,
                }),
            ] {
                if let Some(SyncRegistryEntry::Claim(sibling)) = claims.entries.get(&sibling_key) {
                    let _ = sibling.merge(&[], None, None, Some(not_before));
                }
            }
        }
        // A floor a sibling owner already earned binds this owner too,
        // copied at creation under the same lock that publishes the
        // claim: without it the new owner's admission waits only its own
        // empty floor, every round defers at the send-path recheck
        // against the sibling's floor, and the rounds exhaust without a
        // send or a successor — a `full_sync` snapshot request lost to a
        // floor it never copied. The sibling's later incremental fetch
        // does not replace it.
        let mut sibling_floor = None;
        for sibling_key in [
            SyncRegistryKey::Claim(RetryClaimKey::Batched(name)),
            SyncRegistryKey::Claim(RetryClaimKey::Task {
                name,
                full_sync: !full_sync,
            }),
        ] {
            if let Some(SyncRegistryEntry::Claim(sibling)) = claims.entries.get(&sibling_key) {
                sibling_floor = later_floor(sibling_floor, sibling.not_before());
            }
        }
        let not_before = later_floor(not_before, sibling_floor);
        let existing = match claims.entries.get(&key) {
            Some(SyncRegistryEntry::Claim(shared)) => Some(Arc::clone(shared)),
            _ => None,
        };
        if let Some(existing) = existing
            && existing.merge(&[name], None, None, not_before)
        {
            drop(claims);
            return;
        }
        // No live scheduler for this key, or the one there is finishing
        // and refused the merge. Claim the key for a fresh scheduler;
        // the finishing owner's guard removes only its own claims.
        let shared = RetrySchedulerShared::new();
        shared.merge(&[], None, None, not_before);
        claims
            .entries
            .insert(key, SyncRegistryEntry::Claim(Arc::clone(&shared)));
        drop(claims);
        self.spawn_app_state_task_retry(name, full_sync, shared);
    }

    /// Merge a server-directed floor into every retry owner currently
    /// claiming `names`, across both claim kinds and both task modes.
    /// Owners that have not begun admission observe it at their floor
    /// wait. Budgets stay with their owners. Used when a refusal inside
    /// one retry loop earns the hint, so a sibling owner for the same
    /// collection cannot send ahead of it on its local delay.
    pub(crate) fn merge_retry_floor_for_collections(&self, names: &[WAPatchName], floor: Duration) {
        if floor.is_zero() {
            return;
        }
        let not_before = retry_not_before(&self.runtime, floor);
        let claims = self
            .app_state_syncing
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        for &name in names {
            for key in [
                SyncRegistryKey::Claim(RetryClaimKey::Batched(name)),
                SyncRegistryKey::Claim(RetryClaimKey::Task {
                    name,
                    full_sync: true,
                }),
                SyncRegistryKey::Claim(RetryClaimKey::Task {
                    name,
                    full_sync: false,
                }),
            ] {
                if let Some(SyncRegistryEntry::Claim(owner)) = claims.entries.get(&key) {
                    let _ = owner.merge(&[], None, None, not_before);
                }
            }
        }
    }

    /// Whether any retry owner claiming `name` is currently floored.
    /// Admission checks the floor once, but a hint can land after it —
    /// during the version reads between admission and send — so the
    /// send paths recheck through here. Lock order is the established
    /// registry-then-shared.
    fn collection_retry_floor_pending(&self, name: WAPatchName) -> bool {
        self.collection_retry_floor_deadline(name)
            .is_some_and(|deadline| deadline > self.runtime.monotonic_time())
    }

    /// The latest floor deadline any retry owner claiming `name` carries,
    /// across both claim kinds and both task modes.
    fn collection_retry_floor_deadline(&self, name: WAPatchName) -> Option<wacore::time::Instant> {
        let claims = self
            .app_state_syncing
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut deadline = None;
        for key in [
            SyncRegistryKey::Claim(RetryClaimKey::Batched(name)),
            SyncRegistryKey::Claim(RetryClaimKey::Task {
                name,
                full_sync: true,
            }),
            SyncRegistryKey::Claim(RetryClaimKey::Task {
                name,
                full_sync: false,
            }),
        ] {
            if let Some(SyncRegistryEntry::Claim(owner)) = claims.entries.get(&key) {
                deadline = later_floor(deadline, owner.not_before());
            }
        }
        deadline
    }

    fn spawn_app_state_task_retry(
        self: &Arc<Self>,
        name: WAPatchName,
        full_sync: bool,
        shared: Arc<RetrySchedulerShared>,
    ) {
        let mut scope = self.sync_scope(None);
        // Weak across the sleep: the backoff doubles to an hour, and holding a
        // strong reference through it keeps the entire client graph — caches,
        // stores, subsystems — alive for that long after the application has
        // dropped its handle, and defers the `Drop` that signals shutdown. The
        // runtime handle is kept separately so the sleep needs nothing from the
        // client, and the loop re-acquires a strong reference for the round it
        // is about to run and releases it again at the end of the iteration.
        let weak_client = Arc::downgrade(self);
        let runtime = self.runtime.clone();
        let registry = Arc::clone(&self.app_state_syncing);
        // Built before the future exists, so a task dropped unpolled still
        // releases its claim when the future drops its captures.
        let claims_guard = RetryClaimGuard {
            registry: Arc::clone(&registry),
            shared: Arc::clone(&shared),
        };
        self.runtime.spawn_detached(Box::pin(async move {
            let _claims = claims_guard;
            // Attempts and rounds are counted separately: a wait that ran out
            // never reached the server, so spending an attempt on it would let a
            // long-lived holder burn the budget without the sync being tried
            // once. Rounds still bound the loop overall.
            let mut budget = RetryBudget::default();
            while let Some(delay) = budget.next_delay() {
                runtime.sleep(delay).await;
                // Settle and admit without holding the client through a floor
                // wait, and without spending a round on deferrals: wait the
                // floor out, take the client, wait for a connection, rebind,
                // reserve, then start the attempt in one transition that
                // retests the floor and takes merged duplicates. Scope and
                // reachability are rechecked after the last awaited floor.
                // Draining only there is what makes the close handshake below
                // see only merges that landed during the fetch itself, so a
                // duplicate arriving during any wait is covered by this fetch.
                enum Admission {
                    Ready(Arc<Client>, SyncInFlightGuard),
                    RetryRound,
                }
                let admission = loop {
                    wait_for_retry_floor(&runtime, &shared).await;
                    let Some(client) = weak_client.upgrade() else {
                        debug!(target: "Client/AppState", "App state task retry cancelled: client is gone");
                        return;
                    };
                    if client.is_terminal() {
                        debug!(target: "Client/AppState", "App state task retry cancelled: client is finished");
                        return;
                    }
                    // Wait the planned reconnect out rather than spending an attempt
                    // on it. `process_app_state_sync_task` defers at its own guard
                    // without contacting the server, so attempting here would burn
                    // the budget on rounds that never asked anything.
                    //
                    // Waited on rather than polled, and on the connection itself
                    // rather than on any particular reason there is not one:
                    // `reconnect()` tears down without setting `expected_disconnect`,
                    // so asking about the reason misses the ordinary case.
                    if !client.await_connection().await {
                        debug!(target: "Client/AppState", "App state task retry cancelled: client is finished");
                        return;
                    }
                    // Rebound after the wait, not before: the generation is only
                    // final once `<success>` has landed, which is what the wait
                    // waits for. Binding first pinned the outgoing connection's
                    // generation, and `admits` then rejected every attempt made on
                    // the replacement — rounds spent without one request being sent.
                    //
                    // Rebound rather than discarded, because nothing on the new
                    // connection re-issues a consumer's task, and a `full_sync` one
                    // is the snapshot request this scheduler exists to keep alive.
                    scope.rebind(client.connection_generation.load(Ordering::SeqCst));

                    // A sibling owner's floor binds this task too, even
                    // one earned after this owner was created by a path
                    // that did not merge it here. Copy it into this
                    // owner's floor and wait it out at the loop top:
                    // deferring at the send path instead would spend a
                    // budget round per second of sibling backoff and
                    // exhaust without ever sending.
                    if let Some(deadline) = client.collection_retry_floor_deadline(name)
                        && deadline > runtime.monotonic_time()
                    {
                        let _ = shared.merge(&[], None, None, Some(deadline));
                        drop(client);
                        continue;
                    }

                    let guard = match client
                        .reserve_for_sync(name, ReservationWait::Always, scope)
                        .await
                    {
                        Ok(guard) => guard,
                        // Someone equivalent picked it up, so the request is covered,
                        // unless a duplicate merged during the wait for the holder:
                        // that request predates the equivalent fetch landing and
                        // gets its own round instead of being settled over.
                        Err(ReservationSkip::EquivalentSyncInFlight) => {
                            if client
                                .app_state_syncing
                                .close_retry_scheduler(&shared)
                            {
                                return;
                            }
                            drop(client);
                            break Admission::RetryRound;
                        }
                        Err(ReservationSkip::WaitTimedOut) => {
                            warn!(target: "Client/AppState", "Still waiting on the writer holding {name:?}");
                            drop(client);
                            break Admission::RetryRound;
                        }
                    };
                    // The reservation wait is itself an await, so the connection can
                    // go inside it and the answer above is already stale. Asked
                    // again before an attempt is counted, so a round spent waiting
                    // is not charged as one spent asking.
                    if !client.can_reach_server() || client.admits(scope).is_err() {
                        debug!(target: "Client/AppState", "Dropping the {name:?} attempt: state moved while reserving");
                        drop(guard);
                        drop(client);
                        break Admission::RetryRound;
                    }
                    // Peek the binding before admission takes merged
                    // extras: a round that cannot bind spends no attempt
                    // and keeps its duplicates for the replacement.
                    if matches!(
                        client.bind_scope(scope.generation()),
                        ScopeBinding::Unavailable
                    ) {
                        debug!(target: "Client/AppState", "Dropping the {name:?} attempt: no bound connection for the reserved scope");
                        drop(guard);
                        drop(client);
                        break Admission::RetryRound;
                    }
                    match shared.begin_attempt(runtime.monotonic_time()) {
                        BeginAttempt::Floored => {
                            drop(guard);
                            drop(client);
                            continue;
                        }
                        BeginAttempt::Started => break Admission::Ready(client, guard),
                    }
                };
                let (client, guard) = match admission {
                    Admission::Ready(client, guard) => (client, guard),
                    Admission::RetryRound => continue,
                };
                // Bind the attempt to the reserved scope before counting
                // it. A retirement between admission and the send spends
                // no attempt: the tracked send proves whether this round
                // actually enqueued an IQ, and only then is it charged.
                let binding = client.bind_scope(scope.generation());
                let bound_guard = match &binding {
                    ScopeBinding::Bound(bound) => Some(bound),
                    ScopeBinding::Unavailable => {
                        drop(guard);
                        drop(client);
                        continue;
                    }
                };
                let attempted = AtomicBool::new(false);
                let attempt_signal = bound_guard.map(|bound| bound.shutdown.clone());
                let outcome = client
                    .process_app_state_sync_task_in_scope(
                        name,
                        full_sync,
                        bound_guard,
                        Some(&attempted),
                        true,
                    )
                    .await;
                if attempted.load(Ordering::Acquire) {
                    budget.record_attempt();
                }
                if let Err(e) = &outcome {
                    drop(guard);
                    client.log_sync_error("app state task retry", e);
                    // Ungated refusals fall through to the owed check
                    // below and rebind on the next round. The bound
                    // attempt's signal is asked too, for the same
                    // same-generation retirement the task handler checks.
                    if client.admits(scope).is_ok()
                        && !client.is_terminal()
                        && !attempt_signal.is_some_and(|signal| signal.is_fired())
                    {
                        match global_iq_outcome(e) {
                            Some(GlobalIqOutcome::Fatal) => {
                                client.dispatch_app_state_sync_failed(
                                    &global_fatal_outcome(&[name]),
                                    client.session_ready_reached(Ordering::Relaxed),
                                );
                                // A duplicate merged during the fetch, or
                                // reentrantly by the handler above, is a new
                                // request under this claim. The close
                                // handshake refuses while one is pending;
                                // fall through and let the loop fetch it, or
                                // the loop-exit rescue hand it on.
                                if client.app_state_syncing.close_retry_scheduler(&shared) {
                                    return;
                                }
                            }
                            Some(GlobalIqOutcome::RetryAfter(next_floor)) => {
                                client.merge_retry_floor_for_collections(&[name], next_floor);
                            }
                            None => {}
                        }
                    }
                }
                // The callee says which happened, so this no longer
                // reconstructs it from lifecycle flags. That proxy read `Ok(())`
                // as done for every cut-short run whose reason it did not model
                // — a 429 or 503 clears `is_logged_in` without setting
                // `expected_disconnect` — and the request was lost with the
                // `full_sync` snapshot it carried.
                //
                // `admits` still gates it: a run that completed against a
                // retired socket completed for somebody else.
                if !sync_still_owed(&outcome) && client.admits(scope).is_ok() {
                    // A duplicate that merged during the fetch gets its own
                    // round rather than being settled over by this one.
                    if client.app_state_syncing.close_retry_scheduler(&shared) {
                        return;
                    }
                    debug!(target: "Client/AppState", "The {name:?} attempt completed with a merged duplicate pending; keeping it queued");
                    continue;
                }
                debug!(target: "Client/AppState", "The {name:?} attempt did not settle it; keeping it queued");
            }
            // Duplicates that merged during the final fetch were never
            // fetched by this owner. They get a successor with their own
            // budget under the same identity, carrying whatever floor is
            // still owed. A quiet exhaustion respawns nothing, and a
            // terminal or gone client rearms nothing either.
            let extras = registry.close_retry_and_take_extra(&shared);
            if !extras.is_empty()
                && let Some(client) = weak_client.upgrade()
                && !client.is_terminal()
            {
                let remaining_floor = retry_floor_remaining(&runtime, &shared);
                debug!(target: "Client/AppState", "App state task for {name:?} exhausted with a late duplicate pending; scheduling its successor");
                client.schedule_app_state_task_retry_with_delay_floor(
                    name,
                    full_sync,
                    remaining_floor,
                );
            }
        }));
    }

    /// Re-sync collections a run left retryable, spaced the way WA Web spaces
    /// the same case (`WASyncdConst`: 1s base, doubling, capped at an hour).
    ///
    /// A transient error takes the collection out of the batched loop rather
    /// than being re-asked inside it, which is what WA Web does — but WA Web
    /// hands it to a retry state machine afterwards, and without one a single
    /// 500 would leave the collection stale until some unrelated trigger came
    /// along. This is that machine, minus the persisted two-day expiry.
    ///
    /// The scope is taken from the caller, which has already validated it, so
    /// dispatching the failure event in between — consumer handlers run
    /// synchronously and may disconnect — cannot silently rebind these retries
    /// to whatever replaced the connection.
    ///
    /// `already_stranded` carries forward what the originating outcome left
    /// behind but did not hand over: a refusal, or a collection another writer
    /// held. Those are not in `collections`, so without it a later clean round
    /// would look like everything recovered. Only a bootstrap-settling
    /// report records that evidence, on new owners and merged ones alike.
    pub(crate) fn schedule_app_state_retry(
        self: &Arc<Self>,
        collections: Vec<WAPatchName>,
        scope: SyncScope,
        settles: SyncSettles,
        already_stranded: bool,
    ) {
        self.schedule_app_state_retry_with_delay_floor(
            collections,
            scope,
            settles,
            already_stranded,
            Duration::ZERO,
        );
    }

    /// [`schedule_app_state_retry`](Self::schedule_app_state_retry) with a
    /// floor under the next send. The floor merges like the work does: a
    /// duplicate report carrying a later deadline holds the pending
    /// scheduler to it instead of sending ahead of it, and never renews
    /// the budget. Production callers pass no floor yet.
    pub(crate) fn schedule_app_state_retry_with_delay_floor(
        self: &Arc<Self>,
        collections: Vec<WAPatchName>,
        scope: SyncScope,
        settles: SyncSettles,
        already_stranded: bool,
        delay_floor: Duration,
    ) {
        let _ = self.schedule_app_state_retry_with_floor_and_obligation(
            collections,
            scope,
            settles,
            already_stranded,
            delay_floor,
            false,
            None,
        );
    }

    /// The shared partition above, optionally counting one extra
    /// participant slice that lives outside the retry schedulers (the
    /// background sync beside a floored critical retry). The returned
    /// obligation is the one governing this partition on this
    /// generation: the obligation an owner already carries when
    /// exactly one is carried, extended in place with every slice
    /// this call adds, or the obligation this call creates for the
    /// partition. All of it is decided under the one registry lock,
    /// before any scheduler spawns, so no slice can resolve between
    /// the partition and the background participant joining it.
    #[allow(clippy::too_many_arguments)]
    fn schedule_app_state_retry_with_floor_and_obligation(
        self: &Arc<Self>,
        collections: Vec<WAPatchName>,
        scope: SyncScope,
        settles: SyncSettles,
        already_stranded: bool,
        delay_floor: Duration,
        background_participant: bool,
        join_obligation: Option<SplitSettlementAttach>,
    ) -> Option<SplitSettlementAttach> {
        if collections.is_empty() {
            return None;
        }
        let settles_upgrade =
            (settles == SyncSettles::InitialSync).then_some((settles, scope.generation));
        // Stranded evidence belongs to the bootstrap obligation that
        // produced it. A plain report merging into a settling owner, or
        // seeding a plain owner a later InitialSync report upgrades,
        // contributes work and floors but no stranded fact, so a skipped
        // or refused sibling in its outcome cannot arm a gate it does
        // not settle. The same scoping seeds a new owner at creation.
        let bootstrap_stranded = already_stranded && settles == SyncSettles::InitialSync;
        let stranded_fact = bootstrap_stranded.then_some(scope.generation);
        let not_before = retry_not_before(&self.runtime, delay_floor);
        let mut return_obligation: Option<SplitSettlementAttach> = None;
        let (new_shared, owned, stranded) = {
            let mut claims = self
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            // Decide the partition before any merge lands. The claim lock is
            // held throughout, and scheduler closes take it too, so no owner
            // can finish between the peek and the merges.
            let mut peeked: Vec<(WAPatchName, Option<Arc<RetrySchedulerShared>>)> =
                Vec::with_capacity(collections.len());
            // Floors task owners for these names already earned, parallel
            // to `peeked`: a batched owner created or merged beside a
            // floored task sibling copies that deadline, for the same
            // reason a task owner copies a batched sibling's — otherwise
            // its rounds defer against a floor it never waits out.
            let mut sibling_floors: Vec<Option<wacore::time::Instant>> =
                Vec::with_capacity(collections.len());
            for &name in &collections {
                let key = SyncRegistryKey::Claim(RetryClaimKey::Batched(name));
                let owner = match claims.entries.get(&key) {
                    Some(SyncRegistryEntry::Claim(shared)) if shared.is_accepting() => {
                        Some(Arc::clone(shared))
                    }
                    _ => None,
                };
                peeked.push((name, owner));
                let mut sibling_floor = None;
                for full_sync in [true, false] {
                    let task_key = SyncRegistryKey::Claim(RetryClaimKey::Task { name, full_sync });
                    if let Some(SyncRegistryEntry::Claim(task_owner)) =
                        claims.entries.get(&task_key)
                    {
                        sibling_floor = later_floor(sibling_floor, task_owner.not_before());
                    }
                }
                sibling_floors.push(sibling_floor);
            }
            let mut distinct_owners = 0usize;
            for (index, (_, owner)) in peeked.iter().enumerate() {
                if let Some(owner) = owner
                    && !peeked[..index].iter().any(|(_, previous)| {
                        previous.as_ref().is_some_and(|p| Arc::ptr_eq(p, owner))
                    })
                {
                    distinct_owners += 1;
                }
            }
            // Merge every claimed name into its owner first. A name
            // with no owner folds into the single live owner when that
            // owner has not attempted yet; anything remaining gets a
            // fresh owner. One scheduler, one budget (never renewed).
            for (index, (name, owner)) in peeked.iter().enumerate() {
                if let Some(owner) = owner {
                    let _ = owner.merge(
                        &[*name],
                        stranded_fact,
                        settles_upgrade,
                        later_floor(not_before, sibling_floors[index]),
                    );
                }
            }
            // A single-collection task retry may own the same name under
            // its own claim key. The floor alone merges there too, so
            // its next send waits the server hint out without renewing
            // its budget; the batched partition above still owns the
            // settlement slice for the name.
            if not_before.is_some() {
                for &name in &collections {
                    for full_sync in [true, false] {
                        let key = SyncRegistryKey::Claim(RetryClaimKey::Task { name, full_sync });
                        if let Some(SyncRegistryEntry::Claim(task_owner)) = claims.entries.get(&key)
                        {
                            let _ = task_owner.merge(&[], None, None, not_before);
                        }
                    }
                }
            }
            let mut unclaimed: Vec<WAPatchName> = peeked
                .iter()
                .filter(|(_, owner)| owner.is_none())
                .map(|(name, _)| *name)
                .collect();
            let mut folded_mask = CollectionSet::default();
            if distinct_owners == 1 {
                let owner = peeked
                    .iter()
                    .find_map(|(_, owner)| owner.clone())
                    .expect("one distinct owner was counted");
                unclaimed.retain(|&name| {
                    let sibling_floor = collections
                        .iter()
                        .position(|&candidate| candidate == name)
                        .and_then(|index| sibling_floors[index]);
                    if owner.merge_if_unattempted(
                        &[name],
                        stranded_fact,
                        settles_upgrade,
                        later_floor(not_before, sibling_floor),
                    ) {
                        folded_mask.insert(name);
                        insert_retry_claim(&mut claims.entries, name, &owner);
                        false
                    } else {
                        true
                    }
                });
            }
            let new_shared = if unclaimed.is_empty() {
                None
            } else {
                let shared = RetrySchedulerShared::new();
                let mut floor = not_before;
                for &name in &unclaimed {
                    if let Some(index) = collections.iter().position(|&candidate| candidate == name)
                    {
                        floor = later_floor(floor, sibling_floors[index]);
                    }
                }
                shared.merge(&[], stranded_fact, settles_upgrade, floor);
                if settles == SyncSettles::InitialSync {
                    shared.lock_state().settles_mask = unclaimed.iter().copied().collect();
                }
                for &name in &unclaimed {
                    insert_retry_claim(&mut claims.entries, name, &shared);
                }
                Some(shared)
            };
            // A bootstrap report spanning several owners, or one owner
            // plus a fresh sibling, settles through one shared
            // obligation: every slice resolves once, and the gate
            // settles only when the last slice resolves cleanly on this
            // generation. A plain report creates none and forces
            // nothing, so it cannot poison a settling owner.
            //
            // With a background participant, that outside slice joins
            // the same obligation before anything spawns. When exactly
            // one partition owner already carries an obligation for
            // this generation, it is that obligation: every slice this
            // call adds (other owners, a fresh sibling, and the
            // background) is counted into it under this same lock, so
            // it can never settle clean beside work it does not cover.
            if settles == SyncSettles::InitialSync {
                let mut distinct_owner_arcs: Vec<Arc<RetrySchedulerShared>> = Vec::new();
                for (_, owner) in &peeked {
                    if let Some(owner) = owner
                        && !distinct_owner_arcs
                            .iter()
                            .any(|seen| Arc::ptr_eq(seen, owner))
                    {
                        distinct_owner_arcs.push(Arc::clone(owner));
                    }
                }
                let mut carried: Vec<SplitSettlementAttach> = Vec::new();
                for owner in &distinct_owner_arcs {
                    if let Some(arc) = owner.carried_obligation(scope.generation)
                        && !carried.iter().any(|seen| Arc::ptr_eq(seen, &arc))
                    {
                        carried.push(arc);
                    }
                }
                let slice_mask_for = |owner: &Arc<RetrySchedulerShared>| {
                    let mask: CollectionSet = peeked
                        .iter()
                        .filter(|(_, peek_owner)| {
                            peek_owner
                                .as_ref()
                                .is_some_and(|previous| Arc::ptr_eq(previous, owner))
                        })
                        .map(|(name, _)| *name)
                        .collect();
                    mask.union(folded_mask)
                };
                let join_root = join_obligation
                    .as_ref()
                    .filter(|join| join.generation() == scope.generation())
                    .map(|join| join.resolve());
                let mut roots: Vec<SplitSettlementAttach> = Vec::new();
                for arc in &carried {
                    let root = arc.resolve();
                    if !roots.iter().any(|seen| Arc::ptr_eq(seen, &root)) {
                        roots.push(root);
                    }
                }
                if let Some(join_root) = &join_root
                    && !roots.iter().any(|seen| Arc::ptr_eq(seen, join_root))
                {
                    roots.push(Arc::clone(join_root));
                }
                if (background_participant || join_root.is_some()) && !roots.is_empty() {
                    // One shared completion for this generation: fold
                    // every carried obligation — and the joined one,
                    // when transferring — into a single root. Their
                    // outstanding slices and poisoned flags merge once
                    // under the union locks, and every later vote on
                    // any member resolves to the survivor, so the gate
                    // settles exactly once, when the last slice of any
                    // folded obligation reports.
                    let mut root = roots[0].clone();
                    for other in &roots[1..] {
                        root = SplitSettlement::union_roots(root, Arc::clone(other));
                    }
                    let intended: Vec<Arc<RetrySchedulerShared>> = distinct_owner_arcs
                        .iter()
                        .filter(|owner| owner.carried_obligation(scope.generation).is_none())
                        .cloned()
                        .collect();
                    // Reserve every slot this call adds — owners not
                    // already counted through a folded obligation, a
                    // fresh sibling, and the background when it is not
                    // already counted in the joined obligation — before
                    // any attachment is attempted, so an exclusion
                    // always decrements a counted slot.
                    let reserve = intended.len()
                        + usize::from(new_shared.is_some())
                        + usize::from(background_participant && join_root.is_none());
                    root.add_participants(reserve);
                    for owner in &intended {
                        if !owner.merge_settlement(Arc::clone(&root), slice_mask_for(owner)) {
                            root.exclude();
                        }
                    }
                    if let Some(shared) = &new_shared {
                        let mut state = shared.lock_state();
                        state.settlement = Some(Arc::clone(&root));
                        state.settlement_mask = unclaimed.iter().copied().collect();
                    }
                    if background_participant {
                        return_obligation = Some(root);
                    }
                } else if distinct_owners >= 2
                    || (distinct_owners == 1 && new_shared.is_some())
                    || (background_participant
                        && (!distinct_owner_arcs.is_empty() || new_shared.is_some()))
                {
                    let participants = distinct_owner_arcs.len()
                        + usize::from(new_shared.is_some())
                        + usize::from(background_participant);
                    let obligation = SplitSettlement::new(scope.generation, participants);
                    for owner in &distinct_owner_arcs {
                        if !owner.merge_settlement(Arc::clone(&obligation), slice_mask_for(owner)) {
                            obligation.exclude();
                        }
                    }
                    if let Some(shared) = &new_shared {
                        let mut state = shared.lock_state();
                        state.settlement = Some(Arc::clone(&obligation));
                        state.settlement_mask = unclaimed.iter().copied().collect();
                    }
                    if background_participant {
                        return_obligation = Some(obligation);
                    }
                }
            }
            (new_shared, unclaimed, bootstrap_stranded)
        };
        let Some(shared) = new_shared else {
            return return_obligation;
        };
        self.spawn_app_state_retry(owned, scope, settles, stranded, shared);
        return_obligation
    }

    /// Schedule refused critical collections behind a server-directed
    /// floor, through the shared retry scheduler, and return the split
    /// settlement the background slice must also report to.
    ///
    /// The floor merges like any other schedule report: a name already
    /// claimed by a concurrent scheduler raises that owner's floor
    /// instead of acquiring a detached sleep nobody coordinates with.
    /// The background participant joins the partition's obligation
    /// atomically inside that schedule call, before any scheduler
    /// spawns, so the gate can stand down only after the floored
    /// slices and the background slice have all resolved.
    pub(crate) fn schedule_refused_critical_floor(
        self: &Arc<Self>,
        refused: Vec<WAPatchName>,
        scope: SyncScope,
        floor: Duration,
        stranded: bool,
    ) -> Option<SplitSettlementAttach> {
        if refused.is_empty() || floor.is_zero() {
            return None;
        }
        // The critical watchdog deadline belongs to the bootstrap fetch
        // that just refused. A server floor can outlive it by hours, and
        // an expired scope can never reserve again, so the scheduler
        // would exhaust its rounds without sending. The originating
        // generation stays for settlement. The scheduler rebinds it on
        // every round anyway.
        let scope = SyncScope {
            generation: scope.generation(),
            deadline: None,
        };
        self.schedule_app_state_retry_with_floor_and_obligation(
            refused,
            scope,
            SyncSettles::InitialSync,
            stranded,
            floor,
            true,
            None,
        )
    }

    /// Close a batched scheduler and prepare its successor in the same
    /// atomic step, under the registry lock then the old shared lock.
    /// The live generation is sampled once after the registry lock is
    /// held and before the old state is taken, so a rotation and its
    /// merged report that publish before closure are both seen. Late
    /// names, undrained authority, and the exact pending split
    /// obligation are installed on a fresh successor shared state
    /// before its claims are published. The caller spawns the successor
    /// task after this returns and the locks are released. With no late
    /// names, or when terminal, no successor state is allocated and the
    /// pending obligation comes back for the tail to resolve.
    fn close_retry_and_prepare_successor(
        &self,
        shared: &RetrySchedulerShared,
        absorbed_generation: Option<u64>,
        local_stranded_generation: Option<u64>,
        pending_names: &[WAPatchName],
        local_obligation: Option<SplitSettlementAttach>,
        local_obligation_mask: CollectionSet,
    ) -> PreparedClosure {
        let mut entries = self
            .app_state_syncing
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let live_generation = self.connection_generation.load(Ordering::SeqCst);
        // Atomic reads only, so safe to ask under the registry lock. A
        // terminal flip after this point still leaves a prepared
        // successor whose task exits at its reachability wait.
        let respawn = !self.is_terminal();
        let (
            names,
            settles,
            settles_mask,
            stranded_generation,
            settlement,
            settlement_mask,
            not_before,
            admitted,
            drained_settles,
            drained_settles_mask,
        ) = {
            let mut state = shared.lock_state();
            state.accepting = false;
            (
                std::mem::take(&mut state.extra),
                state.settles.take(),
                std::mem::take(&mut state.settles_mask),
                state.stranded_generation.take(),
                state.settlement.take(),
                std::mem::take(&mut state.settlement_mask),
                state.not_before.take(),
                state.admitted,
                state.drained_settles,
                state.drained_settles_mask,
            )
        };
        let can_respawn = respawn && !names.is_empty();
        let pending_mask: CollectionSet = pending_names.iter().copied().collect();
        let late_mask: CollectionSet = names.iter().copied().collect();
        let omitted_owed = !pending_mask.difference(late_mask).is_empty();
        let pending_omitted = settlement.as_ref().is_some_and(|arc| {
            arc.generation() == live_generation
                && pending_names
                    .iter()
                    .any(|name| settlement_mask.contains(*name) && !late_mask.contains(*name))
        });
        let transfer_pending_obligation = can_respawn
            && settlement
                .as_ref()
                .is_some_and(|arc| arc.generation() == live_generation)
            && !pending_omitted;
        let local_post_admission = local_obligation.as_ref().is_some_and(|arc| {
            arc.generation() == live_generation && admitted.settlement != Some(arc.generation())
        });
        let local_omitted = local_obligation.as_ref().is_some_and(|arc| {
            arc.generation() == live_generation
                && pending_names
                    .iter()
                    .any(|name| local_obligation_mask.contains(*name) && !late_mask.contains(*name))
        });
        let transfer_local_obligation = can_respawn && local_post_admission && !local_omitted;
        let (transfer_obligation, transferred_mask) = if transfer_pending_obligation {
            (settlement.clone(), settlement_mask)
        } else if transfer_local_obligation {
            (local_obligation.clone(), local_obligation_mask)
        } else {
            (None, CollectionSet::default())
        };
        let admitted_settles_mask =
            if admitted.settles == Some((SyncSettles::InitialSync, live_generation)) {
                admitted.settles_mask
            } else {
                CollectionSet::default()
            };
        let settles_diff = if matches!(
            settles,
            Some((SyncSettles::InitialSync, generation)) if generation == live_generation
        ) {
            settles_mask.difference(admitted_settles_mask)
        } else {
            CollectionSet::default()
        };
        let drained_diff = if drained_settles == Some((SyncSettles::InitialSync, live_generation)) {
            drained_settles_mask.difference(admitted_settles_mask)
        } else {
            CollectionSet::default()
        };
        // A transfer must carry the whole live authorized debt still
        // owed, admitted and late alike. Admitted names the final
        // outcome already completed are no longer debt. Names outside
        // the successor set stay with the dying slice, which resolves
        // them dirty from actual pending work instead of letting the
        // successor clear them on the same generation.
        let live_debt_mask = admitted_settles_mask
            .intersection(pending_mask)
            .union(settles_diff)
            .union(drained_diff);
        let debt_covered = live_debt_mask.is_subset_of(late_mask);
        // A still-pending settles slot has never been drained, so no
        // completed round consumed it, admitted or not. It transfers
        // whenever the successor covers the full live debt.
        let transfer_settles = matches!(
            settles,
            Some((SyncSettles::InitialSync, generation)) if generation == live_generation
        ) && debt_covered;
        let post_admission_absorbed = absorbed_generation == Some(live_generation)
            && !drained_diff.is_empty()
            && debt_covered;
        let authority_transferred = can_respawn
            && (transfer_settles || post_admission_absorbed || transfer_obligation.is_some());
        let successor_settles = if authority_transferred {
            SyncSettles::InitialSync
        } else {
            SyncSettles::JustTheCollections
        };
        // Local fatal and absorbed evidence counts only at the
        // generation it was observed on. Evidence from a retired scope
        // never seeds or dirties the live generation's settlement.
        let stranded_live = (stranded_generation == Some(live_generation)
            || local_stranded_generation == Some(live_generation))
        .then_some(live_generation);
        let successor_seed =
            successor_settles == SyncSettles::InitialSync && stranded_live.is_some();
        let pending_obligation = if transfer_pending_obligation {
            None
        } else {
            settlement
        };
        let local_obligation = if transfer_local_obligation {
            None
        } else {
            local_obligation
        };
        let successor_shared = if can_respawn {
            let successor = RetrySchedulerShared::new();
            {
                let mut state = successor.lock_state();
                state.settles = (successor_settles == SyncSettles::InitialSync)
                    .then_some((SyncSettles::InitialSync, live_generation));
                if successor_settles == SyncSettles::InitialSync {
                    state.settles_mask = late_mask;
                }
                if successor_seed {
                    state.stranded_generation = Some(live_generation);
                }
                state.not_before = not_before;
                state.settlement = transfer_obligation;
                state.settlement_mask = transferred_mask;
            }
            for &name in &names {
                insert_retry_claim(&mut entries.entries, name, &successor);
            }
            Some(successor)
        } else {
            None
        };
        PreparedClosure {
            late_names: names,
            pending_obligation,
            local_obligation,
            successor_shared,
            successor_settles,
            successor_seed,
            live_generation,
            stranded_generation: stranded_live,
            authority_transferred,
            omitted_owed,
            admitted_authority: admitted.settles
                == Some((SyncSettles::InitialSync, live_generation)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_app_state_retry(
        self: &Arc<Self>,
        collections: Vec<WAPatchName>,
        scope: SyncScope,
        settles: SyncSettles,
        already_stranded: bool,
        shared: Arc<RetrySchedulerShared>,
    ) {
        // Weak across the sleep, for the same reason as
        // `schedule_app_state_task_retry`: an hour-long backoff must not keep
        // the client graph alive after the application lets go of it.
        let weak_client = Arc::downgrade(self);
        let runtime = self.runtime.clone();
        let registry = Arc::clone(&self.app_state_syncing);
        // Built before the future exists, so a task dropped unpolled still
        // releases its claim when the future drops its captures.
        let claims_guard = RetryClaimGuard {
            registry: Arc::clone(&registry),
            shared: Arc::clone(&shared),
        };
        self.runtime.spawn_detached(Box::pin(async move {
            let _claims = claims_guard;
            let mut scope = scope;
            let mut recovery = CollectionRetryState::new(settles, already_stranded);
            let mut pending = collections;
            // Names a round here settled whose claim stayed as the
            // bootstrap link (see the release below). If one merges
            // back and is still owed when this owner exhausts, that
            // report is new work and keeps a fresh-budget successor
            // instead of dying with this budget.
            let mut settled_names: Vec<WAPatchName> = Vec::new();
            // Split-settlement attachment for this owner, once taken.
            let mut obligation: Option<SplitSettlementAttach> = None;
            // Names the attached obligation slice covers, recorded with
            // it at attach time for the closure coverage decision.
            let mut obligation_mask = CollectionSet::default();
            // This slice's stranded evidence for the current generation
            // only, split by source: collection refusals observed here, and
            // stranded facts absorbed from merged reports. Both reset when
            // the scope rebinds, so retired-generation facts cannot poison
            // a replacement settlement. A transient skip is in neither set:
            // it stays pending and clears when a later fetch lands it.
            // Eligible fatal names under the per-name rule below.
            let mut gen_fatal_mask = CollectionSet::default();
            let mut gen_absorbed_stranded = already_stranded;
            // Generation whose settles authority this owner has absorbed
            // by draining an upgrade, or was created with. Rebinds clear
            // it with the evidence above. The tail resolves authority
            // only from this, never from a retired scope it rebound from.
            let mut absorbed_generation: Option<u64> =
                (settles == SyncSettles::InitialSync).then_some(scope.generation());
            // Attempts and rounds are counted separately. A round spent waiting
            // for a socket never reached the server, and the reconnect backoff
            // runs far longer than these delays do, so charging it as an attempt
            // would exhaust the budget before the replacement connection exists
            // and drop a trigger that is already consumed.
            let mut budget = RetryBudget::default();
            while let Some(delay) = budget.next_delay() {
                runtime.sleep(delay).await;
                // Settle this round's preconditions client-free through any
                // floor wait, then recheck scope and reachability after the
                // last awaited floor. A floor landing during the connection
                // wait releases the client and settles again, so no strong
                // reference is held through the long delay.
                let result = 'attempts: loop {
                    wait_for_retry_floor(&runtime, &shared).await;
                    let Some(client) = weak_client.upgrade() else {
                        debug!(target: "Client/AppState", "App state retry cancelled: client is gone");
                        return;
                    };
                    // Waited for, not charged for. Without this the loop spends an
                    // attempt on every offline round, and the whole budget is gone
                    // long before a reconnect that backs off in minutes returns —
                    // taking a trigger the server already considers handled.
                    if !client.await_connection().await {
                        debug!(target: "Client/AppState", "App state retry cancelled: client is finished");
                        return;
                    }
                    // Rebound after the wait, not before: the connection that
                    // arrives is the one this attempt belongs to.
                    if recovery.rebind(&mut scope, client.connection_generation.load(Ordering::SeqCst))
                    {
                        gen_fatal_mask = CollectionSet::default();
                        gen_absorbed_stranded = false;
                        absorbed_generation = None;
                    }
                    // The same guard the task retry makes, and for the same reason:
                    // the wait can resolve just as a planned reconnect begins, and
                    // the generation does not bump until cleanup. `admits(scope)` is
                    // fresh from the rebind above and would say yes to that retiring
                    // socket, so reachability is the question that catches it.
                    if !client.can_reach_server() {
                        debug!(target: "Client/AppState", "Dropping the batched {pending:?} attempt: the connection is retiring");
                        drop(client);
                        break 'attempts None;
                    }
                    // Capture the attempt's actual connection before the
                    // fetch. The batch binds to it, and its shutdown
                    // signal is checked after the fetch: a signal fired
                    // with the generation unchanged is invisible to the
                    // rebind check below, which is the only evidence a
                    // planned retirement on this generation leaves.
                    let attempt_bound = match client.capture_connection_scope() {
                        Ok(bound) if bound.generation == scope.generation() => bound,
                        _ => {
                            drop(client);
                            break 'attempts None;
                        }
                    };
                    let attempt_signal = attempt_bound.shutdown.clone();

                    debug!(
                        target: "Client/AppState",
                        "Retrying app state {pending:?} (attempt {}/{APP_STATE_RETRY_MAX_ROUNDS})",
                        budget.attempts() + 1
                    );
                    // The fetch waits holders guard-free and runs the
                    // admission step against `&mut pending` directly, so
                    // names joining during the wait are recorded in this
                    // authoritative set before the send and survive an
                    // error return, a rebind drop, or a floor deferral.
                    let (outcome, error) = client
                        .sync_collections_batched_impl_outcome(
                            &mut pending,
                            scope,
                            BatchedSyncRequest {
                                rebuild: false,
                                wait_for_holder: true,
                            },
                            Some(shared.as_ref()),
                            Some(&attempt_bound),
                        )
                        .await;
                    if error.is_none()
                        && !outcome.reached_server()
                        && !retry_floor_remaining(&runtime, &shared).is_zero()
                    {
                        drop(client);
                        continue 'attempts;
                    }
                    break 'attempts Some((client, outcome, error, attempt_signal));
                };
                let Some((client, outcome, error, attempt_signal)) = result else {
                    continue;
                };
                // Charged after the call, for what reached the server. A round
                // where every collection was held by another writer sent no IQ;
                // eight of those in a row would otherwise spend the whole budget
                // on someone else's patch send and drop a consumed trigger.
                // The outcome's reached-server evidence is the tracked send
                // flag now: an error alone proves nothing, because a
                // pre-send retirement errors without enqueueing anything.
                if outcome.reached_server() {
                    budget.record_attempt();
                }

                // Rebinding here drops the outcome, not the work: publishing a
                // retired socket's refusal could have a consumer log out the
                // live session, while abandoning the names would strand them.
                if recovery.rebind(&mut scope, client.connection_generation.load(Ordering::SeqCst)) {
                    gen_fatal_mask = CollectionSet::default();
                    gen_absorbed_stranded = false;
                    absorbed_generation = None;
                    debug!(target: "Client/AppState", "App state retry outcome dropped; rebound");
                    continue;
                }

                // Finished on this generation mid-round: publish, settle,
                // and floor nothing, whatever shape the outcome took.
                if client.is_terminal() {
                    return;
                }

                // The attempt's captured shutdown signal fired with the
                // generation unchanged: this socket is retiring without a
                // generation move for the rebind check above to see. The
                // outcome belongs to it in full, so nothing is applied
                // from it — no fatal dispatch, no floor, no settlement,
                // and no pending removal. The still-owed work goes
                // through the same atomic closure the exhaustion tail
                // uses: every attempt name is recorded as owed again,
                // late extras and undrained authority come with it, and
                // the split obligation transfers to the successor when
                // its coverage allows. This scheduler then stops
                // instead of spinning on rounds against a fired signal;
                // the guard drops on return, after the successor's
                // claims are already installed under its own shared
                // state, so it cannot evict them.
                if attempt_signal.is_fired() {
                    let owed_names = pending.clone();
                    let _ = shared.merge(&owed_names, None, None, None);
                    let mut prepared = client.close_retry_and_prepare_successor(
                        &shared,
                        absorbed_generation,
                        (gen_absorbed_stranded || !gen_fatal_mask.is_empty())
                            .then_some(scope.generation()),
                        &owed_names,
                        obligation.take(),
                        obligation_mask,
                    );
                    let live_generation = prepared.live_generation;
                    let settle_scope = SyncScope {
                        generation: live_generation,
                        deadline: scope.deadline,
                    };
                    let slice_dirty =
                        prepared.stranded_generation.is_some() || !owed_names.is_empty();
                    let mut resolved_obligation = false;
                    for arc in [
                        prepared.local_obligation.take(),
                        prepared.pending_obligation.take(),
                    ] {
                        if let Some(arc) = arc
                            && arc.generation() == live_generation
                        {
                            if let Some(outstanding) =
                                arc.report(slice_dirty, live_generation)
                            {
                                client.settle_bootstrap(settle_scope, outstanding);
                            }
                            resolved_obligation = true;
                        }
                    }
                    if !resolved_obligation
                        && absorbed_generation == Some(live_generation)
                        && prepared.admitted_authority
                        && (!prepared.authority_transferred || prepared.omitted_owed)
                    {
                        client.settle_bootstrap(settle_scope, slice_dirty);
                    }
                    if let Some(successor_shared) = prepared.successor_shared.take() {
                        debug!(target: "Client/AppState", "App state retry handing its owed work to a successor after the attempt signal fired: {:?}", prepared.late_names);
                        client.spawn_app_state_retry(
                            prepared.late_names,
                            settle_scope,
                            prepared.successor_settles,
                            prepared.successor_seed,
                            successor_shared,
                        );
                    }
                    return;
                }

                let mut floor_to_merge: Option<Duration> = None;
                let mut classified_retry_after = false;
                if let Some(e) = &error {
                    client.log_sync_error("app state retry", e);
                    match global_iq_outcome(e) {
                        Some(GlobalIqOutcome::Fatal) => {
                            if !outcome.all_synced() {
                                client.dispatch_app_state_sync_failed(
                                    &outcome,
                                    client.session_ready_reached(Ordering::Relaxed),
                                );
                            }
                        }
                        Some(GlobalIqOutcome::RetryAfter(next_floor)) => {
                            // An earlier per-collection fatal must not hide
                            // behind a later global refusal.
                            if !outcome.fatal.is_empty() || !outcome.skipped.is_empty() {
                                client.dispatch_app_state_sync_failed(
                                    &outcome,
                                    client.session_ready_reached(Ordering::Relaxed),
                                );
                            }
                            floor_to_merge = Some(next_floor);
                            classified_retry_after = true;
                        }
                        None => {
                            // No buckets to act on: pending stays queued
                            // for the next round, exactly as before.
                            continue;
                        }
                    }
                } else if !outcome.all_synced() {
                    client.dispatch_app_state_sync_failed(
                        &outcome,
                        client.session_ready_reached(Ordering::Relaxed),
                    );
                }

                if let Some(next_floor) = floor_to_merge {
                    // Only the refused page waits out the floor; a
                    // sibling an earlier page left retryable keeps its
                    // ordinary schedule.
                    client.merge_retry_floor_for_collections(
                        &outcome.retry_floored,
                        next_floor,
                    );
                }
                // Absorb merges landed during the round, then decide completion.
                // The settles upgrade is tagged with its report's generation
                // and only counts while this scope is still that generation,
                // mirroring the authority `rebind` revokes on a reconnect.
                // A classified global refusal is the exception. Parent
                // closure transfers undrained authority and obligations by
                // admitted and late masks, and draining here would spend
                // pre-admission authority that closure then cannot move.
                // Observe and retain still run below, so owed names and
                // fatal evidence keep their buckets.
                let absorbed_before_round = absorbed_generation;
                let (settles_upgrade, admitted_then, drained_mask) = if classified_retry_after {
                    (
                        SyncSettles::JustTheCollections,
                        shared.admitted_snapshot(),
                        CollectionSet::default(),
                    )
                } else {
                    let DrainedUpgrades {
                        stranded_generation,
                        settles: merged_settles,
                        settlement: settlement_pending,
                        settlement_mask,
                        admitted: admitted_then,
                        drained_settles_mask: drained_mask,
                    } = shared.drain_upgrades(scope.generation);
                    let merged_stranded = stranded_generation == Some(scope.generation);
                    if let Some(pending) = settlement_pending
                        && attach_settlement(&mut obligation, pending)
                    {
                        obligation_mask = settlement_mask;
                    }
                    let settles_upgrade = match merged_settles {
                        Some((settles, generation)) if generation == scope.generation => {
                            if settles == SyncSettles::InitialSync {
                                absorbed_generation = Some(generation);
                            }
                            settles
                        }
                        _ => SyncSettles::JustTheCollections,
                    };
                    recovery.absorb(settles_upgrade, merged_stranded);
                    gen_absorbed_stranded |= merged_stranded;
                    (settles_upgrade, admitted_then, drained_mask)
                };
                // Fatal evidence is eligible per name. A refusal
                // counts when an admitted authority covered that
                // name at this fetch's seal, or when no authority
                // had been absorbed yet. A same-round arrival
                // supersedes only the names it covers, and a
                // covering clean answer supersedes earlier
                // refusals for the names it actually synced.
                if !outcome.fatal.is_empty() || !outcome.synced.is_empty() {
                    let admitted_now = admitted_then.settles
                        == Some((SyncSettles::InitialSync, scope.generation));
                    let arrived_this_round = settles_upgrade
                        == SyncSettles::InitialSync
                        && absorbed_before_round != Some(scope.generation)
                        && !admitted_now;
                    for &name in &outcome.synced {
                        if (admitted_now
                            && admitted_then.settles_mask.contains(name))
                            || (arrived_this_round && drained_mask.contains(name))
                        {
                            gen_fatal_mask.remove(name);
                        }
                    }
                    for &name in &outcome.fatal {
                        let eligible = if admitted_now {
                            admitted_then.settles_mask.contains(name)
                        } else if arrived_this_round {
                            !drained_mask.contains(name)
                        } else {
                            absorbed_before_round.is_none()
                        };
                        if eligible {
                            gen_fatal_mask.insert(name);
                        }
                    }
                }
                let progress = recovery.observe(&outcome);
                // Skipped names stay owed: a holder retaken in the
                // gap after the admission wait must not complete
                // the recovery state and drop its collection.
                // Retain only what this outcome left owed, in
                // place in the authoritative set.
                pending.retain(|name| {
                    outcome.retryable.contains(name) || outcome.skipped.contains(name)
                });
                // Names this round settled keep no claim on this
                // scheduler, whether or not siblings remain owed.
                // Releasing each synced or fatally refused name's claim
                // under the registry lock, by identity, lets a fresh
                // notification for it claim its own scheduler and budget
                // instead of inheriting this owner's remaining attempts.
                // Work that merged into this owner before the release is
                // still in its extras and keeps the claim for a later
                // round here. Fatal evidence stays behind in this
                // owner's settlement state (`gen_fatal_mask` and its
                // obligation slice). It no longer holds the scheduling
                // claim hostage: new work for the name gets a fresh
                // budget instead of dying at this owner's exhaustion.
                //
                // The one exception is bootstrap settlement: while this
                // owner carries InitialSync authority for the live
                // generation and a sibling is still owed, the claim is
                // the only discoverable link between the settled name
                // and the unfinished owner. Releasing it would let a
                // later InitialSync report for just that name create an
                // independent owner whose clean round settles the gate
                // while the sibling is still owed. Keeping the claim
                // merges that report into this owner instead, so one
                // settlement relationship covers both names; a name
                // merged late still gets a fresh-budget successor if
                // this owner exhausts.
                let bootstrap_authority = absorbed_generation == Some(scope.generation)
                    || obligation
                        .as_ref()
                        .is_some_and(|arc| arc.generation() == scope.generation)
                    || shared.carries_bootstrap_authority(scope.generation);
                if pending.is_empty() || !bootstrap_authority {
                    for &name in outcome.synced.iter().chain(outcome.fatal.iter()) {
                        if !pending.contains(&name) {
                            registry.release_batched_retry_claim(name, &shared);
                        }
                    }
                } else {
                    for &name in outcome.synced.iter().chain(outcome.fatal.iter()) {
                        if !pending.contains(&name) && !settled_names.contains(&name) {
                            settled_names.push(name);
                        }
                    }
                }
                if pending.is_empty()
                    && let RetryProgress::Complete { bootstrap_outstanding } = progress
                {
                    // Close before settling: a merge that landed
                    // during the round must be fetched by another
                    // round here, not settled over and dropped.
                    if !registry.close_retry_scheduler(&shared) {
                        debug!(target: "Client/AppState", "App state retry completed its round with merged work pending; continuing");
                        continue;
                    }
                    if let Some((pending, _names)) =
                        shared.take_settlement(scope.generation)
                    {
                        attach_settlement(&mut obligation, pending);
                    }
                    match obligation.take() {
                        Some(arc) if arc.generation() == scope.generation => {
                            // Dirty is this generation's own stranded
                            // evidence, including facts from before the
                            // split attached. A since-attachment flag
                            // would open the gate over a collection
                            // stranded earlier on this generation.
                            if let Some(outstanding) = arc.report(
                                !gen_fatal_mask.is_empty() || gen_absorbed_stranded,
                                scope.generation,
                            )
                            {
                                client.settle_bootstrap(scope, outstanding);
                            }
                        }
                        // A retired obligation settles nothing and
                        // must not suppress this owner's own current
                        // settlement authority. The recovery outcome
                        // is the authority (its stranded fact is
                        // sticky across rebinds by design); the value
                        // is this generation's own stranded evidence.
                        _ => {
                            if bootstrap_outstanding.is_some() {
                                client.settle_bootstrap(
                                    scope,
                                    !gen_fatal_mask.is_empty() || gen_absorbed_stranded,
                                );
                            }
                        }
                    }
                    return;
                        }
            }
            // Names merged in after the last admission were never fetched
            // by this owner. They are new requests, not part of this
            // exhausted report, so they keep their own successor below
            // instead of being folded into it and lost. Closing takes
            // them, with any undrained authority, atomically against
            // concurrent merges.
            // Nobody to report to if the client is gone; the strong reference
            // the rounds held was released with the last of them.
            let Some(client) = weak_client.upgrade() else {
                return;
            };
            // A settled name that merged back through its kept claim
            // and is still owed is late work, not part of the budget
            // that just exhausted: hand it to the successor closure
            // with the other late names.
            let remerged: Vec<WAPatchName> = pending
                .iter()
                .filter(|name| settled_names.contains(name))
                .copied()
                .collect();
            if !remerged.is_empty() {
                shared.merge(&remerged, None, None, None);
            }
            let mut prepared = client.close_retry_and_prepare_successor(
                &shared,
                absorbed_generation,
                (gen_absorbed_stranded || !gen_fatal_mask.is_empty())
                    .then_some(scope.generation()),
                &pending,
                obligation.take(),
                obligation_mask,
            );
            let live_generation = prepared.live_generation;
            let settle_scope = SyncScope {
                generation: live_generation,
                deadline: scope.deadline,
            };
            let attempts = budget.attempts();
            warn!(
                target: "Client/AppState",
                "App state {pending:?} still unsynced after {attempts} attempts; \
                 leaving them to the next sync trigger"
            );
            // Resolve this slice from its actual pending work and this
            // generation's fatal and absorbed facts, as the completion
            // block does, plus any live stranded fact closure surfaced
            // undrained. The filtered set below is only for the
            // exhausted report, so late duplicates are not re-reported.
            let owed_names: Vec<WAPatchName> = pending
                .iter()
                .filter(|name| !prepared.late_names.contains(name))
                .copied()
                .collect();
            let slice_dirty = prepared.stranded_generation.is_some() || !pending.is_empty();
            let mut resolved_obligation = false;
            let mut resolve_obligation = |arc: SplitSettlementAttach| {
                if arc.generation() == live_generation {
                    if let Some(outstanding) = arc.report(slice_dirty, live_generation) {
                        client.settle_bootstrap(settle_scope, outstanding);
                    }
                    resolved_obligation = true;
                }
            };
            if let Some(arc) = prepared.local_obligation.take() {
                resolve_obligation(arc);
            }
            if let Some(arc) = prepared.pending_obligation.take() {
                resolve_obligation(arc);
            }
            if !resolved_obligation
                && absorbed_generation == Some(live_generation)
                && prepared.admitted_authority
                && (!prepared.authority_transferred || prepared.omitted_owed)
            {
                client.settle_bootstrap(settle_scope, slice_dirty);
            }
            // Spawn the prepared successor before the exhausted
            // dispatch, so a duplicate reported synchronously by a
            // failure handler folds into it. Its claims were installed
            // atomically at closure, before this spawn.
            if let Some(successor_shared) = prepared.successor_shared.take() {
                debug!(target: "Client/AppState", "App state retry exhausted with a late duplicate pending; scheduling its successor for {:?}", prepared.late_names);
                client.spawn_app_state_retry(
                    prepared.late_names,
                    settle_scope,
                    prepared.successor_settles,
                    prepared.successor_seed,
                    successor_shared,
                );
            }
            if client.admits(scope).is_ok() && !owed_names.is_empty() {
                // Consumers heard about every round that produced buckets,
                // but a sequence that ends here would otherwise finish in
                // silence with the collections still stale. `retryable`
                // is exactly what these are: not synced, and a later
                // trigger can still fix them.
                let exhausted = BatchedSyncOutcome {
                    retryable: owed_names,
                    ..Default::default()
                };
                client.dispatch_app_state_sync_failed(
                    &exhausted,
                    client.session_ready_reached(Ordering::Relaxed),
                );
            }
        }));
    }

    /// Reserve `name` for a sync.
    ///
    /// Skipping is only ever sound behind an equivalent sync, and only for a
    /// caller whose request that sync subsumes — see [`ReservationWait`]. A
    /// patch send is never equivalent: it takes the same reservation and never
    /// fetches, so a sync that skipped behind one would be dropped silently and
    /// the patches that prompted it would go unfetched. Every wait is bounded by
    /// [`APP_STATE_RESERVATION_WAIT`], because the sync worker's intake loop
    /// runs non-history tasks inline and a wedged holder would otherwise stall
    /// everything queued behind it.
    /// The scope caps the wait further: the bootstrap runs under a watchdog that
    /// reconnects on wall-clock, so waiting past its deadline only guarantees the
    /// work lands on a socket that is already gone.
    async fn reserve_for_sync(
        &self,
        name: WAPatchName,
        wait: ReservationWait,
        scope: SyncScope,
    ) -> Result<SyncInFlightGuard, ReservationSkip> {
        match self.app_state_syncing.try_begin_as(name, SyncHolder::Sync) {
            Ok(guard) => return Ok(guard),
            Err(holder) => {
                if let Some(skip) = wait.blocked_by(holder) {
                    return Err(skip);
                }
                debug!(target: "Client/AppState", "Waiting for the {holder:?} holding {name:?}");
            }
        }
        let bound = match scope.remaining_with(|| self.runtime.monotonic_time()) {
            Some(remaining) => APP_STATE_RESERVATION_WAIT.min(remaining),
            None => APP_STATE_RESERVATION_WAIT,
        };
        rt_timeout(
            &*self.runtime,
            bound,
            self.app_state_syncing.begin(name, SyncHolder::Sync),
        )
        .await
        .map_err(|_| ReservationSkip::WaitTimedOut)
    }

    /// Stand `name` down to the state of a collection that has never synced.
    ///
    /// The only way to ask the server to replay a collection: it sends a
    /// snapshot when the request carries no version, and the processor applies
    /// one only over a version older than its own — so a rebuild is expressed by
    /// having nothing rather than by asking for something. That also keeps this
    /// on the path the first sync already takes, instead of teaching the
    /// snapshot rules a second shape to recognise.
    ///
    /// The version goes first. Either write can be the last one a cancelled or
    /// failed rebuild completes, and of the two halves it can stop at, `v0` with
    /// stale MACs is the recoverable one: `process_patch_list` clears them
    /// itself before applying anything to an empty baseline. The other order
    /// leaves the collection claiming a version whose MACs are gone, which
    /// nothing downstream is looking for.
    ///
    /// Callers hold the collection's reservation across this, so no other writer
    /// can observe the half-stood-down state while the rebuild runs — while the
    /// scope holds. A reconnect clears the reservation registry out from under
    /// live tasks, so the scope is re-asked before each write, and a rebuild
    /// that has lost it leaves the collection exactly as it was rather than half
    /// reset.
    ///
    /// Those checks narrow the window; they do not close it. A connection that
    /// retires while one of these writes is in flight is not seen, so the write
    /// still lands — the same shape as the apply itself, whose three writes sit
    /// behind one admission check in
    /// [`sync_collections_batched_inner`](Self::sync_collections_batched_inner).
    /// What remains is bounded by how long a local store write takes, against a
    /// replacement connection that would have to handshake, reserve and apply
    /// inside it. Closing it properly means a store that refuses writes from a
    /// retired generation, which is the same change the apply wants and does not
    /// belong to one caller.
    async fn stand_collection_down(
        &self,
        backend: &dyn wacore::store::traits::Backend,
        name: WAPatchName,
        scope: SyncScope,
        guard: Option<&BoundConnection<'_>>,
    ) -> Result<StandDown, AppStateSyncFailure> {
        let Some(state) = backend.get_version(name.as_str()).await? else {
            return Ok(StandDown::Done);
        };
        if let Err(lost) = self.admits_bound_sync(scope, guard) {
            return Ok(StandDown::Declined(lost));
        }
        debug!(
            target: "Client/AppState",
            "Batched sync: standing {name:?} down from v{} to rebuild it",
            state.version
        );
        backend.delete_version(name.as_str()).await?;
        if let Err(lost) = self.admits_bound_sync(scope, guard) {
            // The version is already down, and that half is the recoverable one:
            // the next sync sees an unsynced collection and rebuilds it, clearing
            // the MACs on the way. Stopping here is still better than writing on,
            // because by now another generation may own the collection.
            return Ok(StandDown::Declined(lost));
        }
        backend.clear_mutation_macs(name.as_str()).await?;
        Ok(StandDown::Done)
    }

    /// Wait out whoever holds any of `collections`, taking nothing.
    ///
    /// Only useful before a batch that waits: it moves the waiting to a point
    /// where this call holds no reservation, so a slow holder of one collection
    /// cannot block writers to the others through us. Each collection is waited
    /// for and released immediately — the reservation is not the point, the
    /// holder being gone is.
    ///
    /// Best effort by construction. A holder that outlasts the bound, or a
    /// collection taken again before the caller reserves it, is left to the
    /// caller's own pass to report.
    async fn wait_for_contended(
        &self,
        collections: &[WAPatchName],
        scope: SyncScope,
        guard: Option<&BoundConnection<'_>>,
    ) {
        for &name in collections {
            if !self.app_state_syncing.is_held(name) {
                continue;
            }
            if self.admits_bound_sync(scope, guard).is_err() {
                return;
            }
            debug!(target: "Client/AppState", "Waiting out the holder of {name:?} before reserving the batch");
            let _ = self
                .reserve_for_sync(name, ReservationWait::Always, scope)
                .await;
        }
    }

    /// Insert `name` in `reservation_rank` order, skipping duplicates.
    /// Placed one by one rather than sorted: the set is at most six
    /// elements, and a generic sort over them monomorphizes to kilobytes.
    fn insert_by_reservation_rank(collections: &mut Vec<WAPatchName>, name: WAPatchName) {
        if collections.contains(&name) {
            return;
        }
        let at = collections
            .iter()
            .position(|placed| placed.reservation_rank() > name.reservation_rank())
            .unwrap_or(collections.len());
        collections.insert(at, name);
    }

    /// Sync multiple collections in a single IQ request, re-fetching those with `has_more_patches`.
    /// Mirrors WA Web's `serverSync()` outer loop (`WAWebSyncdServerSync`).
    ///
    /// `scope` pins the work to the connection that asked for it and, for the
    /// initial bootstrap, to the 180s critical-sync deadline. Everything that
    /// follows an await re-asks [`Client::admits`] before writing, publishing or
    /// scheduling, so a batch cannot outlive the socket it belongs to. The
    /// deadline also bounds the missing-key wait, letting the explicit
    /// `AppStateSyncKeyRequest` fallback recover a late key on this connection
    /// without running past the watchdog.
    ///
    /// Not instrumented itself: it forwards to
    /// [`Self::sync_collections_batched_with`], whose span would otherwise nest
    /// inside an identical one.
    #[cfg(test)]
    pub(crate) async fn sync_collections_batched(
        &self,
        collections: Vec<WAPatchName>,
        scope: SyncScope,
    ) -> Result<BatchedSyncOutcome, AppStateSyncFailure> {
        self.sync_collections_batched_with(collections, scope, BatchedSyncRequest::default())
            .await
    }

    pub(crate) async fn rebuild_uninitialized_labels(
        &self,
        guard: &crate::GuardedLabels<'_>,
    ) -> Result<crate::ChatLabelsRebuild, AppStateError> {
        let name = WAPatchName::Regular;
        let scope = SyncScope {
            generation: guard.scope.generation,
            deadline: None,
        };
        let reservation = wait_for_connection_scope(
            Some(&guard.scope),
            self.reserve_for_sync(name, ReservationWait::Always, scope),
        )
        .await
        .map_err(|_| AppStateError::StaleConnection)?;

        let mut outcome = BatchedSyncOutcome::default();
        let view = guard.view().await?;
        let view = match reservation {
            Ok(_reservation)
                if matches!(view.sync_state, crate::ChatLabelsSyncState::Uninitialized) =>
            {
                if self.authoritative_app_state()? {
                    return Err(AppStateSyncFailure::from(
                        AppStateSyncFailureKind::AuthoritativeCannotRestoreSnapshot,
                    )
                    .into());
                }
                drop(view);
                let result = Box::pin(self.sync_collections_batched_inner(
                    vec![name],
                    scope,
                    true,
                    &mut outcome,
                    Some(&guard.scope),
                    false,
                ))
                .await;
                guard.ensure_current()?;
                result?;
                guard.view().await?
            }
            Ok(_) => view,
            Err(_) => {
                outcome.retryable.push(name);
                view
            }
        };
        Ok(crate::ChatLabelsRebuild {
            view,
            report: outcome.into(),
        })
    }

    /// [`Self::sync_collections_batched`] with the two decisions a background
    /// trigger takes for granted spelled out — see [`BatchedSyncRequest`].
    ///
    /// A failed run reports only the error, as it always has. Callers that
    /// act on the outcome of a failed run use
    /// [`Self::sync_collections_batched_with_outcome`] instead, which keeps
    /// the per-collection buckets the run accumulated before it failed.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.appstate.sync_batched", level = "debug", skip_all, fields(count = collections.len(), rebuild = request.rebuild), err(Debug)))]
    pub(crate) async fn sync_collections_batched_with(
        &self,
        collections: Vec<WAPatchName>,
        scope: SyncScope,
        request: BatchedSyncRequest,
    ) -> Result<BatchedSyncOutcome, AppStateSyncFailure> {
        let (outcome, error) = self
            .sync_collections_batched_with_outcome(collections, scope, request)
            .await;
        match error {
            Some(error) => Err(error),
            None => Ok(outcome),
        }
    }

    /// Shared batched fetch keeping its outcome on failure. `collections`
    /// is the caller's authoritative set, taken by mutable borrow so names
    /// joining through the scheduler admission step are recorded in it
    /// before the fetch starts. When `scheduler` is present, its admission
    /// step runs after holders were waited out and reservations taken,
    /// under the scheduler's own lock, immediately before the fetch starts.
    async fn sync_collections_batched_impl_outcome(
        &self,
        collections: &mut Vec<WAPatchName>,
        scope: SyncScope,
        request: BatchedSyncRequest,
        scheduler: Option<&RetrySchedulerShared>,
        guard: Option<&BoundConnection<'_>>,
    ) -> (BatchedSyncOutcome, Option<AppStateSyncFailure>) {
        let mut outcome = BatchedSyncOutcome::default();
        let authoritative = match self.authoritative_app_state() {
            Ok(authoritative) => authoritative,
            Err(error) => return (outcome, Some(error)),
        };
        if authoritative && request.rebuild {
            return (
                outcome,
                Some(AppStateSyncFailureKind::AuthoritativeCannotRestoreSnapshot.into()),
            );
        }
        // Initial extras merged before the first attempt, or during the
        // floor and connection waits that precede this call, join the
        // authoritative set here, under the scheduler lock.
        if let Some(scheduler) = scheduler {
            scheduler.merge_extra_into(collections);
        }
        if collections.is_empty() {
            return (outcome, None);
        }

        // Dedup and order in place. A caller can name a collection twice
        // (a `server_sync` may repeat a child); reserving it twice would
        // file it under both synced and skipped. Reservation follows the
        // fixed `reservation_rank` order so two waiting batches naming
        // overlapping sets in opposite orders cannot deadlock each
        // holding the other's next collection.
        let mut ordered: Vec<WAPatchName> = Vec::with_capacity(collections.len());
        for &name in collections.iter() {
            Self::insert_by_reservation_rank(&mut ordered, name);
        }
        *collections = ordered;

        // The bootstrap cannot skip: it has to know the collection is synced
        // before it dispatches Connected, and an equivalent sync in flight only
        // tells it someone else is trying. So when a deadline is supplied — which
        // is what marks the critical path — it waits for whoever holds it, and
        // finding the collection already synced afterwards is the fast case.
        // Background callers still skip, because for them the in-flight sync
        // genuinely does the work.
        let wait = if request.wait_for_holder {
            // Holders were waited out guard-free below, so reserving does
            // not wait again holding earlier guards. A collection taken
            // back in the gap is reported rather than waited on.
            ReservationWait::TryOnce
        } else if scope.is_bootstrap() {
            ReservationWait::Always
        } else {
            ReservationWait::SkipBehindSync
        };

        // Wait holding nothing: the reservation loop keeps every guard it
        // has taken, and waiting while holding one blocks writers to the
        // other collections (a patch send takes the global send lock
        // before waiting for its own reservation). Admission may then
        // join names that arrived during the wait; those wait on their
        // own, guard-free, and re-admit. Each join adds a name from a
        // six-name universe, so the loop is bounded.
        if request.wait_for_holder {
            self.wait_for_contended(collections.as_slice(), scope, guard)
                .await;
        }
        let mut guards = Vec::new();
        let mut reserved = Vec::new();
        loop {
            outcome = BatchedSyncOutcome::default();
            guards.clear();
            reserved.clear();
            for &name in collections.iter() {
                // Asked per reservation, not once for the batch: each wait can burn
                // the remaining deadline, and the watchdog fires on wall-clock
                // regardless of which collection the batch is stuck on.
                if let Err(lost) = self.admits_bound_sync(scope, guard) {
                    warn!(target: "Client/AppState", "Not reserving {name:?}: {lost:?}");
                    outcome.retryable.push(name);
                    continue;
                }
                match self.reserve_for_sync(name, wait, scope).await {
                    Ok(guard) => {
                        guards.push(guard);
                        reserved.push(name);
                    }
                    // An equivalent sync in flight is doing this work, so the
                    // collection is covered and only worth reporting. A wait that ran
                    // out is not covered by anyone, so it belongs with the misses
                    // that deserve another attempt.
                    Err(ReservationSkip::EquivalentSyncInFlight) => {
                        debug!(target: "Client/AppState", "Skipping {name:?} in batch: an equivalent sync holds it");
                        outcome.skipped.push(name);
                    }
                    Err(ReservationSkip::WaitTimedOut) => {
                        warn!(target: "Client/AppState", "Gave up waiting for the writer holding {name:?}");
                        outcome.retryable.push(name);
                    }
                }
            }

            if let Some(scheduler) = scheduler {
                match scheduler.admit_for_fetch(
                    collections,
                    !reserved.is_empty(),
                    self.runtime.monotonic_time(),
                ) {
                    AdmissionStep::Floored => {
                        drop(guards);
                        outcome.retryable.extend(reserved.iter().copied());
                        return (outcome, None);
                    }
                    AdmissionStep::HeldOnly => {
                        return (outcome, None);
                    }
                    AdmissionStep::Joined(new_names) => {
                        guards.clear();
                        self.wait_for_contended(&new_names, scope, guard).await;
                        for &name in &new_names {
                            Self::insert_by_reservation_rank(collections, name);
                        }
                        continue;
                    }
                    AdmissionStep::Admitted => {}
                }
            }

            if reserved.is_empty() {
                return (outcome, None);
            }
            break;
        }

        // Bind the fetch to the reserved scope's connection now that
        // reservations are held. Holder and reservation waits above
        // keep their exact pre-binding semantics for scopes with no
        // usable connection (wait, skip, or time out as before); the
        // binding only gates the sends that follow. A caller that
        // already captured its attempt connection (the retry
        // scheduler) passes it in, so the scheduler's signal check and
        // the batch's scope checks read the same connection. No bound
        // connection for this scope means nothing is sent: reserved
        // names stay owed in the outcome and no attempt is spent.
        let owned_bound;
        let effective_guard: Option<&BoundConnection<'_>> = match guard {
            Some(passed) if passed.generation == scope.generation() => Some(passed),
            Some(_) => {
                outcome.retryable.extend(reserved.iter().copied());
                return (outcome, None);
            }
            None => match self.bind_scope(scope.generation()) {
                ScopeBinding::Bound(bound) => {
                    owned_bound = bound;
                    Some(&owned_bound)
                }
                ScopeBinding::Unavailable => {
                    outcome.retryable.extend(reserved.iter().copied());
                    return (outcome, None);
                }
            },
        };

        let inner_result = Box::pin(self.sync_collections_batched_inner(
            reserved,
            scope,
            request.rebuild,
            &mut outcome,
            effective_guard,
            true,
        ))
        .await;
        if let Err(error) = inner_result {
            return (outcome, Some(error));
        }

        // A run that crossed its deadline is not a clean one, even if every
        // collection it touched came back applied. Reporting it as fully synced
        // would let the bootstrap abort its watchdog and dispatch Connected on a
        // scope that has already expired, which is the outcome the deadline
        // exists to prevent. Moving the synced names to `retryable` sends it
        // down the retry path instead; the versions are persisted, so the next
        // attempt resumes rather than repeats.
        if !outcome.synced.is_empty()
            && let Err(lost @ ScopeLost::Expired) = self.admits_bound_sync(scope, effective_guard)
        {
            warn!(
                target: "Client/AppState",
                "Batched sync: {:?} applied but the run outlived its scope ({lost:?})",
                outcome.synced
            );
            let applied = std::mem::take(&mut outcome.synced);
            outcome.retryable.extend(applied);
        }

        (outcome, None)
    }

    /// [`Self::sync_collections_batched_with`] keeping the outcome on failure.
    ///
    /// When the failing IQ carried a global refusal, the collections on
    /// that page are already bucketed by the refusal's disposition.
    /// Everything else keeps the bucket it earned, so a fatal page cannot
    /// relabel a collection that synced on an earlier page or was never
    /// asked about because another sync held it.
    pub(crate) async fn sync_collections_batched_with_outcome(
        &self,
        collections: Vec<WAPatchName>,
        scope: SyncScope,
        request: BatchedSyncRequest,
    ) -> (BatchedSyncOutcome, Option<AppStateSyncFailure>) {
        let mut collections = collections;
        self.sync_collections_batched_impl_outcome(&mut collections, scope, request, None, None)
            .await
    }

    /// A default batched sync that keeps its outcome when it fails.
    ///
    /// The outcome of a failed run is only useful to a caller that acts on
    /// it, which today means the global-refusal handling in the report and
    /// scheduler paths. Direct callers keep using
    /// [`Self::sync_collections_batched_with`] and its error-only contract.
    pub(crate) async fn sync_collections_batched_attempt(
        &self,
        collections: Vec<WAPatchName>,
        scope: SyncScope,
    ) -> (BatchedSyncOutcome, Option<AppStateSyncFailure>) {
        let (outcome, error) = self
            .sync_collections_batched_with_outcome(
                collections,
                scope,
                BatchedSyncRequest::default(),
            )
            .await;
        #[cfg(test)]
        self.park_after_fatal_sync_outcome_for_test(&outcome, &error)
            .await;
        (outcome, error)
    }

    #[cfg(test)]
    pub(crate) fn install_fatal_sync_outcome_gate_for_test(&self, gate: Arc<FatalSyncOutcomeGate>) {
        *self
            .fatal_sync_outcome_gate
            .lock()
            .expect("fatal sync outcome gate mutex") = Some(gate);
    }

    /// Holds a fatally classified outcome at the gate until the test
    /// releases it. The caller has not resumed yet, so no decision made
    /// from this outcome can precede the retirement the test fires while
    /// the worker is parked here.
    #[cfg(test)]
    async fn park_after_fatal_sync_outcome_for_test(
        &self,
        outcome: &BatchedSyncOutcome,
        error: &Option<AppStateSyncFailure>,
    ) {
        let classified_fatal = !outcome.fatal.is_empty()
            || error.as_ref().is_some_and(|failure| {
                matches!(global_iq_outcome(failure), Some(GlobalIqOutcome::Fatal))
            });
        if !classified_fatal {
            return;
        }
        let gate = self
            .fatal_sync_outcome_gate
            .lock()
            .expect("fatal sync outcome gate mutex")
            .clone();
        if let Some(gate) = gate {
            gate.park().await;
        }
    }

    async fn sync_collections_batched_inner(
        &self,
        mut pending: Vec<WAPatchName>,
        scope: SyncScope,
        mut rebuild: bool,
        outcome: &mut BatchedSyncOutcome,
        guard: Option<&BoundConnection<'_>>,
        // Peer decode-key recovery stays with the caller that already
        // scoped it (the labels rebuild, whose guard suppresses it).
        // The batched impl binds for send safety but keeps its inline
        // key recovery either way.
        key_recovery: bool,
    ) -> Result<(), AppStateSyncFailure> {
        use wacore::appstate::patch_decode::CollectionSyncError;
        let authoritative = self.authoritative_app_state()?;
        // WA Web's own bound. Its loop reads `(l < y || (i.length > 0 && l < C))`
        // with `y = 5` and `C = 500`, and since the body only runs while there
        // is something left to refetch, that collapses to `l < 500` — the `y`
        // never bites. Rounds are back-to-back there too; the syncd backoff
        // applies to retrying a *failed* collection later, not to paging one
        // that is still making progress.
        let mut pages = Pagination::default();
        // Which collections are mid-replay, kept across rounds rather than
        // rebuilt per round. A snapshot that answers `has_more_patches` is still
        // being replayed on the pages that follow it, and those pages carry the
        // same rebuild — `process_app_state_sync_task` holds its own `full_sync`
        // across pagination for exactly this reason. Rebuilding it per round
        // dispatched page two onward as live changes, which is what a consumer
        // reads `from_full_sync` to tell apart.
        // Keep a nonzero observation across empty pages that omit the version
        // or report zero.
        let mut unserved_snapshot_versions =
            [None; WAPatchName::Unknown.reservation_rank() as usize + 1];
        let mut replaying_snapshot = CollectionSet::default();

        while !pending.is_empty()
            && let Some(iteration) = pages.next_page()
        {
            // With the cap at WA Web's 500, a collection paging healthily can
            // outlast the bootstrap's watchdog and be cut off mid-page on every
            // attempt, never reaching readiness though every page succeeded.
            // Stopping here instead keeps the progress: the versions applied so
            // far are persisted and the reconnect resumes from them.
            if let Err(lost) = self.admits_bound_sync(scope, guard) {
                warn!(
                    target: "Client/AppState",
                    "Batched sync: stopping with {pending:?} still paging ({lost:?})"
                );
                outcome.retryable.extend(pending);
                return Ok(());
            }
            debug!(
                target: "Client/AppState",
                "Batched sync iteration {}/{}: {:?}",
                iteration, MAX_SYNC_PAGES, pending
            );

            let backend = self.persistence_manager.backend();

            // Build multi-collection IQ, tracking which collections need a snapshot
            let mut collection_nodes = Vec::with_capacity(pending.len());
            let mut requested = CollectionSet::default();
            let mut requested_snapshots = CollectionSet::default();
            for &name in &pending {
                if rebuild
                    && let StandDown::Declined(lost) = self
                        .stand_collection_down(&*backend, name, scope, guard)
                        .await?
                {
                    warn!(
                        target: "Client/AppState",
                        "Batched sync: not rebuilding {name:?} ({lost:?})"
                    );
                    continue;
                }
                let stored = backend.get_version(name.as_str()).await?;
                // WA Web reads `isBootstrap = version == null`. Presence alone
                // cannot answer it here: version 0 with an empty ltHash is
                // byte-identical between a collection that never synced and one
                // that synced and is empty, and a row written by an older build
                // could be either. The flag is what separates them, and it is
                // false on every row that predates it -- so those bootstrap once
                // more, which is the safe direction.
                let want_snapshot =
                    !authoritative && !stored.as_ref().is_some_and(|s| s.has_baseline());
                let state = stored.unwrap_or_default();
                if want_snapshot {
                    replaying_snapshot.insert(name);
                    requested_snapshots.insert(name);
                }
                // `version` goes on every node, snapshot request included. WA
                // Web's `_buildCollectionNodes` emits `version: INT(v ?? 0)`
                // unconditionally, so a `<collection>` without one is a shape the
                // official client never sends.
                let builder = NodeBuilder::new("collection")
                    .attr("name", name.as_str())
                    .attr(
                        "return_snapshot",
                        if want_snapshot { "true" } else { "false" },
                    )
                    .attr("version", state.version);
                requested.insert(name);
                collection_nodes.push(builder.build());
            }
            // Standing down again would discard the page just applied.
            rebuild = false;

            // The version reads and stand-downs above are awaits the bound
            // connection can retire across, after the loop-top check. Asked
            // again before the send is counted or built into a frame: a
            // retirement here sends nothing on the replacement and spends
            // no attempt, while pages already sent keep their evidence.
            if let Err(lost) = self.admits_bound_sync(scope, guard) {
                warn!(
                    target: "Client/AppState",
                    "Batched sync: dropping the round for {pending:?} before its send ({lost:?})"
                );
                outcome.retryable.extend(pending);
                return Ok(());
            }

            // Every collection declined its rebuild, so there is nothing to ask
            // about. A collection left out of the request is reconciled as
            // retryable below, but only once a response comes back — and sending
            // an empty `<sync>` to get one is a round trip for no work.
            if collection_nodes.is_empty() {
                warn!(
                    target: "Client/AppState",
                    "Batched sync: nothing left to ask about for {pending:?}"
                );
                outcome.retryable.extend(pending);
                return Ok(());
            }

            // Admission checked the floor before the version reads that
            // built these nodes. A hint landing across those reads
            // holds this send: reservations drop with the outcome, the
            // names stay retryable, and no attempt was spent.
            if guard.is_some()
                && pending
                    .iter()
                    .any(|name| self.collection_retry_floor_pending(*name))
            {
                warn!(
                    target: "Client/AppState",
                    "Batched sync: deferring {pending:?} behind a retry floor that landed after admission"
                );
                outcome.retryable.extend(pending);
                return Ok(());
            }

            let iq = app_state_sync_query(
                collection_nodes,
                authoritative,
                Some(Duration::from_secs(30)),
            );

            // The send is what spends an attempt, and an IQ that errors or
            // times out spent one just as much as one that answered — but
            // only once it actually enqueued. The tracked send proves
            // that: a generation rejection before enqueue resets the flag,
            // so a retirement at the send spends nothing, while a timeout
            // after enqueue still counts in full.
            let attempted = AtomicBool::new(false);
            let response = match guard {
                Some(guard) => Box::pin(self.send_iq_in_scope_tracked(iq, guard, &attempted)).await,
                None => {
                    attempted.store(true, Ordering::Release);
                    Box::pin(self.send_iq(iq)).await
                }
            };
            if attempted.load(Ordering::Acquire) {
                outcome.note_reached_server();
            }
            let resp = match response {
                Ok(resp) => resp,
                // Losing the transport is what the buckets are for, not what an
                // error is for: the collections this round was carrying are not
                // covered by anyone, and the rounds before it are already applied
                // and dispatched into `outcome`. Raising instead would throw that
                // away and tell the caller nothing about which collections it
                // still owes. Anything else — a timeout, a server error, a
                // response that would not parse — is a genuine failure and keeps
                // travelling as one.
                //
                // `retryable` is exact here even if the server did receive the
                // IQ. This one only ever reads: its `<collection>` carries a name
                // and a cursor, never a `<patch>` — that is
                // `send_app_state_patch`, and the difference is why a lost answer
                // leaves nothing half-done to reason about. Whatever the server
                // did with it, this side did not advance.
                Err(e) if e.is_transport_unavailable() => {
                    warn!(
                        target: "Client/AppState",
                        "Batched sync: transport went while asking about {pending:?} ({e})"
                    );
                    outcome.retryable.extend(pending);
                    return Ok(());
                }
                Err(e) => {
                    let failure: AppStateSyncFailure = e.into();
                    // Bucket only the names this page actually sent, so a
                    // refusal cannot relabel held or already-synced siblings.
                    if let Some(global) = global_iq_outcome(&failure) {
                        let refused: Vec<WAPatchName> = pending
                            .iter()
                            .filter(|name| requested.contains(**name))
                            .copied()
                            .collect();
                        match global {
                            GlobalIqOutcome::Fatal => outcome.fatal.extend(refused),
                            GlobalIqOutcome::RetryAfter(_) => {
                                outcome.retry_floored.extend(refused.iter().copied());
                                outcome.retryable.extend(refused);
                            }
                        }
                    }
                    return Err(failure);
                }
            };

            // The IQ can outrun the scope, so the round is re-admitted before
            // any of it is trusted.
            if let Err(lost) = self.admits_bound_sync(scope, guard) {
                warn!(
                    target: "Client/AppState",
                    "Batched sync: dropping the response for {pending:?} ({lost:?})"
                );
                outcome.retryable.extend(pending);
                return Ok(());
            }

            // Parse the response once here for pre-download; the same parsed
            // lists are handed to the processor below (no second parse).
            let parsed_lists =
                wacore::appstate::patch_decode::iter_sync_patch_lists_ref(resp.get())?;
            let mut patch_lists = Vec::with_capacity(pending.len());
            let mut responded = CollectionSet::default();
            for entry in parsed_lists {
                let (mut list, server_version) = entry?;
                // Only accepted entries may change snapshot recovery state or
                // reach the processor, which commits each list it receives.
                if !requested.contains(list.name) {
                    warn!(
                        target: "Client/AppState",
                        "Batched sync: response carried unrequested collection {:?}; dropping it",
                        list.name
                    );
                    continue;
                }
                if !responded.insert(list.name) {
                    warn!(
                        target: "Client/AppState",
                        "Batched sync: response repeated collection {:?}; dropping the duplicate",
                        list.name
                    );
                    continue;
                }

                let remembered =
                    &mut unserved_snapshot_versions[list.name.reservation_rank() as usize];
                let served_data = list.error.is_none()
                    && (list.snapshot.is_some()
                        || list.snapshot_ref.is_some()
                        || !list.patches.is_empty());
                if served_data {
                    *remembered = None;
                } else if list.error.is_none() && requested_snapshots.contains(list.name) {
                    mark_unserved_nonzero_snapshot(&mut list, server_version, remembered);
                }
                discard_authoritative_snapshot(&mut list, authoritative);
                patch_lists.push(list);
            }

            let proc = self.get_app_state_processor();
            // Pre-download all external blobs for all collections in the response,
            // concurrently (independent CDN GETs, keyed by directPath).
            let (patch_lists, pre_downloaded) = self.pre_download_external_blobs(patch_lists).await;

            let download = external_blob_resolver(&pre_downloaded);

            // Request any missing decode keys and wait for them BEFORE processing. Inline
            // each list's external blobs first so the SNAPSHOT's key_id (inside the blob,
            // not the patch metadata) is visible -- else process_patch_lists aborts with
            // KeyNotFound on the snapshot key. If the share doesn't land in time, skip
            // this batch instead of aborting; it re-syncs on a later cycle once the key
            // arrives (process_patch_lists is all-or-nothing on a missing key anyway).
            let mut missing_all: Vec<Vec<u8>> = Vec::new();
            let mut prepared_lists = Vec::with_capacity(patch_lists.len());
            // End owning-list temporaries before suspending on boxed operations.
            let mut patch_lists = patch_lists.into_iter();
            loop {
                let preparing = {
                    let Some(pl) = patch_lists.next() else {
                        break;
                    };
                    Box::pin(proc.prepare_metadata_validated_patch_list(pl, &download))
                };
                prepared_lists.push(preparing.await);
                if let Some(prepared) = prepared_lists.last()
                    && prepared.is_ready()
                    && let Ok(m) = proc.get_missing_key_ids(prepared.list()).await
                {
                    missing_all.extend(m);
                }
            }
            drop(patch_lists);
            let patch_lists = prepared_lists;
            // Bound the key wait by the critical-sync deadline when one was given
            // (initial bootstrap), so a late/never-auto-shared key still recovers via
            // the explicit request on this connection; otherwise a fixed short wait.
            let key_wait = scope
                .remaining_with(|| self.runtime.monotonic_time())
                .unwrap_or(APP_STATE_KEY_REQUEST_TIMEOUT);
            // Peer key requests are not bound to a connection. Leave key
            // recovery to normal sync when this run opted out above.
            if !missing_all.is_empty()
                && (!key_recovery
                    || !Box::pin(self.request_keys_and_wait(missing_all, key_wait)).await)
            {
                // The re-shared key didn't land in time. Nothing in this round can
                // be decoded, so report every collection still pending as
                // retryable rather than as synced: they re-sync on a later cycle
                // once the share arrives, and the keys we DID repair are already
                // persisted.
                warn!(
                    target: "Client/AppState",
                    "Batched sync: decode key(s) unavailable, deferring {pending:?}"
                );
                outcome.retryable.extend(pending);
                return Ok(());
            }

            // The last gate before anything is written. Blob downloads and the
            // key wait both sit between the previous check and here, and neither
            // is bounded by the scope, so this is where a response that is no
            // longer ours stops being applied.
            if let Err(lost) = self.admits_bound_sync(scope, guard) {
                warn!(
                    target: "Client/AppState",
                    "Batched sync: not applying {pending:?} ({lost:?})"
                );
                outcome.retryable.extend(pending);
                return Ok(());
            }

            // Applied one collection at a time rather than handing the whole
            // batch over, because the processor persists each list as it goes:
            // a batch that starts inside the scope can still be writing its
            // third collection well outside it. Per-list is the finest boundary
            // available without teaching `wacore` about connections, and it caps
            // what a retired scope can commit at one collection instead of five.
            let mut results = Vec::with_capacity(patch_lists.len());
            // Held rather than raised with `?`, for the same reason the dispatch
            // loop below refuses to drop a collection: each list this loop
            // finished is already persisted, so failing out from here would strand
            // its mutations behind an advanced cursor that no later sync re-reads.
            // The error still ends the run — after what was applied has been
            // dispatched.
            let mut apply_error = None;
            let mut patch_lists = patch_lists.into_iter();
            loop {
                let (name, processing) = {
                    let Some(pl) = patch_lists.next() else {
                        break;
                    };
                    if let Err(lost) = self.admits_bound_sync(scope, guard) {
                        warn!(
                            target: "Client/AppState",
                            "Batched sync: stopping before {:?} ({lost:?})", pl.list().name
                        );
                        break;
                    }
                    let name = pl.list().name;
                    (
                        name,
                        Box::pin(proc.process_one_prepared_patch_list(pl, true)),
                    )
                };
                match processing.await {
                    Ok(applied) => results.push(applied),
                    Err(e) => {
                        // Named here or nowhere: the loop stops on the first
                        // failure, and the collections behind it are reported as
                        // unaccounted for without anything saying which one
                        // actually broke. Ordering makes this concrete --
                        // `regular_low` sorts last, so it is the usual casualty.
                        warn!(
                            target: "Client/AppState",
                            "Batched sync: apply failed for {name:?}: {e}"
                        );
                        apply_error = Some((name, e));
                        break;
                    }
                }
            }
            drop(patch_lists);

            let mut needs_refetch = Vec::new();
            // A `<sync>` that simply omits a requested `<collection>` parses
            // fine, so without this the collection lands in no bucket at all and
            // `all_synced()` reports a batch that never covered it. Track what
            // the response actually accounted for and reconcile below.
            // Duplicates are already gone, dropped above before anything applied
            // them.
            let mut answered = CollectionSet::default();
            let mut baseline_error: Option<AppStateSyncFailure> = None;

            for (ref mut mutations, ref new_state, ref list) in results {
                let name = list.name;
                answered.insert(name);

                // No admission check here, deliberately. `process_one_patch_list`
                // persists the collection's version and mutation MACs before it
                // returns, so by this point the cursor has already moved. A
                // collection dropped here would never be re-sent — the retry
                // asks from the advanced version — and its mutations would be
                // lost for good, `setting_pushName` and the NCT salt included.
                // The scope is checked before the apply, which is the last
                // moment a collection can still be declined; after it,
                // dispatching is not optional.

                if let Some(ref error) = list.error {
                    let has_baseline =
                        if matches!(error, CollectionSyncError::Conflict { has_more: false }) {
                            match Box::pin(has_complete_conflict_baseline(
                                &*backend,
                                name,
                                replaying_snapshot.contains(name),
                            ))
                            .await
                            {
                                Ok(has_baseline) => has_baseline,
                                Err(err) => {
                                    baseline_error.get_or_insert(err);
                                    continue;
                                }
                            }
                        } else {
                            false
                        };
                    match CollectionDisposition::from_error(error, has_baseline) {
                        CollectionDisposition::Refetch => {
                            warn!(target: "Client/AppState", "Collection {name:?} conflict has more pages; refetching");
                            needs_refetch.push(name);
                        }
                        CollectionDisposition::Synced => {
                            debug!(target: "Client/AppState", "Collection {name:?} conflict is current with a persisted baseline");
                            outcome.synced.push(name);
                        }
                        CollectionDisposition::Retryable => {
                            warn!(target: "Client/AppState", "Collection {name:?} remains retryable: {error:?}");
                            outcome.retryable.push(name);
                        }
                        CollectionDisposition::Fatal => {
                            warn!(target: "Client/AppState", "Collection {name:?} was refused: {error:?}");
                            outcome.fatal.push(name);
                        }
                    }
                    continue;
                }

                // Handle missing keys
                if key_recovery {
                    let missing = match proc.get_missing_key_ids(list).await {
                        Ok(v) => v,
                        Err(e) => {
                            warn!("Failed to get missing key IDs for {:?}: {}", name, e);
                            Vec::new()
                        }
                    };
                    Box::pin(
                        self.request_missing_keys_with_dedup(&missing, APP_STATE_KEY_REQUEST_DEDUP),
                    )
                    .await;
                }

                // full_sync marks a rebuild rather than a live change, so it is
                // true for every page of a replay a snapshot started — not only
                // the page the snapshot itself arrived on. A `server_sync`
                // fetching patches for an already-synced collection never enters
                // the set, which is what keeps it from reading as a full sync.
                let full_sync = replaying_snapshot.contains(name);
                Box::pin(self.dispatch_collection_mutations(
                    std::mem::take(mutations),
                    name,
                    new_state.version,
                    full_sync,
                    full_sync,
                ))
                .await;

                // No version write here. `process_one_patch_list` already
                // persisted this exact state — alongside the mutation MACs it
                // belongs with, which is what makes the pair agree — so rewriting
                // it only widened the window in which it could be wrong. A
                // reconnect between the apply and here clears the reservation
                // registry, so the replacement connection can reserve the same
                // collection and move it on; this write would then land after it
                // and put the older version back, next to the newer MACs.

                // Check if this collection needs more patches
                if list.has_more_patches {
                    needs_refetch.push(name);
                } else {
                    outcome.synced.push(name);
                }

                debug!(
                    target: "Client/AppState",
                    "Batched sync: {:?} done (version={}, has_more={})",
                    name, new_state.version, list.has_more_patches
                );
            }

            // Anything asked for that the response did not mention is not synced
            // and did not fail either; treat it as retryable so it is neither
            // reported as done nor re-asked immediately in this loop.
            for name in pending {
                match unaccounted_for(name, responded, answered) {
                    None => {}
                    Some(Unaccounted::Omitted) => {
                        warn!(
                            target: "Client/AppState",
                            "Batched sync: response omitted collection {name:?}"
                        );
                        outcome.retryable.push(name);
                    }
                    Some(Unaccounted::NotApplied) => {
                        warn!(
                            target: "Client/AppState",
                            "Batched sync: {name:?} came back but was not applied"
                        );
                        outcome.retryable.push(name);
                    }
                }
            }

            // Raised only now, so that everything this round did apply has been
            // dispatched and reconciled first. The buckets do not survive the
            // trip — the caller gets `Err` and `outcome` is dropped with it — so
            // what the deferral buys is not a report but the dispatch itself:
            // mutations already persisted reach their consumer instead of being
            // stranded behind a cursor that has moved past them.
            if let Some((name, error)) = apply_error {
                let full_sync = replaying_snapshot.contains(name);
                let error = self
                    .dispatch_committed_mutations_from_error(error, full_sync, full_sync)
                    .await;
                if key_recovery {
                    Box::pin(self.escalate_to_snapshot_recovery(name, &error)).await;
                }
                return Err(error);
            }
            if let Some(error) = baseline_error {
                return Err(error);
            }

            pending = needs_refetch;
        }

        if !pending.is_empty() {
            // Still paging when the cap ran out. Retryable, not fatal: the
            // versions applied so far are persisted, so a later sync resumes
            // where this one stopped. WA Web classifies the same exhaustion as
            // `ErrorRetry`.
            warn!(
                target: "Client/AppState",
                "Batched sync: max iterations ({}) reached for {:?}",
                MAX_SYNC_PAGES, pending
            );
            outcome.retryable.extend(pending);
        }

        Ok(())
    }

    // Test-only now: production callers bind a scope explicitly.
    #[cfg(test)]
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.appstate.sync", level = "debug", skip_all, fields(name = ?name, full_sync = full_sync), err(Debug)))]
    pub(crate) async fn process_app_state_sync_task(
        &self,
        name: WAPatchName,
        full_sync: bool,
    ) -> Result<SyncOutcome, AppStateSyncFailure> {
        self.process_app_state_sync_task_in_scope(name, full_sync, None, None, true)
            .await
    }

    async fn process_app_state_sync_task_in_scope(
        &self,
        name: WAPatchName,
        full_sync: bool,
        guard: Option<&BoundConnection<'_>>,
        attempted: Option<&AtomicBool>,
        // Peer decode-key recovery stays with the caller that already
        // scoped it (the patch send under the labels guard). Connection
        // checks stay on `guard` either way: a bound send may still ask
        // the primary for a missing key or a replacement snapshot.
        key_recovery: bool,
    ) -> Result<SyncOutcome, AppStateSyncFailure> {
        if let Some(guard) = guard {
            guard
                .ensure_current()
                .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
        }
        let authoritative = self.authoritative_app_state()?;
        if authoritative && full_sync {
            return Err(AppStateSyncFailureKind::AuthoritativeCannotRestoreSnapshot.into());
        }
        // Two questions, where `is_shutting_down()` answered a blend of them: is
        // the client finished, and can a request reach the server at all. A
        // planned reconnect is neither — it clears `is_connected` and leaves
        // everything else alone — so the work waits instead of stopping.
        if self.is_terminal() || !self.can_reach_server() {
            debug!(
                target: "Client/AppState",
                "Skipping app state sync task {name:?}: no usable connection"
            );
            return Ok(SyncOutcome::Deferred);
        }

        let backend = self.persistence_manager.backend();
        let mut full_sync = full_sync;

        // See the batched builder: a completed bootstrap is a fact the record
        // carries, not one its presence implies.
        let stored = backend.get_version(name.as_str()).await?;
        // The version read is an await, so the bound connection can retire
        // across it. Re-asked before the send is built: a retirement here
        // spends no attempt and sends nothing on the replacement.
        if let Some(guard) = guard {
            guard
                .ensure_current()
                .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
        }
        // A floor can land across that read too, merged into this
        // collection's retry owner while admission already passed.
        // Scheduler-driven attempts defer without spending one; the
        // round re-admits after the floor wait. Callers without an
        // attempt flag (the patch send, a manual sync) keep their
        // existing behavior.
        if attempted.is_some() && self.collection_retry_floor_pending(name) {
            debug!(target: "Client/AppState", "Deferring app state sync task {name:?}: a retry floor landed across the version read");
            return Ok(SyncOutcome::Deferred);
        }
        if !authoritative && !stored.as_ref().is_some_and(|s| s.has_baseline()) {
            full_sync = true;
        }
        let mut state = stored.unwrap_or_default();

        let mut has_more = true;
        let mut unserved_snapshot_version = None;
        let mut baseline_established = false;
        // Safety cap to prevent infinite loops if the server keeps returning
        // has_more_patches=true without advancing the version (WA Web uses 500).
        let mut pages = Pagination::default();
        let mut outcome = SyncOutcome::Completed;

        while has_more {
            if self.is_terminal() || !self.can_reach_server() {
                debug!(target: "Client/AppState", "Stopping app state sync task {name:?}: no usable connection");
                outcome = SyncOutcome::Deferred;
                break;
            }
            // Same late-floor deferral as before the first page, per
            // page: a hint landing during an earlier page holds the
            // next send here instead of spending ahead of it.
            if attempted.is_some() && self.collection_retry_floor_pending(name) {
                debug!(target: "Client/AppState", "Deferring app state sync task {name:?}: a retry floor landed");
                outcome = SyncOutcome::Deferred;
                break;
            }
            let Some(_page) = pages.next_page() else {
                warn!(target: "Client/AppState", "App state sync for {:?} exceeded {} iterations, aborting", name, MAX_SYNC_PAGES);
                // `has_more` is still set, so the persisted version is below the
                // server's head — which is the definition of deferred, whatever
                // the reason for stopping. Reporting completion here would have
                // callers drop the trigger and leave it there for good.
                //
                // The cost is a retry that may re-page against the same
                // non-progress, bounded by the attempt budget and its backoff.
                // That is the cheaper mistake: this cap is a should-never-happen
                // guard, and if it fires because the server was briefly wedged,
                // a later attempt is the only thing that ever fixes it.
                outcome = SyncOutcome::Deferred;
                break;
            };
            let want_snapshot = full_sync && !baseline_established;
            debug!(target: "Client/AppState", "Fetching app state patch batch: name={:?} want_snapshot={want_snapshot} version={} full_sync={} has_more_previous={}", name, state.version, full_sync, has_more);

            // See the batched builder: `version` is unconditional, matching
            // `_buildCollectionNodes`.
            let collection_builder = NodeBuilder::new("collection")
                .attr("name", name.as_str())
                .attr(
                    "return_snapshot",
                    if want_snapshot { "true" } else { "false" },
                )
                .attr("version", state.version);
            let iq = app_state_sync_query(vec![collection_builder.build()], authoritative, None);

            let resp = match guard {
                Some(guard) => {
                    // Fresh flag per page, latched into the round flag
                    // before any error propagates: the tracked sender
                    // resets its flag when a later page is rejected
                    // before enqueue, and that must not erase an earlier
                    // page that did reach the server.
                    let page_attempted = AtomicBool::new(false);
                    let result = self
                        .send_iq_in_scope_tracked(iq, guard, &page_attempted)
                        .await;
                    if page_attempted.load(Ordering::Acquire)
                        && let Some(attempted) = attempted
                    {
                        attempted.store(true, Ordering::Release);
                    }
                    result?
                }
                None => {
                    if let Some(attempted) = attempted {
                        attempted.store(true, Ordering::Release);
                    }
                    self.send_iq(iq).await?
                }
            };
            if let Some(guard) = guard {
                guard
                    .ensure_current()
                    .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
            }
            if self.is_terminal() || !self.can_reach_server() {
                debug!(target: "Client/AppState", "Discarding app state sync response for {name:?}: no usable connection");
                outcome = SyncOutcome::Deferred;
                break;
            }
            debug!(target: "Client/AppState", "Received IQ response for {:?}; decoding patches", name);

            let _decode_start = self.runtime.monotonic_time();

            // Parse the response once here; the same parsed list is handed to the
            // processor below (no second parse).
            let (mut pl, server_version) =
                wacore::appstate::patch_decode::parse_sync_patch_list_ref(resp.get())?;
            let served_data = pl.error.is_none()
                && (pl.snapshot.is_some() || pl.snapshot_ref.is_some() || !pl.patches.is_empty());
            if want_snapshot && !served_data && pl.error.is_none() {
                mark_unserved_nonzero_snapshot(
                    &mut pl,
                    server_version,
                    &mut unserved_snapshot_version,
                );
            }
            discard_authoritative_snapshot(&mut pl, authoritative);
            debug!(target: "Client/AppState", "Parsed patch list for {:?}: has_snapshot_ref={} has_more_patches={} patches_count={}",
                name, pl.snapshot_ref.is_some(), pl.has_more_patches, pl.patches.len());

            let proc = self.get_app_state_processor();

            // Pre-download all external blobs (snapshot and patch mutations),
            // concurrently, keyed by directPath.
            let (pl, pre_downloaded) = self.pre_download_one_external_blobs(pl).await;

            let download = external_blob_resolver(&pre_downloaded);

            // Request any missing decode keys and wait for them BEFORE processing. Inline
            // the blobs first so the SNAPSHOT's key_id (inside its external blob, not the
            // patch metadata) is visible -- else process aborts with KeyNotFound on the
            // snapshot key. If the share doesn't land in time, skip this collection
            // instead of aborting; it re-syncs on a later cycle once the key arrives.
            let prepared =
                Box::pin(proc.prepare_metadata_validated_patch_list(pl, &download)).await;
            let missing = if prepared.is_ready() {
                proc.get_missing_key_ids(prepared.list())
                    .await
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            // Peer key requests do not carry this connection scope.
            if !missing.is_empty() && !key_recovery {
                return Err(AppStateSyncFailureKind::DecodeKeysMissing(name).into());
            }
            if !missing.is_empty()
                && !self
                    .request_keys_and_wait(missing, APP_STATE_KEY_REQUEST_TIMEOUT)
                    .await
            {
                // Report failure (not a partial success) so the caller retries instead of
                // treating the collection as synced; it re-syncs once the share lands.
                // Pages already decoded this run have their version persisted.
                return Err(AppStateSyncFailureKind::DecodeKeysMissing(name).into());
            }

            if let Some(guard) = guard {
                guard
                    .ensure_current()
                    .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
            }

            let (mutations, new_state, list) = match proc
                .process_prepared_patch_list_tracking_baseline(
                    prepared,
                    true,
                    Some(&mut baseline_established),
                )
                .await
            {
                Ok(applied) => applied,
                Err(error) => {
                    // The single-collection path fails the same way the batched
                    // one does and deserves the same escalation; without it, a
                    // collection would recover only when its failure happened to
                    // arrive in a batch.
                    let error = self
                        .dispatch_committed_mutations_from_error(error, full_sync, full_sync)
                        .await;
                    if key_recovery {
                        self.escalate_to_snapshot_recovery(name, &error).await;
                    }
                    return Err(error);
                }
            };
            let decode_elapsed = self
                .runtime
                .monotonic_time()
                .saturating_duration_since(_decode_start);
            if decode_elapsed.as_millis() > 500 {
                debug!(target: "Client/AppState", "Patch decode for {:?} took {:?}", name, decode_elapsed);
            }

            let missing = match proc.get_missing_key_ids(&list).await {
                Ok(v) => v,
                Err(e) => {
                    warn!("Failed to get missing key IDs for {:?}: {}", name, e);
                    Vec::new()
                }
            };
            if key_recovery {
                self.request_missing_keys_with_dedup(&missing, APP_STATE_KEY_REQUEST_DEDUP)
                    .await;
            }

            self.dispatch_collection_mutations(
                mutations,
                name,
                new_state.version,
                full_sync,
                full_sync,
            )
            .await;

            // A collection the server refused advances nothing: the processor
            // returns the state untouched for a list carrying an error
            // (`process_parsed_patch_list`, the `pl.error.is_some()` early
            // return). Reporting `Completed` for it would say the loop ended,
            // not that the collection synced -- and the conflict recovery reads
            // that answer as "the base moved", then re-sends the same patch
            // until the attempt cap. The batched path buckets these as
            // retryable or fatal; this one has no buckets, so it raises.
            if let Some(refused) = &list.error
                && new_state.version <= state.version
            {
                use wacore::appstate::patch_decode::CollectionSyncError;
                match refused {
                    // WA Web reads a conflict with nothing left to come as
                    // success once it has nothing to push, provided an explicit
                    // snapshot request actually replayed and any partial baseline
                    // has already finished bootstrapping.
                    CollectionSyncError::Conflict { has_more: false }
                        if Box::pin(has_complete_task_conflict_baseline(
                            &*backend,
                            name,
                            full_sync,
                            baseline_established,
                            &new_state,
                        ))
                        .await? =>
                    {
                        debug!(
                            target: "Client/AppState",
                            "{name:?} conflict with no more patches; nothing left to apply"
                        );
                    }
                    // A collection the server will not serve. Retrying is what
                    // the batched path already refuses to do with these.
                    CollectionSyncError::Fatal { code, text } => {
                        return Err(AppStateSyncFailureKind::SyncRefusedFatal {
                            name,
                            code: *code,
                            text: text.clone(),
                        }
                        .into());
                    }
                    // Retryable, or a conflict that says more is coming: the
                    // collection did not advance, so reporting this run as
                    // completed would tell the conflict recovery that the base
                    // moved when it did not.
                    _ => {
                        return Err(AppStateSyncFailureKind::SyncRefusedRetryable {
                            name,
                            error: refused.clone(),
                        }
                        .into());
                    }
                }
            }

            state = new_state;
            has_more = list.has_more_patches;
            debug!(target: "Client/AppState", "After processing batch name={:?} has_more={has_more} new_version={}", name, state.version);
        }

        if full_sync && (!baseline_established || !state.bootstrapped) {
            outcome = SyncOutcome::Deferred;
        }

        // No version write here. `process_patch_list` persists each page as it
        // applies it, the snapshot branch persists its baseline, and a bootstrap
        // the server answered with nothing persists its zero -- all inside the
        // same section that writes the mutation MACs. A second write from out
        // here would carry a `state` read before several awaits, and could land
        // after a replacement connection had already moved the collection,
        // putting the older version back next to the newer MACs. The batched
        // path removed its own copy of this write for exactly that reason.
        debug!(target: "Client/AppState", "Finished app state sync for {name:?} as {outcome:?} (final version={})", state.version);
        Ok(outcome)
    }

    /// Request the missing decode keys, wait up to `timeout` for the re-share, then
    /// VERIFY they actually landed. Returns true only when every requested key is now
    /// stored (the caller may process); false means the share didn't arrive in time and
    /// the caller must NOT process -- doing so would abort with KeyNotFound -- and should
    /// skip the collection so it re-syncs on a later cycle. Empty input returns true
    /// (nothing to wait for). Waits even when the per-key dedup suppressed the send: a
    /// deduped request means an earlier one is still in flight, so the key may yet land
    /// here, and a re-verify that fails can't be masked by treating "request sent" as
    /// success or by a wake from an unrelated key share.
    async fn request_keys_and_wait(&self, mut missing: Vec<Vec<u8>>, timeout: Duration) -> bool {
        if missing.is_empty() {
            return true;
        }
        let deadline = self.runtime.monotonic_time() + timeout;
        let backend = self.persistence_manager.backend();
        let mut retry_after = initial_app_state_key_retry(timeout);
        loop {
            let listener = self.initial_keys_synced_notifier.listen();
            remove_available_app_state_keys(&*backend, &mut missing).await;
            if missing.is_empty() {
                return true;
            }

            let schedule = {
                let mut request =
                    Box::pin(self.request_missing_keys_with_dedup(&missing, retry_after));
                match self
                    .await_app_state_key_request(
                        &*backend,
                        &missing,
                        deadline,
                        listener,
                        request.as_mut(),
                    )
                    .await
                {
                    AppStateKeyRequestProgress::Scheduled(schedule) => schedule,
                    AppStateKeyRequestProgress::KeysReady => return true,
                    AppStateKeyRequestProgress::TimedOut => return false,
                }
            };
            if schedule.sent {
                debug!(target: "Client/AppState", "Requested {} missing app-state key(s); retrying after {retry_after:?} if no share arrives", missing.len());
                retry_after = next_key_retry(retry_after);
            }

            let listener = self.initial_keys_synced_notifier.listen();
            remove_available_app_state_keys(&*backend, &mut missing).await;
            if missing.is_empty() {
                return true;
            }

            let remaining = deadline.saturating_duration_since(self.runtime.monotonic_time());
            if remaining.is_zero() {
                return false;
            }

            let retry_wait = schedule
                .retry_at
                .saturating_duration_since(self.runtime.monotonic_time());
            let wait = remaining.min(retry_wait);
            if !wait.is_zero() {
                let _ = rt_timeout(&*self.runtime, wait, listener).await;
            }
        }
    }

    async fn await_app_state_key_request<F>(
        &self,
        backend: &dyn crate::store::traits::Backend,
        missing: &[Vec<u8>],
        deadline: wacore::time::Instant,
        mut listener: event_listener::EventListener,
        request: F,
    ) -> AppStateKeyRequestProgress
    where
        F: Future<Output = AppStateKeyRequestSchedule>,
    {
        futures::pin_mut!(request);
        loop {
            let remaining = deadline.saturating_duration_since(self.runtime.monotonic_time());
            if remaining.is_zero() {
                return if app_state_keys_available(backend, missing).await {
                    AppStateKeyRequestProgress::KeysReady
                } else {
                    AppStateKeyRequestProgress::TimedOut
                };
            }

            let notified = rt_timeout(&*self.runtime, remaining, listener);
            futures::pin_mut!(notified);
            match futures::future::select(request.as_mut(), notified.as_mut()).await {
                futures::future::Either::Left((schedule, _)) => {
                    return AppStateKeyRequestProgress::Scheduled(schedule);
                }
                futures::future::Either::Right((notification, _)) => {
                    let next_listener = self.initial_keys_synced_notifier.listen();
                    if app_state_keys_available(backend, missing).await {
                        return AppStateKeyRequestProgress::KeysReady;
                    }
                    if notification.is_err() {
                        return AppStateKeyRequestProgress::TimedOut;
                    }
                    listener = next_listener;
                }
            }
        }
    }

    /// Request missing app-state keys with dedup stamps.
    /// Total failure removes stamps; partial fanout gets a short retry deadline.
    async fn request_missing_keys_with_dedup(
        &self,
        missing: &[Vec<u8>],
        retry_after: Duration,
    ) -> AppStateKeyRequestSchedule {
        if missing.is_empty() {
            return AppStateKeyRequestSchedule {
                retry_at: self.runtime.monotonic_time() + retry_after,
                sent: false,
            };
        }
        let mut guard = self.app_state_key_requests.lock().await;
        let now = self.runtime.monotonic_time();
        let requested_retry_at = now + retry_after;
        guard.retain(|_, retry_at| now < *retry_at);

        let mut to_request: Option<Vec<&[u8]>> = None;
        let mut next_retry_at = requested_retry_at;
        for key_id in missing {
            if let Some(retry_at) = guard.get_mut(key_id.as_slice()) {
                if *retry_at > requested_retry_at {
                    *retry_at = requested_retry_at;
                }
                next_retry_at = next_retry_at.min(*retry_at);
            } else {
                guard.insert(key_id.clone(), requested_retry_at);
                to_request
                    .get_or_insert_with(|| Vec::with_capacity(missing.len()))
                    .push(key_id.as_slice());
            }
        }
        drop(guard);

        let Some(to_request) = to_request else {
            return AppStateKeyRequestSchedule {
                retry_at: next_retry_at,
                sent: false,
            };
        };

        match self
            .request_app_state_keys(&to_request, retry_after.min(APP_STATE_KEY_REQUEST_TIMEOUT))
            .await
        {
            Ok(AppStateKeyRequestDelivery::AllPeers) => AppStateKeyRequestSchedule {
                retry_at: next_retry_at,
                sent: true,
            },
            Ok(AppStateKeyRequestDelivery::SomePeers) => {
                let retry_at = self.runtime.monotonic_time() + APP_STATE_KEY_PARTIAL_RETRY;
                let mut guard = self.app_state_key_requests.lock().await;
                for key_id in &to_request {
                    if let Some(deadline) = guard.get_mut(*key_id) {
                        *deadline = (*deadline).min(retry_at);
                    }
                }
                AppStateKeyRequestSchedule {
                    retry_at: next_retry_at.min(retry_at),
                    sent: true,
                }
            }
            Err(e) => {
                warn!("Failed to send app state key request: {e}");
                let mut guard = self.app_state_key_requests.lock().await;
                for key_id in &to_request {
                    if guard
                        .get(*key_id)
                        .is_some_and(|deadline| *deadline == requested_retry_at)
                    {
                        guard.remove(*key_id);
                    }
                }
                AppStateKeyRequestSchedule {
                    retry_at: requested_retry_at,
                    sent: false,
                }
            }
        }
    }

    async fn app_state_key_request_peers(&self) -> Result<Vec<Jid>, AppStateSyncFailure> {
        let device_snapshot = self.persistence_manager.get_device_snapshot();
        let own_jid = device_snapshot
            .pn
            .as_ref()
            .ok_or(AppStateSyncFailureKind::NoOwnJidForKeyRequest)?;
        let current_device = own_jid.device;
        let primary = own_jid.to_non_ad();
        drop(device_snapshot);

        let peers = match self.get_user_devices(std::slice::from_ref(&primary)).await {
            Ok(devices) => devices,
            Err(error) => {
                warn!(
                    "Own device-list query failed; requesting app-state keys from primary only: {error}"
                );
                Vec::new()
            }
        };
        finalize_app_state_key_request_peers(peers, current_device, primary)
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.appstate.request_keys", level = "debug", skip_all, fields(count = raw_key_ids.len()), err(Debug)))]
    async fn request_app_state_keys(
        &self,
        raw_key_ids: &[&[u8]],
        fanout_timeout: Duration,
    ) -> Result<AppStateKeyRequestDelivery, AppStateSyncFailure> {
        if raw_key_ids.is_empty() {
            return Ok(AppStateKeyRequestDelivery::AllPeers);
        }
        let peers = Box::pin(self.app_state_key_request_peers()).await?;
        let key_ids: Vec<wa::message::AppStateSyncKeyId> = raw_key_ids
            .iter()
            .map(|k| {
                let mut proto = wa::message::AppStateSyncKeyId::default();
                proto.key_id = Some(k.to_vec());
                proto
            })
            .collect();
        let msg = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::AppStateSyncKeyRequest);
                proto_.app_state_sync_key_request = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::AppStateSyncKeyRequest::default();
                    proto.key_ids = key_ids;
                    proto
                });
                proto_
            });
            proto_
        };

        let requests = futures::stream::FuturesUnordered::new();
        for peer in peers {
            let msg = &msg;
            requests.push(async move {
                let device = peer.device;
                let result = async {
                    self.ensure_e2e_sessions(std::slice::from_ref(&peer))
                        .await?;
                    let request_id = self.generate_message_id_at(self.runtime.wall_time_secs_u64());
                    self.send_message_impl(
                        peer,
                        msg,
                        crate::send::SendPipelineOptions {
                            request_id: Some(&request_id),
                            peer: true,
                            ..Default::default()
                        },
                    )
                    .await?;
                    Ok::<(), crate::send::SendError>(())
                }
                .await;
                (device, result)
            });
        }

        collect_app_state_key_request_results(&*self.runtime, requests, fanout_timeout).await
    }

    /// Send an app state patch to the server for a given collection.
    ///
    /// The server enforces optimistic concurrency on the collection `version`:
    /// a patch built on a base another device has already moved past is refused
    /// with `<collection type="error"><error code="409">`, *inside an otherwise
    /// successful IQ*, together with the patches that won. WA Web resolves that
    /// by applying the winners and letting `serverSync` re-queue the collection
    /// while pending mutations remain, so the mutation is re-sent on the new
    /// base instead of being dropped; this mirrors that, bounded by the same
    /// iteration cap WA Web uses (`ServerSync.js`, `y = 5`).
    ///
    /// `400`/`404` are fatal and anything else retryable, per
    /// `WAWebSyncdResponseParser`. All of them are errors here — never `Ok`.
    #[cfg(test)]
    pub(crate) async fn send_app_state_patch(
        &self,
        collection_name: &str,
        mutations: Vec<wa::SyncdMutation>,
    ) -> Result<(), AppStateSyncFailure> {
        self.send_app_state_patch_in_scope(collection_name, mutations, None)
            .await
            .map(|_| ())
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.appstate.send_patch", level = "debug", skip_all, fields(name = %collection_name, count = mutations.len()), err(Debug)))]
    pub(crate) async fn send_app_state_patch_in_scope(
        &self,
        collection_name: &str,
        mutations: Vec<wa::SyncdMutation>,
        guard: Option<&BoundConnection<'_>>,
    ) -> Result<PatchSendOutcome, AppStateSyncFailure> {
        use wacore::appstate::patch_decode::CollectionSyncError;
        if guard.is_some_and(|guard| !std::ptr::eq(self, guard.client)) {
            return Err(AppStateSyncFailureKind::StaleConnection.into());
        }
        if let Some(guard) = guard {
            guard
                .ensure_current()
                .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
        }
        let authoritative = self.authoritative_app_state()?;

        let patch_name = collection_name.parse::<WAPatchName>().ok();
        // Held across the whole build-send-resolve cycle: the base version is
        // read at build time and only stops being valid once the send lands, so
        // releasing earlier would let a second verb build on a base this one is
        // about to consume. Deliberately held over the trailing re-sync too —
        // dropping it there would let the next send start from a base the
        // re-sync is about to move, trading a short wait for the 409s this
        // whole path exists to avoid.
        let send_lock = self.app_state_send_lock.lock();
        futures::pin_mut!(send_lock);
        #[cfg(test)]
        let send_lock = futures::future::poll_fn(|cx| {
            let result = send_lock.as_mut().poll(cx);
            if result.is_pending()
                && let Some(reached) = self.app_state_send_wait_checkpoint.lock().unwrap().take()
            {
                let _ = reached.send(());
            }
            result
        });
        let _send_guard = wait_for_connection_scope(guard, send_lock).await?;
        // The send lock only orders sends against each other. This one orders
        // the send against the sync worker, which writes the same version and
        // mutation-MAC rows: without it, a conflict response for vN could be
        // absorbed while a sync is persisting vN+1, and the interleaved writes
        // would leave the ltHash disagreeing with the MAC store — the very
        // divergence #1156 is about. Waits rather than skipping, and the
        // re-syncs below go through `_inner` because this task already holds
        // the reservation they would otherwise take.
        let _collection_guard = match patch_name {
            Some(name) => Some(
                wait_for_connection_scope(
                    guard,
                    self.app_state_syncing.begin(name, SyncHolder::PatchSend),
                )
                .await?,
            ),
            None => None,
        };
        if let Some(guard) = guard {
            guard
                .ensure_current()
                .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
        }
        let proc = self.get_app_state_processor();

        // A collection that never synced has nothing to build on: its ltHash is
        // empty and the server is at whatever version the account reached, so the
        // patch is refused with a 409 by construction rather than by a race, and
        // the 409 is what drags the send into the rebuild loop. WA Web does not
        // send one either -- `pendingCollectionsInBootstrap` holds the mutations
        // back and logs "skipping N collections in sync iq patch because initial
        // full sync is incomplete". Sync first, then build.
        if !authoritative && let Some(name) = patch_name {
            let backend = self.persistence_manager.backend();
            if !backend
                .get_version(collection_name)
                .await?
                .is_some_and(|s| s.bootstrapped)
            {
                debug!(
                    target: "Client/AppState",
                    "{collection_name} has not completed a bootstrap; syncing before building a patch on it"
                );
                // A record is not enough: a bootstrap that persisted some pages
                // and then deferred leaves one behind while the collection is
                // still short of the head, and a patch built on that base is the
                // 409 this guard exists to avoid.
                let synced = self.fetch_app_state_with_retry_inner(name, guard).await?;
                if synced != SyncOutcome::Completed
                    || !backend
                        .get_version(collection_name)
                        .await?
                        .is_some_and(|s| s.bootstrapped)
                {
                    return Err(AppStateSyncFailureKind::BootstrapIncomplete(
                        collection_name.to_owned(),
                    )
                    .into());
                }
            }
        }

        for attempt in 1..=APP_STATE_PATCH_SEND_ATTEMPTS {
            if let Some(guard) = guard {
                guard
                    .ensure_current()
                    .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
            }
            // Cloned per attempt because a conflict rebuilds the patch against
            // the winner's base; verbs carry one or two mutations, and this only
            // runs on the (rare) conflict path after the first attempt.
            let (mut patch_bytes, base_version) =
                proc.build_patch(collection_name, mutations.clone()).await?;
            if authoritative {
                // Zapo's resolveDeviceIndex includes primary device zero. This
                // field is added after the MACs; other profiles retain omission.
                let mut patch = waproto::codec::syncd_patch_decode(&patch_bytes)?;
                patch.device_index = Some(0);
                patch_bytes = waproto::codec::syncd_patch_to_vec(&patch);
            }

            let collection_node = NodeBuilder::new("collection")
                .attr("name", collection_name)
                .attr("version", base_version)
                .attr("return_snapshot", "false")
                .children([NodeBuilder::new("patch").bytes(patch_bytes).build()])
                .build();
            let iq = app_state_sync_query(vec![collection_node], authoritative, None);

            let resp = match guard {
                Some(guard) => self.send_iq_in_scope(iq, guard).await?,
                None => self.send_iq(iq).await?,
            };
            // Absence and malformation are different answers. A response with no
            // `<sync><collection>` at all carries no per-collection verdict —
            // a transport-level failure would have come back as
            // `<iq type="error">` and been raised by send_iq already — so it is
            // an accepted patch. A collection that IS present but does not parse
            // may well be carrying the rejection, and manufacturing an empty
            // success from it would drop the mutation exactly as before.
            let list = match wacore::appstate::patch_decode::parse_patch_list_ref(resp.get()) {
                Ok(list) => list,
                Err(e)
                    if resp
                        .get()
                        .get_optional_child_by_tag(&["sync", "collection"])
                        .is_none() =>
                {
                    debug!(
                        target: "Client/AppState",
                        "Patch response for {collection_name} carried no collection verdict ({e}); treating as accepted"
                    );
                    wacore::appstate::patch_decode::PatchList {
                        name: patch_name.unwrap_or(WAPatchName::Unknown),
                        has_more_patches: false,
                        patches: Vec::new(),
                        snapshot: None,
                        snapshot_ref: None,
                        error: None,
                    }
                }
                Err(e) => {
                    return Err(AppStateSyncFailureKind::UnreadablePatchResponse {
                        collection: collection_name.to_owned(),
                        source: e,
                    }
                    .into());
                }
            };
            drop(resp);
            if Some(list.name) != patch_name {
                return Err(AppStateSyncFailureKind::PatchCollectionMismatch {
                    requested: collection_name.to_owned(),
                    got: list.name.as_str(),
                }
                .into());
            }

            match list.error {
                None => {
                    // Re-sync to pick up whatever else moved while we were sending.
                    // Matches whatsmeow's fetchAppState after a successful send.
                    let sync = if let Some(patch_name) = patch_name {
                        match self
                            .fetch_app_state_with_retry_inner(patch_name, guard)
                            .await
                        {
                            Ok(SyncOutcome::Completed) => SyncOutcome::Completed,
                            Ok(SyncOutcome::Deferred) => SyncOutcome::Deferred,
                            Err(e) => {
                                log::warn!(
                                    "Failed to re-sync {collection_name} after patch send: {e}"
                                );
                                SyncOutcome::Deferred
                            }
                        }
                    } else {
                        SyncOutcome::Deferred
                    };
                    return Ok(PatchSendOutcome { sync, base_version });
                }
                Some(CollectionSyncError::Conflict { has_more }) => {
                    if let Some(guard) = guard {
                        guard
                            .ensure_current()
                            .map_err(|_| AppStateSyncFailureKind::StaleConnection)?;
                    }
                    warn!(
                        target: "Client/AppState",
                        "Patch for {collection_name} conflicted on v{base_version} \
                         (attempt {attempt}/{APP_STATE_PATCH_SEND_ATTEMPTS}, has_more={has_more}); \
                         applying the conflicting patches and rebuilding"
                    );
                    // A rebuild is only worth re-sending if the absorb could move
                    // the base. When the recovery itself failed -- a snapshot
                    // whose MAC will not validate is the case production hit --
                    // the next attempt sends byte-identical bytes and earns the
                    // byte-identical refusal, so the cap turns one deterministic
                    // failure into five round trips, with the collection
                    // reservation held throughout.
                    if let Recovery::Failed(e) = self
                        .absorb_conflicting_patches(
                            collection_name,
                            patch_name,
                            list,
                            has_more,
                            authoritative,
                            guard,
                        )
                        .await
                    {
                        return Err(AppStateSyncFailureKind::PatchConflictRecoveryFailed {
                            collection: collection_name.to_owned(),
                            version: base_version,
                            source: e,
                        }
                        .into());
                    }
                }
                Some(error) => {
                    return Err(AppStateSyncFailureKind::PatchRejected {
                        collection: collection_name.to_owned(),
                        error,
                    }
                    .into());
                }
            }
        }

        Err(AppStateSyncFailureKind::PatchStillConflicting {
            collection: collection_name.to_owned(),
            attempts: APP_STATE_PATCH_SEND_ATTEMPTS,
        }
        .into())
    }

    /// Fold the patches a 409 response carried into local state, so the retry
    /// builds on the base that actually won.
    ///
    /// Best-effort by design: if the response carried nothing usable (or failed
    /// to apply — a missing decode key, a bad blob), a plain re-sync is the
    /// fallback that advances the base. Either way the caller retries; the only
    /// unrecoverable outcome is making no progress, which the attempt cap turns
    /// into an error rather than a silent drop.
    async fn absorb_conflicting_patches(
        &self,
        collection_name: &str,
        patch_name: Option<WAPatchName>,
        mut list: wacore::appstate::patch_decode::PatchList,
        has_more: bool,
        authoritative: bool,
        guard: Option<&BoundConnection<'_>>,
    ) -> Recovery {
        discard_authoritative_snapshot(&mut list, authoritative);
        // What the recovery has to move, read before anything can move it.
        // `process_parsed_patch_list` persists each patch as it applies it, so
        // reading after it would compare the advanced version against itself and
        // call a successful absorb a failure -- dropping the user's mutation on
        // the one path where rebuilding would have worked.
        let backend = self.persistence_manager.backend();
        let base_before = backend
            .get_version(collection_name)
            .await
            .ok()
            .flatten()
            .map(|s| s.version);

        // The error tag described the send; the patches under it are ordinary
        // inbound data, so clear it before handing the list to the processor.
        list.error = None;
        let applied = if list.patches.is_empty() && list.snapshot_ref.is_none() {
            false
        } else {
            let (list, pre_downloaded) = self.pre_download_one_external_blobs(list).await;
            let download = external_blob_resolver(&pre_downloaded);
            let replaying_snapshot =
                list.list().snapshot.is_some() || list.list().snapshot_ref.is_some();
            let proc = self.get_app_state_processor();
            let prepared =
                Box::pin(proc.prepare_metadata_validated_patch_list(list, &download)).await;
            if guard.is_some_and(|guard| guard.ensure_current().is_err()) {
                return Recovery::Failed(AppStateSyncFailureKind::StaleConnection.into());
            }
            match proc.process_prepared_patch_list(prepared, true).await {
                // The third element is the processor's own verdict, and it is
                // not always agreement: a collection with an empty ltHash and a
                // non-genesis first patch is refused here, with `Retry` set and
                // the version untouched. Discarding it read that refusal as a
                // clean apply.
                Ok((mutations, new_state, list)) => {
                    wacore::telemetry::appstate_mutations(mutations.len() as u64);
                    // Same semantic context as the sync paths: the conflict
                    // absorb runs through the processor, so `new_state` is
                    // the post-apply cursor and `list.name` the collection —
                    // without it these mutations would dispatch with `ctx`
                    // unset and lose their per-mutation line entirely.
                    // A 409 absorb replays what the server sent, snapshot
                    // included (inline or via `snapshot_ref`, inlined before
                    // processing): like any full replay, per-mutation lines
                    // stay at TRACE (the processor aggregate keeps DEBUG).
                    // That is logging volume only: events keep
                    // `event_full_sync=false` (the base passed `false`
                    // here unconditionally), so the split args below must
                    // not be reunited into one `full_sync`.
                    let total = mutations.len();
                    for (position, mut m) in mutations.into_iter().enumerate() {
                        self.dispatch_app_state_mutation_inner(
                            &mut m,
                            false, // event provenance: a conflict absorb is not a full sync
                            replaying_snapshot, // logging mode: snapshot replays stay at TRACE
                            Some((list.name, new_state.version, position + 1, total)),
                        )
                        .await;
                    }
                    if let Some(refused) = &list.error {
                        debug!(
                            target: "Client/AppState",
                            "{collection_name} refused the conflicting patches ({refused}); \
                             a re-sync is the only way forward"
                        );
                        false
                    } else {
                        true
                    }
                }
                Err(error) => {
                    let error = self
                        .dispatch_committed_mutations_from_error(error, false, replaying_snapshot)
                        .await;
                    warn!(
                        target: "Client/AppState",
                        "Failed to apply the patches {collection_name} conflicted with: {error:#}"
                    );
                    false
                }
            }
        };

        // `has_more` means the server held patches back, so even a clean apply
        // leaves the base short of the head.
        if !applied || has_more {
            let Some(patch_name) = patch_name else {
                // Nothing to re-sync against, and the apply did not land: the
                // retry would rebuild on the same base.
                return Recovery::Failed(
                    AppStateSyncFailureKind::UnknownConflictCollection(collection_name.to_owned())
                        .into(),
                );
            };
            match self
                .fetch_app_state_with_retry_inner(patch_name, guard)
                .await
            {
                // The base is where it was and the re-sync is the only thing that
                // could have moved it. A snapshot MAC that will not validate
                // fails this way every time, so the remaining attempts are the
                // same request and the same refusal.
                Err(e) => {
                    warn!(
                        target: "Client/AppState",
                        "Failed to re-sync {collection_name} after a patch conflict: {e}"
                    );
                    return Recovery::Failed(e);
                }
                // Deferred is not recovered: the sync was scheduled for a later
                // connection and this one applied nothing, so the base is exactly
                // where the refused patch was built.
                Ok(SyncOutcome::Deferred) => {
                    warn!(
                        target: "Client/AppState",
                        "Re-sync of {collection_name} after a patch conflict was deferred; \
                         the base has not moved"
                    );
                    return Recovery::Failed(
                        AppStateSyncFailureKind::ConflictResyncDeferred(collection_name.to_owned())
                            .into(),
                    );
                }
                Ok(SyncOutcome::Completed) => {}
            }
        }

        let base_after = backend
            .get_version(collection_name)
            .await
            .ok()
            .flatten()
            .map(|s| s.version);
        if base_after == base_before {
            warn!(
                target: "Client/AppState",
                "Recovering {collection_name} left the base at {base_before:?}; \
                 rebuilding would send the same patch again"
            );
            return Recovery::Failed(
                AppStateSyncFailureKind::ConflictRecoveryDidNotAdvance {
                    collection: collection_name.to_owned(),
                    version: base_before.unwrap_or(0),
                }
                .into(),
            );
        }
        Recovery::Recovered
    }

    /// Write a collection the primary sent back, and announce what changed.
    ///
    /// Lives here rather than beside the peer-message plumbing because the write
    /// is app-state's: it takes the same reservation a sync and a patch send
    /// take, since it is a clear, a put and a set over the very rows they write,
    /// and interleaving with either can leave the persisted ltHash and the MAC
    /// store describing different states.
    ///
    /// The caller is already detached from the inbound path, so this waits for
    /// the reservation on its own time.
    ///
    /// `request_id` is the ask the reply was matched to, or `None` for a reply
    /// nothing here is waiting for any more, which is applied all the same when
    /// it moves the collection forward.
    pub(crate) async fn apply_recovered_collection(
        &self,
        name: &str,
        request_id: Option<&str>,
        recovery: waproto::whatsapp::SyncdSnapshotRecovery,
    ) {
        self.write_recovered_collection(name, recovery).await;
        // Released at every ending, applied or not, and whichever id the ask
        // was made under. The question it raised has been answered -- with this
        // collection, or with one this side refused or already holds past --
        // and a marker left standing would suppress the next escalation for the
        // rest of the window over a collection no less stuck than before.
        self.get_app_state_processor()
            .end_recovery_answer(name, request_id)
            .await;
    }

    async fn write_recovered_collection(
        &self,
        name: &str,
        recovery: waproto::whatsapp::SyncdSnapshotRecovery,
    ) {
        if !matches!(self.authoritative_app_state(), Ok(false)) {
            warn!(target: "Client/AppState", "Not restoring a peer snapshot without a snapshot-compatible app-state policy");
            return;
        }
        let patch_name = name.parse::<WAPatchName>().unwrap_or(WAPatchName::Unknown);
        let admitted = match RecoveryCollection::admit(patch_name) {
            Ok(admitted) => admitted,
            Err(reason) => {
                warn!(target: "Client/AppState", "Refusing snapshot recovery for {name}: {reason:?}");
                return;
            }
        };

        // The record count WA Web allows a recovery to carry. The byte ceiling
        // bounds the payload, but small records encode in a few bytes each, so
        // 64 MiB is room for orders of magnitude more than a collection has --
        // and every one of them is an HMAC, a store row and a dispatched event.
        // The prop's registry default is 2000, which is what an account that is
        // never sent it reads.
        let allowed = self
            .ab_props()
            .get_int(wacore::iq::abprops::web::SNAPSHOT_RECOVERY_MAX_MUTATIONS_COUNT_ALLOWED)
            .await;
        if admitted
            .admit_records(recovery.mutation_records.len(), allowed)
            .is_err()
        {
            warn!(
                target: "Client/AppState",
                "Snapshot recovery for {name} carries {} records, over the {allowed} allowed; refusing it",
                recovery.mutation_records.len()
            );
            return;
        }

        let proc = self.get_app_state_processor();

        // A first look at the version, before the key repair and the
        // reservation. In a burst most replies are behind the one applied just
        // before them, and each would otherwise wait out a key share and hold
        // the collection away from its sync for nothing. The check inside the
        // apply, under the reservation, is still the one that decides.
        let offered = recovery
            .version
            .as_option()
            .and_then(|v| v.version)
            .unwrap_or(0);
        if let Ok(Some(state)) = proc.backend.get_version(name).await
            && wacore::appstate_sync::snapshot_is_stale(state.version, offered)
        {
            info!(
                target: "Client/AppState",
                "Discarding the primary's {name} at v{offered}: this side already holds v{}",
                state.version
            );
            return;
        }

        // The keys the primary signed these records with, asked for before the
        // reservation rather than during it. A recovery is reached because the
        // collection is already stuck, and a historical key this side never
        // received would fail every attempt at it identically -- the normal
        // snapshot path repairs exactly this with a key share, and skipping it
        // here would leave the one escalation that exists to unstick a
        // collection stuck on a key nobody ever asked for.
        let mut seen: HashSet<Vec<u8>> = HashSet::new();
        let mut missing_keys = Vec::new();
        for record in &recovery.mutation_records {
            let Some(key_id) = record.key_id.as_deref() else {
                continue;
            };
            if !seen.insert(key_id.to_vec()) {
                continue;
            }
            // Only a key that is genuinely absent. Any other store error means
            // the key may well be there, and asking peers for it buys a ten
            // second wait and a message nobody needed -- the apply below reports
            // the real failure.
            if let Err(wacore::appstate_sync::AppStateSyncError::KeyNotFound(_)) =
                proc.get_app_state_key(key_id).await
            {
                missing_keys.push(key_id.to_vec());
            }
        }
        if !missing_keys.is_empty() {
            let asked = missing_keys.len();
            if !self
                .request_keys_and_wait(missing_keys, APP_STATE_KEY_REQUEST_TIMEOUT)
                .await
            {
                // Not a refusal: the apply below reports which record it could
                // not read, and the ask is spent either way rather than left to
                // suppress the next one.
                warn!(
                    target: "Client/AppState",
                    "{asked} app-state key(s) the {name} recovery needs are still missing"
                );
            }
        }

        // The reservation is a connection's, and a disconnect clears the
        // registry wholesale, so a guard taken before one stops excluding the
        // new connection's own sync from the rows about to be written. What
        // this write stands behind is therefore the generation current while
        // the reservation is held -- read before the wait and confirmed after
        // it, and reserved again under the new one if a reconnect landed in
        // between -- not the one the ask was made on: the reply is the
        // account's, and the connection that asked for it may be long gone.
        //
        // Held as a patch send, not a sync: it writes the same rows a sync
        // writes but fetches nothing. A background sync finding a `Sync` holder
        // stands down as covered and files the collection as skipped, never to
        // retry it; finding a writer, it waits and then fetches what this did
        // not.
        let Ok((_reservation, generation)) =
            rt_timeout(&*self.runtime, APP_STATE_RESERVATION_WAIT, async {
                loop {
                    let generation = self.connection_generation.load(Ordering::Acquire);
                    let reservation = self
                        .app_state_syncing
                        .begin(patch_name, RECOVERY_HOLDER)
                        .await;
                    if self.connection_generation.load(Ordering::Acquire) == generation {
                        return (reservation, generation);
                    }
                }
            })
            .await
        else {
            warn!(
                target: "Client/AppState",
                "Gave up waiting to reserve {name} for a snapshot recovery; syncing it instead"
            );
            self.converge_after_dropped_recovery_weak(patch_name);
            return;
        };

        // The generation check above is true only until the next await. Beneath
        // this call are a store lookup per key, a whole collection's worth of
        // HMACs, and then the three writes that replace the collection -- and a
        // disconnect anywhere in there drops the registry wholesale, so the
        // reservation held here stops excluding the new connection's own sync
        // from the very rows about to be written. So the apply asks again, on
        // the far side of that work and in front of the first write.
        // The counter, not `self`: the predicate is `Send + Sync` so it can be
        // held across the awaits inside the apply, and `Client` carries trait
        // objects that are neither on wasm.
        let live = Arc::clone(&self.connection_generation);
        let still_current = move || live.load(Ordering::Acquire) == generation;
        // The recovery's own version, read above before
        // `apply_snapshot_recovery` moves `recovery`: it is the post-apply
        // cursor for the semantic context below. `apply_snapshot_recovery`
        // refuses a version-less recovery, so a missing version here means the
        // apply below fails — defaulting to 0 keeps the log honest about what
        // was observed.
        let recovery_version = offered;
        match proc
            .apply_snapshot_recovery(recovery, name, &still_current)
            .await
        {
            Ok(wacore::appstate_sync::RecoveryOutcome::Applied(mutations)) => {
                info!(
                    target: "Client/AppState",
                    "Recovered the {name} collection from the primary device: {} record(s)",
                    mutations.len()
                );
                // Announced unconditionally, even if the connection has gone in
                // the meantime. The rows are committed and the collection now
                // reads as current, so the next sync starts past these records
                // and they are never offered again -- withholding them here
                // would lose a mute or an archive for good. And what they
                // describe is the account, not the session that learned it,
                // which is why the ordinary sync path dispatches the same way.
                // Contextual dispatch, like the sync paths: without it these
                // mutations would lose their per-mutation line entirely and
                // recreate the original gap ("N records, but which ones?")
                // for exactly the recovery path that exists to unstick a
                // collection. `full_sync = true`: a recovery replaces the
                // whole collection, so per-mutation lines stay at TRACE.
                self.dispatch_collection_mutations(
                    mutations,
                    patch_name,
                    recovery_version,
                    true,
                    true,
                )
                .await;
            }
            Ok(wacore::appstate_sync::RecoveryOutcome::Retired) => {
                info!(
                    target: "Client/AppState",
                    "Discarding the primary's {name} at v{recovery_version}: the connection went while it was being prepared; syncing it instead"
                );
                self.converge_after_dropped_recovery_weak(patch_name);
            }
            Ok(wacore::appstate_sync::RecoveryOutcome::Stale { held, offered }) => {
                info!(
                    target: "Client/AppState",
                    "Discarding the primary's {name} at v{offered}: this side already holds v{held}"
                );
            }
            Err(e) => {
                // The ask is released all the same, by the caller. One request
                // was answered and this was the answer, so keeping its marker
                // would only suppress the next ask for the rest of the window
                // while the collection stayed stuck.
                //
                // What happens instead is the next sync of this collection: the
                // snapshot fails to validate exactly as before and escalates
                // again. That is not necessarily soon -- the retry rounds that
                // produced this ask may already be spent -- so the honest
                // statement is that the collection stays where it was until the
                // next connection syncs it, which is where it was anyway.
                warn!(
                    target: "Client/AppState",
                    "Failed to apply the snapshot recovery for {name}: {e}"
                );
            }
        }
    }

    /// Ask the primary for a collection whose snapshot this side cannot validate.
    ///
    /// A snapshot MAC that does not match is the one app-state failure with
    /// nothing behind it: the server serves the same bytes on every retry, they
    /// fail the same way, and the collection stays at version 0 for ever --
    /// which means every mutation written to it (a chat marked read, a mute, an
    /// archive) is refused with a conflict that can never resolve. WA Web treats
    /// it as an expected condition and asks the phone; so does this.
    ///
    /// Narrow on purpose. A missing key is answered by a key share and a bad
    /// decode is answered by nothing, so only the mismatch escalates, and only
    /// after the error has been carried here as itself rather than as a string.
    ///
    /// `critical_block` is excluded for the reason WA Web excludes it: it is the
    /// block list, and rebuilding it from a device that may itself be behind is
    /// the one collection where being wrong means talking to somebody who was
    /// blocked.
    async fn escalate_to_snapshot_recovery(&self, name: WAPatchName, err: &AppStateSyncFailure) {
        if self.is_mobile_primary() {
            warn!(target: "Client/AppState", "Not asking a primary session to recover its own snapshot");
            return;
        }
        match RecoveryRequest::for_error(name, app_state_error_marker(err)) {
            RecoveryRequest::NotNeeded => return,
            RecoveryRequest::BlockList => {
                warn!(target: "Client/AppState", "Not asking the primary to rebuild {name:?}: the block list is not recovered this way");
                return;
            }
            RecoveryRequest::Eligible => {}
        }

        // The rollout gate WA Web reads. Honoured when the server has actually
        // spoken: a `0` is the account being told the primary cannot do this,
        // and asking anyway spends a whole-collection request every window on a
        // device that will ignore it. Absence is not a refusal, though -- this
        // client is not on WhatsApp's rollout and may simply never be sent the
        // prop, and treating silence as "no" would turn the escalation off for
        // everyone it exists to help.
        let allowed = {
            let rollout = self
                .ab_props()
                .get(wacore::iq::abprops::web::ENABLE_PEER_SNAPSHOT_RECOVERY)
                .await;
            RecoveryRequest::allowed_by_rollout(rollout.as_deref())
        };
        if !allowed {
            warn!(
                target: "Client/AppState",
                "Not asking the primary to rebuild {name:?}: the account has peer snapshot recovery turned off"
            );
            return;
        }

        info!(
            target: "Client/AppState",
            "Asking the primary device to send back {name:?}: its snapshot did not validate here"
        );
        // The send needs an owned handle and the sync path holds `&self`; this
        // is the same weak-self route the other `&self` callers here take.
        let Some(client) = self.self_weak.get().and_then(|w| w.upgrade()) else {
            warn!(
                target: "Client/AppState",
                "Could not ask the primary to rebuild {name:?}: the client is going away"
            );
            return;
        };
        if let Err(e) = client.request_syncd_snapshot_recovery(name.as_str()).await {
            warn!(
                target: "Client/AppState",
                "Could not ask the primary to rebuild {name:?}: {e}"
            );
        }
    }
}

/// What one app-state mutation did, as a value rather than a bare bool.
///
/// Private and zero-allocation: every variant borrows nothing and carries only
/// a `&'static str` — the event it dispatched, or why nothing was emitted.
/// This is the single vocabulary for the whole dispatch chain: the
/// sub-dispatchers in `crate::features` return it directly, and the top-level
/// `dispatch_app_state_mutation` logs it per mutation.
///
/// `Event` means an event (or a persisted internal effect) was applied.
/// `Malformed` means the command is known but its action payload was absent,
/// so no event was emitted — still claimed, since no other dispatcher owns
/// the command. `Skipped` means claimed without an effect for a benign reason
/// (bad index, redundant state). `Unclaimed` means no dispatcher recognized
/// the command; the next one should try. `EmptyIndex` is the degenerate case
/// the top-level dispatcher reports when the mutation carries no index at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppStateDispatchOutcome {
    Event(&'static str),
    Malformed(&'static str),
    Skipped(&'static str),
    Unclaimed,
    EmptyIndex,
}

impl AppStateDispatchOutcome {
    /// The rendering of the mutation's effect. Dispatched and not-dispatched
    /// are visibly different: a known command whose payload was absent
    /// (`Malformed`) or a claim without an effect (`Skipped`) must never read
    /// as a bare event name, or a drifted mutation is indistinguishable from
    /// a working one. The caller owns the `SET archive target=…` half.
    fn effect(self) -> Cow<'static, str> {
        match self {
            Self::Event(name) => Cow::Borrowed(name),
            Self::Malformed(name) => Cow::Owned(format!("{name} (malformed: no event)")),
            Self::Skipped(name) => Cow::Owned(format!("{name} (skipped: no event)")),
            Self::Unclaimed => Cow::Borrowed("unclaimed"),
            Self::EmptyIndex => Cow::Borrowed("empty-index"),
        }
    }
}

/// Renders `index[0]` for a log line. Empty renders `<no-command>`. A verb
/// no dispatcher claimed renders verbatim only if the protocol declares it
/// (protocol-known but unhandled, e.g. `settings_sync` — worth naming so
/// the gap is visible); anything else becomes `unknown=<fingerprint>`.
/// Routing keys on the raw verb, so unknown commands still reach `Unclaimed`.
fn render_command(command: &str, outcome: AppStateDispatchOutcome) -> String {
    if command.is_empty() {
        return "<no-command>".to_string();
    }
    if matches!(outcome, AppStateDispatchOutcome::Unclaimed) && !is_known_app_state_command(command)
    {
        return format!("unknown={}", fingerprint_id(command));
    }
    sanitize_command(command)
}

/// An opaque fingerprint for any identifier that must stay correlatable
/// across log lines within one run without ever printing whole: the first 8
/// bytes of HMAC-SHA256 hex (`id#<16 hex chars>`), so short ids (`call-42`,
/// `MSGID123`, `label123`) are masked exactly like long ones and no
/// prefix/suffix of the real identifier leaks. Same input renders the same
/// output within this process; 64 bits make accidental collision
/// insignificant for log correlation. Computed only behind the DEBUG/TRACE
/// gate, like every other projection here.
///
/// Keyed by a process-local secret: low-entropy ids (numeric label ids,
/// timestamp-like quick-reply ids) are enumerable offline, so a plain hash
/// would let an observer precompute candidates and match logged prefixes.
/// The key is generated once per process from OS randomness, so fingerprints
/// correlate within one run's logs but are meaningless across runs — which is
/// exactly the window correlation needs. (Cross-run correlation would require
/// a persisted secret; deliberately not done: it would turn the log into a
/// long-lived join key for guessable ids.)
///
/// Module-private like every other projection here — except the
/// sub-dispatchers reuse it for their own WARNs (see the re-export through
/// `crate::client`): a malformed wire value must never reach the log
/// verbatim either.
pub(crate) fn fingerprint_id(id: &str) -> String {
    use hmac::Mac;
    use hmac::digest::KeyInit;
    use std::sync::OnceLock;

    static FINGERPRINT_KEY: OnceLock<[u8; 32]> = OnceLock::new();
    let key = FINGERPRINT_KEY.get_or_init(|| {
        use rand::RngExt;
        rand::make_rng::<rand::rngs::StdRng>().random()
    });

    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(key).expect("any key length is valid");
    mac.update(id.as_bytes());
    let digest = mac.finalize().into_bytes();
    format!(
        "id#{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    )
}

/// The kind a single index element has for logging: either a JID-shaped
/// account reference or an opaque identifier. Decided by schema position,
/// never by sniffing the value for `@` — an opaque id may legally contain
/// one (e.g. a caller-provided label id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexLogKind {
    Jid,
    Opaque,
    /// A wire flag that is exactly `"0"` / `"1"` (`from_me`, `writer_flag`,
    /// the `"0"` participant sentinel). Anything else in such a slot is an
    /// opaque value, not a flag.
    Flag,
}

/// Redact a `Jid` for a log line: the user part is fully masked
/// (`…@server`) and only the server stays whole, so `s.whatsapp.net` vs
/// `g.us` vs `lid` routing is still answerable without keeping any digits
/// of the account. Typed, not stringly: callers holding a validated `Jid`
/// redact through here instead of re-rendering it into the log.
///
/// Module-private like every other projection here — except the
/// sub-dispatchers reuse it for their own `debug!`s (see the re-export
/// through `crate::client`): an outgoing action log must never print the
/// account it acts on either.
pub(crate) fn redact_jid(jid: &Jid) -> String {
    use std::fmt::Write;
    // `Server::as_str` is a static table — no wire text reaches the line —
    // so the surviving server half needs no sanitization, and the masked
    // user half is a fixed literal.
    let server = jid.server.as_str();
    let mut out = String::with_capacity(server.len() + 4);
    out.push('…');
    out.push('@');
    let _ = write!(out, "{server}");
    out
}

/// Redact a value sitting in a position the schema declares as a JID:
/// a value that parses as a JID with a known server redacts to
/// `…@server`, anything else (corrupt wire data, a future shape, an opaque
/// value where a JID was expected) fingerprints instead of leaking verbatim.
/// Parsing — not `contains('@')` — is the trust boundary: `x@CUSTOMER_ID`
/// has an `@` but is not a JID, and must never keep its suffix. The `"0"`
/// participant sentinel passes through: it means "no participant", not an
/// identifier.
///
/// Module-private: all JID-declared positions route through it.
fn redact_jid_or_fingerprint(arg: &str) -> String {
    if arg == "0" {
        return "0".to_string();
    }
    match wacore_binary::jid::parse_jid_ref(arg) {
        Some(jid) => format!("…@{}", jid.server.as_str()),
        None => fingerprint_id(arg),
    }
}

/// Command-aware semantic projection of the full index for TRACE.
///
/// Positional, because every command owns its index shape:
///
/// - JID positions redact via [`redact_jid_or_fingerprint`] (`…@server`),
/// - every other position fingerprints via [`fingerprint_id`]
///   (`label=id#<hex>`), so correlated mutations stay correlatable without
///   printing any identifier whole.
///
/// Unknown commands are conservative: the verb plus redacted/fingerprinted
/// elements, with no positional labels invented for a shape nobody declared
/// and — critically — no assumption that `index[1]` is a JID. Any element
/// that is not JID-shaped fingerprints, so an opaque
/// TRACE must never serialize `m.index` verbatim: past the target it can
/// carry chat JIDs, message ids and participant JIDs, which would bypass
/// the DEBUG-level redaction. The projection itself is bounded too:
/// [`MAX_LOG_INDEX_PARTS`] elements past the verb (see below), so a
/// malformed index with tens of thousands of elements costs one short
/// line, not a `Vec<String>` plus an HMAC per element.
fn redacted_index(
    m: &crate::appstate_sync::Mutation,
    outcome: AppStateDispatchOutcome,
) -> Vec<String> {
    use IndexLogKind::{Flag, Jid, Opaque};

    let command = m.index.first().map(String::as_str).unwrap_or("");
    // The schema shape per command, as kinds from index 1 on. Shapes mirror
    // the dispatchers: chat message keys are `[cmd, chat, msg_id, from_me,
    // participant]`; label_message is `[cmd, label_id, chat, msg_id,
    // from_me, participant]` (same message-key tail, see `LABEL_MESSAGE`);
    // call_log is `[cmd, creator, call_id, writer_flag]`; deleteChat is
    // `[cmd, chat, deleteMedia]` and clearChat is
    // `[cmd, chat, deleteStarred, deleteMedia]`. Unknown commands
    // declare nothing and fall back to per-element classification below, so
    // no shape is ever guessed from the value's content.
    let shape: &[IndexLogKind] = match command {
        "star" | "deleteMessageForMe" => &[Jid, Opaque, Flag, Jid],
        // Full message-key tail: `from_me` is a declared `Flag` (renders
        // `from_me=1`, never a fingerprint), `participant` a `Jid` (the
        // `"0"` absent-participant sentinel passes through). Truncating
        // here would leave `"1"` to the fallback and read the same slot
        // as `"0"`/`id#…` depending on its value — semantically backwards.
        "label_message" => &[Opaque, Jid, Opaque, Flag, Jid],
        "label_jid" => &[Opaque, Jid],
        "call_log" => &[Jid, Opaque, Flag],
        // `deleteChat`/`clearChat` carry their destructive flags in the
        // index tail (see the schemas and the dispatcher below):
        // `[cmd, chat, deleteMedia]` and
        // `[cmd, chat, deleteStarred, deleteMedia]`. Declared as `Flag`
        // so TRACE renders `delete_media=1` instead of fingerprinting
        // `"1"` while `"0"` passes through — the old `&[Jid]` shape
        // left `"1"` to the fallback and read `false`/`true` as
        // `"0"`/`id#…`, which is semantically backwards.
        "deleteChat" => &[Jid, Flag],
        "clearChat" => &[Jid, Flag, Flag],
        "mute" | "pin" | "pin_v1" | "archive" | "contact" | "mark_chat_as_read"
        | "markChatAsRead" | "lock" | "userStatusMute" => &[Jid],
        "quick_reply"
        | "note_edit"
        | "label_edit"
        | "nct_salt_sync"
        | "setting_pushName"
        | "setting_disableLinkPreviews"
        | "setting_unarchiveChats"
        | "favoriteSticker"
        | "removeRecentSticker" => &[Opaque],
        _ => &[],
    };
    // Positional labels for the fingerprinted slots, for readability
    // (`msg=id#…` rather than a bare hash). Flags with labels render as
    // `delete_media=1` / `from_me=0` instead of a bare `1`/`0`, so the
    // TRACE line names what the flag decided; JID slots need no label
    // (`…@server` is self-describing).
    let labels: &[&str] = match command {
        "star" | "deleteMessageForMe" => &["", "msg", "from_me", ""],
        "label_message" => &["label", "chat", "msg", "from_me", ""],
        "label_jid" => &["label", "chat"],
        "call_log" => &["", "call", "writer_flag"],
        "deleteChat" => &["", "delete_media"],
        "clearChat" => &["", "delete_starred", "delete_media"],
        "quick_reply" | "note_edit" => &["id"],
        "favoriteSticker" | "removeRecentSticker" => &["filehash"],
        "label_edit" => &["label"],
        "nct_salt_sync" => &["salt"],
        "setting_pushName" => &["push_name"],
        "setting_disableLinkPreviews" | "setting_unarchiveChats" => &["setting"],
        _ => &[],
    };
    fn render(kind: IndexLogKind, label: &str, arg: &str) -> String {
        match kind {
            Jid => redact_jid_or_fingerprint(arg),
            // A declared `"0"`/`"1"` wire flag: with a label it names
            // the decision (`delete_media=1`), without one (star's
            // participant-absent tail, unknown tail shapes) it passes
            // through bare. Anything else in a flag slot is opaque wire
            // data, not a flag, so it fingerprints.
            Flag if matches!(arg, "0" | "1") => {
                if label.is_empty() {
                    arg.to_string()
                } else {
                    format!("{label}={arg}")
                }
            }
            Flag => fingerprint_id(arg),
            Opaque if label.is_empty() => fingerprint_id(arg),
            Opaque => format!("{label}={}", fingerprint_id(arg)),
        }
    }
    // Known schemas have tiny indexes (a verb plus ≤4 positions), so cap
    // the projection: without it one malformed mutation with 50k elements
    // turns the TRACE record into a memory/CPU amplification vector (a
    // `Vec<String>` plus an HMAC for every element). The tail count keeps
    // the truncation explicit instead of silently dropping positions.
    const MAX_LOG_INDEX_PARTS: usize = 8;
    let total_parts = m.index.len().saturating_sub(1);
    let shown_parts = total_parts.min(MAX_LOG_INDEX_PARTS);
    let mut out = Vec::with_capacity(shown_parts + 2);
    for (i, arg) in m.index.iter().take(shown_parts + 1).enumerate() {
        if i == 0 {
            out.push(render_command(arg, outcome));
        } else if let Some((kind, label)) =
            shape.get(i - 1).copied().zip(labels.get(i - 1).copied())
        {
            out.push(render(kind, label, arg));
        } else {
            // Beyond the declared shape (or an unknown command): classify by
            // element — JID-parsable redacts, anything else fingerprints —
            // so a future shape leaks nothing either way.
            out.push(redact_jid_or_fingerprint(arg));
        }
    }
    if total_parts > shown_parts {
        out.push(format!("… +{} more", total_parts - shown_parts));
    }
    out
}

/// Render the mutation's routing targets for the semantic line, command-aware
/// like [`redacted_index`]: JID positions redact, opaque ids fingerprint, so
/// caller-provided ids (quick-reply ids, label ids — free-form strings via
/// the public API) never print whole on the DEBUG line either. Multi-target
/// commands join with spaces (`label=id#… chat=…@g.us`), which also
/// fixes `label_jid` previously showing only the label id as `target` while
/// hiding the affected chat. Never the full index: positions past the target
/// can carry participant JIDs.
fn mutation_target(m: &crate::appstate_sync::Mutation) -> Option<String> {
    let command = m.index.first().map(String::as_str).unwrap_or("");
    let get = |i: usize| m.index.get(i);
    // Declared-JID positions go through the shared helper so a malformed
    // value (no `@`) fingerprints instead of leaking verbatim.
    let jid = |i: usize| get(i).map(|j| redact_jid_or_fingerprint(j));
    let fp = |label: &str, i: usize| get(i).map(|id| format!("{label}={}", fingerprint_id(id)));
    match command {
        // Opaque single-arg commands: fingerprint, never `target=`.
        "quick_reply" | "note_edit" => fp("id", 1),
        "favoriteSticker" | "removeRecentSticker" => fp("filehash", 1),
        "label_edit" => fp("label", 1),
        "star" | "deleteMessageForMe" => match (jid(1), fp("msg", 2)) {
            (Some(chat), Some(msg)) => Some(format!("chat={chat} {msg}")),
            (Some(chat), None) => Some(format!("chat={chat}")),
            (None, Some(msg)) => Some(msg),
            (None, None) => None,
        },
        "label_jid" => match (fp("label", 1), jid(2)) {
            (Some(label), Some(chat)) => Some(format!("{label} chat={chat}")),
            (Some(label), None) => Some(label),
            (None, Some(chat)) => Some(format!("chat={chat}")),
            (None, None) => None,
        },
        "label_message" => {
            let mut parts = Vec::with_capacity(3);
            if let Some(label) = fp("label", 1) {
                parts.push(label);
            }
            if let Some(chat) = jid(2) {
                parts.push(format!("chat={chat}"));
            }
            if let Some(msg) = fp("msg", 3) {
                parts.push(msg);
            }
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        "call_log" => match (jid(1), fp("call", 2)) {
            (Some(creator), Some(call)) => Some(format!("creator={creator} {call}")),
            (Some(creator), None) => Some(format!("creator={creator}")),
            (None, Some(call)) => Some(call),
            (None, None) => None,
        },
        // JID-targeted chat commands and everything else with a JID at
        // index 1, via the shared helper so malformed values fingerprint
        // instead of leaking verbatim (opaque, possibly caller-provided).
        _ => get(1).map(|target| format!("target={}", redact_jid_or_fingerprint(target))),
    }
}

/// The effect half of the per-mutation line that depends on the action payload
/// but must never leak it: booleans and counters only.
///
/// A `Copy` enum, formatted only at the log site: building the `String` up
/// front would allocate on every mutation even when no per-mutation record
/// can be emitted (logging off, or a cursor-less caller). `None` means the
/// command has no scalar worth reporting (or its payload was absent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MutationEffectDetail {
    Bool(&'static str, bool),
    BoolUntil(&'static str, bool, i64),
    /// Two destructive flags carried in the index tail rather than the
    /// proto (see `deleteChat`/`clearChat` below): rendered as
    /// `delete_starred=false delete_media=true` on the DEBUG line.
    TwoBools(&'static str, bool, &'static str, bool),
    /// A list's length, for actions whose payload is the list itself and
    /// whose entries (chat JIDs for `favorites`) must stay off the line.
    Count(&'static str, usize),
}

impl MutationEffectDetail {
    fn render(self, out: &mut String) {
        use std::fmt::Write;
        match self {
            Self::Bool(name, b) => {
                let _ = write!(out, "{name}={b}");
            }
            Self::BoolUntil(name, b, until) => {
                let _ = write!(out, "{name}={b} until={until}");
            }
            Self::TwoBools(n1, b1, n2, b2) => {
                let _ = write!(out, "{n1}={b1} {n2}={b2}");
            }
            Self::Count(name, n) => {
                let _ = write!(out, "{name}={n}");
            }
        }
    }
}

fn mutation_effect_detail(m: &crate::appstate_sync::Mutation) -> Option<MutationEffectDetail> {
    let command = m.index.first().map(String::as_str).unwrap_or("");
    let v = m.action_value.as_ref()?;
    match command {
        "archive" => v
            .archive_chat_action
            .as_option()
            .and_then(|a| a.archived)
            .map(|b| MutationEffectDetail::Bool("archived", b)),
        "pin" | "pin_v1" => v
            .pin_action
            .as_option()
            .and_then(|a| a.pinned)
            .map(|b| MutationEffectDetail::Bool("pinned", b)),
        "mute" => {
            let a = v.mute_action.as_option()?;
            let muted = a.muted?;
            Some(match a.mute_end_timestamp {
                Some(until) => MutationEffectDetail::BoolUntil("muted", muted, until),
                None => MutationEffectDetail::Bool("muted", muted),
            })
        }
        "mark_chat_as_read" | "markChatAsRead" => v
            .mark_chat_as_read_action
            .as_option()
            .and_then(|a| a.read)
            .map(|b| MutationEffectDetail::Bool("read", b)),
        "star" => v
            .star_action
            .as_option()
            .and_then(|a| a.starred)
            .map(|b| MutationEffectDetail::Bool("starred", b)),
        "lock" => v
            .lock_chat_action
            .as_option()
            .and_then(|a| a.locked)
            .map(|b| MutationEffectDetail::Bool("locked", b)),
        // `delete_media` lives in the proto here (unlike
        // `deleteChat`/`clearChat`, whose flags are index-tail). Absent
        // field reads as false, the protobuf default.
        "deleteMessageForMe" => v
            .delete_message_for_me_action
            .as_option()
            .map(|a| MutationEffectDetail::Bool("delete_media", a.delete_media.unwrap_or(false))),
        // The destructive flags live in the index tail, not the proto
        // (schemas `DELETE_CHAT`/`CLEAR_CHAT`, dispatcher reads them the
        // same way): the DEBUG line must answer "what was actually
        // deleted", not just which chat. Missing element means the
        // sender omitted it — same defaults as dispatch (`deleteChat`
        // defaults media to true, `clearChat` defaults both to false).
        "deleteChat" => v.delete_chat_action.as_option().map(|_| {
            MutationEffectDetail::Bool("delete_media", m.index.get(2).is_none_or(|f| f != "0"))
        }),
        "clearChat" => v.clear_chat_action.as_option().map(|_| {
            MutationEffectDetail::TwoBools(
                "delete_starred",
                m.index.get(2).is_some_and(|f| f == "1"),
                "delete_media",
                m.index.get(3).is_some_and(|f| f == "1"),
            )
        }),
        "userStatusMute" => v
            .user_status_mute_action
            .as_option()
            .and_then(|a| a.muted)
            .map(|b| MutationEffectDetail::Bool("muted", b)),
        "quick_reply" => v
            .quick_reply_action
            .as_option()
            .and_then(|a| a.deleted)
            .map(|b| MutationEffectDetail::Bool("deleted", b)),
        "note_edit" => v
            .note_edit_action
            .as_option()
            .and_then(|a| a.deleted)
            .map(|b| MutationEffectDetail::Bool("deleted", b)),
        "favoriteSticker" => v
            .sticker_action
            .as_option()
            .and_then(|a| a.is_favorite)
            .map(|b| MutationEffectDetail::Bool("favorite", b)),
        "favorites" => v
            .favorites_action
            .as_option()
            .map(|a| MutationEffectDetail::Count("favorites", a.favorites.len())),
        "setting_disableLinkPreviews" => v
            .privacy_setting_disable_link_previews_action
            .as_option()
            .and_then(|a| a.is_previews_disabled)
            .map(|b| MutationEffectDetail::Bool("disabled", b)),
        "setting_unarchiveChats" => v
            .unarchive_chats_setting
            .as_option()
            .and_then(|a| a.unarchive_chats)
            .map(|b| MutationEffectDetail::Bool("unarchive", b)),
        "label_edit" => v
            .label_edit_action
            .as_option()
            .and_then(|a| a.deleted)
            .map(|b| MutationEffectDetail::Bool("deleted", b)),
        "label_jid" | "label_message" => v
            .label_association_action
            .as_option()
            .and_then(|a| a.labeled)
            .map(|b| MutationEffectDetail::Bool("labeled", b)),
        _ => None,
    }
}

/// Emit the semantic per-mutation line.
///
/// DEBUG carries collection, version/cursor, operation, command, redacted
/// target, scalar effect and outcome — everything the consumer asked for.
/// TRACE adds the full index, ordinal, timestamp and handler. WARN is reserved
/// for a known command whose expected payload is absent (protocol drift), and
/// is emitted by the caller when the outcome is `Malformed`. Never the
/// `SyncActionValue`, the NCT salt, a push name, quick-reply text or key
/// material: the detail helpers above project only booleans and counters.
/// `MutationLine` exists only to keep [`log_mutation_dispatched`] at seven
/// args: the batch cursor (collection/version/position/total) travels as one.
struct MutationLine {
    collection: WAPatchName,
    version: u64,
    position: usize,
    total: usize,
}

fn log_mutation_dispatched(
    cursor: MutationLine,
    log_full_sync: bool,
    handler: &'static str,
    m: &crate::appstate_sync::Mutation,
    outcome: AppStateDispatchOutcome,
    effect_detail: Option<MutationEffectDetail>,
) {
    use log::{Level, log_enabled};

    // Exactly one record per mutation, at exactly one level. Live sync reports
    // at DEBUG (the processor aggregate plus one line per mutation); full sync
    // replays whole collections, so the aggregate stays DEBUG and each
    // mutation drops to TRACE. Every path — including empty-index — routes
    // through here, so the policy holds everywhere by construction.
    // `log_full_sync` is the *logging* mode only: event provenance travels
    // separately (see `dispatch_app_state_mutation_inner`), so a snapshot
    // replayed for log-volume reasons never rewrites what the event claims.
    if log_full_sync {
        if !log_enabled!(target: "Client/AppState", Level::Trace) {
            return;
        }
    } else if !log_enabled!(target: "Client/AppState", Level::Debug) {
        return;
    }
    let MutationLine {
        collection,
        version,
        position,
        total,
    } = cursor;
    let op = match m.operation {
        wa::syncd_mutation::SyncdOperation::SET => "SET",
        wa::syncd_mutation::SyncdOperation::REMOVE => "REMOVE",
        _ => "UNKNOWN",
    };
    let command = m.index.first().map(String::as_str).unwrap_or("");
    // `cursor=` names the page end cursor explicitly: the page concatenates
    // snapshot + patches and the processor returns one final state, so this
    // is the cursor the page ended at — not each mutation's birth version.
    // Per-patch `Decoded … vN` lines keep the exact granularity.
    // Untrusted verb slot: claimed commands render, anything unclaimed
    // becomes `unknown=id#…`. Routing keys on the raw verb (`Unclaimed`).
    let mut line = format!(
        "{collection:?} cursor={version} [{position}/{total}] {op} {}",
        render_command(command, outcome)
    );
    // `mutation_target` already returns `id=…` for `quick_reply` (see above),
    // so no second arm is needed here.
    if let Some(target) = mutation_target(m) {
        line.push(' ');
        line.push_str(&target);
    }
    // Pre-captured before dispatch: the sub-dispatchers move the action out of
    // the mutation with `take()`, so reading it here would see an empty field
    // on every successful mutation and drop the advertised scalar. Rendered
    // here, at the log site, so no `String` exists until a record is emitted.
    if let Some(detail) = effect_detail {
        line.push(' ');
        detail.render(&mut line);
    }
    line.push_str(&format!(" -> {}", outcome.effect()));
    // One record, one level: DEBUG for live, TRACE for full sync (see the gate
    // at the top of this function). TRACE carries the redacted projection of
    // the index — never `m.index` verbatim, whose tail can hold chat JIDs,
    // message ids and participant JIDs — and the DEBUG record carries no index
    // at all, so enabling TRACE never duplicates a mutation's line at two
    // levels and never bypasses the redaction. `log_full_sync` reports the
    // logging mode, not event provenance: a snapshot replayed at TRACE is
    // still `event_full_sync=false` on the event itself.
    if log_full_sync {
        // Timestamps route ordering questions.
        let ts = m.action_value.as_ref().and_then(|v| v.timestamp);
        trace!(
            target: "Client/AppState",
            "{line} (ordinal={position}/{total} index={:?} timestamp={ts:?} \
             log_full_sync={log_full_sync} handler={handler})",
            redacted_index(m, outcome)
        );
    } else {
        debug!(target: "Client/AppState", "{line}");
    }
}

impl Client {
    async fn dispatch_collection_mutations(
        &self,
        mutations: Vec<crate::appstate_sync::Mutation>,
        collection: WAPatchName,
        version: u64,
        event_full_sync: bool,
        log_full_sync: bool,
    ) {
        wacore::telemetry::appstate_mutations(mutations.len() as u64);
        let total = mutations.len();
        // Borrow the iterator's yielded value so the coroutine owns one mutation,
        // not both the iterator temporary and a moved copy across dispatch.
        for (position, ref mut mutation) in mutations.into_iter().enumerate() {
            self.dispatch_app_state_mutation_inner(
                mutation,
                event_full_sync,
                log_full_sync,
                Some((collection, version, position + 1, total)),
            )
            .await;
        }
    }

    async fn dispatch_committed_mutations_from_error(
        &self,
        error: wacore::appstate_sync::AppStateProcessingError,
        event_full_sync: bool,
        log_full_sync: bool,
    ) -> AppStateSyncFailure {
        if !matches!(
            error.kind(),
            wacore::appstate_sync::AppStateProcessingErrorKind::CommittedMutations(_)
        ) {
            return from_processing_error(error);
        }
        let wacore::appstate_sync::AppStateProcessingErrorKind::CommittedMutations(committed) =
            error.into_kind()
        else {
            unreachable!("checked above")
        };
        let (mutations, state, collection, source) = committed.into_parts();
        Box::pin(self.dispatch_collection_mutations(
            mutations,
            collection,
            state.version,
            event_full_sync,
            log_full_sync,
        ))
        .await;
        from_processing_error(source)
    }

    /// Dispatch one app-state mutation, returning its [`AppStateDispatchOutcome`].
    ///
    /// `&mut` so a dispatcher can move the action out of the mutation into
    /// its event instead of deep-cloning it: a full sync dispatches every
    /// mutation of every collection through here.
    ///
    /// `ctx` is `(collection, version, position, total)` and produces the
    /// per-mutation record: DEBUG for live sync, TRACE for full sync (see
    /// [`log_mutation_dispatched`]). The per-batch aggregate is separate and
    /// is emitted by the processor, not here. Returns the outcome so tests
    /// can assert on it without parsing logs.
    ///
    /// The normal path: event provenance and logging mode agree. The 409
    /// conflict absorb is the exception — it replays a snapshot at TRACE
    /// while keeping `event_full_sync=false` — and calls
    /// `dispatch_app_state_mutation_inner` directly for that.
    #[cfg(test)]
    pub(crate) async fn dispatch_app_state_mutation(
        &self,
        m: &mut crate::appstate_sync::Mutation,
        full_sync: bool,
        ctx: (WAPatchName, u64, usize, usize),
    ) -> AppStateDispatchOutcome {
        self.dispatch_app_state_mutation_inner(m, full_sync, full_sync, Some(ctx))
            .await
    }

    /// Split dispatch: `event_full_sync` is public event provenance (lands
    /// on `*.from_full_sync` in every emitted event) while `log_full_sync`
    /// only selects the per-mutation log level (DEBUG vs TRACE). They agree
    /// on every path except the 409 conflict absorb, which replays a
    /// snapshot's worth of mutations at TRACE volume without claiming the
    /// events came from a full sync — the base passed `false` there, and
    /// this PR is observability-only, so the events must keep saying
    /// `false` too. Separate names so the two can never be confused again.
    async fn dispatch_app_state_mutation_inner(
        &self,
        m: &mut crate::appstate_sync::Mutation,
        event_full_sync: bool,
        log_full_sync: bool,
        ctx: Option<(WAPatchName, u64, usize, usize)>,
    ) -> AppStateDispatchOutcome {
        use crate::client::AppStateDispatchOutcome;
        use wacore::types::events::Event;

        // Whether any per-mutation record can be emitted at all: without a
        // cursor there is no line to write, and without the level there is no
        // reader. Computed once, before dispatch, so the scalar capture below
        // and the `format!`s inside the logger cost nothing when observability
        // is off — a full-sync snapshot can carry thousands of mutations.
        // Gated on the *logging* mode: a snapshot replayed at TRACE volume
        // still carries `event_full_sync=false` on the event.
        let wants_semantic_log = ctx.is_some()
            && if log_full_sync {
                log::log_enabled!(target: "Client/AppState", log::Level::Trace)
            } else {
                log::log_enabled!(target: "Client/AppState", log::Level::Debug)
            };
        // Capture the scalar detail BEFORE dispatch: the sub-dispatchers move
        // the action out of the mutation with `take()`, so reading it inside
        // the report closure would see an empty field on every successful
        // mutation and drop the advertised `archived=`/`pinned=`/`read=`….
        // A `Copy` enum rendered at the log site: no `String` is allocated
        // unless a record is actually emitted.
        let effect_detail = wants_semantic_log
            .then(|| mutation_effect_detail(m))
            .flatten();
        // One small helper so every arm logs the same line shape. `handler`
        // names the dispatcher that claimed the mutation.
        let report = |handler: &'static str,
                      m: &crate::appstate_sync::Mutation,
                      outcome: AppStateDispatchOutcome,
                      effect_detail: Option<MutationEffectDetail>| {
            if let Some((collection, version, position, total)) = ctx {
                let cursor = MutationLine {
                    collection,
                    version,
                    position,
                    total,
                };
                // The level policy lives in `log_mutation_dispatched`: DEBUG
                // per mutation for live sync, TRACE for full sync (DEBUG keeps
                // only the processor aggregate). No gate here, so the helper
                // cannot disagree with its caller about what "lowered to
                // TRACE" means. Logging mode, not event provenance.
                log_mutation_dispatched(cursor, log_full_sync, handler, m, outcome, effect_detail);
            }
            // Protocol drift: WARN names the command, DEBUG showed the line.
            if let AppStateDispatchOutcome::Malformed(event) = outcome {
                let command = m.index.first().map(String::as_str).unwrap_or("");
                warn!(
                    target: "Client/AppState",
                    "{} mutation missing {event} payload; index has {} element(s)",
                    render_command(command, outcome),
                    m.index.len()
                );
            }
            outcome
        };

        if m.index.is_empty() {
            // No command to name and no dispatcher to try; still reported so
            // the batch position is accounted for. Routes through the same
            // level policy as every other mutation (TRACE in full sync).
            if let Some((collection, version, position, total)) = ctx {
                log_mutation_dispatched(
                    MutationLine {
                        collection,
                        version,
                        position,
                        total,
                    },
                    log_full_sync,
                    "none",
                    m,
                    AppStateDispatchOutcome::EmptyIndex,
                    None,
                );
            }
            return AppStateDispatchOutcome::EmptyIndex;
        }

        // NCT salt sync — handles both "set" (store salt) and "remove" (clear salt).
        // Source: WAWebNctSaltSync, syncd collection RegularHigh, action "nct_salt_sync".
        // Only the byte count reaches the log; the salt itself never does.
        if m.index[0] == "nct_salt_sync" {
            let outcome = if m.operation == wa::syncd_mutation::SyncdOperation::Remove {
                debug!(target: "Client/AppState", "Removing NCT salt via app state sync");
                Box::pin(
                    self.persistence_manager
                        .process_command(DeviceCommand::SetNctSalt(None)),
                )
                .await;
                AppStateDispatchOutcome::Event("NctSaltCleared")
            } else if let Some(val) = &m.action_value
                && let Some(act) = val.nct_salt_sync_action.as_option()
                && let Some(salt) = &act.salt
            {
                if salt.is_empty() {
                    warn!(target: "Client/AppState", "nct_salt_sync mutation has empty salt, ignoring");
                    AppStateDispatchOutcome::Skipped("empty-salt")
                } else {
                    debug!(target: "Client/AppState", "Stored NCT salt via app state sync ({} bytes)", salt.len());
                    Box::pin(
                        self.persistence_manager
                            .process_command(DeviceCommand::SetNctSalt(Some(salt.clone()))),
                    )
                    .await;
                    AppStateDispatchOutcome::Event("NctSaltStored")
                }
            } else {
                // Warned once centrally by `report` (Malformed authority).
                AppStateDispatchOutcome::Malformed("NctSaltStored")
            };
            return report("nct_salt", m, outcome, effect_detail);
        }

        // Delegate chat-related mutations (mute, pin, archive, star, contact, etc.).
        // Runs before the Set-only gate below because contact deletion arrives as
        // a `Remove`; the handler claims nothing else on that operation.
        // Event provenance, never the logging mode: what the event claims
        // about `from_full_sync` must not change because the replay was
        // logged at TRACE volume.
        let chat_outcome = crate::features::chat_actions::dispatch_chat_mutation_outcome_with_clock(
            || self.runtime.wall_time_utc(),
            &self.core.event_bus,
            m,
            event_full_sync,
        );
        if chat_outcome != AppStateDispatchOutcome::Unclaimed {
            return report("chat_actions", m, chat_outcome, effect_detail);
        }

        // Labels have their own index shape. Sublist deletion is a Remove,
        // so this handler must also run before the Set-only gate.
        let outcome = crate::features::labels::dispatch_label_mutation_outcome_with_clock(
            || self.runtime.wall_time_utc(),
            &self.core.event_bus,
            m,
            event_full_sync,
        );
        if outcome != AppStateDispatchOutcome::Unclaimed {
            return report("labels", m, outcome, effect_detail);
        }

        // All remaining mutations only care about Set operations
        if m.operation != wa::syncd_mutation::SyncdOperation::Set {
            return report("none", m, AppStateDispatchOutcome::Unclaimed, effect_detail);
        }

        if m.index[0] == wacore::appstate::schemas::PN_FOR_LID_CHAT.name {
            // The processor's mutation hook already made these pairs durable
            // before committing the cursor. Dispatch only reports their effect.
            let outcome = if wacore::appstate_sync::pn_for_lid_chat_pair(m).is_some() {
                AppStateDispatchOutcome::Event("LidPnMappingStored")
            } else {
                AppStateDispatchOutcome::Malformed("LidPnMappingStored")
            };
            return report("pn_for_lid_chat", m, outcome, effect_detail);
        }

        if m.index[0] == wacore::appstate::schemas::WASA_ROOT_SECRET.name {
            // The processor's mutation hook already persisted valid WASA roots and
            // updated active root selection before committing the cursor.
            let outcome = if wacore::appstate_sync::wasa_root_secret_action(m).is_some() {
                AppStateDispatchOutcome::Event("WasaRootSecretStored")
            } else {
                AppStateDispatchOutcome::Malformed("WasaRootSecretStored")
            };
            return report("wasa_root_secret", m, outcome, effect_detail);
        }

        // WA Web's WAWebStatusPrivacySettingSync (whatspec .wa-cache,
        // 1N0AcCuvvZU.js, build 2.3000.1044770897) applies only a single
        // Set with a present mode. Keep the full action rather than guessing
        // an audience from the three legacy status_setting wire values.
        if m.index.len() == 1 && m.index[0] == wacore::appstate::schemas::STATUS_PRIVACY.name {
            let outcome = if wacore::appstate_sync::status_privacy_action(m).is_some() {
                let action_timestamp = m
                    .action_value
                    .as_ref()
                    .and_then(|v| v.timestamp)
                    .and_then(wacore::time::Timestamp::from_millis);
                let action = m
                    .action_value
                    .as_mut()
                    .and_then(|v| v.status_privacy.take())
                    .expect("validated status privacy action");
                self.core.event_bus.dispatch(Event::StatusPrivacyUpdate(
                    wacore::types::events::StatusPrivacyUpdate::builder()
                        .timestamp(action_timestamp.unwrap_or_else(|| {
                            wacore::time::from_millis(self.runtime.wall_time_millis())
                                .unwrap_or_else(|| self.runtime.wall_time_utc())
                        }))
                        .maybe_action_timestamp(action_timestamp)
                        .action(Box::new(action))
                        .from_full_sync(event_full_sync)
                        .build(),
                ));
                AppStateDispatchOutcome::Event("StatusPrivacyUpdate")
            } else {
                AppStateDispatchOutcome::Malformed("StatusPrivacyUpdate")
            };
            return report("status_privacy", m, outcome, effect_detail);
        }

        // A call's direction is its creator compared against this account; the
        // predicate is only consulted once the mutation is known to be a call
        // log, so the other mutation kinds do not pay for the snapshot.
        let outcome = crate::features::call_log::dispatch_call_log_mutation_outcome_with_clock(
            || self.runtime.wall_time_utc(),
            &self.core.event_bus,
            m,
            event_full_sync,
            |jid| self.is_own_jid(jid),
        );
        if outcome != AppStateDispatchOutcome::Unclaimed {
            return report("call_log", m, outcome, effect_detail);
        }

        // Quick replies and account-level syncd settings key on their own index
        // shapes (an opaque id, or no argument at all).
        let outcome =
            crate::features::quick_replies::dispatch_quick_reply_mutation_outcome_with_clock(
                || self.runtime.wall_time_utc(),
                &self.core.event_bus,
                m,
                event_full_sync,
            );
        if outcome != AppStateDispatchOutcome::Unclaimed {
            return report("quick_replies", m, outcome, effect_detail);
        }
        let outcome = crate::features::notes::dispatch_note_mutation_outcome_with_clock(
            || self.runtime.wall_time_utc(),
            &self.core.event_bus,
            m,
            event_full_sync,
        );
        if outcome != AppStateDispatchOutcome::Unclaimed {
            return report("notes", m, outcome, effect_detail);
        }
        let outcome = crate::features::stickers::dispatch_sticker_mutation_outcome_with_clock(
            || self.runtime.wall_time_utc(),
            &self.core.event_bus,
            m,
            event_full_sync,
        );
        if outcome != AppStateDispatchOutcome::Unclaimed {
            return report("stickers", m, outcome, effect_detail);
        }
        let outcome = crate::features::favorites::dispatch_favorites_mutation_outcome_with_clock(
            || self.runtime.wall_time_utc(),
            &self.core.event_bus,
            m,
            event_full_sync,
        );
        if outcome != AppStateDispatchOutcome::Unclaimed {
            return report("favorites", m, outcome, effect_detail);
        }
        let outcome =
            crate::features::app_state_settings::dispatch_app_state_setting_mutation_outcome_with_clock(||self.runtime.wall_time_utc(),
                &self.core.event_bus,
                m,
                event_full_sync,
            );
        if outcome != AppStateDispatchOutcome::Unclaimed {
            return report("app_state_settings", m, outcome, effect_detail);
        }

        // Handle client-internal mutations that need persistence/presence access.
        // The name itself never reaches the log: it is account PII, and the
        // pre-existing DEBUG lines below already say only whether it changed.
        if m.index[0] == "setting_pushName" {
            let outcome = if let Some(val) = &m.action_value
                && let Some(act) = val.push_name_setting.as_option()
                && let Some(new_name) = &act.name
            {
                let new_name = new_name.clone();
                let bus = self.core.event_bus.clone();

                let snapshot = self.persistence_manager.get_device_snapshot();
                let old = snapshot.push_name.clone();
                let outcome = if old != new_name {
                    debug!(target: "Client/AppState", "Persisting changed push name from app state mutation");
                    Box::pin(
                        self.persistence_manager
                            .process_command(DeviceCommand::SetPushName(new_name.clone())),
                    )
                    .await;
                    bus.dispatch(Event::SelfPushNameUpdated(
                        crate::types::events::SelfPushNameUpdated::builder()
                            .from_server(true)
                            .old_name(old.clone())
                            .new_name(new_name.clone())
                            .build(),
                    ));

                    // WhatsApp Web sends presence immediately when receiving pushname
                    if old.is_empty() && !new_name.is_empty() {
                        match Box::pin(self.send_automatic_available()).await {
                            Ok(true) => {
                                debug!(target: "Client/AppState", "Sent presence after receiving initial pushname from app state sync");
                            }
                            Ok(false) => {}
                            Err(e) => {
                                warn!(target: "Client/AppState", "Failed to send presence after pushname sync: {e:?}");
                            }
                        }
                    }
                    AppStateDispatchOutcome::Event("SelfPushNameUpdated")
                } else {
                    debug!(target: "Client/AppState", "Push name mutation received but name unchanged");
                    // No event dispatched, nothing persisted: a no-op. `Event`
                    // would report a `SelfPushNameUpdated` that never existed;
                    // `Skipped` says exactly what happened.
                    AppStateDispatchOutcome::Skipped("unchanged-push-name")
                };
                // `report` borrows `m` while the outcome is already owned;
                // hoist the return out of the `if let` so the borrow ends first.
                let owned = outcome;
                return report("push_name", m, owned, effect_detail);
            } else {
                // Warned once centrally by `report` (Malformed authority).
                AppStateDispatchOutcome::Malformed("SelfPushNameUpdated")
            };
            return report("push_name", m, outcome, effect_detail);
        }

        report("none", m, AppStateDispatchOutcome::Unclaimed, effect_detail)
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.appstate.clean_dirty", level = "debug", skip_all, fields(bit = ?bit), err(Debug)))]
    pub async fn clean_dirty_bits(
        &self,
        bit: wacore::iq::dirty::DirtyBit,
    ) -> Result<(), crate::request::IqError> {
        self.clean_dirty_bits_batch(vec![bit]).await
    }

    /// Clear every bit in one dirty IQ, preserving each type/timestamp pair.
    ///
    /// The `<ib>` handler collects the markers of one bulletin and cleans
    /// them together, as WA Web's `WAWebClearDirtyBitsJob` sends one IQ for
    /// the whole list. An empty batch sends nothing, matching that job's
    /// early return, instead of an IQ with no clean children.
    pub(crate) async fn clean_dirty_bits_batch(
        &self,
        bits: Vec<wacore::iq::dirty::DirtyBit>,
    ) -> Result<(), crate::request::IqError> {
        use wacore::iq::dirty::CleanDirtyBitsSpec;

        if bits.is_empty() {
            return Ok(());
        }
        let spec = CleanDirtyBitsSpec::multiple(bits);
        self.execute(spec).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "mobile-core")]
    #[test]
    fn app_state_preserves_mobile_session_error_source() {
        let error = AppStateSyncFailure::from(wacore::mobile::MobileSessionError::InvalidDevice);
        assert!(
            crate::ErrorChainExt::sources(&error)
                .any(|source| source.is::<wacore::mobile::MobileSessionError>())
        );
    }

    #[test]
    fn external_blob_resolution_preserves_bytes_and_missing_path_errors() {
        let blobs = HashMap::from([(
            "/snapshot".into(),
            Ok(bytes::Bytes::from_static(b"snapshot")),
        )]);
        let resolve = external_blob_resolver(&blobs);
        let mut reference = wa::ExternalBlobReference::default();
        assert_eq!(
            resolve(&reference).unwrap_err().to_string(),
            "external blob has no directPath"
        );
        reference.direct_path = Some("/missing".into());
        assert_eq!(
            resolve(&reference).unwrap_err().to_string(),
            "external blob not pre-downloaded: /missing"
        );
        reference.direct_path = Some("/snapshot".into());
        let resolved = resolve(&reference).unwrap();
        assert_eq!(resolved, *blobs["/snapshot"].as_ref().unwrap());
        assert_eq!(
            resolved.as_ptr(),
            blobs["/snapshot"].as_ref().unwrap().as_ptr()
        );
    }

    fn empty_recovery(collection: &str, version: u64) -> wa::SyncdSnapshotRecovery {
        let mut recovery = wa::SyncdSnapshotRecovery::default();
        recovery.collection_name = Some(collection.to_string());
        let mut synced = wa::SyncdVersion::default();
        synced.version = Some(version);
        recovery.version = waproto::protobuf::MessageField::some(synced);
        recovery.collection_lthash = Some(vec![0x5A; 128]);
        recovery
    }

    /// The phone answers whenever it answers, and the connection that asked
    /// is often gone by then: the answer is the account's, so it is applied
    /// under whatever connection is current, and the ask it settled is spent.
    #[tokio::test]
    async fn recovery_from_an_older_request_generation_is_applied_under_the_current_one() {
        let client =
            crate::test_utils::create_test_client_with_name("older-generation-recovery").await;
        client
            .persistence_manager
            .backend()
            .set_version(
                "regular_low",
                wacore::appstate::hash::HashState {
                    version: 7,
                    bootstrapped: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let generation = client.connection_generation.load(Ordering::Acquire);
        let proc = client.get_app_state_processor();
        assert!(
            proc.mark_recovery_requested_on_generation("regular_low", generation)
                .await
        );
        proc.note_recovery_request_id("regular_low", "old-request")
            .await;
        client.set_generation_for_test(generation + 1, Ordering::Release);
        assert!(
            proc.claim_recovery_request_by_id("old-request")
                .await
                .is_some()
        );
        client
            .apply_recovered_collection(
                "regular_low",
                Some("old-request"),
                empty_recovery("regular_low", 8),
            )
            .await;
        let stored = client
            .persistence_manager
            .backend()
            .get_version("regular_low")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.version, 8);
        assert_eq!(stored.hash, [0x5A; 128]);
        assert!(!proc.has_recovery_request("regular_low").await);
        assert!(
            proc.mark_recovery_requested_on_generation("regular_low", generation + 1)
                .await,
            "an applied answer does not suppress the next ask"
        );
    }

    /// The block list is never asked for, and a reply no longer has to match
    /// an ask to be applied, so the apply refuses it on its own.
    #[tokio::test]
    async fn a_recovery_of_the_block_list_is_never_applied() {
        let client = crate::test_utils::create_test_client_with_name("block-list-recovery").await;
        client
            .apply_recovered_collection("critical_block", None, empty_recovery("critical_block", 8))
            .await;
        assert!(
            client
                .persistence_manager
                .backend()
                .get_version("critical_block")
                .await
                .unwrap()
                .is_none_or(|state| state.version == 0)
        );
    }

    /// A recovery writes a collection's rows but fetches nothing, so a
    /// background sync that finds one holding the collection waits for it and
    /// then reserves it, rather than standing down as covered and filing it
    /// as skipped.
    #[tokio::test]
    async fn a_background_sync_waits_behind_a_recovery_instead_of_skipping_it() {
        let client = crate::test_utils::create_test_client_with_name("sync-behind-recovery").await;
        let recovery = client
            .app_state_syncing
            .begin(WAPatchName::RegularLow, RECOVERY_HOLDER)
            .await;
        let syncing = Arc::clone(&client);
        let sync = tokio::spawn(async move {
            let scope = syncing.sync_scope(None);
            syncing
                .sync_collections_batched(vec![WAPatchName::RegularLow], scope)
                .await
        });
        crate::test_utils::wait_for_notifier_listeners(&client.app_state_syncing.released, 1).await;
        assert!(!sync.is_finished(), "the sync waits behind the recovery");

        drop(recovery);
        crate::test_utils::poll_until("the sync to take the collection", || {
            client.app_state_syncing.is_held(WAPatchName::RegularLow) || sync.is_finished()
        })
        .await;
        if !sync.is_finished() {
            sync.abort();
            return;
        }
        if let Ok(outcome) = sync.await.expect("the sync task") {
            assert!(
                outcome.skipped.is_empty(),
                "a recovery is not an equivalent sync: {:?}",
                outcome.skipped
            );
        }
    }

    /// JID redaction keeps routing answerable without leaking accounts:
    /// a value that parses as a JID with a known server redacts to
    /// `…@server` regardless of user length — even 8 retained digits of an
    /// 11-digit number leave ~1,000 candidates — while anything else
    /// fingerprints whole instead of leaking a suffix verbatim. The
    /// `"0"` participant sentinel passes through: it means "no
    /// participant", not an identifier.
    #[test]
    fn redact_jid_or_fingerprint_masks_every_jid_shape() {
        assert_eq!(
            redact_jid_or_fingerprint("5511999990042@s.whatsapp.net"),
            "…@s.whatsapp.net"
        );
        assert_eq!(
            redact_jid_or_fingerprint("120363000000000042@g.us"),
            "…@g.us"
        );
        // Short users mask whole: length is no evidence of "not an
        // account", and index strings are unvalidated wire text.
        assert_eq!(
            redact_jid_or_fingerprint("1@s.whatsapp.net"),
            "…@s.whatsapp.net"
        );
        assert_eq!(
            redact_jid_or_fingerprint("42@s.whatsapp.net"),
            "…@s.whatsapp.net"
        );
        assert_eq!(redact_jid_or_fingerprint("12345678@g.us"), "…@g.us");
        // LID and other known servers redact the same way.
        assert_eq!(redact_jid_or_fingerprint("1234567890123456@lid"), "…@lid");
        // An unknown server is not a JID at all: fingerprint whole instead
        // of leaking the suffix verbatim.
        assert_eq!(
            redact_jid_or_fingerprint("x@CUSTOMER_INTERNAL_ID_42"),
            fingerprint_id("x@CUSTOMER_INTERNAL_ID_42")
        );
        // Malformed values (no JID shape) fingerprint, never leak verbatim.
        assert_eq!(
            redact_jid_or_fingerprint("qr-id-1"),
            fingerprint_id("qr-id-1")
        );
        assert_eq!(redact_jid_or_fingerprint("0"), "0");
    }

    /// Parsing — not `contains('@')` — is the trust boundary, and it must
    /// be character-safe for any (unvalidated, JSON-decoded) input: a
    /// multibyte user can never land a byte slice inside a code point, and
    /// a control character smuggled into either half can neither forge log
    /// lines nor emit escapes.
    #[test]
    fn redact_jid_or_fingerprint_never_panics_or_forges() {
        let redacted = redact_jid_or_fingerprint("a\u{1F600}foooooooo@s.whatsapp.net");
        assert_eq!(redacted, "…@s.whatsapp.net");
        assert_eq!(
            redact_jid_or_fingerprint("\u{00E9}b@s.whatsapp.net"),
            "…@s.whatsapp.net"
        );
        for c in ['\n', '\u{85}', '\u{2028}', '\u{202E}'] {
            // A control char anywhere in the value must not survive into
            // the line — either the value redacts to a fixed server that
            // cannot carry it, or it fingerprints whole.
            for value in [
                format!("user{c}name@s.whatsapp.net"),
                format!("user@s.whatsapp.net{c}FORGED"),
                format!("{c}@s.whatsapp.net"),
            ] {
                let redacted = redact_jid_or_fingerprint(&value);
                assert!(!redacted.contains(c), "{value:?} leaked {c:?}");
            }
        }
    }

    /// TRACE must carry the redacted projection, never `m.index` verbatim:
    /// the tail of `star` / `deleteMessageForMe` / `label_message` indexes can
    /// hold chat JIDs, message ids and participant JIDs.
    ///
    /// Fingerprints are HMAC-SHA256 prefixes under a per-process random
    /// key: nothing of the input leaks — not even for short ids — while the
    /// same id stays correlatable across lines within this process.
    #[test]
    fn fingerprint_id_masks_short_and_long_ids_stably() {
        // Keyed by a process-local secret: stable within this run (so lines
        // correlate), meaningless across runs (so offline enumeration of
        // low-entropy ids buys nothing). Assert shape + stability + masking,
        // never a fixed digest — the key is random per process.
        // `xyz` is short and cannot occur in the hex digest by chance; a
        // probe made of hex digits (such as `abc`) would, now and then.
        for id in ["MSGID123", "call-42", "xyz"] {
            let fp = fingerprint_id(id);
            assert!(fp.starts_with("id#"), "{id} fingerprints, got {fp}");
            assert_eq!(fp.len(), 3 + 16);
            assert!(!fp.contains(id));
        }
        // Stable within the process; distinct inputs diverge (including the
        // old head/tail-collision pair, which a prefix scheme conflated).
        assert_eq!(fingerprint_id("xyz"), fingerprint_id("xyz"));
        assert_ne!(
            fingerprint_id("ABCD1111WXYZ"),
            fingerprint_id("ABCD2222WXYZ")
        );
        // No byte of the input survives, whatever its length or charset.
        for id in ["MSGID123", "3EB0284A7C9112345678", "a\u{1F600}bcdefghij"] {
            let fp = fingerprint_id(id);
            assert!(!fp.contains(id));
            assert!(fp.starts_with("id#"));
        }
    }

    #[test]
    fn redacted_index_redacts_every_jid_shaped_element() {
        use crate::appstate_sync::Mutation;

        let msg_id = "3EB0284A7C9112345678";
        let m = Mutation {
            index: vec![
                "star".to_string(),
                "120363000000000042@g.us".to_string(),
                msg_id.to_string(),
                "1".to_string(),
                "5511999990042@s.whatsapp.net".to_string(),
            ],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: None,
        };
        let redacted = redacted_index(&m, AppStateDispatchOutcome::Event("StarUpdate"));
        assert_eq!(
            redacted,
            vec![
                "star".to_string(),
                "…@g.us".to_string(),
                format!("msg={}", fingerprint_id(msg_id)),
                "from_me=1".to_string(),
                "…@s.whatsapp.net".to_string(),
            ]
        );
        // No verbatim account or message id survives the projection.
        for element in &redacted {
            assert!(!element.contains("120363000000000042"));
            assert!(!element.contains("5511999990042"));
            assert!(!element.contains(msg_id));
        }
    }

    /// Single-char opaque values fingerprint too: the length of the value
    /// Only declared `from_me`/`writer_flag` slots pass through.
    #[test]
    fn redacted_index_fingerprints_single_char_ids() {
        use crate::appstate_sync::Mutation;

        for (command, index) in [
            (
                "star",
                vec!["star", "120363000000000042@g.us", "X", "1", "0"],
            ),
            (
                "call_log",
                vec!["call_log", "5511999990042@s.whatsapp.net", "A", "0"],
            ),
        ] {
            let m = Mutation {
                index: index.into_iter().map(str::to_string).collect(),
                operation: wa::syncd_mutation::SyncdOperation::SET,
                action_value: None,
            };
            let redacted = redacted_index(&m, AppStateDispatchOutcome::Event("test"));
            assert!(
                redacted[2].starts_with("msg=id#") || redacted[2].starts_with("call=id#"),
                "{command}: single-char id must fingerprint, got {}",
                redacted[2]
            );
            assert!(!redacted[2].ends_with("=X") && !redacted[2].ends_with("=A"));
        }
        // …while the real flags still pass through untouched.
        let flags = Mutation {
            index: vec![
                "star".to_string(),
                "120363000000000042@g.us".to_string(),
                "3EB0284A7C9112345678".to_string(),
                "1".to_string(),
                "0".to_string(),
            ],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: None,
        };
        let redacted = redacted_index(&flags, AppStateDispatchOutcome::Event("StarUpdate"));
        assert_eq!(redacted[3], "from_me=1");
        // The `"0"` participant sentinel means "no participant" and
        // passes through untouched.
        assert_eq!(redacted[4], "0");
    }

    /// A malformed index with tens of thousands of elements must not turn
    /// the TRACE record into a memory/CPU amplification vector: the
    /// projection shows [`MAX_LOG_INDEX_PARTS`]-worth of positions (here
    /// via the 8-part cap) plus an explicit tail count.
    #[test]
    fn redacted_index_caps_huge_indexes() {
        use crate::appstate_sync::Mutation;

        let mut index = vec!["star".to_string(), "120363000000000042@g.us".to_string()];
        index.extend((0..50_000).map(|i| format!("pad-{i}")));
        let m = Mutation {
            index,
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: None,
        };
        let redacted = redacted_index(&m, AppStateDispatchOutcome::Event("StarUpdate"));
        // Verb + 8 parts + tail count.
        assert_eq!(redacted.len(), 10);
        assert_eq!(redacted[1], "…@g.us");
        assert!(redacted.last().is_some_and(|t| t.starts_with("… +")));
        for element in &redacted {
            assert!(!element.contains("pad-"));
        }
    }

    /// `call_log`'s fourth element is a writer flag with disputed meaning
    /// (see `call_log.rs`): TRACE reports it as `writer_flag=`, asserting
    /// the wire value without claiming the semantics.
    #[test]
    fn redacted_index_reports_call_log_writer_flag() {
        use crate::appstate_sync::Mutation;

        let call_id = "3EB0284A7C9112345678";
        let m = Mutation {
            index: vec![
                "call_log".to_string(),
                "5511999990042@s.whatsapp.net".to_string(),
                call_id.to_string(),
                "0".to_string(),
            ],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: None,
        };
        assert_eq!(
            redacted_index(&m, AppStateDispatchOutcome::Event("CallLogSync")),
            vec![
                "call_log".to_string(),
                "…@s.whatsapp.net".to_string(),
                format!("call={}", fingerprint_id(call_id)),
                "writer_flag=0".to_string(),
            ]
        );
    }

    /// `deleteChat`/`clearChat` carry their destructive flags in the index
    /// tail, so TRACE must name them: `delete_media=1` instead of a bare
    /// `id#…` (the old `&[Jid]` shape left `"1"` to the JID-or-fingerprint
    /// fallback, which reads `false`/`true` as `"0"`/`id#…` — backwards).
    /// Labeled `"0"`/`"1"` flags (`from_me`, `writer_flag`) render labeled
    /// too; anything else in a flag slot is opaque wire data and
    /// fingerprints.
    #[test]
    fn redacted_index_names_delete_and_clear_flags() {
        use crate::appstate_sync::Mutation;

        let m = Mutation {
            index: vec![
                "deleteChat".to_string(),
                "120363000000000042@g.us".to_string(),
                "1".to_string(),
            ],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: None,
        };
        assert_eq!(
            redacted_index(&m, AppStateDispatchOutcome::Event("DeleteChatUpdate")),
            vec![
                "deleteChat".to_string(),
                "…@g.us".to_string(),
                "delete_media=1".to_string(),
            ]
        );
        let m = Mutation {
            index: vec![
                "clearChat".to_string(),
                "120363000000000042@g.us".to_string(),
                "0".to_string(),
                "1".to_string(),
            ],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: None,
        };
        assert_eq!(
            redacted_index(&m, AppStateDispatchOutcome::Event("ClearChatUpdate")),
            vec![
                "clearChat".to_string(),
                "…@g.us".to_string(),
                "delete_starred=0".to_string(),
                "delete_media=1".to_string(),
            ]
        );
    }

    /// Unknown commands: verb renders as `unknown=id#…`.
    #[test]
    fn redacted_index_is_conservative_on_unknown_commands() {
        use crate::appstate_sync::Mutation;

        let opaque = "CUSTOMER_INTERNAL_ID_42";
        for index in [
            vec![
                "some_new_whatsapp_action".to_string(),
                "120363000000000042@g.us".to_string(),
                "3EB0284A7C9112345678".to_string(),
            ],
            vec!["some_new_whatsapp_action".to_string(), opaque.to_string()],
        ] {
            let m = Mutation {
                index,
                operation: wa::syncd_mutation::SyncdOperation::SET,
                action_value: None,
            };
            let redacted = redacted_index(&m, AppStateDispatchOutcome::Unclaimed);
            for element in redacted.iter().skip(1) {
                assert!(!element.contains("120363000000000042"));
                assert!(!element.contains("3EB0284A7C9112345678"));
                assert!(!element.contains(opaque));
            }
        }
        // The JID case keeps its redaction; the opaque case fingerprints.
        let jid_case = Mutation {
            index: vec![
                "some_new_whatsapp_action".to_string(),
                "120363000000000042@g.us".to_string(),
            ],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: None,
        };
        assert_eq!(
            redacted_index(&jid_case, AppStateDispatchOutcome::Unclaimed)[1],
            "…@g.us"
        );
        let opaque_case = Mutation {
            index: vec!["some_new_whatsapp_action".to_string(), opaque.to_string()],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: None,
        };
        assert_eq!(
            redacted_index(&opaque_case, AppStateDispatchOutcome::Unclaimed)[1],
            fingerprint_id(opaque)
        );
        // The verb never renders verbatim: a JID or message id smuggled
        // into `index[0]` becomes `unknown=id#…`.
        let smuggled = Mutation {
            index: vec!["5511999999999@s.whatsapp.net".to_string()],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: None,
        };
        let verb = &redacted_index(&smuggled, AppStateDispatchOutcome::Unclaimed)[0];
        assert!(
            verb.starts_with("unknown=id#"),
            "smuggled verb must fingerprint, got {verb}"
        );
        assert!(!verb.contains("5511999999999"));
    }

    /// `label_message` carries the full message-key tail (`from_me`,
    /// `participant`) after the label/chat/msg triple: `from_me` is a
    /// declared flag rendering `from_me=1` (never a fingerprint), the
    /// participant redacts as a JID with the `"0"` sentinel passing
    /// through — the same positions star already models.
    #[test]
    fn redacted_index_models_label_message_tail() {
        use crate::appstate_sync::Mutation;

        let m = Mutation {
            index: vec![
                "label_message".to_string(),
                "5".to_string(),
                "120363000000000042@g.us".to_string(),
                "3EB0284A7C9112345678".to_string(),
                "1".to_string(),
                "5511999990042@s.whatsapp.net".to_string(),
            ],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: None,
        };
        let msg_id = "3EB0284A7C9112345678";
        assert_eq!(
            redacted_index(
                &m,
                AppStateDispatchOutcome::Event("MessageLabelAssociationUpdate")
            ),
            vec![
                "label_message".to_string(),
                format!("label={}", fingerprint_id("5")),
                "…@g.us".to_string(),
                format!("msg={}", fingerprint_id(msg_id)),
                "from_me=1".to_string(),
                "…@s.whatsapp.net".to_string(),
            ]
        );
        // The `"0"` absent-participant sentinel passes through bare.
        let mut absent = m.clone();
        absent.index[5] = "0".to_string();
        assert_eq!(
            redacted_index(&absent, AppStateDispatchOutcome::Event("test"))[5],
            "0"
        );
    }

    /// The line renders `cursor=`, not `@`: the version is the page end
    /// cursor (snapshot + patches concatenate), never each mutation's birth
    /// version — per-patch `Decoded … vN` lines keep that granularity.
    #[test]
    fn mutation_line_names_the_page_end_cursor() {
        let cursor = MutationLine {
            collection: WAPatchName::RegularLow,
            version: 365,
            position: 1,
            total: 20,
        };
        let rendered = format!(
            "{:?} cursor={} [{}/{}]",
            cursor.collection, cursor.version, cursor.position, cursor.total
        );
        assert_eq!(rendered, "RegularLow cursor=365 [1/20]");
    }

    /// Dispatched and not-dispatched must read differently: a malformed
    /// `archive` (known command, payload absent) renders `ArchiveUpdate
    /// (malformed: no event)`, never the bare event name a success produces.
    #[test]
    fn outcome_effect_distinguishes_malformed_from_applied() {
        assert_eq!(
            AppStateDispatchOutcome::Event("ArchiveUpdate")
                .effect()
                .as_ref(),
            "ArchiveUpdate"
        );
        assert_eq!(
            AppStateDispatchOutcome::Malformed("ArchiveUpdate")
                .effect()
                .as_ref(),
            "ArchiveUpdate (malformed: no event)"
        );
        assert_eq!(
            AppStateDispatchOutcome::Skipped("empty-salt")
                .effect()
                .as_ref(),
            "empty-salt (skipped: no event)"
        );
        assert_eq!(
            AppStateDispatchOutcome::Unclaimed.effect().as_ref(),
            "unclaimed"
        );
    }

    /// `mutation_effect_detail` projects booleans/counters only: archived,
    /// pinned, mute-until, read, starred, locked. Contact names, push names,
    /// quick-reply text, salts and full action values must never appear.
    #[test]
    fn mutation_effect_detail_reports_scalars_not_payloads() {
        use crate::appstate_sync::Mutation;

        let scalar = |index: &[&str], value: wa::SyncActionValue| Mutation {
            index: index.iter().map(|s| s.to_string()).collect(),
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: Some(value),
        };
        let archived = scalar(&["archive", "120363000000000042@g.us"], {
            let mut proto = wa::SyncActionValue::default();
            proto.archive_chat_action = waproto::protobuf::MessageField::some({
                let mut proto = wa::sync_action_value::ArchiveChatAction::default();
                proto.archived = Some(true);
                proto
            });
            proto
        });
        assert_eq!(
            mutation_effect_detail(&archived),
            Some(MutationEffectDetail::Bool("archived", true))
        );

        let muted = scalar(&["mute", "5511999990042@s.whatsapp.net"], {
            let mut proto = wa::SyncActionValue::default();
            proto.mute_action = waproto::protobuf::MessageField::some({
                let mut proto = wa::sync_action_value::MuteAction::default();
                proto.muted = Some(true);
                proto.mute_end_timestamp = Some(1_789_834_000_000);
                proto
            });
            proto
        });
        assert_eq!(
            mutation_effect_detail(&muted),
            Some(MutationEffectDetail::BoolUntil(
                "muted",
                true,
                1_789_834_000_000
            ))
        );
        // The enum renders at the log site, with no intermediate `String`.
        let mut rendered = String::new();
        mutation_effect_detail(&archived)
            .expect("archived detail")
            .render(&mut rendered);
        assert_eq!(rendered, "archived=true");
        rendered.clear();
        mutation_effect_detail(&muted)
            .expect("mute detail")
            .render(&mut rendered);
        assert_eq!(rendered, "muted=true until=1789834000000");

        // Contact carries names: the detail is None, so the log line shows the
        // redacted target and the event name but no PII.
        let contact = scalar(&["contact", "5511999990042@s.whatsapp.net"], {
            let mut proto = wa::SyncActionValue::default();
            proto.contact_action = waproto::protobuf::MessageField::some({
                let mut proto = wa::sync_action_value::ContactAction::default();
                proto.full_name = Some("Alex Doe".to_string());
                proto.first_name = Some("Alex".to_string());
                proto
            });
            proto
        });
        assert_eq!(mutation_effect_detail(&contact), None);
        assert_eq!(
            mutation_target(&contact),
            Some("target=…@s.whatsapp.net".to_string())
        );

        // Unknown commands and missing payloads have no scalar to report.
        let unknown = scalar(
            &["some_new_whatsapp_action"],
            wa::SyncActionValue::default(),
        );
        assert_eq!(mutation_effect_detail(&unknown), None);
    }

    /// `deleteChat`/`clearChat` answer "what was actually deleted" on the
    /// DEBUG line: the flags live in the index tail (same defaults as
    /// dispatch), not the proto. Missing elements keep the dispatch
    /// defaults (`deleteChat` media defaults true, `clearChat` both false).
    ///
    /// The split-dispatch contract behind this: `event_full_sync=false` +
    /// `log_full_sync=true` (the 409 snapshot-absorb combination) must keep
    /// `ArchiveUpdate.from_full_sync == false` — logging volume never
    /// rewrites event provenance. Covered by
    /// `snapshot_conflict_logging_does_not_change_event_full_sync_provenance`
    /// at the bottom of this module, which drives
    /// `dispatch_app_state_mutation_inner` directly.
    #[test]
    fn mutation_effect_detail_reports_delete_and_clear_flags() {
        use crate::appstate_sync::Mutation;

        let scalar = |index: &[&str], value: wa::SyncActionValue| Mutation {
            index: index.iter().map(|s| s.to_string()).collect(),
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: Some(value),
        };
        let delete_chat = || {
            let mut proto = wa::SyncActionValue::default();
            proto.delete_chat_action = waproto::protobuf::MessageField::some(
                wa::sync_action_value::DeleteChatAction::default(),
            );
            proto
        };
        let clear_chat = || {
            let mut proto = wa::SyncActionValue::default();
            proto.clear_chat_action = waproto::protobuf::MessageField::some(
                wa::sync_action_value::ClearChatAction::default(),
            );
            proto
        };
        assert_eq!(
            mutation_effect_detail(&scalar(
                &["deleteChat", "120363000000000042@g.us", "1"],
                delete_chat()
            )),
            Some(MutationEffectDetail::Bool("delete_media", true))
        );
        assert_eq!(
            mutation_effect_detail(&scalar(
                &["deleteChat", "120363000000000042@g.us", "0"],
                delete_chat()
            )),
            Some(MutationEffectDetail::Bool("delete_media", false))
        );
        assert_eq!(
            mutation_effect_detail(&scalar(
                &["clearChat", "120363000000000042@g.us", "0", "1"],
                clear_chat()
            )),
            Some(MutationEffectDetail::TwoBools(
                "delete_starred",
                false,
                "delete_media",
                true
            ))
        );
        let mut rendered = String::new();
        mutation_effect_detail(&scalar(
            &["clearChat", "120363000000000042@g.us", "1", "1"],
            clear_chat(),
        ))
        .expect("clear detail")
        .render(&mut rendered);
        assert_eq!(rendered, "delete_starred=true delete_media=true");
        // Absent payload means no scalar, even with flags present.
        assert_eq!(
            mutation_effect_detail(&scalar(
                &["deleteChat", "120363000000000042@g.us", "1"],
                wa::SyncActionValue::default()
            )),
            None
        );
    }

    /// A note's id is fingerprinted and its text and chat never reach the
    /// log; only the `deleted` flag is surfaced.
    #[test]
    fn note_edit_logs_only_a_fingerprinted_id_and_the_deleted_flag() {
        use crate::appstate_sync::Mutation;

        let note_id = "1700000000000";
        let mutation = Mutation {
            index: vec!["note_edit".to_string(), note_id.to_string()],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: Some({
                let mut proto = wa::SyncActionValue::default();
                proto.note_edit_action = waproto::protobuf::MessageField::some({
                    let mut proto = wa::sync_action_value::NoteEditAction::default();
                    proto.deleted = Some(true);
                    proto.chat_jid = Some("15550000001@s.whatsapp.net".to_string());
                    proto.unstructured_content = Some("private text".to_string());
                    proto
                });
                proto
            }),
        };
        assert_eq!(
            mutation_target(&mutation),
            Some(format!("id={}", fingerprint_id(note_id)))
        );
        assert_eq!(
            mutation_effect_detail(&mutation),
            Some(MutationEffectDetail::Bool("deleted", true))
        );
    }

    /// `deleteMessageForMe.delete_media` is applied by the dispatcher from
    /// the proto (not the index tail): DEBUG must distinguish a
    /// media-preserving replay from a media-deleting one.
    #[test]
    fn mutation_effect_detail_counts_favorites_without_their_jids() {
        use crate::appstate_sync::Mutation;

        let favorites = |ids: &[&str]| Mutation {
            index: vec!["favorites".to_string()],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: Some({
                let mut proto = wa::SyncActionValue::default();
                proto.favorites_action = waproto::protobuf::MessageField::some({
                    let mut proto = wa::sync_action_value::FavoritesAction::default();
                    proto.favorites = ids
                        .iter()
                        .map(|id| {
                            let mut proto =
                                wa::sync_action_value::favorites_action::Favorite::default();
                            proto.id = Some((*id).to_string());
                            proto
                        })
                        .collect();
                    proto
                });
                proto
            }),
        };
        let detail = mutation_effect_detail(&favorites(&[
            "15550000002@s.whatsapp.net",
            "120363000000000042@g.us",
        ]));
        assert_eq!(detail, Some(MutationEffectDetail::Count("favorites", 2)));
        let mut rendered = String::new();
        detail.unwrap().render(&mut rendered);
        assert_eq!(rendered, "favorites=2");
        assert_eq!(
            mutation_effect_detail(&favorites(&[])),
            Some(MutationEffectDetail::Count("favorites", 0))
        );
    }

    #[test]
    fn mutation_effect_detail_reports_delete_for_me_media() {
        use crate::appstate_sync::Mutation;

        let scalar = |delete_media: Option<bool>| Mutation {
            index: vec![
                "deleteMessageForMe".to_string(),
                "120363000000000042@g.us".to_string(),
                "3EB0284A7C9112345678".to_string(),
                "1".to_string(),
                "0".to_string(),
            ],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: Some({
                let mut proto = wa::SyncActionValue::default();
                proto.delete_message_for_me_action = waproto::protobuf::MessageField::some({
                    let mut proto = wa::sync_action_value::DeleteMessageForMeAction::default();
                    proto.delete_media = delete_media;
                    proto
                });
                proto
            }),
        };
        assert_eq!(
            mutation_effect_detail(&scalar(Some(true))),
            Some(MutationEffectDetail::Bool("delete_media", true))
        );
        assert_eq!(
            mutation_effect_detail(&scalar(Some(false))),
            Some(MutationEffectDetail::Bool("delete_media", false))
        );
        // Omitted field reads as false, the protobuf default.
        assert_eq!(
            mutation_effect_detail(&scalar(None)),
            Some(MutationEffectDetail::Bool("delete_media", false))
        );
    }

    /// Unknown verbs fingerprint, never render. Protocol-known but
    /// unhandled verbs render verbatim so the gap stays visible.
    #[test]
    fn render_command_never_prints_unknown_verbs() {
        use AppStateDispatchOutcome::{EmptyIndex, Event, Unclaimed};

        assert_eq!(render_command("archive", Event("ArchiveUpdate")), "archive");
        assert_eq!(render_command("", Event("test")), "<no-command>");
        assert_eq!(render_command("", EmptyIndex), "<no-command>");
        assert_eq!(render_command("settings_sync", Unclaimed), "settings_sync");
        // Claimed verbs render even when hostile-looking: dispatch proved
        // the command exists, `sanitize_command` handles the controls.
        assert!(render_command("archive\nFORGED", Event("ArchiveUpdate")).starts_with("archive"));
        for hostile in [
            "5511999999999@s.whatsapp.net".to_string(),
            "CUSTOMER_SECRET_MESSAGE_ID".to_string(),
            "a".repeat(2_000_000),
        ] {
            let rendered = render_command(&hostile, Unclaimed);
            assert!(
                rendered.starts_with("unknown=id#"),
                "{hostile:?} must fingerprint, got {rendered}"
            );
            assert!(!rendered.contains(&hostile[..hostile.len().min(8)]));
        }
    }

    #[test]
    fn sanitize_command_escapes_and_bounds_hostile_verbs() {
        assert_eq!(sanitize_command("archive"), "archive");
        let forged = sanitize_command("archive\nFORGED: yes\u{1B}[2J");
        assert!(!forged.contains('\n'));
        assert!(!forged.contains('\u{1B}'));
        assert!(forged.starts_with("archive"));
        assert!(forged.contains('\u{FFFD}'));
        // The full Unicode unsafe set, not just C0 + DEL.
        for c in [
            '\u{85}', '\u{9B}', '\u{2028}', '\u{2029}', '\u{202E}', '\u{061C}', '\u{200E}',
            '\u{200F}', '\u{2067}', '\u{206A}',
        ] {
            let rendered = sanitize_command(&format!("archive{c}FORGED"));
            assert!(!rendered.contains(c), "verb must not carry {c:?}");
            assert!(rendered.contains('\u{FFFD}'));
        }
        let long = "a".repeat(200);
        let bounded = sanitize_command(&long);
        assert!(bounded.chars().count() <= 48 + 1);
        assert!(bounded.contains('…'));
        // Bounded during processing, not just in the output: a hostile
        // multi-MB verb costs O(48) output, never O(input).
        let huge = "a".repeat(2_000_000);
        let bounded = sanitize_command(&huge);
        assert!(bounded.chars().count() <= 48 + 1);
    }

    /// DEBUG targets are command-aware too: quick-reply and label ids are
    /// caller-provided free-form strings, so they fingerprint instead of
    /// printing whole; `label_jid` additionally names the affected chat,
    /// which the old `target=<label id>` rendering hid.
    #[test]
    fn mutation_target_fingerprints_caller_provided_ids() {
        use crate::appstate_sync::Mutation;

        let target_of = |index: &[&str]| {
            mutation_target(&Mutation {
                index: index.iter().map(|s| s.to_string()).collect(),
                operation: wa::syncd_mutation::SyncdOperation::SET,
                action_value: None,
            })
        };
        let qr_id = "my-quick-reply";
        assert_eq!(
            target_of(&["quick_reply", qr_id]),
            Some(format!("id={}", fingerprint_id(qr_id)))
        );
        let label = "my-label";
        assert_eq!(
            target_of(&["label_edit", label]),
            Some(format!("label={}", fingerprint_id(label)))
        );
        let chat = "120363000000000042@g.us";
        assert_eq!(
            target_of(&["label_jid", label, chat]),
            Some(format!("label={} chat=…@g.us", fingerprint_id(label)))
        );
        // JID-targeted commands keep the redacted target.
        assert_eq!(
            target_of(&["archive", chat]),
            Some("target=…@g.us".to_string())
        );
        // No verbatim caller-provided id survives any of these.
        for target in [
            target_of(&["quick_reply", qr_id]),
            target_of(&["label_edit", label]),
            target_of(&["label_jid", label, chat]),
        ] {
            let target = target.expect("target present");
            assert!(!target.contains(qr_id));
            assert!(!target.contains(label));
        }
        // A malformed chat where a JID belongs fingerprints instead of
        // leaking verbatim on the DEBUG line.
        let evil = "CUSTOMER_SECRET_VALUE";
        let target = target_of(&["label_jid", label, evil]).expect("target present");
        assert!(!target.contains(evil));
        assert!(target.contains(&fingerprint_id(evil)));
    }

    /// Neither retry scheduler may keep the client alive while it sleeps.
    ///
    /// The backoff doubles to an hour, so a strong reference held across it
    /// pins the whole graph — caches, stores, the persistence manager — and
    /// defers the `Drop` that signals shutdown, for as long after the
    /// application let go of the client. Both loops re-acquire a strong
    /// reference for the round they are about to run and release it again.
    #[tokio::test]
    async fn a_sleeping_app_state_retry_does_not_hold_the_client() {
        let client = crate::test_utils::create_test_client_with_name("appstate_retry_weak").await;
        let scope = client.sync_scope(None);
        // Let construction settle before the count is taken: a startup task
        // still holding its own clone would otherwise release it during the
        // yields below and read as this scheduler letting one go.
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        let before = Arc::strong_count(&client);

        client.schedule_app_state_task_retry(WAPatchName::RegularLow, false);
        client.schedule_app_state_retry(
            vec![WAPatchName::RegularHigh],
            scope,
            SyncSettles::JustTheCollections,
            false,
        );

        // Time is not advanced here on purpose: both tasks park in their first
        // backoff sleep, which is exactly the state being asserted about. Polled
        // rather than counted in yields, because under a loaded test host the
        // spawned tasks may not have reached their sleep after any fixed number
        // of yields; a task that held the client across its backoff would keep
        // the count above `before` for the whole (minutes-long) sleep, which the
        // poll's deadline turns into a failure. `<=` tolerates a startup task
        // releasing its own clone in the meantime.
        crate::test_utils::poll_until(
            "both retry schedulers to park in their backoff holding the client weakly",
            || Arc::strong_count(&client) <= before,
        )
        .await;
    }

    #[tokio::test]
    async fn collection_replay_reports_unknown_collection() {
        let client =
            crate::test_utils::create_test_client_with_name("appstate_replay_unknown").await;

        let error = client
            .resync_app_state_collection(WAPatchName::Unknown)
            .await
            .expect_err("unknown collection must not be replayed");

        assert!(matches!(error, AppStateError::InvalidRequest(_)));
    }

    #[tokio::test]
    async fn key_arrival_finishes_before_a_slow_fanout() {
        let client = crate::test_utils::create_test_client_with_name("appstate_slow_peer").await;
        let backend = client.persistence_manager.backend();
        let key_id = vec![7, 8, 9, 10];
        let listener = client.initial_keys_synced_notifier.listen();
        let notifier = client.initial_keys_synced_notifier.clone();
        let writer = backend.clone();
        let stored_id = key_id.clone();
        let (fanout_polled_tx, fanout_polled_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            fanout_polled_rx.await.expect("fanout must be polled");
            writer
                .set_sync_key(
                    &stored_id,
                    crate::store::traits::AppStateSyncKey {
                        key_data: vec![7; 32],
                        ..Default::default()
                    },
                )
                .await
                .expect("store recovered key");
            notifier.notify(usize::MAX);
        });

        let slow_fanout = async move {
            let _ = fanout_polled_tx.send(());
            std::future::pending::<AppStateKeyRequestSchedule>().await
        };

        let progress = client
            .await_app_state_key_request(
                &*backend,
                std::slice::from_ref(&key_id),
                wacore::time::Instant::now() + Duration::from_secs(1),
                listener,
                slow_fanout,
            )
            .await;

        assert!(matches!(progress, AppStateKeyRequestProgress::KeysReady));
    }

    #[tokio::test]
    async fn passive_key_request_fanout_is_bounded() {
        async fn peer_request(device: u16, completes: bool) -> (u16, Result<(), std::io::Error>) {
            if !completes {
                std::future::pending::<()>().await;
            }
            (device, Ok(()))
        }

        let client =
            crate::test_utils::create_test_client_with_name("appstate_fanout_timeout").await;
        let requests = futures::stream::FuturesUnordered::new();
        requests.push(peer_request(1, true));
        requests.push(peer_request(2, false));

        let delivery = tokio::time::timeout(
            Duration::from_secs(1),
            collect_app_state_key_request_results(
                &*client.runtime,
                requests,
                Duration::from_millis(20),
            ),
        )
        .await
        .expect("fanout collection must finish")
        .expect("one completed peer must preserve partial delivery");

        assert_eq!(delivery, AppStateKeyRequestDelivery::SomePeers);
    }

    #[test]
    fn empty_companion_discovery_falls_back_to_primary() {
        let primary: Jid = "5511000000000@s.whatsapp.net".parse().expect("primary jid");
        let peers = finalize_app_state_key_request_peers(Vec::new(), 7, primary.clone())
            .expect("companion fallback");
        assert_eq!(peers, vec![primary.clone()]);
        assert!(finalize_app_state_key_request_peers(Vec::new(), 0, primary).is_err());
    }

    #[test]
    fn app_state_peers_use_the_own_pn_namespace() {
        let primary = Jid::pn("5511000000000");
        let peers = finalize_app_state_key_request_peers(
            vec![
                Jid::lid_device("100000000000001", 0),
                Jid::lid_device("100000000000001", 7),
                Jid::pn_device("5511000000000", 7),
            ],
            33,
            primary.clone(),
        )
        .expect("peer devices");

        assert_eq!(peers, vec![primary, Jid::pn_device("5511000000000", 7)]);
    }

    #[tokio::test]
    async fn active_key_wait_shortens_a_passive_dedup_stamp() {
        let client = crate::test_utils::create_test_client_with_name("appstate_retry_stamp").await;
        let key_id = vec![1, 2, 3, 4];
        client.app_state_key_requests.lock().await.insert(
            key_id.clone(),
            wacore::time::Instant::now() + APP_STATE_KEY_REQUEST_DEDUP,
        );

        let started = wacore::time::Instant::now();
        let schedule = client
            .request_missing_keys_with_dedup(
                std::slice::from_ref(&key_id),
                APP_STATE_KEY_PARTIAL_RETRY,
            )
            .await;

        assert!(
            !schedule.sent,
            "an in-flight request must not be duplicated"
        );
        assert!(schedule.retry_at > started);
        assert!(
            schedule.retry_at.saturating_duration_since(started)
                <= APP_STATE_KEY_PARTIAL_RETRY + Duration::from_millis(100),
            "an active waiter must retry before the passive 24-hour deadline"
        );
        assert_eq!(
            client
                .app_state_key_requests
                .lock()
                .await
                .get(key_id.as_slice())
                .copied(),
            Some(schedule.retry_at)
        );
    }

    #[test]
    fn ordinary_key_wait_leaves_time_for_a_retry() {
        let retry = initial_app_state_key_retry(APP_STATE_KEY_REQUEST_TIMEOUT);

        assert_eq!(retry, Duration::from_secs(5));
        assert!(retry < APP_STATE_KEY_REQUEST_TIMEOUT);
        assert_eq!(
            initial_app_state_key_retry(Duration::from_secs(180)),
            APP_STATE_KEY_PARTIAL_RETRY
        );
    }
}

// ─── #1157: the app-state send path must read the server's answer ───────────
//
// `w:sync:app:state` enforces optimistic concurrency on the collection's
// `version`. A patch built against a stale base is not rejected at the IQ
// level: the IQ succeeds and the failure is reported *inside* it, as
// `<collection type="error"><error code="409"/>`, carrying the patches that
// won. WA Web reads exactly that (`WAWebSyncdResponseParser`, fn `h`) and maps
// it onto `CollectionState.Conflict{,HasMore}`; the collection then goes
// through `applyAppStateSyncResponse` like any other, and `serverSync` re-queues
// it for another round as long as pending mutations remain — so the mutation is
// re-sent on the winner's base instead of being dropped. `400`/`404` map to
// `ErrorFatal`, anything else to `ErrorRetry`.
//
// These tests pin what the send path must make of each response shape: a 409 it
// can resolve (rebuild and resend), a 409 it cannot (an error, after exhausting
// the rebuild attempts), a fatal code (an error, not retried), and a response
// carrying no collection verdict at all (accepted). Discarding the response —
// which is what made a 409 indistinguishable from success — fails all four.
#[cfg(test)]
mod send_patch_response_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use wacore_binary::node::Node;

    /// Seed the client's store with an app-state key so `build_patch` can sign,
    /// and give the collection a bootstrapped, non-zero base so the IQ carries a
    /// `version`. The base has to say it bootstrapped: `send_app_state_patch`
    /// syncs a collection that never completed one instead of building on it,
    /// and these tests are about what the send does with the server's answer to
    /// a patch, not about reaching that state.
    pub(super) async fn seed_collection(client: &Arc<Client>, collection: &str) -> Vec<u8> {
        let backend = client.persistence_manager.backend();
        let key_id = b"send-patch-key".to_vec();
        backend
            .set_sync_key(
                &key_id,
                crate::store::traits::AppStateSyncKey {
                    key_data: vec![5u8; 32],
                    ..Default::default()
                },
            )
            .await
            .expect("test backend should accept a sync key");
        backend
            .set_version(
                collection,
                wacore::appstate::hash::HashState {
                    version: 7,
                    bootstrapped: true,
                    ..Default::default()
                },
            )
            .await
            .expect("test backend should accept a version");
        key_id
    }

    /// A `<collection>` the server marks as failed, mirroring the shape
    /// `WAWebSyncdResponseParser` reads.
    pub(super) fn collection_error_result(request_id: &str, collection: &str, code: &str) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", request_id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("sync")
                .children([NodeBuilder::new("collection")
                    .attr("name", collection)
                    .attr("type", "error")
                    .children([NodeBuilder::new("error")
                        .attr("code", code)
                        .attr("text", "")
                        .build()])
                    .build()])
                .build()])
            .build()
    }

    /// A collection the server reports as clean and up to date.
    pub(super) fn empty_sync_result(request_id: &str, collection: &str) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", request_id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("sync")
                .children([NodeBuilder::new("collection")
                    .attr("name", collection)
                    .build()])
                .build()])
            .build()
    }

    /// An IQ-level failure, which `send_iq` raises. A collection-level error is
    /// bucketed into the sync outcome instead, so it is not the shape that makes
    /// a re-sync fail from the caller's point of view.
    pub(super) fn iq_error_result(request_id: &str) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", request_id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "server-error")
                .build()])
            .build()
    }

    const COLLECTION: &str = "regular_low";

    /// Answers every IQ the client writes, in order, with whatever `reply`
    /// returns for it — `Some(code)` for a `<collection type="error">`, `None`
    /// for a clean result. Runs forever: callers race it against the send, so a
    /// send that stops writing simply drops this future.
    ///
    /// `reply` is told the send-attempt number for patch IQs (0 for the
    /// re-syncs in between), which is what lets a test answer "conflict once,
    /// then accept".
    async fn serve_iqs(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        patch_attempts: &AtomicUsize,
        response_collection: &str,
        mut reply: impl FnMut(usize) -> Option<&'static str>,
    ) {
        let mut frame = 0usize;
        loop {
            let node = crate::test_utils::decode_sent_iq(transport, frame).await;
            let node = node.get().to_owned();
            let id = node
                .attrs()
                .optional_string("id")
                .expect("every IQ carries an id")
                .into_owned();
            let attempt = if node
                .get_optional_child_by_tag(&["sync", "collection", "patch"])
                .is_some()
            {
                patch_attempts.fetch_add(1, Ordering::Relaxed) + 1
            } else {
                0
            };
            // Evaluated once: `reply` is `FnMut`, so asking it twice for the same
            // frame is asking a different question.
            let verdict = reply(attempt);
            let response = match verdict {
                Some("iq-error") => iq_error_result(&id),
                Some(code) => collection_error_result(&id, response_collection, code),
                None => empty_sync_result(&id, response_collection),
            };
            // A re-sync the server answers cleanly is one that found it ahead of
            // us, so it moves the base -- which is what makes the next patch a
            // different request rather than the same one. The real
            // `process_patch_list` does this from the patches it applies; the
            // empty fixture has none, so the harness stands in for it. Without
            // this the mock says "your base is stale" and then "nothing new",
            // which no server does, and the retry it provoked was measuring an
            // impossible sequence.
            //
            // Moved before the answer on purpose. `answer_iq` releases the
            // waiter, so the sender resumes and `absorb_conflicting_patches`
            // reads the base to decide whether the recovery moved it. Bumping
            // afterwards races that read: lose it and the absorb sees the base
            // it started from, calls the recovery failed and breaks the retry
            // loop early. A real server has already moved before it answers.
            if attempt == 0 && verdict.is_none() {
                let backend = client.persistence_manager.backend();
                let current = backend
                    .get_version(COLLECTION)
                    .await
                    .expect("the test backend should be readable")
                    .unwrap_or_default();
                backend
                    .set_version(
                        COLLECTION,
                        wacore::appstate::hash::HashState {
                            version: current.version + 1,
                            ..current
                        },
                    )
                    .await
                    .expect("the test backend should accept a version");
            }
            crate::test_utils::answer_iq(client, &id, &response).await;
            frame += 1;
        }
    }

    /// Drives one `send_app_state_patch` to completion against `reply`, and
    /// reports how many patch IQs reached the wire.
    async fn send_against(
        reply: impl FnMut(usize) -> Option<&'static str>,
    ) -> (Result<(), AppStateSyncFailure>, usize) {
        send_against_collection(COLLECTION, reply).await
    }

    async fn send_against_collection(
        response_collection: &'static str,
        reply: impl FnMut(usize) -> Option<&'static str>,
    ) -> (Result<(), AppStateSyncFailure>, usize) {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        // Reachable, so the re-sync between attempts actually runs: an
        // unreachable client defers it and reports Ok, which hides whether the
        // collection was recovered at all.
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        seed_collection(&client, COLLECTION).await;

        let mut send = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .send_app_state_patch(COLLECTION, vec![wa::SyncdMutation::default()])
                    .await
            })
        };

        let patch_attempts = AtomicUsize::new(0);
        let server = serve_iqs(
            &client,
            &transport,
            &patch_attempts,
            response_collection,
            reply,
        );
        futures::pin_mut!(server);
        let result = futures::select! {
            result = (&mut send).fuse() => result.expect("the send task should not panic"),
            () = server.as_mut().fuse() => unreachable!("the responder never completes"),
        };

        (result, patch_attempts.load(Ordering::Relaxed))
    }

    #[tokio::test]
    async fn response_for_a_different_collection_is_rejected() {
        for error in [None, Some("409")] {
            let (result, patches) = send_against_collection("regular_high", move |_| error).await;
            assert!(
                result.is_err(),
                "a response for another collection must not accept or absorb this send"
            );
            assert_eq!(
                patches, 1,
                "a mismatched response must fail before retrying the mutation"
            );
        }
    }

    /// A 409 means the patch was built on a stale base and did NOT land. A
    /// server that keeps rejecting must end as an error, never as success — a
    /// `markChatAsRead` that silently lost must not be reported as done.
    ///
    /// The re-sync between attempts is answered cleanly here, so each rebuild
    /// starts from a base that may have moved and the attempts are worth
    /// spending. When the re-sync fails, is deferred, or is refused, see the
    /// three `a_conflict_whose_resync_*` tests — those stop at the first attempt.
    #[tokio::test]
    async fn unresolvable_conflict_is_not_reported_as_success() {
        // attempt 0 is the re-sync between patches; only the patches conflict.
        let (result, patches) =
            send_against(|attempt| if attempt == 0 { None } else { Some("409") }).await;
        assert!(
            result.is_err(),
            "a 409 conflict means the mutation was dropped; reporting Ok hides the loss"
        );
        assert_eq!(
            patches, APP_STATE_PATCH_SEND_ATTEMPTS,
            "the send must exhaust its rebuild attempts before giving up"
        );
    }

    /// Production symptom: `regular_low` sat at v0 because its sync never
    /// landed, and a `markChatAsRead` was still built on it. A patch over an
    /// empty ltHash against a server at v61 is refused by construction, not by a
    /// race, and that refusal is what drags the send into the rebuild loop.
    ///
    /// WA Web holds those mutations back instead
    /// (`pendingCollectionsInBootstrap`, "skipping N collections in sync iq
    /// patch because initial full sync is incomplete").
    #[tokio::test]
    async fn a_collection_that_never_synced_is_synced_before_it_is_patched() {
        // Deliberately no version: the collection has never synced, which is
        // (0, all-zero ltHash).
        let (result, first_iq_carried_a_patch, patch_attempts) =
            send_after_an_empty_sync(None).await;

        result.expect("the bootstrap sync lifts the collection out of never-synced");
        assert!(
            !first_iq_carried_a_patch,
            "the first thing on the wire must be the bootstrap sync, not a patch built \
             on an empty ltHash"
        );
        assert!(
            patch_attempts >= 1,
            "once the collection has a record the patch is legitimate and must be sent"
        );
    }

    /// Production symptom: an upgrade reset the flag on every stored
    /// collection, and every chat action after it was refused with "its
    /// bootstrap has not completed". The guard's sync found the collection
    /// already at the head, applied nothing, and so recorded nothing -- on
    /// every attempt, since only an incoming patch would have set the flag
    /// and a quiet collection never gets one.
    #[tokio::test]
    async fn an_unmarked_baseline_at_the_head_is_patched_after_one_sync() {
        let (result, first_iq_carried_a_patch, patch_attempts) =
            send_after_an_empty_sync(Some(wacore::appstate::hash::HashState {
                version: 1399,
                bootstrapped: false,
                ..Default::default()
            }))
            .await;

        result.expect("a sync that finds the head completes the bootstrap");
        assert!(
            !first_iq_carried_a_patch,
            "a base that never recorded finishing its bootstrap is synced first"
        );
        assert!(
            patch_attempts >= 1,
            "the sync proved the base is at the head, so the patch must be sent"
        );
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_app_state_profiles_choose_bootstrap_and_wire_namespace_explicitly() {
        for (policy, first_is_patch, namespace) in [
            (
                crate::MobileAppStatePolicy::AuthoritativeZapo,
                true,
                Some("3"),
            ),
            (crate::MobileAppStatePolicy::SnapshotCompatible, false, None),
        ] {
            let (client, transport) =
                crate::test_utils::create_primary_iq_test_client_with_app_state_policy(
                    crate::test_utils::primary_test_backend(),
                    Some(policy),
                )
                .await;
            let (result, first, patches) = send_named_after_an_empty_sync_with_client(
                wacore::appstate::schemas::SETTING_PUSH_NAME
                    .collection
                    .as_str(),
                None,
                client,
                transport,
                namespace,
                true,
            )
            .await;
            result.expect("selected primary policy must complete shared patch path");
            assert_eq!(first, first_is_patch);
            assert_eq!(patches, 1);
        }
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_single_and_batched_sync_use_selected_snapshot_policy() {
        for (policy, namespace, snapshot) in [
            (
                crate::MobileAppStatePolicy::AuthoritativeZapo,
                Some("3"),
                "false",
            ),
            (
                crate::MobileAppStatePolicy::SnapshotCompatible,
                None,
                "true",
            ),
        ] {
            for batched in [false, true] {
                let (client, transport) =
                    crate::test_utils::create_primary_iq_test_client_with_app_state_policy(
                        crate::test_utils::primary_test_backend(),
                        Some(policy),
                    )
                    .await;
                client.set_logged_in_for_test(true, Ordering::Relaxed);
                client.authenticated_generation.store(
                    client.connection_generation.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                let backend = client.persistence_manager.backend();
                let key_id = b"primary-incoming-patch";
                backend
                    .set_sync_key(
                        key_id,
                        crate::store::traits::AppStateSyncKey {
                            key_data: vec![5; 32],
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                client
                    .persistence_manager
                    .process_command(DeviceCommand::SetPushName("Before patch".into()))
                    .await;
                let mut value = wa::SyncActionValue::default();
                value.push_name_setting.get_or_insert_default().name = Some("Primary patch".into());
                value.timestamp = Some(1_700_000_000_000);
                let keys = wacore::appstate::keys::expand_app_state_keys(&[5; 32]);
                let (mutation, _) = wacore::appstate::encode::encode_record(
                    wa::syncd_mutation::SyncdOperation::Set,
                    b"[\"setting_pushName\"]",
                    &value,
                    &keys,
                    key_id,
                    &[7; 16],
                    1,
                );
                let (patch, base) = client
                    .get_app_state_processor()
                    .build_patch(WAPatchName::CriticalBlock.as_str(), vec![mutation])
                    .await
                    .unwrap();
                assert_eq!(base, 0);
                let mut patch = waproto::codec::syncd_patch_decode(&patch).unwrap();
                patch.version.get_or_insert_default().version = Some(1);
                let patch = waproto::codec::syncd_patch_to_vec(&patch);
                let sync = async {
                    if batched {
                        client
                            .sync_collections_batched(
                                vec![WAPatchName::CriticalBlock],
                                client.sync_scope(None),
                            )
                            .await
                            .map(|_| ())
                    } else {
                        client
                            .process_app_state_sync_task(WAPatchName::CriticalBlock, false)
                            .await
                            .map(|_| ())
                    }
                };
                let server = async {
                    let node = crate::test_utils::decode_sent_iq(&transport, 0).await;
                    let node = node.get();
                    let mut attrs = node.attrs();
                    let id = attrs.optional_string("id").unwrap();
                    let sync = node.get_optional_child("sync").unwrap();
                    assert_eq!(
                        sync.attrs().optional_string("data_namespace").as_deref(),
                        namespace
                    );
                    let collection = sync.get_optional_child("collection").unwrap();
                    assert_eq!(
                        collection
                            .attrs()
                            .optional_string("return_snapshot")
                            .as_deref(),
                        Some(snapshot)
                    );
                    assert_eq!(
                        collection.attrs().optional_string("version").as_deref(),
                        Some("0")
                    );
                    crate::test_utils::answer_iq(
                        &client,
                        &id,
                        &NodeBuilder::new("iq")
                            .attr("type", "result")
                            .attr("id", id.as_ref())
                            .attr("from", "s.whatsapp.net")
                            .children([NodeBuilder::new("sync")
                                .children([NodeBuilder::new("collection")
                                    .attr("name", WAPatchName::CriticalBlock.as_str())
                                    .children([NodeBuilder::new("patches")
                                        .children([NodeBuilder::new("patch").bytes(patch).build()])
                                        .build()])
                                    .build()])
                                .build()])
                            .build(),
                    )
                    .await;
                };
                let (result, ()) = futures::join!(sync, server);
                result.unwrap();
                assert_eq!(transport.sent_count(), 1);
                assert_eq!(
                    backend
                        .get_version(WAPatchName::CriticalBlock.as_str())
                        .await
                        .unwrap()
                        .unwrap()
                        .version,
                    1
                );
                assert_eq!(
                    client.persistence_manager.get_device_snapshot().push_name,
                    "Primary patch"
                );
            }
        }
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn primary_missing_app_state_policy_fails_before_transport_or_snapshot_writes() {
        let (client, transport) =
            crate::test_utils::create_primary_iq_test_client_with_app_state_policy(
                crate::test_utils::primary_test_backend(),
                None,
            )
            .await;
        assert!(
            client
                .send_app_state_patch(COLLECTION, vec![wa::SyncdMutation::default()])
                .await
                .unwrap_err()
                .to_string()
                .contains("explicit policy")
        );
        assert!(
            client
                .process_app_state_sync_task(WAPatchName::Regular, false)
                .await
                .is_err()
        );
        assert!(
            client
                .sync_collections_batched(vec![WAPatchName::Regular], client.sync_scope(None))
                .await
                .is_err()
        );
        client
            .apply_recovered_collection(COLLECTION, None, wa::SyncdSnapshotRecovery::default())
            .await;
        assert!(
            client
                .persistence_manager
                .backend()
                .get_version(COLLECTION)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(transport.sent_count(), 0);
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn authoritative_primary_rejects_destructive_rebuild_and_preserves_local_baseline() {
        let (client, transport) =
            crate::test_utils::create_primary_iq_test_client_with_app_state_policy(
                crate::test_utils::primary_test_backend(),
                Some(crate::MobileAppStatePolicy::AuthoritativeZapo),
            )
            .await;
        let before = wacore::appstate::hash::HashState {
            version: 9,
            bootstrapped: true,
            ..Default::default()
        };
        client
            .persistence_manager
            .backend()
            .set_version(COLLECTION, before.clone())
            .await
            .unwrap();
        assert!(
            client
                .process_app_state_sync_task(WAPatchName::Regular, true)
                .await
                .is_err()
        );
        let request = BatchedSyncRequest {
            rebuild: true,
            ..Default::default()
        };
        assert!(
            client
                .sync_collections_batched_with(
                    vec![WAPatchName::Regular],
                    client.sync_scope(None),
                    request
                )
                .await
                .is_err()
        );
        client
            .apply_recovered_collection(COLLECTION, None, wa::SyncdSnapshotRecovery::default())
            .await;
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_version(COLLECTION)
                .await
                .unwrap()
                .unwrap()
                .version,
            before.version
        );
        assert_eq!(transport.sent_count(), 0);
    }

    #[test]
    fn only_authoritative_profile_discards_inline_and_external_server_snapshots() {
        use wacore::appstate::patch_decode::PatchList;
        for authoritative in [false, true] {
            let mut list = PatchList {
                name: WAPatchName::Regular,
                has_more_patches: false,
                patches: vec![],
                snapshot: Some(wa::SyncdSnapshot::default().into()),
                snapshot_ref: Some(wa::ExternalBlobReference::default()),
                error: None,
            };
            discard_authoritative_snapshot(&mut list, authoritative);
            assert_eq!(list.snapshot.is_none(), authoritative);
            assert_eq!(list.snapshot_ref.is_none(), authoritative);
        }
    }

    /// Send a patch on `COLLECTION`, seeded with `version` (or no record), to a
    /// server that answers every IQ with a clean, empty collection. Returns the
    /// send's result, whether the very first IQ already carried a patch, and
    /// how many IQs did.
    async fn send_after_an_empty_sync(
        version: Option<wacore::appstate::hash::HashState>,
    ) -> (anyhow::Result<()>, bool, usize) {
        send_named_after_an_empty_sync(COLLECTION, version).await
    }

    #[tokio::test]
    async fn every_catalog_collection_bootstraps_and_sends_under_its_wire_name() {
        for collection in wacore::appstate::schemas::COLLECTIONS {
            let (result, first_was_patch, patches) =
                send_named_after_an_empty_sync(collection.as_str(), None).await;
            result.expect("catalog collection should bootstrap and send");
            assert!(!first_was_patch);
            assert!(patches > 0);
        }
    }

    async fn send_named_after_an_empty_sync(
        collection: &'static str,
        version: Option<wacore::appstate::hash::HashState>,
    ) -> (anyhow::Result<()>, bool, usize) {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        send_named_after_an_empty_sync_with_client(
            collection, version, client, transport, None, false,
        )
        .await
    }

    async fn send_named_after_an_empty_sync_with_client(
        collection: &'static str,
        version: Option<wacore::appstate::hash::HashState>,
        client: Arc<Client>,
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        expected_namespace: Option<&'static str>,
        public_action: bool,
    ) -> (anyhow::Result<()>, bool, usize) {
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        let backend = client.persistence_manager.backend();
        backend
            .set_sync_key(
                b"send-patch-key",
                crate::store::traits::AppStateSyncKey {
                    key_data: vec![5u8; 32],
                    ..Default::default()
                },
            )
            .await
            .expect("test backend should accept a sync key");
        if let Some(version) = version {
            backend
                .set_version(collection, version)
                .await
                .expect("test backend should accept a version");
        }

        let patch_attempts = Arc::new(AtomicUsize::new(0));
        let first_iq_carried_a_patch = Arc::new(AtomicUsize::new(0));

        let mut send = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                if public_action {
                    client
                        .profile()
                        .sync_push_name("Synthetic primary")
                        .await
                        .map_err(Into::into)
                } else {
                    client
                        .send_app_state_patch(collection, vec![wa::SyncdMutation::default()])
                        .await
                        .map_err(Into::into)
                }
            })
        };

        let server = {
            let client = Arc::clone(&client);
            let transport = Arc::clone(&transport);
            let patch_attempts = Arc::clone(&patch_attempts);
            let first_iq_carried_a_patch = Arc::clone(&first_iq_carried_a_patch);
            async move {
                let mut frame = 0usize;
                loop {
                    let node = crate::test_utils::decode_sent_iq(&transport, frame).await;
                    let node = node.get().to_owned();
                    let id = node
                        .attrs()
                        .optional_string("id")
                        .expect("every IQ carries an id")
                        .into_owned();
                    let sync = node.get_optional_child("sync").expect("sync child");
                    assert_eq!(
                        sync.attrs().optional_string("data_namespace").as_deref(),
                        expected_namespace
                    );
                    if expected_namespace.is_some() {
                        assert_eq!(
                            sync.get_optional_child("collection")
                                .unwrap()
                                .attrs()
                                .optional_string("return_snapshot")
                                .as_deref(),
                            Some("false")
                        );
                    }
                    let requested = node
                        .get_optional_child_by_tag(&["sync", "collection"])
                        .expect("sync request collection")
                        .attrs()
                        .optional_string("name")
                        .unwrap()
                        .into_owned();
                    assert_eq!(
                        requested, collection,
                        "bootstrap and patch must retain the catalog name"
                    );
                    let is_patch = node
                        .get_optional_child_by_tag(&["sync", "collection", "patch"])
                        .is_some();
                    if is_patch {
                        let patch_node = node
                            .get_optional_child_by_tag(&["sync", "collection", "patch"])
                            .unwrap();
                        let patch = waproto::codec::syncd_patch_decode(
                            patch_node.as_node_ref().content_bytes().unwrap(),
                        )
                        .unwrap();
                        assert_eq!(patch.device_index, expected_namespace.map(|_| 0));
                        patch_attempts.fetch_add(1, Ordering::Relaxed);
                        if frame == 0 {
                            first_iq_carried_a_patch.store(1, Ordering::Relaxed);
                        }
                    }
                    // An empty result is what the server sends a bootstrap with
                    // nothing in it -- WA Web writes version 0 with an empty
                    // ltHash and the collection is synced from then on -- and
                    // what it sends a collection already at its head.
                    let response = empty_sync_result(&id, collection);
                    crate::test_utils::answer_iq(&client, &id, &response).await;
                    frame += 1;
                }
            }
        };
        futures::pin_mut!(server);
        let result = futures::select! {
            result = (&mut send).fuse() => result.expect("the send task should not panic"),
            () = server.fuse() => unreachable!("the server loop never returns"),
        };
        (
            result,
            first_iq_carried_a_patch.load(Ordering::Relaxed) != 0,
            patch_attempts.load(Ordering::Relaxed),
        )
    }

    /// A conflict the server says has nothing more coming is not a recovery
    /// either. It is the benign shape -- the scheduler should not burn its retry
    /// budget rediscovering it -- but it applies nothing, so the base is exactly
    /// where the refused patch was built and re-sending is the same request.
    #[tokio::test]
    async fn a_conflict_whose_resync_also_conflicts_stops_at_the_first_attempt() {
        let (result, patches) = send_against(|_| Some("409")).await;
        let err = result.expect_err("a re-sync that applied nothing is not a recovery");
        assert!(
            format!("{err:#}").contains("could not be recovered"),
            "the error should say the collection could not be recovered, got: {err:#}"
        );
        assert_eq!(
            patches, 1,
            "a base that did not move makes the next attempt the same request"
        );
    }
    /// Production shape, and review of #1365: a re-sync whose collection comes
    /// back with an error advances nothing, but the loop around it still ends,
    /// so `SyncOutcome::Completed` said "recovered" and the send re-tried the
    /// same patch against the same base until the cap.
    ///
    /// `Completed` has to mean the collection synced, not that the loop stopped.
    #[tokio::test]
    async fn a_conflict_whose_resync_is_refused_stops_at_the_first_attempt() {
        // Patch IQs conflict; the re-sync between them is answered with a
        // collection-level error, which advances nothing.
        let (result, patches) =
            send_against(|attempt| Some(if attempt == 0 { "500" } else { "409" })).await;
        let err = result.expect_err("a re-sync the server refused is not a recovery");
        assert!(
            format!("{err:#}").contains("could not be recovered"),
            "the error should say the collection could not be recovered, got: {err:#}"
        );
        assert_eq!(
            patches, 1,
            "a refused re-sync leaves the base where it was, so re-sending is the \
             same request"
        );
    }
    /// Production symptom: `regular_low` conflicted on v0, the re-sync that
    /// would have moved the base answered `snapshot MAC mismatch`, and the send
    /// spent all five attempts re-asking the same question — holding the
    /// collection's sync reservation for the whole run — before reporting the
    /// `markChatAsRead` lost.
    ///
    /// A recovery that failed leaves the base exactly where the refused patch
    /// was built, so the remaining attempts are the same bytes and the same
    /// refusal.
    #[tokio::test]
    async fn a_conflict_whose_resync_fails_stops_at_the_first_attempt() {
        // Patch IQs (attempt >= 1) conflict; the re-sync in between (attempt 0)
        // fails outright, so the collection cannot be recovered and the base
        // cannot move.
        let (result, patches) =
            send_against(|attempt| Some(if attempt == 0 { "iq-error" } else { "409" })).await;
        let err = result.expect_err("an unrecoverable conflict is not a successful send");
        assert!(
            format!("{err:#}").contains("could not be recovered"),
            "the error should say the collection could not be recovered, got: {err:#}"
        );
        assert_eq!(
            patches, 1,
            "once the re-sync fails the base cannot move, so re-sending is the same request"
        );
    }
    /// The resolution path: the first attempt loses the race, the client
    /// rebuilds against the new base, and the second attempt lands. That is WA
    /// Web's conflict loop, and the mutation survives it.
    #[tokio::test]
    async fn conflict_is_resolved_by_rebuilding_and_resending() {
        let (result, patches) =
            send_against(|attempt| if attempt == 1 { Some("409") } else { None }).await;
        result.expect("a conflict the server later accepts must succeed, not fail");
        assert_eq!(
            patches, 2,
            "the losing patch must be rebuilt and re-sent exactly once"
        );
    }

    /// A bare `<iq type="result"/>` carries no per-collection verdict, so there
    /// is nothing to reject: reading the response must not turn a peer that
    /// answers tersely into a failing send.
    #[tokio::test]
    async fn response_without_a_collection_verdict_is_accepted() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        seed_collection(&client, COLLECTION).await;

        let mut send = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .send_app_state_patch(COLLECTION, vec![wa::SyncdMutation::default()])
                    .await
            })
        };

        let bare = async {
            let mut frame = 0usize;
            loop {
                let node = crate::test_utils::decode_sent_iq(&transport, frame).await;
                let id = node
                    .get()
                    .attrs()
                    .optional_string("id")
                    .expect("every IQ carries an id")
                    .into_owned();
                crate::test_utils::answer_iq(
                    &client,
                    &id,
                    &NodeBuilder::new("iq")
                        .attr("type", "result")
                        .attr("id", &id)
                        .attr("from", "s.whatsapp.net")
                        .build(),
                )
                .await;
                frame += 1;
            }
        };
        futures::pin_mut!(bare);

        let result = futures::select! {
            result = (&mut send).fuse() => result.expect("the send task should not panic"),
            () = bare.as_mut().fuse() => unreachable!("the responder never completes"),
        };
        result.expect("a terse but successful response must not read as a rejection");
    }

    /// A `<collection>` that IS present but does not parse may be carrying the
    /// rejection. Manufacturing an empty success from it would drop the
    /// mutation exactly as discarding the response did.
    #[tokio::test]
    async fn unreadable_collection_is_not_mistaken_for_an_absent_one() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        seed_collection(&client, COLLECTION).await;

        let mut send = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .send_app_state_patch(COLLECTION, vec![wa::SyncdMutation::default()])
                    .await
            })
        };

        let malformed = async {
            let mut frame = 0usize;
            loop {
                let node = crate::test_utils::decode_sent_iq(&transport, frame).await;
                let id = node
                    .get()
                    .attrs()
                    .optional_string("id")
                    .expect("every IQ carries an id")
                    .into_owned();
                // A collection with no `name`: present, unreadable.
                crate::test_utils::answer_iq(
                    &client,
                    &id,
                    &NodeBuilder::new("iq")
                        .attr("type", "result")
                        .attr("id", &id)
                        .attr("from", "s.whatsapp.net")
                        .children([NodeBuilder::new("sync")
                            .children([NodeBuilder::new("collection")
                                .attr("type", "error")
                                .build()])
                            .build()])
                        .build(),
                )
                .await;
                frame += 1;
            }
        };
        futures::pin_mut!(malformed);

        let result = futures::select! {
            result = (&mut send).fuse() => result.expect("the send task should not panic"),
            () = malformed.as_mut().fuse() => unreachable!("the responder never completes"),
        };
        assert!(
            result.is_err(),
            "a collection we cannot read may be the rejection; it must not read as success"
        );
    }

    /// 400/404 are `ErrorFatal` in WA Web and `ErrAppStateUpdate` in whatsmeow —
    /// never success, and never retried.
    #[tokio::test]
    async fn fatal_collection_error_is_not_reported_as_success() {
        let (result, patches) = send_against(|_| Some("400")).await;
        assert!(
            result.is_err(),
            "a fatal collection error must surface to the caller, not read as success"
        );
        assert_eq!(patches, 1, "a fatal error must not be retried");
    }
}

#[cfg(test)]
mod sync_in_flight_tests {
    use super::*;

    /// A consumer-issued full sync must not run alongside a sync already
    /// writing the collection's version and mutation MACs — and must not be
    /// dropped either, since the snapshot it asks for is not what an
    /// incremental sync in flight is fetching.
    #[tokio::test]
    async fn a_full_sync_task_waits_for_the_collection() {
        let client = crate::test_utils::create_test_client_with_name("appstate-task-wait").await;
        let held = client
            .app_state_syncing
            .try_begin(WAPatchName::CriticalBlock)
            .expect("reserve the collection first");

        let task = tokio::spawn({
            let client = Arc::clone(&client);
            async move {
                client
                    .process_sync_task(MajorSyncTask::AppStateSync {
                        name: WAPatchName::CriticalBlock,
                        full_sync: true,
                    })
                    .await;
            }
        });

        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(
            !task.is_finished(),
            "the task ran while the collection was reserved"
        );
        assert_eq!(
            client.app_state_syncing.len(),
            1,
            "only the held reservation"
        );

        drop(held);
        // The client has no socket, so the sync itself fails fast with
        // NotConnected; what matters is that it got to run and released.
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("released collection must let the task proceed")
            .expect("task panicked");
        assert_eq!(
            client.app_state_syncing.len(),
            0,
            "the task's own reservation must be released"
        );
    }

    /// An incremental task waits too: the holder may be a patch send, which
    /// never fetches, so skipping would drop the requested sync entirely.
    #[tokio::test]
    async fn an_incremental_sync_task_also_waits() {
        let client = crate::test_utils::create_test_client_with_name("appstate-task-skip").await;
        let held = client
            .app_state_syncing
            .try_begin(WAPatchName::Regular)
            .expect("reserve the collection first");

        let task = tokio::spawn({
            let client = Arc::clone(&client);
            async move {
                client
                    .process_sync_task(MajorSyncTask::AppStateSync {
                        name: WAPatchName::Regular,
                        full_sync: false,
                    })
                    .await;
            }
        });

        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(
            !task.is_finished(),
            "the task ran while the collection was reserved"
        );

        drop(held);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("released collection must let the task proceed")
            .expect("task panicked");
        assert_eq!(client.app_state_syncing.len(), 0, "reservation released");
    }

    #[test]
    fn second_begin_blocked_until_release() {
        let registry = SyncInFlight::new();
        let guard = registry
            .try_begin(WAPatchName::Regular)
            .expect("first begin must reserve");
        assert!(
            registry.try_begin(WAPatchName::Regular).is_none(),
            "in-flight collection must dedup"
        );
        // Other collections are independent.
        assert!(registry.try_begin(WAPatchName::CriticalBlock).is_some());

        drop(guard);
        assert!(
            registry.try_begin(WAPatchName::Regular).is_some(),
            "release (including cancellation drop) must free the slot"
        );
    }

    #[test]
    fn stale_guard_does_not_clobber_new_generation() {
        let registry = SyncInFlight::new();
        // Generation 1 reserves, then a reconnect clears the registry while
        // the task is still in flight.
        let stale = registry
            .try_begin(WAPatchName::Regular)
            .expect("gen-1 reserve");
        registry.clear();

        // Generation 2 reserves the same collection.
        let fresh = registry
            .try_begin(WAPatchName::Regular)
            .expect("post-clear reserve");

        // The stale task finishing must NOT evict generation 2's reservation.
        drop(stale);
        assert!(
            registry.try_begin(WAPatchName::Regular).is_none(),
            "stale release clobbered the new generation's reservation"
        );

        drop(fresh);
        assert!(registry.try_begin(WAPatchName::Regular).is_some());
    }

    /// A claim from a retired generation must not replace or raise the live
    /// generation's mark. The live generation is consulted inside the claim,
    /// so this holds even when the stale task only reaches the claim after
    /// the newer connection has taken the collection.
    #[test]
    fn a_stale_generation_claim_preserves_the_live_mark() {
        let registry = SyncInFlight::new();
        let live = AtomicU64::new(2);

        assert_eq!(
            registry.claim_server_sync_recheck(WAPatchName::Regular, 5, 2, &live),
            Some(5),
            "the live generation claims its runner"
        );
        assert_eq!(
            registry.claim_server_sync_recheck(WAPatchName::Regular, 9, 1, &live),
            None,
            "a stale claim must not displace the live runner"
        );
        assert_eq!(
            registry.server_sync_recheck_version(WAPatchName::Regular, 2),
            Some(5),
            "the live mark keeps its version and owner"
        );
        assert_eq!(
            registry.claim_server_sync_recheck(WAPatchName::Regular, 5, 2, &live),
            None,
            "the live runner is still the active one"
        );
        assert_eq!(
            registry.finish_server_sync_recheck(WAPatchName::Regular, 2, 5),
            None,
            "discharging the live version clears the mark, with no leftover from the stale claim"
        );

        registry.clear();
        assert_eq!(
            registry.claim_server_sync_recheck(WAPatchName::Regular, 9, 1, &live),
            None,
            "a stale claim after the clear finds the live generation moved on"
        );
        assert!(
            !registry.has_server_sync_mark(WAPatchName::Regular),
            "the refused claim allocated no mark"
        );
    }

    /// Marks allocate on first claim and hand their storage back when the
    /// last one clears. An idle registry carries no mark map.
    #[test]
    fn server_sync_marks_allocate_lazily_and_reclaim_when_empty() {
        let registry = SyncInFlight::new();
        let live = AtomicU64::new(1);
        let marks_present = |registry: &SyncInFlight| {
            registry
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .server_sync_marks
                .is_some()
        };

        assert!(!marks_present(&registry), "no marks, no map");
        assert_eq!(
            registry.claim_server_sync_recheck(WAPatchName::Regular, 3, 1, &live),
            Some(3)
        );
        assert!(marks_present(&registry), "the first claim allocates");
        assert_eq!(
            registry.finish_server_sync_recheck(WAPatchName::Regular, 1, 3),
            None
        );
        assert!(
            !marks_present(&registry),
            "clearing the last mark returns the storage"
        );
    }

    /// `clear()` drops reservations and marks wholesale but must leave retry
    /// claims standing: their schedulers rebind on the replacement
    /// connection. A claim is not a holder, so it must not read as one, and
    /// the stale reservation guard released by the clear must not evict a
    /// fresh reservation for the same name.
    #[test]
    fn clear_keeps_retry_claims_without_counting_them_as_held() {
        let registry = SyncInFlight::new();
        let stale = registry
            .try_begin(WAPatchName::Regular)
            .expect("reserve before clear");
        let shared = RetrySchedulerShared::new();
        {
            let mut state = registry.state.lock().unwrap_or_else(|p| p.into_inner());
            state.entries.insert(
                SyncRegistryKey::Claim(RetryClaimKey::Batched(WAPatchName::Regular)),
                SyncRegistryEntry::Claim(Arc::clone(&shared)),
            );
        }

        registry.clear();

        assert!(
            !registry.is_held(WAPatchName::Regular),
            "claims are not holders"
        );
        assert_eq!(registry.len(), 0, "only reservations count as held");
        {
            let state = registry.state.lock().unwrap_or_else(|p| p.into_inner());
            assert!(
                matches!(
                    state
                        .entries
                        .get(&SyncRegistryKey::Claim(RetryClaimKey::Batched(
                            WAPatchName::Regular
                        ))),
                    Some(SyncRegistryEntry::Claim(held)) if Arc::ptr_eq(held, &shared)
                ),
                "the claim survives a reconnect clear"
            );
        }

        let fresh = registry
            .try_begin(WAPatchName::Regular)
            .expect("reserve after clear");
        drop(stale);
        assert!(
            registry.is_held(WAPatchName::Regular),
            "the stale guard must not evict the fresh reservation"
        );
        drop(fresh);
        assert!(!registry.is_held(WAPatchName::Regular));
    }

    /// Claim-driven bucket growth is reclaimed whichever guard leaves last,
    /// back to at most the reservation-only capacity. Neither release order
    /// may leave the larger claim-sized allocation retained.
    #[test]
    fn claim_capacity_is_reclaimed_in_either_release_order() {
        fn claim_keys() -> Vec<RetryClaimKey> {
            let names = [
                WAPatchName::CriticalBlock,
                WAPatchName::CriticalUnblockLow,
                WAPatchName::Regular,
                WAPatchName::RegularHigh,
                WAPatchName::RegularLow,
            ];
            let mut keys: Vec<RetryClaimKey> = names
                .iter()
                .map(|&name| RetryClaimKey::Batched(name))
                .collect();
            for &name in &names {
                keys.push(RetryClaimKey::Task {
                    name,
                    full_sync: false,
                });
                keys.push(RetryClaimKey::Task {
                    name,
                    full_sync: true,
                });
            }
            keys
        }

        fn capacity(registry: &Arc<SyncInFlight>) -> usize {
            registry
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .entries
                .capacity()
        }

        fn burst(registry: &Arc<SyncInFlight>) -> Vec<RetryClaimGuard> {
            claim_keys()
                .into_iter()
                .map(|key| {
                    let shared = RetrySchedulerShared::new();
                    {
                        let mut state = registry.state.lock().unwrap_or_else(|p| p.into_inner());
                        state.entries.insert(
                            SyncRegistryKey::Claim(key),
                            SyncRegistryEntry::Claim(Arc::clone(&shared)),
                        );
                    }
                    RetryClaimGuard {
                        registry: Arc::clone(registry),
                        shared,
                    }
                })
                .collect()
        }

        // Reservation-only baseline: one reservation rises and falls.
        let baseline_registry = SyncInFlight::new();
        let baseline_guard = baseline_registry
            .try_begin(WAPatchName::Regular)
            .expect("baseline reserve");
        let baseline_capacity = capacity(&baseline_registry);
        drop(baseline_guard);
        assert_eq!(capacity(&baseline_registry), baseline_capacity);

        // Claims depart first, reservation last.
        let registry = SyncInFlight::new();
        let held = registry
            .try_begin(WAPatchName::RegularHigh)
            .expect("reserve beside the burst");
        let guards = burst(&registry);
        assert!(
            capacity(&registry) > baseline_capacity,
            "the burst must grow the map beyond the reservation baseline"
        );
        drop(guards);
        assert!(
            capacity(&registry) <= baseline_capacity,
            "last-claim departure must reclaim claim-grown capacity"
        );
        drop(held);
        assert!(capacity(&registry) <= baseline_capacity);

        // Reservation departs first, claims last.
        let registry = SyncInFlight::new();
        let held = registry
            .try_begin(WAPatchName::RegularHigh)
            .expect("reserve beside the burst");
        let guards = burst(&registry);
        drop(held);
        drop(guards);
        assert_eq!(
            capacity(&registry),
            0,
            "an empty registry releases its buckets entirely"
        );
    }

    /// A late older settles upgrade must not displace newer recorded
    /// authority, stranded evidence keeps the newest generation seen, and
    /// a drain for an older generation leaves newer work pending intact
    /// for the following drain on its own generation.
    #[test]
    fn a_late_older_upgrade_does_not_displace_newer_authority() {
        let shared = RetrySchedulerShared::new();
        assert!(shared.merge(&[], Some(7), Some((SyncSettles::InitialSync, 7)), None));
        assert!(shared.merge(&[], Some(3), Some((SyncSettles::InitialSync, 3)), None));
        let obligation = SplitSettlement::new(7, 1);
        assert!(shared.merge_settlement(
            Arc::clone(&obligation),
            [WAPatchName::Regular].into_iter().collect()
        ));

        let drained = shared.drain_upgrades(3);
        let stranded_generation = drained.stranded_generation;
        let settles = drained.settles;
        let settlement = drained.settlement;
        assert_eq!(
            stranded_generation, None,
            "newer stranded evidence is preserved"
        );
        assert_eq!(settles, None, "newer authority is preserved");
        assert!(settlement.is_none(), "newer attachment is preserved");

        let drained = shared.drain_upgrades(7);
        let stranded_generation = drained.stranded_generation;
        let settles = drained.settles;
        let settlement = drained.settlement;
        assert_eq!(stranded_generation, Some(7));
        assert_eq!(settles, Some((SyncSettles::InitialSync, 7)));
        assert!(
            settlement.is_some_and(|arc| Arc::ptr_eq(&arc, &obligation)),
            "the following drain takes the preserved attachment"
        );
    }

    /// A report resolved through a victim root after a union must follow
    /// the forward under the lock and decrement the survivor, whose count
    /// absorbed the victim's. Reporting on the zeroed victim would settle
    /// the gate early and lose the survivor's completion.
    #[test]
    fn report_on_a_moved_root_follows_the_forward() {
        let first = SplitSettlement::new(7, 2);
        let second = SplitSettlement::new(7, 1);
        let survivor = SplitSettlement::union_roots(first.clone(), second.clone());
        // Three slices now live on the survivor, whichever root reports.
        assert_eq!(first.report(true, 7), None, "victim report follows forward");
        assert_eq!(second.report(false, 7), None);
        let last = survivor
            .report(false, 7)
            .expect("the last slice settles through the survivor");
        assert!(last, "the dirty victim vote poisoned the survivor");
        // A report on a retired generation still resolves nowhere.
        assert_eq!(first.report(false, 8), None);
    }

    /// The attempt boundary is one transition at the fetch itself: extras
    /// merged before it are taken by that attempt, a fold before the fetch
    /// reaches the server still lands (the holder-wait window), and a fold
    /// after the attempt is marked takes its own owner instead of riding
    /// this budget.
    #[test]
    fn begin_attempt_takes_extras_and_closes_the_fold_window() {
        let shared = RetrySchedulerShared::new();
        let now = wacore::time::Instant::ZERO;
        assert!(
            shared.merge_if_unattempted(&[WAPatchName::Regular], None, None, None),
            "a fold before the first attempt lands"
        );
        match shared.admit_for_fetch(&[WAPatchName::Regular], true, now) {
            AdmissionStep::Admitted => {}
            other => panic!("expected admission, got {other:?}"),
        }
        assert!(
            !shared.merge_if_unattempted(&[WAPatchName::RegularLow], None, None, None),
            "a fold after admission must take its own owner"
        );
        assert!(
            shared.merge(&[WAPatchName::RegularLow], None, None, None),
            "already-claimed duplicates still merge after the attempt"
        );
        match shared.admit_for_fetch(&[WAPatchName::Regular, WAPatchName::RegularLow], true, now) {
            AdmissionStep::Admitted => {}
            other => panic!("expected admission, got {other:?}"),
        }
    }

    /// A floor raised between a preliminary read and admission defers the
    /// attempt with state untouched: nothing is marked attempted, no extra
    /// is taken, their fold window stays open, and the deadline is the
    /// later raised one, tested inside the transition itself.
    #[test]
    fn begin_attempt_defers_on_a_raised_floor_without_marking_or_taking() {
        let shared = RetrySchedulerShared::new();
        let now = wacore::time::Instant::ZERO;
        assert!(
            shared.merge_if_unattempted(
                &[WAPatchName::Regular],
                None,
                None,
                Some(now + Duration::from_secs(5)),
            ),
            "the first fold lands under its floor"
        );
        assert!(
            shared.merge(
                &[WAPatchName::RegularLow],
                None,
                None,
                Some(now + Duration::from_secs(10)),
            ),
            "a later merge raises the floor before admission"
        );
        match shared.begin_attempt(now) {
            BeginAttempt::Floored => {
                assert_eq!(
                    shared.not_before(),
                    Some(now + Duration::from_secs(10)),
                    "the later raised deadline stands"
                )
            }
            BeginAttempt::Started => panic!("a raised floor must defer the attempt"),
        }
        assert!(
            shared.merge_if_unattempted(
                &[WAPatchName::RegularHigh],
                None,
                None,
                Some(now + Duration::from_secs(10)),
            ),
            "deferral leaves the fold window open"
        );
        match shared.admit_for_fetch(&[WAPatchName::Regular], true, now + Duration::from_secs(10)) {
            AdmissionStep::Joined(new_names) => assert_eq!(
                new_names,
                [WAPatchName::RegularLow, WAPatchName::RegularHigh],
                "extras taken by neither attempt survived the deferral"
            ),
            other => panic!("expected the preserved extras to join, got {other:?}"),
        }
        match shared.admit_for_fetch(
            &[
                WAPatchName::Regular,
                WAPatchName::RegularLow,
                WAPatchName::RegularHigh,
            ],
            true,
            now + Duration::from_secs(10),
        ) {
            AdmissionStep::Admitted => {}
            other => panic!("expected admission at expiry, got {other:?}"),
        }
    }

    /// A patch send cannot treat "already in flight" as "nothing to do": it has
    /// to write the same version and mutation-MAC rows the sync writes, so it
    /// waits for the holder instead of skipping.
    #[tokio::test]
    async fn begin_waits_for_the_holder_instead_of_skipping() {
        let registry = SyncInFlight::new();
        let held = registry
            .try_begin(WAPatchName::Regular)
            .expect("first reserve");

        let (reserved_tx, mut reserved_rx) = tokio::sync::oneshot::channel();
        let waiter = {
            let registry = Arc::clone(&registry);
            tokio::spawn(async move {
                let guard = registry.begin(WAPatchName::Regular, SyncHolder::Sync).await;
                let _ = reserved_tx.send(());
                guard
            })
        };

        // A parked listener is proof the waiter reached its await point — the
        // observable a "still waiting" assertion needs instead of a sleep.
        crate::test_utils::poll_until("the waiter to park on the registry", || {
            registry.released.total_listeners() >= 1
        })
        .await;
        assert!(
            reserved_rx.try_recv().is_err(),
            "begin must not resolve while the collection is held"
        );

        drop(held);
        let guard = waiter.await.expect("the waiter should not panic");
        assert!(
            registry.try_begin(WAPatchName::Regular).is_none(),
            "the waiter must now hold the reservation, not merely have observed it free"
        );

        drop(guard);
        assert!(registry.try_begin(WAPatchName::Regular).is_some());
    }
}

#[cfg(test)]
pub(crate) mod batched_sync_outcome_tests {
    use super::*;
    use wacore_binary::node::Node;

    /// One `<iq result>` answering a whole batch, with each collection either
    /// clean or carrying an `<error code>` — the shape
    /// `WAWebSyncdResponseParser` reads.
    pub(crate) fn batch_result(request_id: &str, collections: &[(&str, Option<&str>)]) -> Node {
        let children: Vec<Node> = collections
            .iter()
            .map(|(name, error)| {
                let builder = NodeBuilder::new("collection").attr("name", *name);
                match error {
                    Some(code) => builder
                        .attr("type", "error")
                        .children([NodeBuilder::new("error")
                            .attr("code", *code)
                            .attr("text", "")
                            .build()])
                        .build(),
                    None => builder.build(),
                }
            })
            .collect();
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", request_id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("sync").children(children).build()])
            .build()
    }

    /// Runs one batched sync against a server that answers every IQ with
    /// `collections`, and reports the outcome plus how many IQs reached the
    /// wire. The responder never completes, so it is raced against the sync.
    pub(crate) async fn sync_against(
        request: Vec<WAPatchName>,
        collections: &'static [(&'static str, Option<&'static str>)],
    ) -> (BatchedSyncOutcome, usize) {
        use futures::FutureExt;
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);

        let mut sync = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                let scope = client.sync_scope(None);
                client.sync_collections_batched(request, scope).await
            })
        };

        let sent = AtomicU64::new(0);
        let server = async {
            let mut frame = 0usize;
            loop {
                let node = crate::test_utils::decode_sent_iq(&transport, frame).await;
                let node = node.get().to_owned();
                let id = node
                    .attrs()
                    .optional_string("id")
                    .expect("every IQ carries an id")
                    .into_owned();
                sent.fetch_add(1, Ordering::Relaxed);
                let response = batch_result(&id, collections);
                crate::test_utils::answer_iq(&client, &id, &response).await;
                frame += 1;
            }
        };
        futures::pin_mut!(server);
        let outcome = futures::select! {
            result = (&mut sync).fuse() => result
                .expect("the sync task should not panic")
                .expect("a per-collection error is an outcome, not a transport failure"),
            () = server.as_mut().fuse() => unreachable!("the responder never completes"),
        };

        (outcome, sent.load(Ordering::Relaxed) as usize)
    }

    /// A refused collection used to be logged and dropped, and the batch still
    /// reported success — which the initial bootstrap reads as permission to
    /// dispatch Connected.
    #[tokio::test]
    async fn a_refused_collection_is_reported_fatal_not_synced() {
        let (outcome, _) = sync_against(
            vec![WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
            &[
                ("critical_block", Some("404")),
                ("critical_unblock_low", None),
            ],
        )
        .await;

        assert_eq!(outcome.fatal, vec![WAPatchName::CriticalBlock]);
        assert_eq!(outcome.synced, vec![WAPatchName::CriticalUnblockLow]);
        assert!(!outcome.all_synced(), "the batch did not fully sync");
    }

    /// A retryable collection is done for this run. WA Web routes ErrorRetry to
    /// `doneCollections`, never to `refetchCollections`, so it must not be
    /// re-asked inside the same loop — with a 500-iteration cap that would mean
    /// hammering a failing collection 500 times.
    #[tokio::test]
    async fn a_retryable_collection_is_not_refetched_in_the_same_run() {
        let (outcome, iqs) =
            sync_against(vec![WAPatchName::Regular], &[("regular", Some("500"))]).await;

        assert_eq!(outcome.retryable, vec![WAPatchName::Regular]);
        assert!(outcome.fatal.is_empty(), "500 is not terminal");
        assert_eq!(iqs, 1, "a retryable error must not be re-asked in this run");
    }

    /// The batch reported `Ok(())` when every collection was already in flight,
    /// which reads identically to "all synced" at the call site.
    #[tokio::test]
    async fn collections_held_by_another_sync_are_reported_skipped() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let _held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::CriticalBlock, SyncHolder::Sync)
            .expect("reserve the collection first");

        let outcome = client
            .sync_collections_batched(vec![WAPatchName::CriticalBlock], client.sync_scope(None))
            .await
            .expect("skipping is an outcome, not an error");

        assert_eq!(outcome.skipped, vec![WAPatchName::CriticalBlock]);
        assert!(outcome.synced.is_empty());
        assert!(!outcome.all_synced(), "a skipped collection did not sync");
        assert!(
            transport.sent().is_empty(),
            "a skipped batch must not reach the wire"
        );
    }

    /// A caller that waited out the holders separately must not wait again while
    /// reserving: by then it holds the collections it got first, and waiting on
    /// top of them is the head-of-line blocking the earlier wait exists to
    /// avoid. A collection taken back in the gap between the two passes is
    /// reported instead, costing a retry.
    #[tokio::test]
    async fn a_second_pass_reservation_reports_rather_than_waits() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let _held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("reserve the collection first");

        let refused = tokio::time::timeout(
            Duration::from_secs(5),
            client.reserve_for_sync(
                WAPatchName::Regular,
                ReservationWait::TryOnce,
                client.sync_scope(None),
            ),
        )
        .await
        .expect("the second pass must not wait on the holder");

        assert_eq!(
            refused.map(drop),
            Err(ReservationSkip::WaitTimedOut),
            "a collection nobody is covering, that this call could not take"
        );
    }

    /// A patch send holds the same reservation and never fetches, so a sync
    /// that skipped behind one would be dropped and the patches that prompted
    /// it would go unfetched.
    #[tokio::test]
    async fn a_patch_send_holder_is_waited_out_not_skipped() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("reserve the collection first");

        let reserve = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .reserve_for_sync(
                        WAPatchName::Regular,
                        ReservationWait::SkipBehindSync,
                        client.sync_scope(None),
                    )
                    .await
                    .map(drop)
            })
        };

        crate::test_utils::poll_until("the sync to park behind the patch send", || {
            client.app_state_syncing.released.total_listeners() >= 1
        })
        .await;
        assert!(
            !reserve.is_finished(),
            "a sync must wait for a patch send, not skip it"
        );

        drop(held);
        tokio::time::timeout(Duration::from_secs(5), reserve)
            .await
            .expect("releasing the send must let the sync proceed")
            .expect("the reserve task should not panic")
            .expect("the sync must get the reservation, not time out");
    }

    #[test]
    fn all_synced_is_false_for_every_kind_of_miss() {
        let mut outcome = BatchedSyncOutcome::default();
        assert!(outcome.all_synced(), "an empty batch missed nothing");

        outcome.synced.push(WAPatchName::Regular);
        assert!(outcome.all_synced());

        let buckets: [fn(&mut BatchedSyncOutcome) -> &mut Vec<WAPatchName>; 3] =
            [|o| &mut o.fatal, |o| &mut o.retryable, |o| &mut o.skipped];
        for bucket in buckets {
            bucket(&mut outcome).push(WAPatchName::CriticalBlock);
            assert!(!outcome.all_synced());
            bucket(&mut outcome).clear();
        }
    }
}

#[cfg(test)]
mod batched_sync_reconciliation_tests {
    use super::{Unaccounted, unaccounted_for};

    /// Production symptom: a snapshot whose MAC would not validate stopped the
    /// apply loop, and every collection left over -- `regular_low` first, since
    /// it sorts last -- was logged as omitted by the server. The server had sent
    /// it.
    #[test]
    fn a_collection_that_came_back_and_failed_is_not_blamed_on_the_server() {
        let responded = [WAPatchName::RegularLow].into_iter().collect();
        let answered = Default::default();
        assert_eq!(
            unaccounted_for(WAPatchName::RegularLow, responded, answered),
            Some(Unaccounted::NotApplied)
        );
    }

    #[test]
    fn a_collection_the_response_never_mentioned_is_an_omission() {
        let responded = [WAPatchName::Regular].into_iter().collect();
        assert_eq!(
            unaccounted_for(WAPatchName::RegularLow, responded, responded),
            Some(Unaccounted::Omitted)
        );
    }

    #[test]
    fn a_collection_that_applied_is_accounted_for() {
        let responded = [WAPatchName::RegularLow].into_iter().collect();
        assert_eq!(
            unaccounted_for(WAPatchName::RegularLow, responded, responded),
            None
        );
    }

    use super::*;
    use crate::client::app_state::batched_sync_outcome_tests::{batch_result, sync_against};

    /// A `<sync>` that simply leaves a requested collection out parses fine, so
    /// nothing used to record it and `all_synced()` reported a batch that never
    /// covered it — the same false success this module exists to stop.
    #[tokio::test]
    async fn a_collection_the_response_omits_is_not_reported_synced() {
        let (outcome, _) = sync_against(
            vec![WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
            &[("critical_unblock_low", None)],
        )
        .await;

        assert_eq!(outcome.synced, vec![WAPatchName::CriticalUnblockLow]);
        assert_eq!(
            outcome.retryable,
            vec![WAPatchName::CriticalBlock],
            "an omitted collection is a miss, not a success"
        );
        assert!(!outcome.all_synced());
    }

    /// An empty `<sync/>` accounts for nothing at all.
    #[tokio::test]
    async fn an_empty_response_leaves_every_collection_unsynced() {
        let (outcome, _) = sync_against(vec![WAPatchName::Regular], &[]).await;

        assert!(outcome.synced.is_empty());
        assert_eq!(outcome.retryable, vec![WAPatchName::Regular]);
        assert!(!outcome.all_synced());
    }

    /// A repeated collection must be applied once, not twice.
    #[tokio::test]
    async fn a_repeated_collection_is_counted_once() {
        let (outcome, _) = sync_against(
            vec![WAPatchName::Regular],
            &[("regular", None), ("regular", None)],
        )
        .await;

        assert_eq!(outcome.synced, vec![WAPatchName::Regular]);
        assert!(outcome.all_synced());
    }

    /// A wait that runs out leaves the collection uncovered by anyone, so it is
    /// a miss worth retrying rather than a skip someone else is handling.
    ///
    /// Paused time so the bound actually elapses instead of the test sitting
    /// there for [`APP_STATE_RESERVATION_WAIT`]; the holder never releases, so
    /// the timeout is the only way out.
    #[tokio::test(start_paused = true)]
    async fn a_wait_that_runs_out_reports_the_collection_retryable() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        // A patch send is never equivalent work, so the batched sync waits for
        // it rather than skipping — which is what puts the bound in play.
        let _held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("reserve the collection first");

        let outcome = client
            .sync_collections_batched(vec![WAPatchName::Regular], client.sync_scope(None))
            .await
            .expect("a wait that ran out is an outcome, not a transport failure");

        assert_eq!(
            outcome.retryable,
            vec![WAPatchName::Regular],
            "nobody is covering it, so it has to come back around"
        );
        assert!(
            outcome.skipped.is_empty(),
            "skipped means an equivalent sync has it, which is not the case here"
        );
        assert!(
            transport.sent().is_empty(),
            "the sync never got its turn, so nothing should reach the wire"
        );
    }

    /// `batch_result` is shared with the outcome tests; this keeps the helper
    /// honest about the shape it builds.
    #[test]
    fn batch_result_marks_errors_on_the_named_collection() {
        let node = batch_result("id-1", &[("regular", Some("500"))]);
        let collection = node
            .get_optional_child_by_tag(&["sync", "collection"])
            .expect("the helper builds sync/collection");
        assert_eq!(
            collection.attrs().optional_string("type").as_deref(),
            Some("error")
        );
    }
}

#[cfg(test)]
mod duplicate_collection_tests {
    use super::*;
    use crate::client::app_state::batched_sync_outcome_tests::sync_against;

    /// The processor persists every list it is handed, so a repeated collection
    /// has to be dropped before it is processed, not reconciled afterwards.
    /// Reconciling late still applies the collection twice, and the second
    /// application can move the MAC store past the version the first writes
    /// back.
    #[tokio::test]
    async fn a_duplicate_collection_is_dropped_before_it_is_applied() {
        let (outcome, _) = sync_against(
            vec![WAPatchName::Regular],
            &[("regular", None), ("regular", None)],
        )
        .await;

        assert_eq!(
            outcome.synced,
            vec![WAPatchName::Regular],
            "the collection is accounted for exactly once"
        );
        assert!(outcome.all_synced());
    }

    /// A duplicate must not make the batch look incomplete either: it is the
    /// same collection, already answered.
    #[tokio::test]
    async fn a_duplicate_does_not_leave_the_batch_unsynced() {
        let (outcome, _) = sync_against(
            vec![WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
            &[
                ("critical_block", None),
                ("critical_block", None),
                ("critical_unblock_low", None),
            ],
        )
        .await;

        assert!(outcome.retryable.is_empty(), "both were answered");
        assert!(outcome.all_synced());
    }

    #[tokio::test]
    async fn duplicate_patch_does_not_clear_an_unserved_snapshot_version() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let collection = || NodeBuilder::new("collection").attr("name", "regular");
        let server = async {
            let responses = [
                vec![
                    collection()
                        .attr("version", 42u64)
                        .attr("has_more_patches", "true")
                        .build(),
                    collection()
                        .children([NodeBuilder::new("patches")
                            .children([NodeBuilder::new("patch")
                                .bytes(waproto::codec::syncd_patch_to_vec(
                                    &waproto::whatsapp::SyncdPatch::default(),
                                ))
                                .build()])
                            .build()])
                        .build(),
                ],
                vec![collection().build()],
            ];
            for (frame, collections) in responses.into_iter().enumerate() {
                let request = crate::test_utils::decode_sent_iq(&transport, frame).await;
                let id = request.get().attrs().optional_string("id").unwrap();
                let response = NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", id.as_ref())
                    .attr("from", "s.whatsapp.net")
                    .children([NodeBuilder::new("sync").children_vec(collections).build()])
                    .build();
                crate::test_utils::answer_iq(&client, &id, &response).await;
            }
        };
        let sync =
            client.sync_collections_batched(vec![WAPatchName::Regular], client.sync_scope(None));
        let (outcome, ()) = tokio::join!(sync, server);
        let outcome = outcome.unwrap();

        assert_eq!(outcome.retryable, vec![WAPatchName::Regular]);
        assert!(outcome.synced.is_empty());
        assert!(
            client
                .persistence_manager
                .backend()
                .get_version("regular")
                .await
                .unwrap()
                .is_none_or(|state| !state.bootstrapped)
        );
    }
}

#[cfg(test)]
mod global_iq_tests {
    use super::*;
    use crate::test_utils::GatedSleepRuntime;
    use crate::types::events::Subscription;
    #[cfg(feature = "instance-clock")]
    use wacore::time::Clock as _;

    type FailureRecord = crate::test_utils::AppStateFailureRecord;
    type FailureRecorder = crate::test_utils::AppStateFailureRecorder;

    type GlobalStep = crate::test_utils::ScriptStep;

    /// Answers frames from `script`, holding every answer from `hold_from`
    /// until the test adds a permit. The hold is what lets a test re-arm the
    /// sleep gate while a retry attempt is parked on its answer, instead of
    /// racing the answer and the next scheduler sleep.
    fn spawn_global_server(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        script: Vec<GlobalStep>,
        hold_from: usize,
        answer_gate: Arc<tokio::sync::Semaphore>,
    ) -> tokio::task::JoinHandle<()> {
        crate::test_utils::spawn_scripted_iq_server(
            client,
            transport,
            script,
            hold_from,
            answer_gate,
        )
    }

    fn answer_gate() -> Arc<tokio::sync::Semaphore> {
        Arc::new(tokio::sync::Semaphore::new(0))
    }

    async fn gated_client() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<GatedSleepRuntime>,
    ) {
        let runtime = GatedSleepRuntime::new();
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime(
            crate::test_utils::create_test_backend().await,
            runtime.clone(),
        )
        .await;
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        (client, transport, runtime)
    }

    /// A client on a manually advanced virtual clock, for the floor
    /// tests whose deadlines and sleeps both read the instance clock.
    /// Nothing elapses unless the test advances it, so a frame's arrival
    /// relative to a floor deadline is exact, not tolerated.
    #[cfg(feature = "instance-clock")]
    async fn clocked_client() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<crate::VirtualClock>,
    ) {
        let clock = Arc::new(
            crate::VirtualClock::new(1_700_000_000_000, wacore::time::Instant::ZERO).unwrap(),
        );
        let backend: Arc<dyn wacore::store::traits::Backend> =
            Arc::new(wacore::store::InMemoryBackend::new().with_clock(clock.clone()));
        let runtime = Arc::new(crate::ClockedRuntime::new(
            Arc::new(crate::runtime_impl::TokioRuntime),
            clock.clone(),
        ));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_runtime(backend, runtime).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        (client, transport, clock)
    }

    /// Advance the virtual clock to `deadline` in bounded steps, asserting
    /// no new frame appears strictly before it. Scheduler sleeps register
    /// against absolute deadlines computed at merge time, so the frame
    /// cannot leave early no matter when in the stepping the scheduler
    /// first polls.
    #[cfg(feature = "instance-clock")]
    async fn advance_to_floor(
        clock: &crate::VirtualClock,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        deadline: wacore::time::Instant,
        frames: usize,
    ) {
        // Step to the deadline, then keep stepping within a bounded grace
        // while polling for the frame. The grace absorbs the scheduler
        // registering its sleeps one or two steps after the merge that
        // set the deadline — their wake instants can land that far past
        // it, never before it.
        let hard_cap = deadline + Duration::from_secs(2);
        while transport.sent().len() == frames {
            let now = clock.monotonic_time();
            assert!(
                now <= hard_cap,
                "no frame within the grace after the floor deadline {deadline:?}"
            );
            if now < deadline {
                let remaining = deadline.saturating_duration_since(now);
                clock
                    .advance(remaining.min(Duration::from_millis(100)))
                    .unwrap();
            } else {
                tokio::task::yield_now().await;
                if transport.sent().len() > frames {
                    break;
                }
                clock.advance(Duration::from_millis(100)).unwrap();
            }
            tokio::task::yield_now().await;
            if clock.monotonic_time() < deadline {
                assert_eq!(
                    transport.sent().len(),
                    frames,
                    "a frame left before its floor deadline at {:?}",
                    clock.monotonic_time()
                );
            }
        }
    }

    fn recorder_for(client: &Client) -> (FailureRecorder, Subscription) {
        let recorder = FailureRecorder::default();
        let subscription = recorder.subscribe(client);
        (recorder, subscription)
    }

    async fn first_global_error(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        script: Vec<GlobalStep>,
        answers: &Arc<tokio::sync::Semaphore>,
        code: u16,
        backoff: Option<u32>,
    ) -> (
        SyncScope,
        BatchedSyncOutcome,
        AppStateSyncFailure,
        tokio::task::JoinHandle<()>,
    ) {
        let server = spawn_global_server(client, transport, script, 1, Arc::clone(answers));
        let sync_client = Arc::clone(client);
        let (scope, attempt) = tokio::spawn(async move {
            let scope = sync_client.sync_scope(None);
            let attempt = sync_client
                .sync_collections_batched_attempt(vec![WAPatchName::Regular], scope)
                .await;
            (scope, attempt)
        })
        .await
        .expect("the sync task should not panic");
        let (outcome, error) = attempt;
        let err = error.expect("a global IQ error surfaces");
        match err.kind() {
            AppStateSyncFailureKind::Iq(crate::request::IqError::ServerError {
                code: got_code,
                backoff: got_backoff,
                ..
            }) => {
                assert_eq!(*got_code, code);
                assert_eq!(*got_backoff, backoff);
            }
            other => panic!("expected the typed global IQ error, got {other:?}"),
        }
        (scope, outcome, err, server)
    }

    async fn await_sleeps(runtime: &GatedSleepRuntime, count: usize) {
        crate::test_utils::poll_until("the gated scheduler sleeps to be recorded", || {
            runtime.recorded().len() >= count
        })
        .await;
    }

    async fn await_frames(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        count: usize,
    ) {
        crate::test_utils::poll_until("the expected frame on the wire", || {
            transport.sent().len() >= count
        })
        .await;
    }

    fn claim_present(client: &Client, key: RetryClaimKey) -> bool {
        let claims = client
            .app_state_syncing
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        matches!(
            claims.entries.get(&SyncRegistryKey::Claim(key)),
            Some(SyncRegistryEntry::Claim(_))
        )
    }

    /// Scheduler completion is claim release: the guard removes its claims
    /// when the scheduler future ends, whatever path ended it.
    async fn await_claim_released(client: &Arc<Client>, key: RetryClaimKey) {
        crate::test_utils::poll_until("the retry claim to release", || !claim_present(client, key))
            .await;
    }

    /// Web's global classification maps 400 to a fatal syncd error. A refused
    /// collection must be reported in `fatal`, nothing may be retried, and an
    /// initial sync must never settle its bootstrap on the back of it.
    #[tokio::test]
    async fn global_400_report_is_terminal_and_keeps_bootstrap_armed() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, err, server) = first_global_error(
            &client,
            &transport,
            vec![GlobalStep::Error("400", None)],
            &answers,
            400,
            None,
        )
        .await;
        client.settle_bootstrap(scope, true);
        assert!(client.needs_initial_full_sync.is_armed());

        client.report_background_attempt(
            "test global 400",
            scope,
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (outcome, Some(err)),
        );

        assert_eq!(
            recorder.records(),
            vec![FailureRecord {
                fatal: vec!["regular".to_owned()],
                retryable: Vec::new(),
                skipped: Vec::new(),
                connected: false,
            }]
        );
        assert_eq!(
            transport.sent().len(),
            1,
            "a fatal global error is not retried"
        );
        assert!(runtime.recorded().is_empty(), "nothing was scheduled");
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "a fatal refusal must not settle the bootstrap"
        );
        server.abort();
    }

    /// A global fatal that arrives on a retired connection is dropped whole:
    /// no event, no schedule, no second frame.
    #[tokio::test]
    async fn retired_global_400_report_publishes_and_schedules_nothing() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, err, server) = first_global_error(
            &client,
            &transport,
            vec![GlobalStep::Error("400", None)],
            &answers,
            400,
            None,
        )
        .await;
        client.set_generation_for_test(scope.generation() + 1, Ordering::SeqCst);
        runtime.arm_next_sleep();

        client.report_background_attempt(
            "test retired global 400",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular],
            (outcome, Some(err)),
        );

        // The claim decision is synchronous inside the report: a
        // scheduler would have claimed the name before returning, and
        // its gated budget sleep would be this runtime's recorded sleep.
        assert!(recorder.records().is_empty());
        assert!(runtime.recorded().is_empty());
        assert!(
            !claim_present(&client, RetryClaimKey::Batched(WAPatchName::Regular)),
            "a retired report registers no scheduler claim"
        );
        assert_eq!(transport.sent().len(), 1);
        server.abort();
    }

    /// Control: a retryable global error with no backoff hint keeps the local
    /// budget delay. One second is the first step of that budget.
    #[tokio::test]
    async fn global_503_without_backoff_keeps_the_local_retry_delay() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, err, server) = first_global_error(
            &client,
            &transport,
            vec![GlobalStep::Error("503", None)],
            &answers,
            503,
            None,
        )
        .await;

        runtime.arm_next_sleep();
        client.report_background_attempt(
            "test global 503",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular],
            (outcome, Some(err)),
        );
        await_sleeps(&runtime, 1).await;
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);
        assert_eq!(transport.sent().len(), 1, "the retry waits for its delay");

        runtime.release(1);
        await_frames(&transport, 2).await;
        answers.add_permits(1);
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::Regular)).await;
        assert!(
            recorder.records().is_empty(),
            "a clean retry reports nothing"
        );
        server.abort();
    }

    /// The `backoff` attribute is seconds in this SDK's IQ contract, so a hint
    /// of 2 floors the first retry at 2 seconds, and a hint on that retry
    /// floors the next one again. The virtual clock makes both deadlines
    /// exact: no frame leaves strictly before expiry, and each leaves at
    /// expiry once the scheduler is given its slices.
    #[cfg(feature = "instance-clock")]
    #[tokio::test]
    async fn global_503_backoff_in_seconds_floors_retry_after_retry() {
        let (client, transport, clock) = clocked_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, err, server) = first_global_error(
            &client,
            &transport,
            vec![
                GlobalStep::Error("503", Some("2")),
                GlobalStep::Error("503", Some("3")),
                GlobalStep::Clean,
            ],
            &answers,
            503,
            Some(2),
        )
        .await;

        let merged_at = clock.monotonic_time();
        client.report_background_attempt(
            "test global 503 backoff",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular],
            (outcome, Some(err)),
        );
        advance_to_floor(&clock, &transport, merged_at + Duration::from_secs(2), 1).await;
        await_frames(&transport, 2).await;

        answers.add_permits(1);
        let merged_at = clock.monotonic_time();
        advance_to_floor(&clock, &transport, merged_at + Duration::from_secs(3), 2).await;
        await_frames(&transport, 3).await;

        answers.add_permits(1);
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::Regular)).await;
        assert!(
            recorder.records().is_empty(),
            "a clean retry reports nothing"
        );
        server.abort();
    }

    /// Classification applies inside the scheduler too, not only at report
    /// time. A retry that meets a global 400 ends the schedule there.
    #[tokio::test]
    async fn global_400_during_a_batched_retry_is_terminal() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, err, server) = first_global_error(
            &client,
            &transport,
            vec![
                GlobalStep::Error("503", None),
                GlobalStep::Error("400", None),
                GlobalStep::Clean,
            ],
            &answers,
            503,
            None,
        )
        .await;
        client.settle_bootstrap(scope, true);

        runtime.arm_next_sleep();
        client.report_background_attempt(
            "test retry then global 400",
            scope,
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (outcome, Some(err)),
        );
        await_sleeps(&runtime, 1).await;
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);

        runtime.release(1);
        await_frames(&transport, 2).await;
        runtime.arm_next_sleep();
        answers.add_permits(1);
        crate::test_utils::poll_until("the fatal dispatch", || !recorder.records().is_empty())
            .await;

        assert_eq!(
            recorder.records(),
            vec![FailureRecord {
                fatal: vec!["regular".to_owned()],
                retryable: Vec::new(),
                skipped: Vec::new(),
                connected: false,
            }]
        );
        assert_eq!(
            transport.sent().len(),
            2,
            "no frame follows the fatal retry"
        );
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "a fatal retry must not settle the bootstrap"
        );
        server.abort();
    }

    /// The single-collection task path classifies its first answer too. A
    /// global 400 is reported fatal and never becomes a task retry.
    #[tokio::test]
    async fn task_global_400_is_terminal() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![GlobalStep::Error("400", None), GlobalStep::Clean],
            0,
            Arc::clone(&answers),
        );
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            task_client
                .process_sync_task(MajorSyncTask::AppStateSync {
                    name: WAPatchName::Regular,
                    full_sync: false,
                })
                .await;
        });
        await_frames(&transport, 1).await;
        answers.add_permits(1);
        task.await.expect("the task sync should not panic");

        assert_eq!(
            recorder.records(),
            vec![FailureRecord {
                fatal: vec!["regular".to_owned()],
                retryable: Vec::new(),
                skipped: Vec::new(),
                connected: false,
            }]
        );
        assert_eq!(transport.sent().len(), 1);
        assert!(runtime.recorded().is_empty());
        server.abort();
    }

    /// A retryable global answer to a task sync carries its backoff through
    /// the task scheduler, including a hint that arrives on a later retry.
    /// Deadlines are exact on the virtual clock: no frame before expiry.
    #[cfg(feature = "instance-clock")]
    #[tokio::test]
    async fn task_global_503_backoff_floors_retry_after_retry() {
        let (client, transport, clock) = clocked_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![
                GlobalStep::Error("503", Some("2")),
                GlobalStep::Error("503", Some("3")),
                GlobalStep::Error("400", None),
            ],
            0,
            Arc::clone(&answers),
        );
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            task_client
                .process_sync_task(MajorSyncTask::AppStateSync {
                    name: WAPatchName::Regular,
                    full_sync: false,
                })
                .await;
        });
        await_frames(&transport, 1).await;
        let merged_at = clock.monotonic_time();
        answers.add_permits(1);
        task.await.expect("the task sync should not panic");

        advance_to_floor(&clock, &transport, merged_at + Duration::from_secs(2), 1).await;
        await_frames(&transport, 2).await;

        let merged_at = clock.monotonic_time();
        answers.add_permits(1);
        advance_to_floor(&clock, &transport, merged_at + Duration::from_secs(3), 2).await;
        await_frames(&transport, 3).await;

        answers.add_permits(1);
        crate::test_utils::poll_until("the fatal dispatch", || !recorder.records().is_empty())
            .await;
        assert_eq!(
            recorder.records(),
            vec![FailureRecord {
                fatal: vec!["regular".to_owned()],
                retryable: Vec::new(),
                skipped: Vec::new(),
                connected: false,
            }],
            "the final retry meets a global 400 and ends the schedule"
        );
        assert_eq!(transport.sent().len(), 3);
        server.abort();
    }

    /// A held collection was never in the failing IQ. Labelling every
    /// requested name fatal strands it under the wrong bucket and loses the
    /// skip that says another sync covers it.
    #[tokio::test]
    async fn held_collection_is_skipped_not_fatal_on_global_400() {
        let (client, transport, _runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let _held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::RegularLow, SyncHolder::Sync)
            .expect("hold regular_low behind an equivalent sync");
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![GlobalStep::Error("400", None)],
            1,
            Arc::clone(&answers),
        );
        let scope = client.sync_scope(None);
        let requesting = Arc::clone(&client);
        let (outcome, error) = tokio::spawn(async move {
            requesting
                .sync_collections_batched_attempt(
                    vec![WAPatchName::RegularLow, WAPatchName::Regular],
                    scope,
                )
                .await
        })
        .await
        .expect("the sync task should not panic");
        assert_eq!(outcome.skipped, vec![WAPatchName::RegularLow]);
        assert_eq!(outcome.fatal, vec![WAPatchName::Regular]);
        assert!(outcome.retryable.is_empty());
        let err = error.expect("the one asked collection meets a global 400");
        assert!(matches!(
            err.kind(),
            AppStateSyncFailureKind::Iq(crate::request::IqError::ServerError { code: 400, .. })
        ));

        client.report_background_attempt(
            "test held plus global 400",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::RegularLow, WAPatchName::Regular],
            (outcome, Some(err)),
        );

        let records = recorder.records();
        assert_eq!(records.len(), 1, "one fatal report: {records:?}");
        assert_eq!(records[0].fatal, vec!["regular".to_owned()]);
        assert_eq!(records[0].skipped, vec!["regular_low".to_owned()]);
        assert!(records[0].retryable.is_empty());
        server.abort();
    }

    /// A refusal on a later page reaches only the collections that page
    /// asked about. A sibling that finished on page one is synced, not
    /// fatal.
    #[tokio::test]
    async fn later_page_global_400_is_fatal_only_for_refetching_collection() {
        let (client, transport, _runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let server_client = Arc::clone(&client);
        let server_transport = Arc::clone(&transport);
        let server = tokio::spawn(async move {
            let mut frame = 0usize;
            loop {
                let node = crate::test_utils::decode_sent_iq(&server_transport, frame).await;
                let node = node.get().to_owned();
                let id = node
                    .attrs()
                    .optional_string("id")
                    .expect("every IQ carries an id")
                    .into_owned();
                let response = if frame == 0 {
                    NodeBuilder::new("iq")
                        .attr("type", "result")
                        .attr("id", &id)
                        .attr("from", "s.whatsapp.net")
                        .children([NodeBuilder::new("sync")
                            .children([
                                NodeBuilder::new("collection")
                                    .attr("name", "regular")
                                    .attr("has_more_patches", "true")
                                    .build(),
                                NodeBuilder::new("collection")
                                    .attr("name", "regular_high")
                                    .build(),
                            ])
                            .build()])
                        .build()
                } else {
                    NodeBuilder::new("iq")
                        .attr("type", "error")
                        .attr("id", &id)
                        .attr("from", "s.whatsapp.net")
                        .children([NodeBuilder::new("error")
                            .attr("code", "400")
                            .attr("text", "global")
                            .build()])
                        .build()
                };
                crate::test_utils::answer_iq(&server_client, &id, &response).await;
                frame += 1;
            }
        });
        let scope = client.sync_scope(None);
        let requesting = Arc::clone(&client);
        let (outcome, error) = tokio::spawn(async move {
            requesting
                .sync_collections_batched_attempt(
                    vec![WAPatchName::Regular, WAPatchName::RegularHigh],
                    scope,
                )
                .await
        })
        .await
        .expect("the sync task should not panic");
        assert_eq!(outcome.synced, vec![WAPatchName::RegularHigh]);
        assert_eq!(outcome.fatal, vec![WAPatchName::Regular]);
        assert!(outcome.retryable.is_empty() && outcome.skipped.is_empty());
        let err = error.expect("the second page meets a global 400");
        assert!(matches!(
            err.kind(),
            AppStateSyncFailureKind::Iq(crate::request::IqError::ServerError { code: 400, .. })
        ));

        client.report_background_attempt(
            "test second page global 400",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            (outcome, Some(err)),
        );

        let records = recorder.records();
        assert_eq!(records.len(), 1, "one fatal report: {records:?}");
        assert_eq!(
            records[0].fatal,
            vec!["regular".to_owned()],
            "regular_high finished on page one and is not refused"
        );
        assert!(records[0].retryable.is_empty());
        assert!(records[0].skipped.is_empty());
        server.abort();
    }

    /// A task answer that lands after its connection retired belongs to the
    /// retired socket. It must not dispatch fatal or cancel the task: the
    /// retry scheduler rebinds and carries the request to the replacement.
    #[tokio::test]
    async fn task_global_400_after_generation_change_is_not_terminal() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![GlobalStep::Error("400", None), GlobalStep::Clean],
            0,
            Arc::clone(&answers),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            task_client
                .process_sync_task(MajorSyncTask::AppStateSync {
                    name: WAPatchName::Regular,
                    full_sync: false,
                })
                .await;
        });
        await_frames(&transport, 1).await;
        runtime.arm_next_sleep();
        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        // Model the replacement connection authenticating: can_reach_server
        // reads the authenticated generation, and no <success> lands in
        // this fixture on its own.
        client
            .authenticated_generation
            .store(generation + 1, Ordering::SeqCst);
        answers.add_permits(1);
        task.await.expect("the task sync should not panic");

        await_sleeps(&runtime, 1).await;
        assert_eq!(
            runtime.recorded(),
            vec![Duration::from_secs(1)],
            "the retry is scheduled on the local budget with no hint applied"
        );
        assert!(
            recorder.records().is_empty(),
            "a retired connection's refusal must not be published"
        );

        runtime.release(1);
        await_frames(&transport, 2).await;
        answers.add_permits(1);
        await_claim_released(
            &client,
            RetryClaimKey::Task {
                name: WAPatchName::Regular,
                full_sync: false,
            },
        )
        .await;
        assert!(recorder.records().is_empty());
        server.abort();
    }

    /// The task retry revalidates its attempt scope on the way back, just
    /// like the initial task. A fatal answer that lands after generation
    /// change does not dispatch and does not end the schedule: the loop
    /// rebinds and carries the task to the replacement connection.
    #[tokio::test]
    async fn task_retry_global_400_after_generation_change_does_not_terminate() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![
                GlobalStep::Error("503", None),
                GlobalStep::Error("400", None),
                GlobalStep::Clean,
            ],
            0,
            Arc::clone(&answers),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            task_client
                .process_sync_task(MajorSyncTask::AppStateSync {
                    name: WAPatchName::Regular,
                    full_sync: false,
                })
                .await;
        });
        await_frames(&transport, 1).await;
        runtime.arm_next_sleep();
        answers.add_permits(1);
        task.await.expect("the task sync should not panic");
        await_sleeps(&runtime, 1).await;
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);

        runtime.release(1);
        await_frames(&transport, 2).await;
        runtime.arm_next_sleep();
        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation + 1, Ordering::SeqCst);
        answers.add_permits(1);

        await_sleeps(&runtime, 2).await;
        assert_eq!(
            runtime.recorded(),
            vec![Duration::from_secs(1), Duration::from_secs(2)],
            "the retired answer neither dispatches nor floors the next retry"
        );
        // The gated budget sleep above is the witness: the scheduler
        // reached that sleep only after deciding not to dispatch, and
        // it cannot send again until the gate is released.
        assert_eq!(transport.sent().len(), 2);
        assert!(recorder.records().is_empty());

        runtime.release(1);
        await_frames(&transport, 3).await;
        answers.add_permits(1);
        await_claim_released(
            &client,
            RetryClaimKey::Task {
                name: WAPatchName::Regular,
                full_sync: false,
            },
        )
        .await;
        assert!(recorder.records().is_empty());
        server.abort();
    }

    /// A generation that retires while the initial task waits for its
    /// reservation must not spend its attempt on a send bound to the
    /// retired scope: nothing reaches the wire for it, the full_sync
    /// request is carried to the replacement by the task scheduler, and
    /// the replacement's own 400 there publishes as live.
    #[tokio::test]
    async fn task_retired_before_send_carries_full_sync_to_replacement() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![GlobalStep::Error("400", None)],
            0,
            Arc::clone(&answers),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::Sync)
            .expect("hold regular behind an equivalent sync");
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            task_client
                .process_sync_task(MajorSyncTask::AppStateSync {
                    name: WAPatchName::Regular,
                    full_sync: true,
                })
                .await;
        });
        crate::test_utils::poll_until("the reservation wait to park", || {
            client.app_state_syncing.released.total_listeners() >= 1
        })
        .await;
        runtime.arm_next_sleep();
        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation + 1, Ordering::SeqCst);
        drop(held);

        await_sleeps(&runtime, 1).await;
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);
        assert!(
            transport.sent().is_empty(),
            "no attempt is spent on the retired scope"
        );
        assert!(
            claim_present(
                &client,
                RetryClaimKey::Task {
                    name: WAPatchName::Regular,
                    full_sync: true,
                }
            ),
            "the full_sync request is carried by the task scheduler"
        );
        task.await.expect("the task sync should not panic");

        runtime.release(1);
        await_frames(&transport, 1).await;
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let sent = sent.get().to_owned();
        let collections = sent
            .get_optional_child("sync")
            .expect("the retry is a sync IQ")
            .get_children_by_tag("collection")
            .collect::<Vec<_>>();
        assert_eq!(collections.len(), 1);
        assert_eq!(
            collections[0]
                .attrs()
                .optional_string("return_snapshot")
                .as_deref(),
            Some("true"),
            "the replacement attempt is still the full sync that was asked for"
        );
        answers.add_permits(1);
        crate::test_utils::poll_until("the live fatal dispatch", || !recorder.records().is_empty())
            .await;
        assert_eq!(
            recorder.records(),
            vec![FailureRecord {
                fatal: vec!["regular".to_owned()],
                retryable: Vec::new(),
                skipped: Vec::new(),
                connected: false,
            }],
            "the replacement's own 400 publishes instead of being lost with the retired attempt"
        );
        await_claim_released(
            &client,
            RetryClaimKey::Task {
                name: WAPatchName::Regular,
                full_sync: true,
            },
        )
        .await;
        server.abort();
    }

    /// An unauthenticated client has no bound connection to send on. The
    /// batch must send nothing and leave every name owed, never fall
    /// through to the legacy unbound send.
    #[tokio::test]
    async fn unauthenticated_batch_sends_nothing_and_leaves_names_owed() {
        // Built through the backend entry point so the fixture stays
        // genuinely unauthenticated (the default IQ fixture now
        // authenticates, like a live connection).
        let (client, transport) = crate::test_utils::create_iq_test_client_with_backend(
            crate::test_utils::create_test_backend().await,
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        assert!(
            !client.can_reach_server(),
            "the fixture really is unauthenticated"
        );
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![GlobalStep::Clean],
            0,
            Arc::clone(&answers),
        );
        let scope = client.sync_scope(None);
        let (outcome, error) = client
            .sync_collections_batched_attempt(vec![WAPatchName::Regular], scope)
            .await;
        assert!(transport.sent().is_empty(), "nothing is sent pre-auth");
        assert!(error.is_none(), "pre-auth is not a failure: {error:?}");
        assert_eq!(outcome.retryable, vec![WAPatchName::Regular]);
        assert!(!outcome.reached_server());
        server.abort();
    }

    /// A duplicate for a just-synced name that merges while the round is
    /// still in flight is late work owed by the same owner. The claim
    /// must survive the round so the duplicate and any later report
    /// stay with one owner instead of spawning a second one.
    #[tokio::test]
    async fn late_duplicate_during_fetch_keeps_the_completed_names_claim() {
        let (client, transport, runtime) = gated_client().await;
        let (_recorder, _subscription) = recorder_for(&client);
        let scope = client.sync_scope(None);
        runtime.arm_next_sleep();
        client.schedule_app_state_retry(
            vec![WAPatchName::RegularHigh, WAPatchName::RegularLow],
            scope,
            SyncSettles::JustTheCollections,
            false,
        );
        await_sleeps(&runtime, 1).await;
        runtime.release(1);
        await_frames(&transport, 1).await;

        // A duplicate for RegularHigh lands while the round is in flight,
        // carrying a short floor that must survive on the one owner.
        client.schedule_app_state_retry_with_delay_floor(
            vec![WAPatchName::RegularHigh],
            scope,
            SyncSettles::JustTheCollections,
            false,
            Duration::from_millis(1),
        );
        let owner_before = {
            let claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match claims
                .entries
                .get(&SyncRegistryKey::Claim(RetryClaimKey::Batched(
                    WAPatchName::RegularHigh,
                ))) {
                Some(SyncRegistryEntry::Claim(shared)) => Arc::clone(shared),
                _ => panic!("the owner claim is registered"),
            }
        };
        assert!(
            owner_before.not_before().is_some(),
            "the late duplicate's floor merged into the owner"
        );

        runtime.arm_next_sleep();
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &id,
            &batch_result(&id, &[("regular_high", None), ("regular_low", Some("500"))]),
        )
        .await;
        await_sleeps(&runtime, 2).await;

        assert!(
            claim_present(&client, RetryClaimKey::Batched(WAPatchName::RegularHigh)),
            "late work for the synced name keeps its claim"
        );
        client.schedule_app_state_retry(
            vec![WAPatchName::RegularHigh],
            scope,
            SyncSettles::JustTheCollections,
            false,
        );
        let claim_shared = |name: WAPatchName| {
            let claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match claims
                .entries
                .get(&SyncRegistryKey::Claim(RetryClaimKey::Batched(name)))
            {
                Some(SyncRegistryEntry::Claim(shared)) => Some(Arc::clone(shared)),
                _ => None,
            }
        };
        let high_shared = claim_shared(WAPatchName::RegularHigh).expect("high claim");
        let low_shared = claim_shared(WAPatchName::RegularLow).expect("low claim");
        assert!(
            Arc::ptr_eq(&high_shared, &low_shared),
            "one owner owns both names after the late duplicates"
        );
        assert!(
            Arc::ptr_eq(&high_shared, &owner_before),
            "the late duplicates never spawned a second owner"
        );

        runtime.release(1);
        await_frames(&transport, 2).await;
        let mut asked = crate::test_utils::asked_collections(&transport, 1).await;
        asked.sort_unstable();
        assert_eq!(
            asked,
            vec!["regular_high".to_owned(), "regular_low".to_owned()],
            "the next round fetches the owed sibling and the late duplicate"
        );
        let sent = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &id,
            &batch_result(&id, &[("regular_high", None), ("regular_low", None)]),
        )
        .await;
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).await;
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::RegularHigh)).await;
    }

    /// A batched retry that completes one name while a sibling remains
    /// owed releases that name's claim promptly. A fresh notification for
    /// the completed name then gets its own scheduler and budget instead
    /// of merging into the sibling's remaining attempts.
    #[tokio::test]
    async fn completed_name_claim_is_released_while_sibling_remains_owed() {
        let (client, transport, runtime) = gated_client().await;
        let (_recorder, _subscription) = recorder_for(&client);
        let scope = client.sync_scope(None);
        runtime.arm_next_sleep();
        client.schedule_app_state_retry(
            vec![WAPatchName::RegularHigh, WAPatchName::RegularLow],
            scope,
            SyncSettles::JustTheCollections,
            false,
        );
        await_sleeps(&runtime, 1).await;
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);

        runtime.release(1);
        await_frames(&transport, 1).await;
        runtime.arm_next_sleep();
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &id,
            &batch_result(&id, &[("regular_high", None), ("regular_low", Some("500"))]),
        )
        .await;
        await_sleeps(&runtime, 2).await;
        assert!(
            claim_present(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)),
            "the sibling scheduler is still parked on its next budget sleep"
        );
        crate::test_utils::poll_until("the completed name's claim to be released", || {
            !claim_present(&client, RetryClaimKey::Batched(WAPatchName::RegularHigh))
        })
        .await;

        let claim_shared = |name: WAPatchName| {
            let claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match claims
                .entries
                .get(&SyncRegistryKey::Claim(RetryClaimKey::Batched(name)))
            {
                Some(SyncRegistryEntry::Claim(shared)) => Some(Arc::clone(shared)),
                _ => None,
            }
        };
        let sibling_shared =
            claim_shared(WAPatchName::RegularLow).expect("the sibling claim is still registered");
        client.schedule_app_state_retry(
            vec![WAPatchName::RegularHigh],
            scope,
            SyncSettles::JustTheCollections,
            false,
        );
        let fresh_shared = claim_shared(WAPatchName::RegularHigh)
            .expect("the fresh notification claims the completed name");
        assert!(
            !Arc::ptr_eq(&sibling_shared, &fresh_shared),
            "a fresh notification for a completed name gets its own scheduler, not the sibling's"
        );

        runtime.release(1);
        await_frames(&transport, 2).await;
        let sent = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        crate::test_utils::answer_iq(&client, &id, &batch_result(&id, &[("regular_low", None)]))
            .await;
        await_frames(&transport, 3).await;
        let sent = crate::test_utils::decode_sent_iq(&transport, 2).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        crate::test_utils::answer_iq(&client, &id, &batch_result(&id, &[("regular_high", None)]))
            .await;
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).await;
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::RegularHigh)).await;
    }

    /// A task owner created beside a floored sibling copies that floor at
    /// creation, and a batched owner created beside a floored task does
    /// the same. Without the copy, the new owner waits only its own empty
    /// floor, defers at the send-path recheck against the sibling's
    /// deadline every round, and exhausts its rounds without sending or
    /// spawning a successor — for a `full_sync` task, the snapshot
    /// request simply disappears.
    #[tokio::test]
    async fn a_new_owner_copies_its_sibling_floor_at_creation() {
        let (client, transport, runtime) = gated_client().await;
        let scope = client.sync_scope(None);
        let claim_shared = |key: RetryClaimKey| {
            let claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match claims.entries.get(&SyncRegistryKey::Claim(key)) {
                Some(SyncRegistryEntry::Claim(shared)) => Arc::clone(shared),
                _ => panic!("the claim is registered"),
            }
        };

        runtime.arm_next_sleep();
        client.schedule_app_state_retry_with_delay_floor(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::JustTheCollections,
            false,
            Duration::from_secs(3600),
        );
        let batched = claim_shared(RetryClaimKey::Batched(WAPatchName::Regular));
        let sibling_deadline = batched.not_before().expect("the batched floor is set");

        client.schedule_app_state_task_retry(WAPatchName::Regular, true);
        let task = claim_shared(RetryClaimKey::Task {
            name: WAPatchName::Regular,
            full_sync: true,
        });
        assert_eq!(
            task.not_before(),
            Some(sibling_deadline),
            "the full-sync task copies the sibling floor instead of deferring against it"
        );

        // The mirror direction: a batched owner beside a floored task.
        client.schedule_app_state_task_retry_with_delay_floor(
            WAPatchName::RegularLow,
            false,
            Duration::from_secs(3600),
        );
        let task = claim_shared(RetryClaimKey::Task {
            name: WAPatchName::RegularLow,
            full_sync: false,
        });
        let task_deadline = task.not_before().expect("the task floor is set");
        client.schedule_app_state_retry(
            vec![WAPatchName::RegularLow],
            scope,
            SyncSettles::JustTheCollections,
            false,
        );
        let batched = claim_shared(RetryClaimKey::Batched(WAPatchName::RegularLow));
        assert_eq!(
            batched.not_before(),
            Some(task_deadline),
            "the batched owner copies the task sibling's floor"
        );
        assert!(
            transport.sent().is_empty(),
            "no owner sends ahead of the floor it copied"
        );
    }

    /// While an InitialSync owner still owes a sibling, a name it settled
    /// fatally keeps its claim: the claim is the only link a later
    /// InitialSync report for that name can discover, and releasing it
    /// would let that report's clean round settle the bootstrap gate
    /// while the sibling is still owed. The later report merges into the
    /// unfinished owner, and the gate stands down only once both names
    /// land clean in its rounds.
    #[tokio::test]
    async fn a_fatal_name_keeps_its_claim_while_bootstrap_sibling_is_owed() {
        let (client, transport, runtime) = gated_client().await;
        let (_recorder, _subscription) = recorder_for(&client);
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        runtime.arm_next_sleep();
        client.schedule_app_state_retry(
            vec![WAPatchName::Regular, WAPatchName::RegularLow],
            scope,
            SyncSettles::InitialSync,
            false,
        );
        await_sleeps(&runtime, 1).await;
        runtime.release(1);
        await_frames(&transport, 1).await;
        runtime.arm_next_sleep();
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &id,
            &batch_result(
                &id,
                &[("regular", Some("400")), ("regular_low", Some("500"))],
            ),
        )
        .await;
        await_sleeps(&runtime, 2).await;
        assert!(
            claim_present(&client, RetryClaimKey::Batched(WAPatchName::Regular)),
            "the fatal name keeps its claim while the bootstrap sibling is owed"
        );
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the sibling still owed keeps the gate armed"
        );

        let claim_shared = |name: WAPatchName| {
            let claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match claims
                .entries
                .get(&SyncRegistryKey::Claim(RetryClaimKey::Batched(name)))
            {
                Some(SyncRegistryEntry::Claim(shared)) => Arc::clone(shared),
                _ => panic!("the claim is registered"),
            }
        };
        let owner = claim_shared(WAPatchName::RegularLow);
        client.schedule_app_state_retry(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::InitialSync,
            false,
        );
        assert!(
            Arc::ptr_eq(&owner, &claim_shared(WAPatchName::Regular)),
            "the later InitialSync report merges into the unfinished owner"
        );

        runtime.release(1);
        await_frames(&transport, 2).await;
        let sent = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &id,
            &batch_result(&id, &[("regular", None), ("regular_low", None)]),
        )
        .await;
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::Regular)).await;
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "both names clean in the one owner settles the gate"
        );
    }

    /// A name that settled, kept its claim as the bootstrap link, and
    /// merged back before the owner's final admission is new work: when
    /// the owner exhausts with it still owed, it keeps a fresh-budget
    /// successor instead of dying with the sibling's budget. The
    /// exhausted sibling stays stranded, so the gate stays armed.
    #[tokio::test]
    async fn a_remerged_settled_name_keeps_a_successor_at_exhaustion() {
        let (client, transport, runtime) = gated_client().await;
        let (_recorder, _subscription) = recorder_for(&client);
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        runtime.arm_next_sleep();
        client.schedule_app_state_retry(
            vec![WAPatchName::Regular, WAPatchName::RegularLow],
            scope,
            SyncSettles::InitialSync,
            false,
        );
        await_sleeps(&runtime, 1).await;
        let owner = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow))
            .expect("the owner claim is registered");
        for frame in 0..8 {
            runtime.release(1);
            await_frames(&transport, frame + 1).await;
            runtime.arm_next_sleep();
            let pairs: &[(&str, Option<&str>)] = if frame == 0 {
                &[("regular", Some("400")), ("regular_low", Some("500"))]
            } else {
                &[("regular", Some("500")), ("regular_low", Some("500"))]
            };
            answer_frame_at(&client, &transport, frame, pairs).await;
            if frame == 0 {
                await_sleeps(&runtime, 2).await;
                client.schedule_app_state_retry(
                    vec![WAPatchName::Regular],
                    scope,
                    SyncSettles::InitialSync,
                    false,
                );
            } else if frame < 7 {
                await_sleeps(&runtime, frame + 2).await;
            }
        }
        crate::test_utils::poll_until("the successor claim", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
                .is_some_and(|shared| !Arc::ptr_eq(&shared, &owner))
                && !claim_present(&client, RetryClaimKey::Batched(WAPatchName::RegularLow))
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the exhausted sibling keeps the gate armed"
        );
        await_sleeps(&runtime, 9).await;
        runtime.release(1);
        await_frames(&transport, 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::Regular)).await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the successor cleaning its name does not settle over the stranded sibling"
        );
    }

    /// A ready 400 that lands after the attempt's captured shutdown signal
    /// fired, with the generation unchanged, belongs to the retiring
    /// socket: the scheduler publishes nothing for it and quietly retains
    /// the unfinished work for the replacement under a fresh budget.
    #[tokio::test]
    async fn scheduler_ready_400_after_shutdown_signal_retains_quietly() {
        let (client, transport, runtime) = gated_client().await;
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, err, server) = first_global_error(
            &client,
            &transport,
            vec![
                GlobalStep::Error("503", None),
                GlobalStep::Error("400", None),
                GlobalStep::Clean,
            ],
            &answers,
            503,
            None,
        )
        .await;

        runtime.arm_next_sleep();
        client.report_background_attempt(
            "test scheduler shutdown race",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular],
            (outcome, Some(err)),
        );
        await_sleeps(&runtime, 1).await;
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);

        runtime.release(1);
        await_frames(&transport, 2).await;
        runtime.arm_next_sleep();
        client.notify_connection_shutdown();
        answers.add_permits(1);

        await_sleeps(&runtime, 2).await;
        assert_eq!(
            runtime.recorded(),
            vec![Duration::from_secs(1), Duration::from_secs(1)],
            "retention registers a fresh scheduler on its own budget sleep"
        );
        assert!(
            recorder.records().is_empty(),
            "a ready 400 racing the fired signal must not publish: {:?}",
            recorder.records()
        );
        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation + 1, Ordering::SeqCst);
        client.reset_connection_shutdown();
        runtime.release(1);
        await_frames(&transport, 3).await;
        assert!(
            recorder.records().is_empty(),
            "a ready 400 racing the fired signal must not publish: {:?}",
            recorder.records()
        );
        answers.add_permits(1);
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::Regular)).await;
        assert!(
            recorder.records().is_empty(),
            "quiet retention publishes nothing at any point: {:?}",
            recorder.records()
        );
        server.abort();
    }

    /// The 503 twin: a ready hinted refusal racing the fired signal must
    /// not install its floor on the retiring socket's scheduler. The work
    /// is retained quietly and refetched promptly on the replacement.
    #[tokio::test]
    async fn scheduler_ready_503_after_shutdown_signal_retains_without_floor() {
        let (client, transport, runtime) = gated_client().await;
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, err, server) = first_global_error(
            &client,
            &transport,
            vec![
                GlobalStep::Error("503", None),
                GlobalStep::Error("503", Some("3600")),
                GlobalStep::Clean,
            ],
            &answers,
            503,
            None,
        )
        .await;

        runtime.arm_next_sleep();
        client.report_background_attempt(
            "test scheduler shutdown floor race",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular],
            (outcome, Some(err)),
        );
        await_sleeps(&runtime, 1).await;
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);

        runtime.release(1);
        await_frames(&transport, 2).await;
        runtime.arm_next_sleep();
        client.notify_connection_shutdown();
        answers.add_permits(1);

        await_sleeps(&runtime, 2).await;
        assert_eq!(
            runtime.recorded(),
            vec![Duration::from_secs(1), Duration::from_secs(1)],
            "retention registers a fresh scheduler instead of flooring this one"
        );
        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation + 1, Ordering::SeqCst);
        client.reset_connection_shutdown();
        runtime.release(1);
        await_frames(&transport, 3).await;
        assert!(
            recorder.records().is_empty(),
            "the floored refusal must not publish: {:?}",
            recorder.records()
        );
        answers.add_permits(1);
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::Regular)).await;
        server.abort();
    }

    /// A default batch whose connection retires while it is gated in
    /// `get_version`, after its scope check and before its send, sends
    /// nothing on the replacement under the retired scope and spends no
    /// attempt. The retry on the replacement then applies its own live
    /// 400.
    #[tokio::test]
    async fn default_batch_retired_during_version_read_sends_nothing_on_replacement() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let backend_dyn: Arc<dyn wacore::store::traits::Backend> = backend.clone();
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime(
            backend_dyn,
            Arc::new(crate::runtime_impl::TokioRuntime),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![GlobalStep::Error("400", None)],
            0,
            Arc::clone(&answers),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let scope = client.sync_scope(None);
        let gate = Arc::new(async_lock::Barrier::new(2));
        backend.gate_next_version_read(Arc::clone(&gate));
        let batch_client = Arc::clone(&client);
        let batch = tokio::spawn(async move {
            batch_client
                .sync_collections_batched_attempt(
                    vec![WAPatchName::Regular, WAPatchName::RegularLow],
                    scope,
                )
                .await
        });
        gate.wait().await;
        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation + 1, Ordering::SeqCst);
        gate.wait().await;

        let (outcome, error) = tokio::time::timeout(Duration::from_secs(5), batch)
            .await
            .expect("the bound batch settles without sending on the replacement")
            .expect("the batch task should not panic");
        assert!(
            error.is_none(),
            "pre-send retirement is not a failure: {error:?}"
        );
        assert!(
            transport.sent().is_empty(),
            "zero send on the replacement under the retired scope, sent {} frames",
            transport.sent().len()
        );
        assert!(
            !outcome.reached_server(),
            "no attempt was spent on the retired scope"
        );
        assert_eq!(
            outcome.retryable.len(),
            2,
            "both collections stay owed: {:?}",
            outcome.retryable
        );

        let scope_b = client.sync_scope(None);
        let batch_client = Arc::clone(&client);
        let batch = tokio::spawn(async move {
            batch_client
                .sync_collections_batched_attempt(
                    vec![WAPatchName::Regular, WAPatchName::RegularLow],
                    scope_b,
                )
                .await
        });
        await_frames(&transport, 1).await;
        answers.add_permits(1);
        let (outcome, error) = batch.await.expect("the batch task should not panic");
        let error = error.expect("the replacement attempt meets the live 400");
        assert_eq!(
            global_iq_outcome(&error),
            Some(GlobalIqOutcome::Fatal),
            "the replacement's own 400 applies as live"
        );
        assert_eq!(
            outcome.fatal.len(),
            2,
            "both refused collections are fatal: {:?}",
            outcome.fatal
        );
        assert!(outcome.reached_server(), "a sent attempt still counts");
        server.abort();
    }

    /// Partial control for the same crossing: page one was sent on the
    /// retired connection and applied, so its reached-server evidence
    /// stands, but page two sends nothing on the replacement.
    #[tokio::test]
    async fn default_batch_retired_on_second_page_preserves_first_page_evidence() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let backend_dyn: Arc<dyn wacore::store::traits::Backend> = backend.clone();
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime(
            backend_dyn,
            Arc::new(crate::runtime_impl::TokioRuntime),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let answers = answer_gate();
        let server = spawn_mixed_server(
            &client,
            &transport,
            vec![MixedStep::MixedPage("500"), MixedStep::Global("400", None)],
            0,
            Arc::clone(&answers),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let scope = client.sync_scope(None);
        let batch_client = Arc::clone(&client);
        let batch = tokio::spawn(async move {
            batch_client
                .sync_collections_batched_attempt(
                    vec![WAPatchName::Regular, WAPatchName::RegularHigh],
                    scope,
                )
                .await
        });
        await_frames(&transport, 1).await;
        let gate = Arc::new(async_lock::Barrier::new(2));
        // Park the second `regular` version read, not the first. The
        // first belongs to page-one application. The next one is the
        // page-two request construction read, which sits between the
        // loop-top scope check and the tracked send this test covers.
        // Page-one outcome is recorded by the time the batch gets
        // there: its only `regular` application read already passed.
        backend.gate_version_read_after(Some("regular"), 1, Arc::clone(&gate));
        answers.add_permits(1);
        gate.wait().await;
        assert_eq!(
            transport.sent().len(),
            1,
            "page two is constructed but not sent while parked"
        );
        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation + 1, Ordering::SeqCst);
        gate.wait().await;

        let (outcome, error) = tokio::time::timeout(Duration::from_secs(5), batch)
            .await
            .expect("the bound batch settles after the retired page")
            .expect("the batch task should not panic");
        assert!(error.is_none(), "pre-send retirement: {error:?}");
        assert_eq!(
            transport.sent().len(),
            1,
            "page two sends nothing on the replacement"
        );
        assert!(
            outcome.reached_server(),
            "page one's send still counts as reached server"
        );
        assert!(
            outcome.retryable.contains(&WAPatchName::Regular),
            "the paging collection stays owed: {:?}",
            outcome.retryable
        );
        assert!(
            outcome.retryable.contains(&WAPatchName::RegularHigh),
            "page one's RegularHigh outcome was recorded before the              generation rotated: {:?}",
            outcome.retryable
        );
        server.abort();
    }

    /// Same-generation shutdown is revalidated the same way: a fatal answer
    /// that lands after the client finished is not published. The task is
    /// still handed to the scheduler, which exits on its terminal check.
    #[tokio::test]
    async fn task_global_400_after_shutdown_is_not_published() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![GlobalStep::Error("400", None), GlobalStep::Clean],
            0,
            Arc::clone(&answers),
        );
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            task_client
                .process_sync_task(MajorSyncTask::AppStateSync {
                    name: WAPatchName::Regular,
                    full_sync: false,
                })
                .await;
        });
        await_frames(&transport, 1).await;
        runtime.arm_next_sleep();
        client.signal_shutdown_sync();
        answers.add_permits(1);
        task.await.expect("the task sync should not panic");

        await_sleeps(&runtime, 1).await;
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);
        assert!(
            recorder.records().is_empty(),
            "a refusal that lands after shutdown is not published"
        );
        assert_eq!(transport.sent().len(), 1);
        server.abort();
    }

    /// The manual resync contract is unchanged by the attempt path: a
    /// global refusal still surfaces as the typed IQ error inside the
    /// public error, code and hint intact.
    #[tokio::test]
    async fn manual_resync_global_error_keeps_its_typed_source() {
        let (client, transport, _runtime) = gated_client().await;
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![GlobalStep::Error("503", Some("30"))],
            usize::MAX,
            Arc::clone(&answers),
        );
        let resync_client = Arc::clone(&client);
        let result = tokio::spawn(async move {
            resync_client
                .resync_app_state([WAPatchName::Regular], AppStateResyncMode::Incremental)
                .await
        })
        .await
        .expect("the resync task should not panic");
        let err = result.expect_err("a global refusal reaches no report bucket here");
        assert!(matches!(err, AppStateError::Internal(_)), "got {err:?}");
        let iq = crate::error::ErrorChainExt::sources(&err)
            .find_map(|source| source.downcast_ref::<crate::request::IqError>())
            .expect("the typed IQ error stays in the public error chain");
        assert!(
            matches!(
                iq,
                crate::request::IqError::ServerError {
                    code: 503,
                    backoff: Some(30),
                    ..
                }
            ),
            "got {iq:?}"
        );
        server.abort();
    }

    #[derive(Clone, Copy)]
    enum MixedStep {
        Global(&'static str, Option<&'static str>),
        /// Page one: `regular` asks for another page, `regular_high` carries
        /// a per-collection error with this code.
        MixedPage(&'static str),
        Clean,
    }

    fn spawn_mixed_server(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        script: Vec<MixedStep>,
        hold_from: usize,
        answer_gate: Arc<tokio::sync::Semaphore>,
    ) -> tokio::task::JoinHandle<()> {
        let client = Arc::clone(client);
        let transport = Arc::clone(transport);
        tokio::spawn(async move {
            let mut frame = 0usize;
            loop {
                let node = crate::test_utils::decode_sent_iq(&transport, frame).await;
                let node = node.get().to_owned();
                let id = node
                    .attrs()
                    .optional_string("id")
                    .expect("every IQ carries an id")
                    .into_owned();
                if frame >= hold_from {
                    answer_gate
                        .clone()
                        .acquire_owned()
                        .await
                        .expect("answer gate semaphore is never closed")
                        .forget();
                }
                let response = match script.get(frame) {
                    Some(MixedStep::MixedPage(sibling_code)) => NodeBuilder::new("iq")
                        .attr("type", "result")
                        .attr("id", &id)
                        .attr("from", "s.whatsapp.net")
                        .children([NodeBuilder::new("sync")
                            .children([
                                NodeBuilder::new("collection")
                                    .attr("name", "regular")
                                    .attr("has_more_patches", "true")
                                    .build(),
                                NodeBuilder::new("collection")
                                    .attr("name", "regular_high")
                                    .attr("type", "error")
                                    .children([NodeBuilder::new("error")
                                        .attr("code", *sibling_code)
                                        .attr("text", "")
                                        .build()])
                                    .build(),
                            ])
                            .build()])
                        .build(),
                    Some(MixedStep::Global(code, backoff)) => {
                        let mut error = NodeBuilder::new("error")
                            .attr("code", *code)
                            .attr("text", "global");
                        if let Some(backoff) = backoff {
                            error = error.attr("backoff", *backoff);
                        }
                        NodeBuilder::new("iq")
                            .attr("type", "error")
                            .attr("id", &id)
                            .attr("from", "s.whatsapp.net")
                            .children([error.build()])
                            .build()
                    }
                    _ => {
                        let collections: Vec<_> = node
                            .get_optional_child("sync")
                            .expect("sync child")
                            .get_children_by_tag("collection")
                            .map(|collection| {
                                NodeBuilder::new("collection")
                                    .attr(
                                        "name",
                                        collection
                                            .attrs()
                                            .optional_string("name")
                                            .expect("every collection is named")
                                            .into_owned(),
                                    )
                                    .build()
                            })
                            .collect();
                        NodeBuilder::new("iq")
                            .attr("type", "result")
                            .attr("id", &id)
                            .attr("from", "s.whatsapp.net")
                            .children([NodeBuilder::new("sync").children(collections).build()])
                            .build()
                    }
                };
                crate::test_utils::answer_iq_if_waiting(&client, &id, &response).await;
                frame += 1;
            }
        })
    }

    async fn mixed_attempt(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        script: Vec<MixedStep>,
        hold_from: usize,
        answers: &Arc<tokio::sync::Semaphore>,
    ) -> (
        SyncScope,
        BatchedSyncOutcome,
        Option<AppStateSyncFailure>,
        tokio::task::JoinHandle<()>,
    ) {
        let server = spawn_mixed_server(client, transport, script, hold_from, Arc::clone(answers));
        let requesting = Arc::clone(client);
        let (scope, attempt) = tokio::spawn(async move {
            let scope = requesting.sync_scope(None);
            let attempt = requesting
                .sync_collections_batched_attempt(
                    vec![WAPatchName::Regular, WAPatchName::RegularHigh],
                    scope,
                )
                .await;
            (scope, attempt)
        })
        .await
        .expect("the sync task should not panic");
        let (outcome, error) = attempt;
        (scope, outcome, error, server)
    }

    /// A global fatal on page two ends only its own collections. An earlier
    /// retryable sibling stays owed and is scheduled on the ordinary budget.
    #[tokio::test]
    async fn report_global_400_schedules_earlier_retryable_sibling() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, error, server) = mixed_attempt(
            &client,
            &transport,
            vec![
                MixedStep::MixedPage("500"),
                MixedStep::Global("400", None),
                MixedStep::Clean,
            ],
            2,
            &answers,
        )
        .await;
        assert_eq!(outcome.fatal, vec![WAPatchName::Regular]);
        assert_eq!(outcome.retryable, vec![WAPatchName::RegularHigh]);
        let err = error.expect("page two meets a global 400");

        runtime.arm_next_sleep();
        client.report_background_attempt(
            "test fatal with retryable sibling",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            (outcome, Some(err)),
        );
        await_sleeps(&runtime, 1).await;
        let records = recorder.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].fatal, vec!["regular".to_owned()]);
        assert_eq!(records[0].retryable, vec!["regular_high".to_owned()]);
        assert_eq!(
            runtime.recorded(),
            vec![Duration::from_secs(1)],
            "the retryable sibling is scheduled on the ordinary budget"
        );

        runtime.release(1);
        await_frames(&transport, 3).await;
        answers.add_permits(1);
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::RegularHigh)).await;
        assert_eq!(transport.sent().len(), 3);
        assert_eq!(
            recorder.records().len(),
            1,
            "no second dispatch on clean completion"
        );
        server.abort();
    }

    /// The scheduler form of the same case: its retry meets the fatal page
    /// two answer and must keep the earlier retryable sibling queued.
    #[tokio::test]
    async fn scheduler_global_400_continues_with_earlier_retryable_sibling() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, error, server) = mixed_attempt(
            &client,
            &transport,
            vec![
                MixedStep::Global("503", None),
                MixedStep::MixedPage("500"),
                MixedStep::Global("400", None),
                MixedStep::Clean,
            ],
            1,
            &answers,
        )
        .await;
        assert_eq!(
            outcome.retryable,
            vec![WAPatchName::Regular, WAPatchName::RegularHigh]
        );
        let err = error.expect("the first answer is a global 503");

        runtime.arm_next_sleep();
        client.report_background_attempt(
            "test scheduler fatal sibling",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            (outcome, Some(err)),
        );
        await_sleeps(&runtime, 1).await;
        assert_eq!(runtime.recorded(), vec![Duration::from_secs(1)]);

        runtime.release(1);
        await_frames(&transport, 2).await;
        answers.add_permits(1);
        await_frames(&transport, 3).await;
        runtime.arm_next_sleep();
        answers.add_permits(1);
        crate::test_utils::poll_until("the fatal dispatch", || !recorder.records().is_empty())
            .await;

        let records = recorder.records();
        assert_eq!(
            records.len(),
            1,
            "the fatal page dispatched once: {records:?}"
        );
        assert_eq!(records[0].fatal, vec!["regular".to_owned()]);
        assert_eq!(records[0].retryable, vec!["regular_high".to_owned()]);
        assert_eq!(
            runtime.recorded(),
            vec![Duration::from_secs(1), Duration::from_secs(2)],
            "the sibling continues on the ordinary budget"
        );

        runtime.release(1);
        await_frames(&transport, 4).await;
        answers.add_permits(1);
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::RegularHigh)).await;
        assert_eq!(recorder.records().len(), 1);
        server.abort();
    }

    /// The converse: a later global 503 must not hide an earlier
    /// per-collection fatal. The fatal fact is dispatched, and the refused
    /// page is scheduled behind its hint, exact on the virtual clock.
    #[cfg(feature = "instance-clock")]
    #[tokio::test]
    async fn report_global_503_dispatches_earlier_fatal_sibling() {
        let (client, transport, clock) = clocked_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, error, server) = mixed_attempt(
            &client,
            &transport,
            vec![
                MixedStep::MixedPage("404"),
                MixedStep::Global("503", Some("2")),
                MixedStep::Clean,
            ],
            2,
            &answers,
        )
        .await;
        assert_eq!(outcome.fatal, vec![WAPatchName::RegularHigh]);
        assert_eq!(outcome.retryable, vec![WAPatchName::Regular]);
        let err = error.expect("page two meets a global 503");

        let merged_at = clock.monotonic_time();
        client.report_background_attempt(
            "test retryable with fatal sibling",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            (outcome, Some(err)),
        );
        let records = recorder.records();
        assert_eq!(
            records.len(),
            1,
            "the earlier fatal is published: {records:?}"
        );
        assert_eq!(records[0].fatal, vec!["regular_high".to_owned()]);
        assert_eq!(records[0].retryable, vec!["regular".to_owned()]);

        advance_to_floor(&clock, &transport, merged_at + Duration::from_secs(2), 2).await;
        await_frames(&transport, 3).await;
        answers.add_permits(1);
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::Regular)).await;
        assert_eq!(recorder.records().len(), 1);
        server.abort();
    }

    /// The scheduler form of the converse case.
    #[cfg(feature = "instance-clock")]
    #[tokio::test]
    async fn scheduler_global_503_dispatches_earlier_fatal_sibling() {
        let (client, transport, clock) = clocked_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, error, server) = mixed_attempt(
            &client,
            &transport,
            vec![
                MixedStep::Global("503", None),
                MixedStep::MixedPage("404"),
                MixedStep::Global("503", Some("2")),
                MixedStep::Clean,
            ],
            1,
            &answers,
        )
        .await;
        let err = error.expect("the first answer is a global 503");

        let merged_at = clock.monotonic_time();
        client.report_background_attempt(
            "test scheduler retryable fatal sibling",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            (outcome, Some(err)),
        );
        advance_to_floor(&clock, &transport, merged_at + Duration::from_secs(1), 1).await;
        await_frames(&transport, 2).await;

        answers.add_permits(1);
        await_frames(&transport, 3).await;

        let merged_at = clock.monotonic_time();
        answers.add_permits(1);
        crate::test_utils::poll_until("the fatal dispatch", || !recorder.records().is_empty())
            .await;

        let records = recorder.records();
        assert_eq!(
            records.len(),
            1,
            "the earlier fatal is published: {records:?}"
        );
        assert_eq!(records[0].fatal, vec!["regular_high".to_owned()]);
        assert_eq!(records[0].retryable, vec!["regular".to_owned()]);

        advance_to_floor(&clock, &transport, merged_at + Duration::from_secs(2), 3).await;
        await_frames(&transport, 4).await;
        answers.add_permits(1);
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::Regular)).await;
        assert_eq!(recorder.records().len(), 1);
        server.abort();
    }

    /// A scheduler that rebounds to a replacement connection loses its
    /// authority to settle that connection's bootstrap. A fatal answer on
    /// the rebound attempt must not re-arm a gate the replacement already
    /// settled clean.
    #[tokio::test]
    async fn rebound_scheduler_fatal_does_not_rearm_settled_bootstrap() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![GlobalStep::Error("400", None)],
            0,
            Arc::clone(&answers),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let scope = client.sync_scope(None);
        client.settle_bootstrap(scope, true);
        assert!(client.needs_initial_full_sync.is_armed());

        runtime.arm_next_sleep();
        client.schedule_app_state_retry(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::InitialSync,
            false,
        );
        await_sleeps(&runtime, 1).await;

        // The replacement connection authenticates and its bootstrap
        // settles clean while the old scheduler is still sleeping.
        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation + 1, Ordering::SeqCst);
        client.settle_bootstrap(client.sync_scope(None), false);
        assert!(!client.needs_initial_full_sync.is_armed());

        runtime.release(1);
        await_frames(&transport, 1).await;
        answers.add_permits(1);
        crate::test_utils::poll_until("the fatal dispatch", || !recorder.records().is_empty())
            .await;

        let records = recorder.records();
        assert_eq!(
            records.len(),
            1,
            "the fatal is still dispatched: {records:?}"
        );
        assert_eq!(records[0].fatal, vec!["regular".to_owned()]);
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the rebound scheduler must not re-arm the replacement bootstrap"
        );
        server.abort();
    }

    /// A directed refusal after reconnect: the rebound scheduler meets a
    /// global fatal with an earlier retryable sibling. The sibling still
    /// gets its retry, and the replacement bootstrap stays settled.
    #[tokio::test]
    async fn rebound_scheduler_fatal_sibling_continues_without_rearming() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let server = spawn_mixed_server(
            &client,
            &transport,
            vec![
                MixedStep::MixedPage("500"),
                MixedStep::Global("400", None),
                MixedStep::Clean,
            ],
            0,
            Arc::clone(&answers),
        );
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let scope = client.sync_scope(None);
        client.settle_bootstrap(scope, true);
        assert!(client.needs_initial_full_sync.is_armed());

        runtime.arm_next_sleep();
        client.schedule_app_state_retry(
            vec![WAPatchName::Regular, WAPatchName::RegularHigh],
            scope,
            SyncSettles::InitialSync,
            false,
        );
        await_sleeps(&runtime, 1).await;

        client.set_generation_for_test(generation + 1, Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation + 1, Ordering::SeqCst);
        client.settle_bootstrap(client.sync_scope(None), false);
        assert!(!client.needs_initial_full_sync.is_armed());

        runtime.release(1);
        await_frames(&transport, 1).await;
        answers.add_permits(1);
        await_frames(&transport, 2).await;
        runtime.arm_next_sleep();
        answers.add_permits(1);

        await_sleeps(&runtime, 2).await;
        assert_eq!(
            runtime.recorded(),
            vec![Duration::from_secs(1), Duration::from_secs(2)],
            "the sibling continues on the ordinary budget"
        );
        crate::test_utils::poll_until("the fatal dispatch", || !recorder.records().is_empty())
            .await;
        let records = recorder.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].fatal, vec!["regular".to_owned()]);
        assert_eq!(records[0].retryable, vec!["regular_high".to_owned()]);
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the rebound fatal must not re-arm the replacement bootstrap"
        );

        runtime.release(1);
        await_frames(&transport, 3).await;
        answers.add_permits(1);
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::RegularHigh)).await;
        assert!(!client.needs_initial_full_sync.is_armed());
        assert_eq!(recorder.records().len(), 1);
        server.abort();
    }

    /// Same-generation shutdown on the batched scheduler path: a fatal
    /// answer that lands after the client finished is not published.
    #[tokio::test]
    async fn scheduler_global_400_after_shutdown_is_not_published() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let (scope, outcome, err, server) = first_global_error(
            &client,
            &transport,
            vec![
                GlobalStep::Error("503", None),
                GlobalStep::Error("400", None),
            ],
            &answers,
            503,
            None,
        )
        .await;

        runtime.arm_next_sleep();
        client.report_background_attempt(
            "test batched shutdown",
            scope,
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular],
            (outcome, Some(err)),
        );
        await_sleeps(&runtime, 1).await;

        runtime.release(1);
        await_frames(&transport, 2).await;
        client.signal_shutdown_sync();
        answers.add_permits(1);
        await_claim_released(&client, RetryClaimKey::Batched(WAPatchName::Regular)).await;

        assert!(
            recorder.records().is_empty(),
            "a fatal that lands after shutdown is not published: {:?}",
            recorder.records()
        );
        server.abort();
    }

    /// A duplicate that merges while the scheduler's fetch is in flight is
    /// a new request, not a retry of the refused attempt. The fatal return
    /// must not drop it: the close handshake refuses, the loop continues,
    /// and the duplicate gets its own fetch.
    #[tokio::test]
    async fn task_fatal_preserves_duplicate_queued_during_the_iq() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![
                GlobalStep::Error("503", None),
                GlobalStep::Error("400", None),
                GlobalStep::Clean,
            ],
            0,
            Arc::clone(&answers),
        );
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            task_client
                .process_sync_task(MajorSyncTask::AppStateSync {
                    name: WAPatchName::Regular,
                    full_sync: false,
                })
                .await;
        });
        await_frames(&transport, 1).await;
        runtime.arm_next_sleep();
        answers.add_permits(1);
        task.await.expect("the task sync should not panic");
        await_sleeps(&runtime, 1).await;

        runtime.release(1);
        await_frames(&transport, 2).await;
        // Queue the duplicate while the scheduler fetch is in flight.
        client.schedule_app_state_task_retry_with_delay_floor(
            WAPatchName::Regular,
            false,
            Duration::ZERO,
        );
        runtime.arm_next_sleep();
        answers.add_permits(1);

        await_sleeps(&runtime, 2).await;
        assert_eq!(runtime.recorded()[1], Duration::from_secs(2));
        crate::test_utils::poll_until("the fatal dispatch", || !recorder.records().is_empty())
            .await;
        assert_eq!(recorder.records()[0].fatal, vec!["regular".to_owned()]);

        runtime.release(1);
        await_frames(&transport, 3).await;
        answers.add_permits(1);
        await_claim_released(
            &client,
            RetryClaimKey::Task {
                name: WAPatchName::Regular,
                full_sync: false,
            },
        )
        .await;
        assert_eq!(transport.sent().len(), 3);
        assert_eq!(recorder.records().len(), 1);
        server.abort();
    }

    /// The same preservation when the duplicate arrives reentrantly from
    /// the fatal event handler itself, synchronously during dispatch.
    #[tokio::test]
    async fn task_fatal_preserves_duplicate_merged_by_the_failure_handler() {
        struct ReschedulingHandler {
            weak: std::sync::Weak<Client>,
            fired: AtomicBool,
        }

        impl crate::types::events::EventHandler for ReschedulingHandler {
            fn handle_event(&self, event: Arc<Event>) {
                if let Event::AppStateSyncFailed(failed) = &*event
                    && failed.fatal.iter().any(|name| name == "regular")
                    && !self.fired.swap(true, Ordering::SeqCst)
                    && let Some(client) = self.weak.upgrade()
                {
                    client.schedule_app_state_task_retry_with_delay_floor(
                        WAPatchName::Regular,
                        false,
                        Duration::ZERO,
                    );
                }
            }
        }

        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let _handler_subscription = client.subscribe_handler(Arc::new(ReschedulingHandler {
            weak: Arc::downgrade(&client),
            fired: AtomicBool::new(false),
        }));
        let answers = answer_gate();
        let server = spawn_global_server(
            &client,
            &transport,
            vec![
                GlobalStep::Error("503", None),
                GlobalStep::Error("400", None),
                GlobalStep::Clean,
            ],
            0,
            Arc::clone(&answers),
        );
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            task_client
                .process_sync_task(MajorSyncTask::AppStateSync {
                    name: WAPatchName::Regular,
                    full_sync: false,
                })
                .await;
        });
        await_frames(&transport, 1).await;
        runtime.arm_next_sleep();
        answers.add_permits(1);
        task.await.expect("the task sync should not panic");
        await_sleeps(&runtime, 1).await;

        runtime.release(1);
        await_frames(&transport, 2).await;
        runtime.arm_next_sleep();
        answers.add_permits(1);

        await_sleeps(&runtime, 2).await;
        assert_eq!(runtime.recorded()[1], Duration::from_secs(2));
        assert_eq!(recorder.records().len(), 1);

        runtime.release(1);
        await_frames(&transport, 3).await;
        answers.add_permits(1);
        await_claim_released(
            &client,
            RetryClaimKey::Task {
                name: WAPatchName::Regular,
                full_sync: false,
            },
        )
        .await;
        assert_eq!(transport.sent().len(), 3);
        assert_eq!(
            recorder.records().len(),
            1,
            "the handler fired once, one dispatch"
        );
        server.abort();
    }

    /// The duplicate survives even when it merges during the last budgeted
    /// attempt: exhaustion hands it to a fresh scheduler instead of
    /// dropping it with the spent budget.
    #[tokio::test]
    async fn task_fatal_on_last_attempt_preserves_duplicate_as_fresh_schedule() {
        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let answers = answer_gate();
        let mut script: Vec<GlobalStep> = vec![GlobalStep::Error("503", None)];
        script.extend((0..7).map(|_| GlobalStep::Error("503", None)));
        script.push(GlobalStep::Error("400", None));
        script.push(GlobalStep::Clean);
        let server = spawn_global_server(&client, &transport, script, 0, Arc::clone(&answers));
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            task_client
                .process_sync_task(MajorSyncTask::AppStateSync {
                    name: WAPatchName::Regular,
                    full_sync: false,
                })
                .await;
        });
        await_frames(&transport, 1).await;
        runtime.arm_next_sleep();
        answers.add_permits(1);
        task.await.expect("the task sync should not panic");

        // Scheduler attempts 1..=7 answer 503; attempt 8 answers 400 with
        // the duplicate queued during its flight.
        for attempt in 1..=8usize {
            await_sleeps(&runtime, attempt).await;
            assert_eq!(
                runtime.recorded()[attempt - 1],
                Duration::from_secs(1u64 << (attempt - 1)),
                "budget step for attempt {attempt}"
            );
            if attempt == 8 {
                runtime.release(1);
                await_frames(&transport, 9).await;
                client.schedule_app_state_task_retry_with_delay_floor(
                    WAPatchName::Regular,
                    false,
                    Duration::ZERO,
                );
                runtime.arm_next_sleep();
                answers.add_permits(1);
            } else {
                runtime.release(1);
                await_frames(&transport, attempt + 1).await;
                runtime.arm_next_sleep();
                answers.add_permits(1);
            }
        }

        // The fresh schedule sleeps on a new budget's first step.
        await_sleeps(&runtime, 9).await;
        assert_eq!(runtime.recorded()[8], Duration::from_secs(1));
        crate::test_utils::poll_until("the fatal dispatch", || !recorder.records().is_empty())
            .await;
        assert_eq!(recorder.records()[0].fatal, vec!["regular".to_owned()]);

        runtime.release(1);
        await_frames(&transport, 10).await;
        answers.add_permits(1);
        await_claim_released(
            &client,
            RetryClaimKey::Task {
                name: WAPatchName::Regular,
                full_sync: false,
            },
        )
        .await;
        assert_eq!(transport.sent().len(), 10);
        assert_eq!(recorder.records().len(), 1);
        server.abort();
    }

    /// A failure handler that merges a duplicate and then shuts the client
    /// down must not produce a fresh schedule. The loop-end rescue checks
    /// terminal state before spawning, exactly like the settle loop does.
    #[tokio::test]
    async fn task_fatal_on_last_attempt_with_handler_shutdown_spawns_nothing() {
        struct MergeAndShutdownHandler {
            weak: std::sync::Weak<Client>,
            fired: AtomicBool,
        }

        impl crate::types::events::EventHandler for MergeAndShutdownHandler {
            fn handle_event(&self, event: Arc<Event>) {
                if let Event::AppStateSyncFailed(failed) = &*event
                    && failed.fatal.iter().any(|name| name == "regular")
                    && !self.fired.swap(true, Ordering::SeqCst)
                    && let Some(client) = self.weak.upgrade()
                {
                    client.schedule_app_state_task_retry_with_delay_floor(
                        WAPatchName::Regular,
                        false,
                        Duration::ZERO,
                    );
                    client.signal_shutdown_sync();
                }
            }
        }

        let (client, transport, runtime) = gated_client().await;
        let (recorder, _subscription) = recorder_for(&client);
        let _handler_subscription = client.subscribe_handler(Arc::new(MergeAndShutdownHandler {
            weak: Arc::downgrade(&client),
            fired: AtomicBool::new(false),
        }));
        let answers = answer_gate();
        let mut script: Vec<GlobalStep> = vec![GlobalStep::Error("503", None)];
        script.extend((0..7).map(|_| GlobalStep::Error("503", None)));
        script.push(GlobalStep::Error("400", None));
        script.push(GlobalStep::Clean);
        let server = spawn_global_server(&client, &transport, script, 0, Arc::clone(&answers));
        let task_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            task_client
                .process_sync_task(MajorSyncTask::AppStateSync {
                    name: WAPatchName::Regular,
                    full_sync: false,
                })
                .await;
        });
        await_frames(&transport, 1).await;
        runtime.arm_next_sleep();
        answers.add_permits(1);
        task.await.expect("the task sync should not panic");

        for attempt in 1..=8usize {
            await_sleeps(&runtime, attempt).await;
            runtime.release(1);
            await_frames(&transport, attempt + 1).await;
            if attempt < 8 {
                runtime.arm_next_sleep();
            }
            answers.add_permits(1);
        }

        await_claim_released(
            &client,
            RetryClaimKey::Task {
                name: WAPatchName::Regular,
                full_sync: false,
            },
        )
        .await;
        assert_eq!(
            runtime.recorded().len(),
            8,
            "no fresh schedule sleeps after the handler shutdown: {:?}",
            runtime.recorded()
        );
        assert_eq!(transport.sent().len(), 9);
        assert_eq!(recorder.records().len(), 1);
        server.abort();
    }

    fn failure(code: u16, backoff: Option<u32>) -> AppStateSyncFailure {
        AppStateSyncFailure::new(AppStateSyncFailureKind::Iq(
            crate::test_utils::server_error_iq(code, "global", None, backoff),
        ))
    }

    #[test]
    fn global_fatal_codes_are_terminal_and_conflicts_are_not() {
        for code in [400, 404, 405, 406] {
            assert_eq!(
                global_iq_outcome(&failure(code, Some(30))),
                Some(GlobalIqOutcome::Fatal),
                "global {code} is fatal even with a backoff hint"
            );
        }
        for code in [409, 500, 503] {
            assert_eq!(
                global_iq_outcome(&failure(code, None)),
                Some(GlobalIqOutcome::RetryAfter(Duration::ZERO)),
                "global {code} stays retryable"
            );
        }
    }

    #[test]
    fn backoff_hint_is_seconds_capped_at_the_local_maximum() {
        assert_eq!(
            global_iq_outcome(&failure(503, Some(30))),
            Some(GlobalIqOutcome::RetryAfter(Duration::from_secs(30)))
        );
        assert_eq!(
            global_iq_outcome(&failure(503, Some(0))),
            Some(GlobalIqOutcome::RetryAfter(Duration::ZERO))
        );
        assert_eq!(
            global_iq_outcome(&failure(503, Some(u32::MAX))),
            Some(GlobalIqOutcome::RetryAfter(RETRY_BACKOFF_MAX)),
            "an absurd hint clamps instead of overflowing the timer"
        );
    }

    #[test]
    fn a_nested_iq_refusal_is_not_a_global_sync_refusal() {
        let nested = AppStateSyncFailure::new(AppStateSyncFailureKind::Iq(
            crate::test_utils::server_error_iq(400, "global", None, Some(30)),
        ));
        let wrapped =
            AppStateSyncFailure::new(AppStateSyncFailureKind::PatchConflictRecoveryFailed {
                collection: "regular".to_owned(),
                version: 1,
                source: nested,
            });
        assert_eq!(global_iq_outcome(&wrapped), None);
    }

    #[test]
    fn an_unclassified_core_server_error_keeps_its_code_and_hint() {
        let failure = AppStateSyncFailure::new(AppStateSyncFailureKind::Iq(
            crate::request::IqError::Unclassified(wacore::request::IqError::ServerError {
                code: 503,
                text: "global".to_owned(),
                error_type: None,
                backoff: Some(12),
            }),
        ));
        assert_eq!(
            global_iq_outcome(&failure),
            Some(GlobalIqOutcome::RetryAfter(Duration::from_secs(12)))
        );
    }
}

#[cfg(test)]
mod background_report_tests {
    use super::*;
    use crate::types::events::{EventHandler, EventInterest, EventKind};

    struct FailureCounter(Arc<AtomicU64>);

    impl EventHandler for FailureCounter {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::AppStateSyncFailed(_)) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// A background sync awaits a round trip before it reports, so its outcome
    /// can belong to a socket that has since been replaced. Publishing it would
    /// hand a consumer a refusal whose documented response — logout, or forcing
    /// a recovery — would land on the healthy session that took its place.
    #[tokio::test]
    async fn an_outcome_from_a_retired_connection_is_not_published() {
        let client = crate::test_utils::create_test_client_with_name("bg-report-gen").await;
        let retired_scope = client.sync_scope(None);

        let seen = Arc::new(AtomicU64::new(0));
        let _subscription = client.subscribe(
            EventInterest::of(&[EventKind::AppStateSyncFailed]),
            Arc::new(FailureCounter(Arc::clone(&seen))),
        );

        let mut outcome = BatchedSyncOutcome::default();
        outcome.fatal.push(WAPatchName::CriticalBlock);

        // The connection this sync belonged to is gone.
        client.set_generation_for_test(retired_scope.generation() + 1, Ordering::SeqCst);
        client.report_background_attempt(
            "test",
            retired_scope,
            SyncSettles::JustTheCollections,
            &[],
            (outcome.clone(), None),
        );
        assert_eq!(
            seen.load(Ordering::Relaxed),
            0,
            "a retired connection's refusal must not reach consumers"
        );

        // The live one still reports.
        client.report_background_attempt(
            "test",
            client.sync_scope(None),
            SyncSettles::JustTheCollections,
            &[],
            (outcome, None),
        );
        assert_eq!(seen.load(Ordering::Relaxed), 1);
    }
}

#[cfg(test)]
mod retry_scheduler_coalescing_tests {
    use super::*;
    use crate::client::app_state::batched_sync_outcome_tests::batch_result;

    async fn spin_until(what: &str, cond: impl Fn() -> bool) {
        for _ in 0..200_000 {
            if cond() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("timed out spinning for {what}");
    }

    async fn spin_yields(count: usize) {
        for _ in 0..count {
            tokio::task::yield_now().await;
        }
    }

    async fn coalescing_client() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        (client, transport)
    }

    async fn asked_collections(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> Vec<String> {
        let frame = crate::test_utils::decode_sent_iq(transport, index).await;
        let frame = frame.get().to_owned();
        frame
            .get_optional_child("sync")
            .expect("a sync IQ")
            .get_children_by_tag("collection")
            .filter_map(|collection| {
                collection
                    .attrs()
                    .optional_string("name")
                    .map(|name| name.as_ref().to_owned())
            })
            .collect()
    }

    fn report_retryable(client: &Arc<Client>, collections: &[WAPatchName], settles: SyncSettles) {
        let outcome = BatchedSyncOutcome {
            retryable: collections.to_vec(),
            ..Default::default()
        };
        client.report_background_attempt(
            "retry coalescing test",
            client.sync_scope(None),
            settles,
            collections,
            (outcome, None),
        );
    }

    /// Answers every sync IQ with a per-collection 500 for the collections it
    /// asked about, but only once the test releases a permit. The permit is
    /// the barrier: a fetch stays in flight, holding its reservation, until
    /// the test lets it land, so frame counts at a checkpoint cannot depend
    /// on how quickly a responder task happened to run.
    fn spawn_barrier_error_server(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        permits: &Arc<tokio::sync::Semaphore>,
    ) -> tokio::task::JoinHandle<()> {
        let client = Arc::clone(client);
        let transport = Arc::clone(transport);
        let permits = Arc::clone(permits);
        tokio::spawn(async move {
            let mut frame = 0usize;
            loop {
                let node = crate::test_utils::decode_sent_iq(&transport, frame).await;
                let node = node.get().to_owned();
                let id = node
                    .attrs()
                    .optional_string("id")
                    .expect("every IQ carries an id")
                    .into_owned();
                let names: Vec<String> = node
                    .get_optional_child("sync")
                    .map(|sync| {
                        sync.get_children_by_tag("collection")
                            .filter_map(|collection| {
                                collection
                                    .attrs()
                                    .optional_string("name")
                                    .map(|name| name.as_ref().to_owned())
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                permits
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("barrier stays open")
                    .forget();
                let pairs: Vec<(&str, Option<&str>)> = names
                    .iter()
                    .map(|name| (name.as_str(), Some("500")))
                    .collect();
                let response = batch_result(&id, &pairs);
                crate::test_utils::answer_iq_if_waiting(&client, &id, &response).await;
                frame += 1;
            }
        })
    }

    /// One failure sequence, run twice from the same starting state: a single
    /// background report that leaves `regular` retryable, and the same report
    /// repeated 600ms later while the first scheduler is still in its first
    /// backoff. Both runs answer the first retry with a 500 and then wait out
    /// the doubled backoff. The frame counts at the checkpoints must match:
    /// a second report for work already pending is the same logical failure,
    /// not a second sequence to send.
    async fn offset_sequence(second_report: bool) -> Vec<usize> {
        let (client, transport) = coalescing_client().await;
        let permits = Arc::new(tokio::sync::Semaphore::new(0));
        let server = spawn_barrier_error_server(&client, &transport, &permits);

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        spin_yields(200).await;
        if second_report {
            tokio::time::advance(Duration::from_millis(600)).await;
            report_retryable(
                &client,
                &[WAPatchName::Regular],
                SyncSettles::JustTheCollections,
            );
            spin_yields(500).await;
        }
        // The first fetch is answered before the second report's backoff
        // lands. A duplicate scheduler waking while the first fetch is still
        // in flight stands down behind its reservation and sends nothing,
        // which would hide the duplication this sequence exists to count.
        permits.add_permits(1);
        if second_report {
            tokio::time::advance(Duration::from_millis(400)).await;
            spin_yields(500).await;
            tokio::time::advance(Duration::from_millis(600)).await;
            spin_until("the first retry frame", || !transport.sent().is_empty()).await;
            spin_yields(500).await;
        } else {
            tokio::time::advance(Duration::from_secs(1)).await;
            spin_until("the first retry frame", || !transport.sent().is_empty()).await;
            spin_yields(500).await;
        }
        let after_dues = transport.sent().len();

        permits.add_permits(1);
        spin_yields(500).await;
        tokio::time::advance(Duration::from_secs(2)).await;
        spin_until("the second retry frame", || transport.sent().len() >= 2).await;
        spin_yields(500).await;
        let after_answer = transport.sent().len();

        server.abort();
        vec![after_dues, after_answer]
    }

    #[tokio::test(start_paused = true)]
    async fn offset_duplicate_background_reports_match_the_single_scheduler_sequence() {
        let control = offset_sequence(false).await;
        assert_eq!(
            control,
            [1, 2],
            "the one-report sequence sends once per round"
        );
        let duplicated = offset_sequence(true).await;
        assert_eq!(
            duplicated, control,
            "a duplicate report offset by 600ms must not send a second sequence"
        );
    }

    /// A report for a subset of what is already pending merges into the
    /// pending work instead of asking for its collection again on its own,
    /// and a report for an unrelated collection still gets its own send at
    /// its own backoff rather than waiting behind the pending batch.
    #[tokio::test(start_paused = true)]
    async fn a_subset_report_merges_and_an_unrelated_report_stays_separate() {
        let (client, transport) = coalescing_client().await;
        let permits = Arc::new(tokio::sync::Semaphore::new(0));
        let server = spawn_barrier_error_server(&client, &transport, &permits);

        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        spin_yields(200).await;
        tokio::time::advance(Duration::from_secs(1)).await;
        spin_until("the batch retry frame", || !transport.sent().is_empty()).await;
        // Let the batch fetch land so its reservation is free: a duplicate
        // scheduler that wakes now would send, which is the offset case.
        permits.add_permits(1);
        spin_yields(500).await;

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        report_retryable(
            &client,
            &[WAPatchName::RegularHigh],
            SyncSettles::JustTheCollections,
        );
        spin_yields(200).await;
        tokio::time::advance(Duration::from_secs(1)).await;
        spin_until("the unrelated retry frame", || transport.sent().len() >= 2).await;
        spin_yields(500).await;

        assert_eq!(
            transport.sent().len(),
            2,
            "the subset must merge into the pending batch instead of sending regular alone"
        );
        assert_eq!(
            asked_collections(&transport, 0).await,
            ["regular", "regular_low"]
        );
        assert_eq!(asked_collections(&transport, 1).await, ["regular_high"]);
        server.abort();
    }

    /// Two offset task retries for one collection are one sequence, and a
    /// full-sync task arriving while the incremental sequence is pending is
    /// not swallowed by it: the snapshot request it carries still sends.
    #[tokio::test(start_paused = true)]
    async fn duplicate_task_retries_coalesce_without_swallowing_a_full_sync() {
        let (client, transport) = coalescing_client().await;
        let permits = Arc::new(tokio::sync::Semaphore::new(0));
        let server = spawn_barrier_error_server(&client, &transport, &permits);

        client.schedule_app_state_task_retry(WAPatchName::Regular, false);
        spin_yields(200).await;
        tokio::time::advance(Duration::from_millis(600)).await;
        client.schedule_app_state_task_retry(WAPatchName::Regular, false);
        spin_yields(500).await;
        // Answer the first fetch before the duplicate's backoff lands, for
        // the same reason as the batched sequence: waking behind an
        // in-flight fetch waits on its reservation instead of sending.
        permits.add_permits(1);
        tokio::time::advance(Duration::from_millis(1000)).await;
        spin_until("the first task retry frame", || {
            !transport.sent().is_empty()
        })
        .await;
        spin_yields(500).await;
        assert_eq!(
            transport.sent().len(),
            1,
            "a duplicate task retry must not send a second fetch for the same collection"
        );

        permits.add_permits(1);
        spin_yields(500).await;
        client.schedule_app_state_task_retry(WAPatchName::Regular, true);
        spin_yields(200).await;
        tokio::time::advance(Duration::from_secs(1)).await;
        spin_until("the full-sync retry frame", || transport.sent().len() >= 2).await;
        spin_yields(500).await;
        assert_eq!(
            transport.sent().len(),
            2,
            "the full-sync task must still send instead of merging into the incremental retry"
        );
        server.abort();
    }

    /// A duplicate report carrying a delay floor holds the merged retry to
    /// it: no send at the original backoff, and the send still happens once
    /// the floor expires. Without the floor merging with the work,
    /// coalescing would spend the hint a duplicate report carried. Run on
    /// the instance clock, where the
    /// monotonic deadline and the sleep clock are the same clock.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_later_delay_floor_holds_the_merged_retry_without_early_send() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let server = spawn_barrier_error_server(&client, &transport, &permits);
        let scope = client.sync_scope(None);

        client.schedule_app_state_retry(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::JustTheCollections,
            false,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(600)).unwrap();
        client.schedule_app_state_retry_with_delay_floor(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::JustTheCollections,
            false,
            Duration::from_secs(5),
        );
        // The original 1s backoff expires inside the floor. The owner's next
        // sleep registration is its floor park, past the backoff expiry.
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        await_sleep_registered(&clock).await;
        assert!(
            transport.sent().is_empty(),
            "the merged retry must not send ahead of the later floor"
        );
        clock.inner.advance(Duration::from_millis(4600)).unwrap();
        crate::test_utils::poll_until("the floored retry frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(transport.sent().len(), 1);
        server.abort();
    }

    /// Test clock forwarding sleep to a virtual clock and signalling after
    /// obtaining each sleep future, so a test can wait until a scheduler has
    /// registered its park instead of guessing with sleeps or yield counts.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    struct SignalingClock {
        inner: Arc<crate::VirtualClock>,
        sleeps: AtomicUsize,
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    fn signaling_clock() -> Arc<SignalingClock> {
        Arc::new(SignalingClock {
            inner: Arc::new(
                crate::VirtualClock::new(1_700_000_000_000, wacore::time::Instant::ZERO).unwrap(),
            ),
            sleeps: AtomicUsize::new(0),
        })
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    impl crate::Clock for SignalingClock {
        fn wall_time_millis(&self) -> i64 {
            self.inner.wall_time_millis()
        }

        fn monotonic_time(&self) -> wacore::time::Instant {
            self.inner.monotonic_time()
        }

        fn sleep(
            self: Arc<Self>,
            duration: Duration,
        ) -> Option<wacore::runtime::BoxFuture<'static, ()>> {
            let future = self.inner.clone().sleep(duration);
            self.sleeps.fetch_add(1, Ordering::Relaxed);
            future
        }
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn await_sleep_registered(clock: &Arc<SignalingClock>) {
        let before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("a sleep to register on the test clock", || {
            clock.sleeps.load(Ordering::Relaxed) > before
        })
        .await;
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn virtual_coalescing_client(
        clock: Arc<SignalingClock>,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let dyn_clock: Arc<dyn crate::Clock> = clock;
        let backend: Arc<dyn wacore::store::traits::Backend> =
            Arc::new(wacore::store::InMemoryBackend::new().with_clock(Arc::clone(&dyn_clock)));
        let runtime: Arc<dyn Runtime> = Arc::new(crate::ClockedRuntime::new(
            Arc::new(crate::TokioRuntime),
            dyn_clock,
        ));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_runtime(backend, runtime).await;
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        (client, transport)
    }

    /// Answer the pending frame that asked about exactly `collection`, for
    /// the per-collection outcome in `code` (None means synced). Frames are
    /// matched by the collection they asked about, never by index, so the
    /// order two owners happened to send in does not matter.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn answer_frame_for(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        collection: &str,
        code: Option<&str>,
    ) {
        for index in 0..transport.sent().len() {
            if asked_collections(transport, index).await == [collection] {
                let frame = crate::test_utils::decode_sent_iq(transport, index).await;
                let id = frame
                    .get()
                    .attrs()
                    .optional_string("id")
                    .expect("every IQ carries an id")
                    .into_owned();
                let response = batch_result(&id, &[(collection, code)]);
                crate::test_utils::answer_iq(client, &id, &response).await;
                return;
            }
        }
        panic!("no frame asking about {collection}");
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn answer_frame_at(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
        pairs: &[(&str, Option<&str>)],
    ) {
        let frame = crate::test_utils::decode_sent_iq(transport, index).await;
        let id = frame
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(&id, pairs);
        crate::test_utils::answer_iq(client, &id, &response).await;
    }

    /// Drives a Regular retry owner through seven refused rounds and
    /// leaves the eighth frame unanswered, so each exhaustion scenario
    /// chooses what lands during the final fetch.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn drive_regular_owner_to_eighth_frame(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        clock: &Arc<SignalingClock>,
        settles: SyncSettles,
    ) {
        report_retryable(client, &[WAPatchName::Regular], settles);
        for frame in 0..8 {
            await_sleep_registered(clock).await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            crate::test_utils::poll_until("an owner frame", || transport.sent().len() > frame)
                .await;
            assert_eq!(asked_collections(transport, frame).await, ["regular"]);
            if frame < 7 {
                answer_frame_at(client, transport, frame, &[("regular", Some("500"))]).await;
            }
        }
    }

    /// Witnesses the successor claim replacing the exhausted Regular
    /// owner and then its first sleep registering, both at the frozen
    /// virtual instant, so one advance fires the successor fetch.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn witness_successor_sleep(
        client: &Arc<Client>,
        clock: &Arc<SignalingClock>,
        dying: &Arc<RetrySchedulerShared>,
    ) {
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("the successor claim", || {
            retry_shared(client, RetryClaimKey::Batched(WAPatchName::Regular))
                .is_some_and(|shared| !Arc::ptr_eq(&shared, dying))
        })
        .await;
        crate::test_utils::poll_until("the successor sleep", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
    }

    /// Counts failure events and, when armed, reports one duplicate for
    /// Regular from inside the failure handler itself. The subscription
    /// guard lives in the test.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    struct LateDuplicateHandler {
        client: std::sync::Weak<Client>,
        armed: AtomicBool,
        failures: Arc<AtomicU64>,
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    impl crate::types::events::EventHandler for LateDuplicateHandler {
        fn handle_event(&self, event: Arc<Event>) {
            if !matches!(&*event, Event::AppStateSyncFailed(_)) {
                return;
            }
            self.failures.fetch_add(1, Ordering::Relaxed);
            if self.armed.swap(false, Ordering::SeqCst)
                && let Some(client) = self.client.upgrade()
            {
                let outcome = BatchedSyncOutcome {
                    retryable: vec![WAPatchName::Regular],
                    ..Default::default()
                };
                client.report_background_attempt(
                    "late duplicate handler test",
                    client.sync_scope(None),
                    SyncSettles::JustTheCollections,
                    &[WAPatchName::Regular],
                    (outcome, None),
                );
            }
        }

        fn interest(&self) -> crate::types::events::EventInterest {
            crate::types::events::EventInterest::of(&[
                crate::types::events::EventKind::AppStateSyncFailed,
            ])
        }
    }

    /// Reports a first same-generation InitialSync for Regular from
    /// inside the failure dispatch, once armed. The merge therefore
    /// lands after the outcome was produced and before its drain.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    struct FirstInitialSyncOnFailure {
        client: std::sync::Weak<Client>,
        armed: AtomicBool,
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    impl crate::types::events::EventHandler for FirstInitialSyncOnFailure {
        fn handle_event(&self, event: Arc<Event>) {
            if !matches!(&*event, Event::AppStateSyncFailed(_)) {
                return;
            }
            if self.armed.swap(false, Ordering::SeqCst)
                && let Some(client) = self.client.upgrade()
            {
                let outcome = BatchedSyncOutcome {
                    retryable: vec![WAPatchName::Regular],
                    ..Default::default()
                };
                client.report_background_attempt(
                    "callback first initial test",
                    client.sync_scope(None),
                    SyncSettles::InitialSync,
                    &[WAPatchName::Regular],
                    (outcome, None),
                );
            }
        }

        fn interest(&self) -> crate::types::events::EventInterest {
            crate::types::events::EventInterest::of(&[
                crate::types::events::EventKind::AppStateSyncFailed,
            ])
        }
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    fn subscribe_first_initial_sync_on_failure(
        client: &Arc<Client>,
    ) -> (
        Arc<FirstInitialSyncOnFailure>,
        crate::types::events::Subscription,
    ) {
        let handler = Arc::new(FirstInitialSyncOnFailure {
            client: Arc::downgrade(client),
            armed: AtomicBool::new(false),
        });
        let guard = client.subscribe(
            crate::types::events::EventInterest::of(&[
                crate::types::events::EventKind::AppStateSyncFailed,
            ]),
            Arc::clone(&handler) as Arc<dyn crate::types::events::EventHandler>,
        );
        (handler, guard)
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    fn subscribe_late_duplicate_handler(
        client: &Arc<Client>,
    ) -> (
        Arc<LateDuplicateHandler>,
        crate::types::events::Subscription,
    ) {
        let handler = Arc::new(LateDuplicateHandler {
            client: Arc::downgrade(client),
            armed: AtomicBool::new(false),
            failures: Arc::new(AtomicU64::new(0)),
        });
        let guard = client.subscribe(
            crate::types::events::EventInterest::of(&[
                crate::types::events::EventKind::AppStateSyncFailed,
            ]),
            Arc::clone(&handler) as Arc<dyn crate::types::events::EventHandler>,
        );
        (handler, guard)
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    fn batched_owner_count(client: &Arc<Client>) -> usize {
        let claims = client
            .app_state_syncing
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut seen: Vec<*const RetrySchedulerShared> = Vec::new();
        for (key, entry) in claims.entries.iter() {
            if let (
                SyncRegistryKey::Claim(RetryClaimKey::Batched(_)),
                SyncRegistryEntry::Claim(shared),
            ) = (key, entry)
                && !seen.contains(&Arc::as_ptr(shared))
            {
                seen.push(Arc::as_ptr(shared));
            }
        }
        seen.len()
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    fn rotate_generation(client: &Arc<Client>, scope: SyncScope) {
        let generation = scope.generation() + 1;
        client.set_generation_for_test(generation, Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation, Ordering::SeqCst);
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn answer_frame_for_from(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        start: usize,
        collection: &str,
        code: Option<&str>,
    ) {
        for index in start..transport.sent().len() {
            if asked_collections(transport, index).await == [collection] {
                answer_frame_at(client, transport, index, &[(collection, code)]).await;
                return;
            }
        }
        panic!("no frame from {start} asking about {collection}");
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    fn retry_shared(client: &Arc<Client>, key: RetryClaimKey) -> Option<Arc<RetrySchedulerShared>> {
        let claims = client
            .app_state_syncing
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match claims.entries.get(&SyncRegistryKey::Claim(key)) {
            Some(SyncRegistryEntry::Claim(shared)) => Some(Arc::clone(shared)),
            _ => None,
        }
    }

    /// Two duplicate wakes against one backoff must leave the fixed
    /// deadline where it was. Recomputing the remainder from the original
    /// start at each wake pulled the send earlier at every merge; the fixed
    /// monotonic deadline only ever waits out what is left of it.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn two_offset_duplicate_wakes_do_not_pull_the_deadline_earlier() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let server = spawn_barrier_error_server(&client, &transport, &permits);
        let scope = client.sync_scope(None);

        client.schedule_app_state_retry(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::JustTheCollections,
            false,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        client.schedule_app_state_retry(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::JustTheCollections,
            false,
        );
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        client.schedule_app_state_retry(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::JustTheCollections,
            false,
        );
        clock.inner.advance(Duration::from_millis(199)).unwrap();
        assert!(
            transport.sent().is_empty(),
            "two duplicate wakes must not pull the 1s deadline earlier"
        );
        clock.inner.advance(Duration::from_millis(1)).unwrap();
        crate::test_utils::poll_until("the retry frame at the fixed deadline", || {
            !transport.sent().is_empty()
        })
        .await;
        assert_eq!(transport.sent().len(), 1);
        server.abort();
    }

    /// A shorter floor arriving later never replaces a longer deadline
    /// already being waited out.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_shorter_later_hint_does_not_replace_the_longer_deadline() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let server = spawn_barrier_error_server(&client, &transport, &permits);
        let scope = client.sync_scope(None);

        client.schedule_app_state_retry_with_delay_floor(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::JustTheCollections,
            false,
            Duration::from_secs(5),
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        client.schedule_app_state_retry_with_delay_floor(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::JustTheCollections,
            false,
            Duration::from_secs(1),
        );
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        assert!(
            transport.sent().is_empty(),
            "the shorter hint must not pull the 5s deadline in to 1.4s"
        );
        clock.inner.advance(Duration::from_millis(3600)).unwrap();
        crate::test_utils::poll_until("the retry frame at the longer deadline", || {
            !transport.sent().is_empty()
        })
        .await;
        assert_eq!(transport.sent().len(), 1);
        server.abort();
    }

    /// A bootstrap-settling report that merges into a plain retry already
    /// pending for the same collection still settles the gate when the
    /// merged work completes. Losing the settles identity in the merge
    /// would leave the gate armed with nothing left to stand it down.
    ///
    /// Both reports land synchronously, before the test task yields, so the
    /// merge is decided by the claim registered at schedule time rather than
    /// by task scheduling. Timing runs on the instance clock, where the
    /// monotonic deadline and the sleep clock agree.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_merged_settling_report_still_settles_the_bootstrap_gate() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        assert!(client.needs_initial_full_sync.is_armed());

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        report_retryable(&client, &[WAPatchName::Regular], SyncSettles::InitialSync);

        let key = RetryClaimKey::Batched(WAPatchName::Regular);
        let shared = retry_shared(&client, key).expect("one shared owner for the collection");
        {
            let claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert_eq!(
                claims
                    .entries
                    .keys()
                    .filter(|key| matches!(key, SyncRegistryKey::Claim(RetryClaimKey::Batched(_))))
                    .count(),
                1,
                "both reports must land on one batched scheduler"
            );
        }
        {
            let state = shared.lock_state();
            assert_eq!(
                state.settles,
                Some((SyncSettles::InitialSync, scope.generation())),
                "the settling report's upgrade must survive the merge"
            );
            assert_eq!(state.extra, [WAPatchName::Regular]);
        }

        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the merged retry frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(transport.sent().len(), 1, "exactly one IQ for both reports");
        assert_eq!(asked_collections(&transport, 0).await, ["regular"]);
        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let id = frame
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(&id, &[("regular", None)]);
        crate::test_utils::answer_iq(&client, &id, &response).await;
        crate::test_utils::poll_until("the bootstrap gate to settle", || {
            !client.needs_initial_full_sync.is_armed()
        })
        .await;
        crate::test_utils::poll_until("the retry claim to be released", || {
            retry_shared(&client, key).is_none()
        })
        .await;
    }

    /// Partial overlap with exactly one live owner folds the unclaimed
    /// names into that owner instead of splitting the report. One budget,
    /// one settlement: when the folded fetch succeeds cleanly the gate
    /// stands down, which a forced split stranded fact would prevent
    /// forever.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_partial_overlap_folds_into_the_pending_owner_and_settles_cleanly() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );

        let regular = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
            .expect("regular owner");
        let regular_low = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow))
            .expect("regular_low owner");
        assert!(
            Arc::ptr_eq(&regular, &regular_low),
            "the unclaimed name must fold into the one live owner"
        );
        assert_eq!(batched_owner_count(&client), 1);
        {
            let state = regular.lock_state();
            assert!(
                state.stranded_generation.is_none(),
                "a fold must not force stranded on the merged owner"
            );
            assert_eq!(
                state.settles,
                Some((SyncSettles::InitialSync, scope.generation()))
            );
            assert!(state.extra.contains(&WAPatchName::RegularLow));
        }

        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("the folded retry frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(transport.sent().len(), 1);
        assert_eq!(
            asked_collections(&transport, 0).await,
            ["regular", "regular_low"]
        );
        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let id = frame
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(&id, &[("regular", None), ("regular_low", None)]);
        crate::test_utils::answer_iq(&client, &id, &response).await;
        crate::test_utils::poll_until("the bootstrap gate to settle", || {
            !client.needs_initial_full_sync.is_armed()
        })
        .await;
        crate::test_utils::poll_until("the folded claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
    }

    /// The mirror image: a plain report overlapping a settling owner folds
    /// in without poisoning it. No split fact is charged to bootstrap
    /// settlement, so the clean completion still stands the gate down.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_plain_partial_report_does_not_poison_a_settling_owner() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(&client, &[WAPatchName::Regular], SyncSettles::InitialSync);
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );

        let regular = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
            .expect("regular owner");
        let regular_low = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow))
            .expect("regular_low owner");
        assert!(Arc::ptr_eq(&regular, &regular_low));
        assert!(
            regular.lock_state().stranded_generation.is_none(),
            "a plain split must not charge stranded to the settling owner"
        );

        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("the folded retry frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(
            asked_collections(&transport, 0).await,
            ["regular", "regular_low"]
        );
        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let id = frame
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(&id, &[("regular", None), ("regular_low", None)]);
        crate::test_utils::answer_iq(&client, &id, &response).await;
        crate::test_utils::poll_until("the bootstrap gate to settle", || {
            !client.needs_initial_full_sync.is_armed()
        })
        .await;
    }

    /// A settling report spanning two live owners settles once, after both
    /// slices complete cleanly. Neither slice alone may stand the gate
    /// down, in either completion order, and split facts from the report
    /// itself must not poison a clean completion into staying armed.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_multi_owner_settling_report_settles_once_after_both_slices_clean() {
        for regular_first in [true, false] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let scope = client.sync_scope(None);
            assert!(
                client
                    .needs_initial_full_sync
                    .settle(scope.generation(), true)
            );

            report_retryable(
                &client,
                &[WAPatchName::Regular],
                SyncSettles::JustTheCollections,
            );
            await_sleep_registered(&clock).await;
            report_retryable(
                &client,
                &[WAPatchName::RegularLow],
                SyncSettles::JustTheCollections,
            );
            await_sleep_registered(&clock).await;
            clock.inner.advance(Duration::from_millis(400)).unwrap();
            report_retryable(
                &client,
                &[WAPatchName::Regular, WAPatchName::RegularLow],
                SyncSettles::InitialSync,
            );

            let regular = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
                .expect("regular owner");
            let regular_low =
                retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow))
                    .expect("regular_low owner");
            assert!(
                !Arc::ptr_eq(&regular, &regular_low),
                "two live owners stay two owners"
            );
            assert!(
                regular.lock_state().stranded_generation.is_none()
                    && regular_low.lock_state().stranded_generation.is_none(),
                "a clean split report forces no stranded fact on its owners"
            );

            clock.inner.advance(Duration::from_millis(600)).unwrap();
            crate::test_utils::poll_until("both slice frames", || transport.sent().len() >= 2)
                .await;
            let (first, second) = if regular_first {
                ("regular", "regular_low")
            } else {
                ("regular_low", "regular")
            };
            let first_name = if regular_first {
                WAPatchName::Regular
            } else {
                WAPatchName::RegularLow
            };
            let second_name = if regular_first {
                WAPatchName::RegularLow
            } else {
                WAPatchName::Regular
            };
            answer_frame_for(&client, &transport, first, None).await;
            crate::test_utils::poll_until("the first slice claim to be released", || {
                retry_shared(&client, RetryClaimKey::Batched(first_name)).is_none()
            })
            .await;
            assert!(
                client.needs_initial_full_sync.is_armed(),
                "the first slice finishing must not stand the gate down for the other"
            );

            answer_frame_for(&client, &transport, second, None).await;
            crate::test_utils::poll_until("the second slice claim to be released", || {
                retry_shared(&client, RetryClaimKey::Batched(second_name)).is_none()
            })
            .await;
            assert!(
                !client.needs_initial_full_sync.is_armed(),
                "both slices clean settles the gate exactly once"
            );
        }
    }

    /// A held slice waits out its holder instead of being skipped behind
    /// it. The unheld slice succeeds independently and stays registered
    /// claims keep the gate armed, then one owed IQ after release settles
    /// cleanly only once both slices have succeeded.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_multi_owner_report_waits_out_a_held_slice_and_settles_after_release() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );
        let _held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::Sync)
            .expect("reserve regular first");

        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("the unheld slice frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(asked_collections(&transport, 0).await, ["regular_low"]);
        answer_frame_for(&client, &transport, "regular_low", None).await;
        crate::test_utils::poll_until("the regular_low claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
        })
        .await;
        assert!(
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_some(),
            "the held owner stays registered while its holder lives"
        );
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "one slice outstanding keeps the bootstrap owed"
        );
        assert_eq!(transport.sent().len(), 1, "the held slice sent nothing yet");

        drop(_held);
        crate::test_utils::poll_until("the owed held-slice frame", || transport.sent().len() >= 2)
            .await;
        assert_eq!(asked_collections(&transport, 1).await, ["regular"]);
        answer_frame_at(&client, &transport, 1, &[("regular", None)]).await;
        crate::test_utils::poll_until("the regular claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_none()
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "both slices clean after release settles the gate"
        );
        assert_eq!(transport.sent().len(), 2);
    }

    /// A new name reported after the pending owner already spent attempts
    /// gets its own scheduler and budget. Folding it into the older
    /// owner's remaining backoff would starve it of attempts it never had,
    /// and folding it in during the owner's last IQ would lose it entirely
    /// when that round settles.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_new_name_after_failed_attempts_gets_its_own_retry_sequence() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the first regular frame", || !transport.sent().is_empty())
            .await;
        answer_frame_at(&client, &transport, 0, &[("regular", Some("500"))]).await;
        await_sleep_registered(&clock).await;

        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        let regular = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
            .expect("regular owner");
        let regular_low = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow))
            .expect("regular_low owner");
        assert!(
            !Arc::ptr_eq(&regular, &regular_low),
            "a name first covered after an attempt must not ride the older budget"
        );
        assert_eq!(batched_owner_count(&client), 2);
        await_sleep_registered(&clock).await;

        // The new owner's own 1s backoff lands before the older owner's 2s.
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the regular_low frame", || transport.sent().len() >= 2)
            .await;
        assert_eq!(asked_collections(&transport, 1).await, ["regular_low"]);
        answer_frame_at(&client, &transport, 1, &[("regular_low", Some("500"))]).await;
        await_sleep_registered(&clock).await;

        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("the regular second frame", || transport.sent().len() >= 3)
            .await;
        assert_eq!(asked_collections(&transport, 2).await, ["regular"]);
    }

    /// The same boundary during the owner's eighth and last IQ. The new
    /// name must still receive its own attempts after the older collection
    /// settles, instead of being reported exhausted with zero attempts.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_new_name_during_the_last_iq_still_gets_its_own_retry_sequence() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        let mut delay = Duration::from_secs(1);
        for index in 0..7 {
            clock.inner.advance(delay).unwrap();
            crate::test_utils::poll_until("a regular attempt frame", || {
                transport.sent().len() > index
            })
            .await;
            answer_frame_at(&client, &transport, index, &[("regular", Some("500"))]).await;
            await_sleep_registered(&clock).await;
            delay *= 2;
        }
        clock.inner.advance(delay).unwrap();
        crate::test_utils::poll_until("the eighth regular frame", || transport.sent().len() >= 8)
            .await;

        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        let regular = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
            .expect("regular owner");
        let regular_low = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow))
            .expect("regular_low owner");
        assert!(
            !Arc::ptr_eq(&regular, &regular_low),
            "a name first covered during the last IQ must not ride the exhausted budget"
        );
        // Witness the new owner sleep registration while the eighth IQ
        // is still in flight. It is the only sleep that can register in
        // this window, and the virtual clock has not moved, so its
        // deadline is exactly one second out.
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("the new owner sleep to register", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;

        answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;

        // The same-name duplicate captured at close gets a successor
        // instead of riding the exhausted report, and the new name keeps
        // its own sequence beside it. Witness the successor claim and
        // then its sleep registration before advancing, so both owners
        // are provably parked on the same virtual deadline. Their frames
        // are matched by collection, not by order.
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("the successor claim to replace the exhausted owner", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
                .is_some_and(|shared| !Arc::ptr_eq(&shared, &regular))
        })
        .await;
        crate::test_utils::poll_until("the successor sleep to register", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("both successor frames", || transport.sent().len() >= 10)
            .await;
        let mut successor_frames = [
            asked_collections(&transport, 8).await,
            asked_collections(&transport, 9).await,
        ];
        successor_frames.sort();
        assert_eq!(
            successor_frames,
            [["regular"], ["regular_low"]],
            "one successor fetch for the duplicate and one first fetch for the new name"
        );
        answer_frame_for_from(&client, &transport, 8, "regular", None).await;
        crate::test_utils::poll_until("the regular claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_none()
        })
        .await;
        answer_frame_for_from(&client, &transport, 8, "regular_low", Some("500")).await;
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(2)).unwrap();
        crate::test_utils::poll_until("the regular_low second frame", || {
            transport.sent().len() >= 11
        })
        .await;
        assert_eq!(asked_collections(&transport, 10).await, ["regular_low"]);
        answer_frame_at(&client, &transport, 10, &[("regular_low", None)]).await;
        crate::test_utils::poll_until("the regular_low claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
        })
        .await;
        assert_eq!(transport.sent().len(), 11);
    }

    /// A split report must not open the gate over an owner already carrying
    /// a stranded fatal from before the split. The fatal collection left
    /// that owner's pending set, so its later rounds are clean, and only
    /// the owner's own stranded state remembers it. An obligation that
    /// counts only post-split rounds would disarm on two clean answers.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_split_report_does_not_disarm_over_an_already_stranded_owner() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        // RegularLow is refused fatally in the first round and leaves the
        // pending set. Regular stays retryable, so this owner lives on
        // carrying the stranded fact.
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the first combined frame", || !transport.sent().is_empty())
            .await;
        answer_frame_at(
            &client,
            &transport,
            0,
            &[("regular", Some("500")), ("regular_low", Some("404"))],
        )
        .await;
        await_sleep_registered(&clock).await;

        report_retryable(
            &client,
            &[WAPatchName::RegularHigh],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            SyncSettles::InitialSync,
        );

        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("the regular_high frame", || transport.sent().len() >= 2)
            .await;
        assert_eq!(asked_collections(&transport, 1).await, ["regular_high"]);
        answer_frame_at(&client, &transport, 1, &[("regular_high", None)]).await;
        crate::test_utils::poll_until("the regular_high claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularHigh)).is_none()
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the first clean slice must not disarm over the stranded fatal"
        );

        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the regular second frame", || transport.sent().len() >= 3)
            .await;
        assert_eq!(asked_collections(&transport, 2).await, ["regular"]);
        answer_frame_at(&client, &transport, 2, &[("regular", None)]).await;
        crate::test_utils::poll_until("the regular claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_none()
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "a collection stranded before the split keeps the gate armed"
        );
    }

    /// A plain JustTheCollections report whose sibling was merely skipped
    /// behind a holder must not strand a settling InitialSync owner. The
    /// skipped sibling was never the bootstrap's evidence, so a clean
    /// round disarms the gate.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_plain_skipped_sibling_does_not_contaminate_a_settling_bootstrap_owner() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(&client, &[WAPatchName::Regular], SyncSettles::InitialSync);
        await_sleep_registered(&clock).await;
        let held_low = client
            .app_state_syncing
            .try_begin_as(WAPatchName::RegularLow, SyncHolder::PatchSend)
            .expect("hold regular_low first");
        let plain_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            skipped: vec![WAPatchName::RegularLow],
            ..Default::default()
        };
        client.report_background_attempt(
            "plain sibling test",
            client.sync_scope(None),
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular],
            (plain_outcome, None),
        );
        drop(held_low);

        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the bootstrap fetch frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(asked_collections(&transport, 0).await, ["regular"]);
        answer_frame_at(&client, &transport, 0, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "a plain skipped sibling must not keep the bootstrap gate armed"
        );
    }

    /// The plain-owner twin. A plain owner created by a report with a
    /// skipped sibling carries no stranded evidence of its own, so when a
    /// later clean InitialSync report upgrades it, a clean round still
    /// disarms the gate.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_plain_owners_skipped_sibling_does_not_arm_an_upgraded_bootstrap() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        let held_low = client
            .app_state_syncing
            .try_begin_as(WAPatchName::RegularLow, SyncHolder::PatchSend)
            .expect("hold regular_low first");
        let plain_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            skipped: vec![WAPatchName::RegularLow],
            ..Default::default()
        };
        client.report_background_attempt(
            "plain owner test",
            client.sync_scope(None),
            SyncSettles::JustTheCollections,
            &[WAPatchName::Regular],
            (plain_outcome, None),
        );
        drop(held_low);
        await_sleep_registered(&clock).await;

        report_retryable(&client, &[WAPatchName::Regular], SyncSettles::InitialSync);

        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the upgraded fetch frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(asked_collections(&transport, 0).await, ["regular"]);
        answer_frame_at(&client, &transport, 0, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the plain origin skipped sibling must not arm the upgraded gate"
        );
    }

    /// Contrast for the two plain cases. When the bootstrap report itself
    /// carries the skipped sibling, that is genuine stranded evidence for
    /// its own obligation and the gate stays armed after a clean round.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_bootstrap_reports_own_skipped_sibling_keeps_the_gate_armed() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        let held_low = client
            .app_state_syncing
            .try_begin_as(WAPatchName::RegularLow, SyncHolder::PatchSend)
            .expect("hold regular_low first");
        let bootstrap_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            skipped: vec![WAPatchName::RegularLow],
            ..Default::default()
        };
        client.report_background_attempt(
            "bootstrap sibling test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (bootstrap_outcome, None),
        );
        drop(held_low);
        await_sleep_registered(&clock).await;

        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the bootstrap fetch frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(asked_collections(&transport, 0).await, ["regular"]);
        answer_frame_at(&client, &transport, 0, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the bootstrap report skipped sibling keeps the gate armed"
        );
    }

    /// The quiet retain path requeues names still owed as skipped behind
    /// the retired scope equivalent sync, alone or beside a retryable
    /// sibling. A skipped-only outcome registers a scheduler instead of
    /// scheduling nothing.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_quiet_retain_requeues_skipped_names_still_owed() {
        for (retryable, expected) in [
            (
                vec![WAPatchName::RegularLow],
                vec!["regular", "regular_low"],
            ),
            (Vec::new(), vec!["regular"]),
        ] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let scope = client.sync_scope(None);
            rotate_generation(&client, scope);
            let live_scope = client.sync_scope(None);
            let outcome = BatchedSyncOutcome {
                retryable,
                skipped: vec![WAPatchName::Regular],
                ..Default::default()
            };
            assert!(
                client.retain_background_retry_quiet(
                    live_scope,
                    SyncSettles::JustTheCollections,
                    &[],
                    &outcome,
                    &None,
                ),
                "the quiet retain registers under the live scope"
            );
            await_sleep_registered(&clock).await;
            clock.inner.advance(Duration::from_secs(1)).unwrap();
            crate::test_utils::poll_until("the retained fetch frame", || {
                !transport.sent().is_empty()
            })
            .await;
            assert_eq!(asked_collections(&transport, 0).await, expected);
            let answers: Vec<(&str, Option<&str>)> =
                expected.iter().map(|name| (*name, None)).collect();
            answer_frame_at(&client, &transport, 0, &answers).await;
            crate::test_utils::poll_until("all claims to be released", || {
                batched_owner_count(&client) == 0
            })
            .await;
            assert_eq!(
                transport.sent().len(),
                1,
                "no duplicate fetch for retained work"
            );
        }
    }

    /// A participating slice that exhausts its budget keeps the gate armed
    /// in either completion order. The other slice finishing first must not
    /// settle, and exhaustion itself must resolve the obligation armed.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_multi_owner_report_with_an_exhausted_slice_stays_armed() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );

        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("both slice frames", || transport.sent().len() >= 2).await;
        answer_frame_for(&client, &transport, "regular_low", None).await;
        crate::test_utils::poll_until("the regular_low claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the clean slice finishing first must not settle"
        );

        // Regular fails every round to exhaustion. Frames after the two
        // slice frames are all Regular's: indices 2..=8 are rounds 2..8.
        answer_frame_for(&client, &transport, "regular", Some("500")).await;
        await_sleep_registered(&clock).await;
        let mut delay = Duration::from_secs(2);
        for index in 2..=8usize {
            clock.inner.advance(delay).unwrap();
            crate::test_utils::poll_until("a regular retry frame", || {
                transport.sent().len() > index
            })
            .await;
            assert_eq!(asked_collections(&transport, index).await, ["regular"]);
            answer_frame_at(&client, &transport, index, &[("regular", Some("500"))]).await;
            if index < 8 {
                await_sleep_registered(&clock).await;
            }
            delay *= 2;
        }
        crate::test_utils::poll_until("the exhausted claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_none()
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "an exhausted slice keeps the gate armed"
        );
        assert_eq!(transport.sent().len(), 9);
    }

    /// A second overlapping split report while the first obligation is
    /// still attached must not accumulate obligations on the same owner or
    /// disarm over the first report's stranded slice.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_repeated_split_report_does_not_accumulate_obligations_or_disarm() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        // Same pre-stranded owner shape as the split-over-stranded case,
        // plus a third plain owner for the repeated report to span.
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the first combined frame", || !transport.sent().is_empty())
            .await;
        answer_frame_at(
            &client,
            &transport,
            0,
            &[("regular", Some("500")), ("regular_low", Some("404"))],
        )
        .await;
        await_sleep_registered(&clock).await;

        report_retryable(
            &client,
            &[WAPatchName::RegularHigh],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            SyncSettles::InitialSync,
        );
        let regular = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
            .expect("regular owner");
        assert!(
            regular.lock_state().settlement.is_some(),
            "the first split attaches its obligation"
        );
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            SyncSettles::InitialSync,
        );
        assert!(
            regular.lock_state().obligation_attached.is_some()
                || regular.lock_state().settlement.is_some(),
            "the repeated split must not stack a second pending obligation"
        );

        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("the regular_high frame", || transport.sent().len() >= 2)
            .await;
        assert_eq!(asked_collections(&transport, 1).await, ["regular_high"]);
        answer_frame_at(&client, &transport, 1, &[("regular_high", None)]).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the regular frame", || transport.sent().len() >= 3).await;
        assert_eq!(asked_collections(&transport, 2).await, ["regular"]);
        answer_frame_at(&client, &transport, 2, &[("regular", None)]).await;
        crate::test_utils::poll_until("all retry claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the pre-split stranded fatal keeps the gate armed across repeated splits"
        );
    }

    /// After a reconnect retires a split settlement, a fresh InitialSync
    /// report over the same owners must settle exactly once when both
    /// slices complete cleanly on the new generation, in either order,
    /// with no early settlement from the first slice. Covers the split
    /// obligation already attached to its owners (one failed retry first)
    /// and still pending at rotation.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_replacement_split_settles_once_after_reconnect_in_both_orders() {
        for attached in [true, false] {
            for regular_first in [true, false] {
                let clock = signaling_clock();
                let (client, transport) = virtual_coalescing_client(clock.clone()).await;
                let scope = client.sync_scope(None);
                assert!(
                    client
                        .needs_initial_full_sync
                        .settle(scope.generation(), true)
                );

                report_retryable(
                    &client,
                    &[WAPatchName::Regular],
                    SyncSettles::JustTheCollections,
                );
                await_sleep_registered(&clock).await;
                report_retryable(
                    &client,
                    &[WAPatchName::RegularLow],
                    SyncSettles::JustTheCollections,
                );
                await_sleep_registered(&clock).await;
                clock.inner.advance(Duration::from_millis(400)).unwrap();
                report_retryable(
                    &client,
                    &[WAPatchName::Regular, WAPatchName::RegularLow],
                    SyncSettles::InitialSync,
                );

                if attached {
                    // One failed round each: the obligation attaches at the
                    // absorb that follows these answers.
                    clock.inner.advance(Duration::from_millis(600)).unwrap();
                    crate::test_utils::poll_until("both first frames", || {
                        transport.sent().len() >= 2
                    })
                    .await;
                    let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
                    answer_frame_for(&client, &transport, "regular", Some("500")).await;
                    answer_frame_for(&client, &transport, "regular_low", Some("500")).await;
                    crate::test_utils::poll_until("both owners to park", || {
                        clock.sleeps.load(Ordering::Relaxed) >= sleeps_before + 2
                    })
                    .await;
                }

                rotate_generation(&client, scope);
                client.app_state_syncing.clear();
                assert!(
                    client.needs_initial_full_sync.is_armed(),
                    "rotation alone settles nothing"
                );

                report_retryable(
                    &client,
                    &[WAPatchName::Regular, WAPatchName::RegularLow],
                    SyncSettles::InitialSync,
                );

                if attached {
                    clock.inner.advance(Duration::from_secs(2)).unwrap();
                } else {
                    clock.inner.advance(Duration::from_millis(600)).unwrap();
                    crate::test_utils::poll_until("both first frames", || {
                        transport.sent().len() >= 2
                    })
                    .await;
                    let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
                    answer_frame_for(&client, &transport, "regular", Some("500")).await;
                    answer_frame_for(&client, &transport, "regular_low", Some("500")).await;
                    crate::test_utils::poll_until("both owners to park", || {
                        clock.sleeps.load(Ordering::Relaxed) >= sleeps_before + 2
                    })
                    .await;
                    clock.inner.advance(Duration::from_secs(2)).unwrap();
                }

                crate::test_utils::poll_until("both clean frames", || transport.sent().len() >= 4)
                    .await;
                let (first, second) = if regular_first {
                    ("regular", "regular_low")
                } else {
                    ("regular_low", "regular")
                };
                let first_name = if regular_first {
                    WAPatchName::Regular
                } else {
                    WAPatchName::RegularLow
                };
                let second_name = if regular_first {
                    WAPatchName::RegularLow
                } else {
                    WAPatchName::Regular
                };
                answer_frame_for_from(&client, &transport, 2, first, None).await;
                crate::test_utils::poll_until("the first clean claim to release", || {
                    retry_shared(&client, RetryClaimKey::Batched(first_name)).is_none()
                })
                .await;
                assert!(
                    client.needs_initial_full_sync.is_armed(),
                    "no early settlement from the first clean slice"
                );
                answer_frame_for_from(&client, &transport, 2, second, None).await;
                crate::test_utils::poll_until("the second clean claim to release", || {
                    retry_shared(&client, RetryClaimKey::Batched(second_name)).is_none()
                })
                .await;
                assert!(
                    !client.needs_initial_full_sync.is_armed(),
                    "exactly one clean replacement settlement after both slices"
                );
            }
        }
    }

    /// Single-owner replacement across a reconnect. A plain pending owner
    /// upgraded by a fresh InitialSync report, and a settling owner whose
    /// authority the reconnect revoked, both settle cleanly on the new
    /// generation through the generation-tagged upgrade.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_single_owner_replacement_upgrade_settles_after_reconnect() {
        for settling_origin in [false, true] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let scope = client.sync_scope(None);
            assert!(
                client
                    .needs_initial_full_sync
                    .settle(scope.generation(), true)
            );
            let origin = if settling_origin {
                SyncSettles::InitialSync
            } else {
                SyncSettles::JustTheCollections
            };
            report_retryable(&client, &[WAPatchName::Regular], origin);
            await_sleep_registered(&clock).await;

            rotate_generation(&client, scope);
            client.app_state_syncing.clear();
            report_retryable(&client, &[WAPatchName::Regular], SyncSettles::InitialSync);

            clock.inner.advance(Duration::from_secs(1)).unwrap();
            crate::test_utils::poll_until("the replacement frame", || !transport.sent().is_empty())
                .await;
            answer_frame_at(&client, &transport, 0, &[("regular", None)]).await;
            crate::test_utils::poll_until("the claim to be released", || {
                retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_none()
            })
            .await;
            assert!(
                !client.needs_initial_full_sync.is_armed(),
                "the replacement upgrade settles on the new generation"
            );
        }
    }

    /// Rotation during an obligation round's fetch drops that round's
    /// outcome without settling. The replacement report merged meanwhile
    /// attaches in place of the retired obligation and settles after the
    /// next clean round, with no early settlement from the dropped round.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_rebind_during_fetch_defers_to_the_replacement_settlement() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );
        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("both failed frames", || transport.sent().len() >= 2).await;
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_for(&client, &transport, "regular", Some("500")).await;
        answer_frame_for(&client, &transport, "regular_low", Some("500")).await;
        crate::test_utils::poll_until("both owners to park", || {
            clock.sleeps.load(Ordering::Relaxed) >= sleeps_before + 2
        })
        .await;

        clock.inner.advance(Duration::from_secs(2)).unwrap();
        crate::test_utils::poll_until("both second frames", || transport.sent().len() >= 4).await;
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        rotate_generation(&client, scope);
        client.app_state_syncing.clear();
        answer_frame_for_from(&client, &transport, 2, "regular", None).await;
        answer_frame_for_from(&client, &transport, 2, "regular_low", None).await;
        crate::test_utils::poll_until("both owners to park again", || {
            clock.sleeps.load(Ordering::Relaxed) >= sleeps_before + 2
        })
        .await;
        assert!(
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_some(),
            "the dropped round keeps its owners pending"
        );
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "a round dropped by rebind settles nothing"
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );
        clock.inner.advance(Duration::from_secs(4)).unwrap();
        crate::test_utils::poll_until("both replacement frames", || transport.sent().len() >= 6)
            .await;
        answer_frame_for_from(&client, &transport, 4, "regular", None).await;
        crate::test_utils::poll_until("the regular claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_none()
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "no settlement before the second slice completes"
        );
        answer_frame_for_from(&client, &transport, 4, "regular_low", None).await;
        crate::test_utils::poll_until("the regular_low claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the replacement obligation settles once both slices are clean"
        );
    }

    /// A plain reconnect with no new settling report revives no authority.
    /// Both owners complete cleanly yet the gate stays armed, because the
    /// obligation that carried their settlement retired with its
    /// generation and recovery was downgraded at the rebind.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_plain_reconnect_without_new_authority_settles_nothing() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );
        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("both failed frames", || transport.sent().len() >= 2).await;
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_for(&client, &transport, "regular", Some("500")).await;
        answer_frame_for(&client, &transport, "regular_low", Some("500")).await;
        crate::test_utils::poll_until("both owners to park", || {
            clock.sleeps.load(Ordering::Relaxed) >= sleeps_before + 2
        })
        .await;

        rotate_generation(&client, scope);
        client.app_state_syncing.clear();
        clock.inner.advance(Duration::from_secs(2)).unwrap();
        crate::test_utils::poll_until("both clean frames", || transport.sent().len() >= 4).await;
        answer_frame_for_from(&client, &transport, 2, "regular", None).await;
        answer_frame_for_from(&client, &transport, 2, "regular_low", None).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "no new authority means no settlement from retired work"
        );
    }

    /// A dirty replacement slice keeps the gate armed after a reconnect.
    /// One slice is refused fatally on the new generation while the other
    /// completes cleanly.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_dirty_replacement_slice_keeps_the_gate_armed_after_reconnect() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );
        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("both failed frames", || transport.sent().len() >= 2).await;
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_for(&client, &transport, "regular", Some("500")).await;
        answer_frame_for(&client, &transport, "regular_low", Some("500")).await;
        crate::test_utils::poll_until("both owners to park", || {
            clock.sleeps.load(Ordering::Relaxed) >= sleeps_before + 2
        })
        .await;

        rotate_generation(&client, scope);
        client.app_state_syncing.clear();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );
        clock.inner.advance(Duration::from_secs(2)).unwrap();
        crate::test_utils::poll_until("both replacement frames", || transport.sent().len() >= 4)
            .await;
        answer_frame_for_from(&client, &transport, 2, "regular", None).await;
        answer_frame_for_from(&client, &transport, 2, "regular_low", Some("404")).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "a fatal replacement slice keeps the bootstrap owed"
        );
    }

    /// A replacement report landing while the old owners still sleep, before
    /// their rebind, carries a fatal sibling outside its retryable list.
    /// That stranded fact belongs to the new generation and must survive
    /// the rebind discard: clean replacement fetches must not disarm.
    /// Covers the split shape and the single-owner shape.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_replacement_fatal_sibling_survives_the_rebind_discard() {
        for split in [true, false] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let scope = client.sync_scope(None);
            assert!(
                client
                    .needs_initial_full_sync
                    .settle(scope.generation(), true)
            );

            report_retryable(
                &client,
                &[WAPatchName::Regular],
                SyncSettles::JustTheCollections,
            );
            await_sleep_registered(&clock).await;
            if split {
                report_retryable(
                    &client,
                    &[WAPatchName::RegularLow],
                    SyncSettles::JustTheCollections,
                );
                await_sleep_registered(&clock).await;
            }
            clock.inner.advance(Duration::from_millis(400)).unwrap();
            if split {
                report_retryable(
                    &client,
                    &[WAPatchName::Regular, WAPatchName::RegularLow],
                    SyncSettles::InitialSync,
                );
            }
            clock.inner.advance(Duration::from_millis(600)).unwrap();
            crate::test_utils::poll_until("the first frames", || {
                transport.sent().len() >= if split { 2 } else { 1 }
            })
            .await;
            let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
            answer_frame_for(&client, &transport, "regular", Some("500")).await;
            if split {
                answer_frame_for(&client, &transport, "regular_low", Some("500")).await;
            }
            crate::test_utils::poll_until("the owners to park", || {
                clock.sleeps.load(Ordering::Relaxed) > sleeps_before + usize::from(split)
            })
            .await;

            rotate_generation(&client, scope);
            client.app_state_syncing.clear();
            let outcome = BatchedSyncOutcome {
                retryable: if split {
                    vec![WAPatchName::Regular, WAPatchName::RegularLow]
                } else {
                    vec![WAPatchName::Regular]
                },
                fatal: vec![WAPatchName::RegularHigh],
                ..Default::default()
            };
            let requested: Vec<WAPatchName> = outcome
                .retryable
                .iter()
                .chain(std::iter::once(&WAPatchName::RegularHigh))
                .copied()
                .collect();
            client.report_background_attempt(
                "replacement with fatal sibling",
                client.sync_scope(None),
                SyncSettles::InitialSync,
                &requested,
                (outcome, None),
            );

            clock.inner.advance(Duration::from_secs(2)).unwrap();
            let clean_start = if split { 2 } else { 1 };
            crate::test_utils::poll_until("the replacement frames", || {
                transport.sent().len() >= clean_start + 1 + usize::from(split)
            })
            .await;
            answer_frame_for_from(&client, &transport, clean_start, "regular", None).await;
            if split {
                answer_frame_for_from(&client, &transport, clean_start, "regular_low", None).await;
            }
            crate::test_utils::poll_until("all claims to be released", || {
                batched_owner_count(&client) == 0
            })
            .await;
            assert!(
                client.needs_initial_full_sync.is_armed(),
                "the new-generation fatal sibling keeps the gate armed after clean fetches"
            );
        }
    }

    /// A retired split obligation must not suppress a fresh single-owner
    /// settlement over one of its old owners. The replacement report names
    /// only that owner, completes cleanly on the new generation, and
    /// settles through its own upgraded authority.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_retired_split_does_not_suppress_a_single_owner_replacement() {
        for attached in [true, false] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let scope = client.sync_scope(None);
            assert!(
                client
                    .needs_initial_full_sync
                    .settle(scope.generation(), true)
            );

            report_retryable(
                &client,
                &[WAPatchName::Regular],
                SyncSettles::JustTheCollections,
            );
            await_sleep_registered(&clock).await;
            report_retryable(
                &client,
                &[WAPatchName::RegularLow],
                SyncSettles::JustTheCollections,
            );
            await_sleep_registered(&clock).await;
            clock.inner.advance(Duration::from_millis(400)).unwrap();
            report_retryable(
                &client,
                &[WAPatchName::Regular, WAPatchName::RegularLow],
                SyncSettles::InitialSync,
            );
            if attached {
                clock.inner.advance(Duration::from_millis(600)).unwrap();
                crate::test_utils::poll_until("both first frames", || transport.sent().len() >= 2)
                    .await;
                let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
                answer_frame_for(&client, &transport, "regular", Some("500")).await;
                answer_frame_for(&client, &transport, "regular_low", Some("500")).await;
                crate::test_utils::poll_until("both owners to park", || {
                    clock.sleeps.load(Ordering::Relaxed) >= sleeps_before + 2
                })
                .await;
            }

            rotate_generation(&client, scope);
            client.app_state_syncing.clear();
            report_retryable(&client, &[WAPatchName::Regular], SyncSettles::InitialSync);

            if attached {
                clock.inner.advance(Duration::from_secs(2)).unwrap();
            } else {
                clock.inner.advance(Duration::from_millis(600)).unwrap();
            }
            let clean_start = if attached { 2 } else { 0 };
            crate::test_utils::poll_until("both replacement frames", || {
                transport.sent().len() >= clean_start + 2
            })
            .await;
            answer_frame_for_from(&client, &transport, clean_start, "regular", None).await;
            crate::test_utils::poll_until("the regular claim to be released", || {
                retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_none()
            })
            .await;
            assert!(
                !client.needs_initial_full_sync.is_armed(),
                "the fresh single-owner settlement must not be suppressed by the retired split"
            );
            answer_frame_for_from(&client, &transport, clean_start, "regular_low", None).await;
            crate::test_utils::poll_until("the regular_low claim to be released", || {
                retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
            })
            .await;
            assert!(
                !client.needs_initial_full_sync.is_armed(),
                "the retired sibling completing afterwards cannot undo the settlement"
            );
        }
    }

    /// A fresh single-owner upgrade settles over a fatal the prior
    /// generation observed. Recovery's stranded fact is sticky across the
    /// rebind by design and supplies only the authority to settle; the
    /// value is this generation's own stranded evidence, which is clean.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_single_owner_upgrade_settles_over_a_prior_generation_fatal() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the first combined frame", || !transport.sent().is_empty())
            .await;
        answer_frame_at(
            &client,
            &transport,
            0,
            &[("regular", Some("500")), ("regular_high", Some("404"))],
        )
        .await;
        await_sleep_registered(&clock).await;

        rotate_generation(&client, scope);
        client.app_state_syncing.clear();
        report_retryable(&client, &[WAPatchName::Regular], SyncSettles::InitialSync);

        clock.inner.advance(Duration::from_secs(2)).unwrap();
        crate::test_utils::poll_until("the replacement frame", || transport.sent().len() >= 2)
            .await;
        assert_eq!(asked_collections(&transport, 1).await, ["regular"]);
        answer_frame_at(&client, &transport, 1, &[("regular", None)]).await;
        crate::test_utils::poll_until("the claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_none()
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the prior generation's fatal must not keep the new bootstrap armed"
        );
    }

    /// A duplicate task request arriving while the first waits for its
    /// holder is covered by that first fetch. Draining before the waits
    /// settles the duplicate over, then pays a second snapshot for it.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_task_duplicate_during_the_holder_wait_is_covered_by_the_first_fetch() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("hold regular first");

        client.schedule_app_state_task_retry(WAPatchName::Regular, false);
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        await_sleep_registered(&clock).await;
        client.schedule_app_state_task_retry(WAPatchName::Regular, false);

        drop(held);
        crate::test_utils::poll_until("the task fetch frame", || !transport.sent().is_empty())
            .await;
        answer_frame_at(&client, &transport, 0, &[("regular", None)]).await;
        crate::test_utils::poll_until("the task claim to be released", || {
            retry_shared(
                &client,
                RetryClaimKey::Task {
                    name: WAPatchName::Regular,
                    full_sync: false,
                },
            )
            .is_none()
        })
        .await;
        clock.inner.advance(Duration::from_secs(2)).unwrap();
        spin_yields(1000).await;
        assert_eq!(
            transport.sent().len(),
            1,
            "the duplicate covered by the first fetch must not pay a second fetch"
        );
    }

    /// A duplicate arriving during an eighth fetch that fails globally is
    /// new work the exhausted owner never fetched. It gets a successor
    /// with its own budget, and the exhausted report does not re-report
    /// the name the successor now owns.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_late_duplicate_after_the_final_failed_fetch_gets_a_successor() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let (handler, _subscription) = subscribe_late_duplicate_handler(&client);

        drive_regular_owner_to_eighth_frame(
            &client,
            &transport,
            &clock,
            SyncSettles::JustTheCollections,
        )
        .await;
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        let frame = crate::test_utils::decode_sent_iq(&transport, 7).await;
        let frame = frame.get().to_owned();
        let frame_id = frame
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", &frame_id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "boom")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &frame_id, &response).await;

        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("the successor to park", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert_eq!(
            handler.failures.load(Ordering::Relaxed),
            9,
            "the initial report, seven refused rounds and the late duplicate report, \
             with no exhausted re-report of the successor name"
        );
    }

    /// The clean eighth fetch twin. The round itself completes, but a
    /// duplicate landed during it, so the owner cannot finish and the
    /// duplicate still gets its successor instead of an exhausted report.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_late_duplicate_after_a_clean_final_fetch_gets_a_successor() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;

        drive_regular_owner_to_eighth_frame(
            &client,
            &transport,
            &clock,
            SyncSettles::JustTheCollections,
        )
        .await;
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;

        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("the successor to park", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert_eq!(transport.sent().len(), 9);
    }

    /// A consumer handler that reports a duplicate sync from inside the
    /// final round failure dispatch merges synchronously, before the
    /// round is even processed. That duplicate gets a successor too.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_duplicate_merged_by_a_failure_handler_in_the_final_round_gets_a_successor() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let (handler, _subscription) = subscribe_late_duplicate_handler(&client);

        drive_regular_owner_to_eighth_frame(
            &client,
            &transport,
            &clock,
            SyncSettles::JustTheCollections,
        )
        .await;
        handler.armed.store(true, Ordering::SeqCst);
        answer_frame_at(&client, &transport, 7, &[("regular", Some("500"))]).await;

        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("the successor to park", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert_eq!(transport.sent().len(), 9);
    }

    /// A late duplicate carrying a directed floor keeps that floor in its
    /// successor. The successor budget sleep elapses first, then the
    /// floor wait holds it to the deadline the duplicate asked for.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_late_duplicate_with_a_floor_carries_the_floor_into_its_successor() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;

        drive_regular_owner_to_eighth_frame(
            &client,
            &transport,
            &clock,
            SyncSettles::JustTheCollections,
        )
        .await;
        client.schedule_app_state_retry_with_delay_floor(
            vec![WAPatchName::Regular],
            client.sync_scope(None),
            SyncSettles::JustTheCollections,
            false,
            Duration::from_secs(10),
        );
        answer_frame_at(&client, &transport, 7, &[("regular", Some("500"))]).await;

        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("the successor to park", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("the successor floor sleep", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        assert_eq!(transport.sent().len(), 8, "the floor holds the successor");
        clock.inner.advance(Duration::from_secs(8)).unwrap();
        assert_eq!(
            transport.sent().len(),
            8,
            "just before the directed deadline"
        );
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
    }

    /// Control for the successor cases. Exhaustion with no late duplicate
    /// restarts nothing and sends nothing more.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_quiet_batched_exhaustion_does_not_restart_itself() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;

        drive_regular_owner_to_eighth_frame(
            &client,
            &transport,
            &clock,
            SyncSettles::JustTheCollections,
        )
        .await;
        answer_frame_at(&client, &transport, 7, &[("regular", Some("500"))]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        assert_eq!(transport.sent().len(), 8);
    }

    /// A late InitialSync report on a fresh generation, arriving during
    /// the old owner's eighth response, carries live settlement
    /// authority the exhausted owner cannot use. The successor inherits
    /// it and settles the new gate when its fetch lands clean. The old
    /// owner's clean answer on the retired socket settles nothing.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_fresh_generation_late_initial_sync_settles_through_its_successor() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_regular_owner_to_eighth_frame(&client, &transport, &clock, SyncSettles::InitialSync)
            .await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");

        rotate_generation(&client, client.sync_scope(None));
        let live_scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(live_scope.generation(), true)
        );
        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        client.report_background_attempt(
            "fresh late initial test",
            live_scope,
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (late_outcome, None),
        );
        answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the successor has not settled before its fetch lands"
        );
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the inherited live authority settles the new gate"
        );
        assert_eq!(transport.sent().len(), 9);
    }

    /// The stranded twin. A fresh late InitialSync carrying a fatal
    /// sibling hands its stranded evidence to the successor with the
    /// authority, so a clean successor fetch still leaves the gate armed.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_fresh_generation_late_stranded_fact_keeps_the_gate_armed() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_regular_owner_to_eighth_frame(&client, &transport, &clock, SyncSettles::InitialSync)
            .await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");

        rotate_generation(&client, client.sync_scope(None));
        let live_scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(live_scope.generation(), true)
        );
        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            fatal: vec![WAPatchName::RegularLow],
            ..Default::default()
        };
        client.report_background_attempt(
            "fresh late stranded test",
            live_scope,
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (late_outcome, None),
        );
        answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the transferred stranded fact keeps the new gate armed"
        );
    }

    /// A late duplicate on the current generation, plain or settling,
    /// does not move authority: the clean original slice settles the
    /// gate at exhaustion and the successor fetches without settling
    /// again. The gate is already disarmed when the successor frame
    /// lands unanswered.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_current_generation_late_duplicate_settles_from_the_clean_original_slice() {
        for late_settles in [SyncSettles::InitialSync, SyncSettles::JustTheCollections] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let scope = client.sync_scope(None);
            assert!(
                client
                    .needs_initial_full_sync
                    .settle(scope.generation(), true)
            );
            drive_regular_owner_to_eighth_frame(
                &client,
                &transport,
                &clock,
                SyncSettles::InitialSync,
            )
            .await;
            let dying =
                retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
            let late_outcome = BatchedSyncOutcome {
                retryable: vec![WAPatchName::Regular],
                ..Default::default()
            };
            client.report_background_attempt(
                "current late duplicate test",
                client.sync_scope(None),
                late_settles,
                &[WAPatchName::Regular],
                (late_outcome, None),
            );
            answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;

            witness_successor_sleep(&client, &clock, &dying).await;
            clock.inner.advance(Duration::from_secs(1)).unwrap();
            crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9)
                .await;
            assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
            assert!(
                !client.needs_initial_full_sync.is_armed(),
                "the clean original slice settles before the successor lands"
            );
            answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
            crate::test_utils::poll_until("all claims to be released", || {
                batched_owner_count(&client) == 0
            })
            .await;
            assert!(!client.needs_initial_full_sync.is_armed());
            assert_eq!(transport.sent().len(), 9);
        }
    }

    /// Split gate, sibling first. RegularLow resolves clean early. The
    /// Regular slice then lands its eighth fetch clean with a plain
    /// duplicate in flight, so close fails and the budget ends. That
    /// slice resolves the shared obligation from its own clean evidence,
    /// not dirty merely because the duplicate blocked the close.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_clean_final_slice_settles_a_split_gate_before_its_sibling() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );
        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("both first frames", || transport.sent().len() >= 2).await;
        answer_frame_for(&client, &transport, "regular_low", None).await;
        crate::test_utils::poll_until("the regular_low claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "one slice outstanding keeps the gate armed"
        );
        let mut sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_for(&client, &transport, "regular", Some("500")).await;

        for round in 0..7 {
            crate::test_utils::poll_until("the regular owner to park", || {
                clock.sleeps.load(Ordering::Relaxed) > sleeps_before
            })
            .await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            let frame = 2 + round;
            crate::test_utils::poll_until("a regular frame", || transport.sent().len() > frame)
                .await;
            assert_eq!(asked_collections(&transport, frame).await, ["regular"]);
            if round < 6 {
                sleeps_before = clock.sleeps.load(Ordering::Relaxed);
                answer_frame_at(&client, &transport, frame, &[("regular", Some("500"))]).await;
            }
        }
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 10).await;
        assert_eq!(asked_collections(&transport, 9).await, ["regular"]);
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the clean final slice settles the split gate clean"
        );
        answer_frame_at(&client, &transport, 9, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert_eq!(transport.sent().len(), 10);
    }

    /// Split gate, clean slice first. Both slices drive to their eighth
    /// fetch in lockstep. Regular lands clean with a plain duplicate in
    /// flight and resolves its share at exhaustion without poisoning.
    /// RegularLow landing clean afterwards discharges the gate. The
    /// successor fetch for the duplicate lands between the two.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_clean_final_slice_settles_a_split_gate_after_its_sibling() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );
        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("both first frames", || transport.sent().len() >= 2).await;
        // Capture the sleep count before answering each pair and require
        // both owners registrations before advancing. Witnessing only
        // the first registration lets the second owner register after
        // the advance, past its own deadline.
        for round in 0..7 {
            let start = 2 * round;
            crate::test_utils::poll_until("a lockstep round", || {
                transport.sent().len() >= start + 2
            })
            .await;
            let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
            answer_frame_for_from(&client, &transport, start, "regular", Some("500")).await;
            answer_frame_for_from(&client, &transport, start, "regular_low", Some("500")).await;
            crate::test_utils::poll_until("both owners to park", || {
                clock.sleeps.load(Ordering::Relaxed) >= sleeps_before + 2
            })
            .await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
        }
        crate::test_utils::poll_until("both eighth frames", || transport.sent().len() >= 16).await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        answer_frame_for_from(&client, &transport, 14, "regular", None).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 17).await;
        assert_eq!(asked_collections(&transport, 16).await, ["regular"]);
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the regular_low slice is still outstanding"
        );
        answer_frame_for_from(&client, &transport, 14, "regular_low", None).await;
        crate::test_utils::poll_until("the regular_low claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the clean sibling discharges the gate the clean final slice left"
        );
        answer_frame_at(&client, &transport, 16, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert_eq!(transport.sent().len(), 17);
    }

    /// Stale control. Authority that was live when the late report
    /// merged is retired by a second rotation before closure. It does
    /// not transfer, and the live gate stays armed after the plain
    /// successor lands clean.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_stale_generation_late_authority_does_not_transfer() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_regular_owner_to_eighth_frame(&client, &transport, &clock, SyncSettles::InitialSync)
            .await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");

        rotate_generation(&client, client.sync_scope(None));
        let stale_scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(stale_scope.generation(), true)
        );
        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        client.report_background_attempt(
            "stale late test",
            stale_scope,
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (late_outcome, None),
        );
        rotate_generation(&client, client.sync_scope(None));
        let live_scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(live_scope.generation(), true)
        );
        answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "retired authority never settles the live gate"
        );
        assert_eq!(transport.sent().len(), 9);
    }

    /// Terminal control. A late duplicate at exhaustion on a terminal
    /// client respawns nothing, whatever the final answer was.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_terminal_exhaustion_with_a_late_duplicate_respawns_nothing() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        drive_regular_owner_to_eighth_frame(
            &client,
            &transport,
            &clock,
            SyncSettles::JustTheCollections,
        )
        .await;
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        client.signal_shutdown_sync();
        answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        assert_eq!(
            transport.sent().len(),
            8,
            "no successor after terminal shutdown"
        );
    }

    /// A failed eighth fetch with a plain duplicate in flight cannot
    /// clear the bootstrap. The authoritative pending set still holds
    /// Regular, so the slice resolves from that actual work, not from
    /// the duplicate-filtered report set. The successor fetches the
    /// duplicate and settles nothing.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_failed_final_fetch_with_a_plain_duplicate_keeps_the_gate_armed() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_regular_owner_to_eighth_frame(&client, &transport, &clock, SyncSettles::InitialSync)
            .await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        answer_frame_at(&client, &transport, 7, &[("regular", Some("500"))]).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "no successful outcome means the gate stays armed"
        );
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the plain successor cannot settle what the original slice failed"
        );
        assert_eq!(transport.sent().len(), 9);
    }

    /// Split twin of the failed final fetch. RegularLow already resolved
    /// clean, and the Regular slice fails its eighth fetch with a plain
    /// duplicate in flight. Its share resolves dirty from its actual
    /// pending work, so the shared gate stays armed after the successor
    /// lands clean.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_failed_final_slice_keeps_a_split_gate_armed_before_its_sibling() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::InitialSync,
        );
        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("both first frames", || transport.sent().len() >= 2).await;
        answer_frame_for(&client, &transport, "regular_low", None).await;
        crate::test_utils::poll_until("the regular_low claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
        })
        .await;
        let mut sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_for(&client, &transport, "regular", Some("500")).await;

        for round in 0..7 {
            crate::test_utils::poll_until("the regular owner to park", || {
                clock.sleeps.load(Ordering::Relaxed) > sleeps_before
            })
            .await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            let frame = 2 + round;
            crate::test_utils::poll_until("a regular frame", || transport.sent().len() > frame)
                .await;
            assert_eq!(asked_collections(&transport, frame).await, ["regular"]);
            if round < 6 {
                sleeps_before = clock.sleeps.load(Ordering::Relaxed);
                answer_frame_at(&client, &transport, frame, &[("regular", Some("500"))]).await;
            }
        }
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        answer_frame_at(&client, &transport, 8, &[("regular", Some("500"))]).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 10).await;
        assert_eq!(asked_collections(&transport, 9).await, ["regular"]);
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the failed slice resolves dirty from its actual pending work"
        );
        answer_frame_at(&client, &transport, 9, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(client.needs_initial_full_sync.is_armed());
        assert_eq!(transport.sent().len(), 10);
    }

    /// A plain owner receives a same-generation InitialSync duplicate
    /// during its final fetch, which then fails globally. The error
    /// round never drains upgrades, so the authority is still pending
    /// at closure and rides the successor, which settles the gate.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_plain_owner_final_error_hands_live_initial_authority_to_its_successor() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_regular_owner_to_eighth_frame(
            &client,
            &transport,
            &clock,
            SyncSettles::JustTheCollections,
        )
        .await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        client.report_background_attempt(
            "plain final error late test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (late_outcome, None),
        );
        let frame = crate::test_utils::decode_sent_iq(&transport, 7).await;
        let frame = frame.get().to_owned();
        let frame_id = frame
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", &frame_id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "boom")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &frame_id, &response).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        assert!(client.needs_initial_full_sync.is_armed());
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the undrained live authority settles through the successor"
        );
        assert_eq!(transport.sent().len(), 9);
    }

    /// A fresh-generation late split report arrives during the old
    /// eighth flight. Its obligation participates exactly once across
    /// the dying owner successor and the new sibling owner, in either
    /// completion order, with no stranded participant and no early
    /// settlement.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_fresh_generation_late_split_obligation_survives_both_completion_orders() {
        for sibling_first in [true, false] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let scope = client.sync_scope(None);
            assert!(
                client
                    .needs_initial_full_sync
                    .settle(scope.generation(), true)
            );
            drive_regular_owner_to_eighth_frame(
                &client,
                &transport,
                &clock,
                SyncSettles::InitialSync,
            )
            .await;
            let dying =
                retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");

            rotate_generation(&client, client.sync_scope(None));
            let live_scope = client.sync_scope(None);
            assert!(
                client
                    .needs_initial_full_sync
                    .settle(live_scope.generation(), true)
            );
            let late_outcome = BatchedSyncOutcome {
                retryable: vec![WAPatchName::Regular, WAPatchName::RegularLow],
                ..Default::default()
            };
            client.report_background_attempt(
                "fresh late split test",
                live_scope,
                SyncSettles::InitialSync,
                &[WAPatchName::Regular, WAPatchName::RegularLow],
                (late_outcome, None),
            );
            answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;

            witness_successor_sleep(&client, &clock, &dying).await;
            clock.inner.advance(Duration::from_secs(1)).unwrap();
            crate::test_utils::poll_until("both successor frames", || transport.sent().len() >= 10)
                .await;
            let mut successor_frames = [
                asked_collections(&transport, 8).await,
                asked_collections(&transport, 9).await,
            ];
            successor_frames.sort();
            assert_eq!(successor_frames, [["regular"], ["regular_low"]]);

            if sibling_first {
                answer_frame_for_from(&client, &transport, 8, "regular_low", None).await;
                crate::test_utils::poll_until("the sibling claim to be released", || {
                    retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
                })
                .await;
                assert!(
                    client.needs_initial_full_sync.is_armed(),
                    "the successor slice is still outstanding"
                );
                answer_frame_for_from(&client, &transport, 8, "regular", None).await;
            } else {
                answer_frame_for_from(&client, &transport, 8, "regular", None).await;
                crate::test_utils::poll_until("the successor claim to be released", || {
                    retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_none()
                })
                .await;
                assert!(
                    client.needs_initial_full_sync.is_armed(),
                    "the sibling slice is still outstanding"
                );
                answer_frame_for_from(&client, &transport, 8, "regular_low", None).await;
            }
            crate::test_utils::poll_until("all claims to be released", || {
                batched_owner_count(&client) == 0
            })
            .await;
            assert!(
                !client.needs_initial_full_sync.is_armed(),
                "both transferred slices resolved clean exactly once"
            );
            assert_eq!(transport.sent().len(), 10);
        }
    }

    /// Helper level proof for the closure race. The generation advances
    /// and a fresh InitialSync report merges into the old owner before
    /// closure acquires the registry. Closure must sample the live
    /// generation inside the lock and transfer that exact authority,
    /// floor, and split obligation to the prepared successor.
    #[tokio::test]
    async fn a_closure_prepares_the_successor_from_the_generation_sampled_inside_the_lock() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let old = RetrySchedulerShared::new();
        {
            let mut claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            claims.entries.insert(
                SyncRegistryKey::Claim(RetryClaimKey::Batched(WAPatchName::Regular)),
                SyncRegistryEntry::Claim(Arc::clone(&old)),
            );
        }
        let stale_generation = client.connection_generation.load(Ordering::SeqCst);
        let live_generation = stale_generation + 1;
        let floor = retry_not_before(&client.runtime, Duration::from_secs(10))
            .expect("a nonzero floor has a deadline");
        let obligation = SplitSettlement::new(live_generation, 2);

        // Rotation and the fresh report publish before closure runs. A
        // snapshot taken before this point would name the stale generation.
        client
            .connection_generation
            .store(live_generation, Ordering::SeqCst);
        old.merge(
            &[WAPatchName::Regular],
            Some(live_generation),
            Some((SyncSettles::InitialSync, live_generation)),
            Some(floor),
        );
        assert!(old.merge_settlement(
            Arc::clone(&obligation),
            [WAPatchName::Regular].into_iter().collect()
        ));

        let prepared = client.close_retry_and_prepare_successor(
            &old,
            None,
            Some(stale_generation),
            &[WAPatchName::Regular],
            None,
            CollectionSet::default(),
        );
        assert_eq!(
            prepared.live_generation, live_generation,
            "the closure sampled the generation inside the lock"
        );
        assert_eq!(prepared.successor_settles, SyncSettles::InitialSync);
        assert!(prepared.successor_seed, "the live stranded fact seeds");
        assert!(prepared.pending_obligation.is_none());
        let successor = prepared.successor_shared.expect("successor prepared");
        {
            let state = successor.lock_state();
            assert_eq!(
                state.settles,
                Some((SyncSettles::InitialSync, live_generation))
            );
            assert_eq!(state.stranded_generation, Some(live_generation));
            assert_eq!(state.not_before, Some(floor));
            assert!(
                state
                    .settlement
                    .as_ref()
                    .is_some_and(|pending| Arc::ptr_eq(pending, &obligation)),
                "the exact obligation Arc transfers"
            );
            assert!(state.extra.is_empty());
            assert!(state.accepting);
        }
        assert!(!old.lock_state().accepting);
        let claims = client
            .app_state_syncing
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        assert!(
            claims.entries.values().any(|entry| {
                matches!(entry, SyncRegistryEntry::Claim(shared) if Arc::ptr_eq(shared, &successor))
            }),
            "the successor claim is published before spawn"
        );
    }

    /// A live stranded fact that lands after the drain but before
    /// closure, while the settles authority was already absorbed, must
    /// survive closure for the tail evidence. It does not seed the plain
    /// successor, and a retired fact surfaces nothing.
    #[tokio::test]
    async fn a_closure_surfaces_an_undrained_live_stranded_fact_when_authority_was_absorbed() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let floor = retry_not_before(&client.runtime, Duration::from_secs(10))
            .expect("a nonzero floor has a deadline");

        let old = RetrySchedulerShared::new();
        {
            let mut claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            claims.entries.insert(
                SyncRegistryKey::Claim(RetryClaimKey::Batched(WAPatchName::Regular)),
                SyncRegistryEntry::Claim(Arc::clone(&old)),
            );
        }
        old.merge(
            &[],
            Some(generation),
            Some((SyncSettles::InitialSync, generation)),
            Some(floor),
        );
        assert!(matches!(
            old.admit_for_fetch(&[WAPatchName::Regular], true, floor),
            AdmissionStep::Admitted
        ));
        let _drained = old.drain_upgrades(generation);
        old.merge(&[WAPatchName::Regular], Some(generation), None, None);
        let prepared = client.close_retry_and_prepare_successor(
            &old,
            Some(generation),
            Some(generation),
            &[WAPatchName::Regular],
            None,
            CollectionSet::default(),
        );
        assert_eq!(prepared.live_generation, generation);
        assert_eq!(
            prepared.successor_settles,
            SyncSettles::JustTheCollections,
            "absorbed authority stays with the dying slice"
        );
        assert!(!prepared.successor_seed);
        assert_eq!(
            prepared.stranded_generation,
            Some(generation),
            "the undrained live fact surfaces for the tail evidence"
        );
        let successor = prepared.successor_shared.expect("plain successor prepared");
        {
            let state = successor.lock_state();
            assert_eq!(
                state.stranded_generation, None,
                "not seeded into the plain successor"
            );
            assert_eq!(state.settles, None);
            assert_eq!(state.not_before, Some(floor), "the floor still carries");
        }

        let retired = RetrySchedulerShared::new();
        {
            let mut claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            claims.entries.insert(
                SyncRegistryKey::Claim(RetryClaimKey::Batched(WAPatchName::RegularLow)),
                SyncRegistryEntry::Claim(Arc::clone(&retired)),
            );
        }
        retired.merge(
            &[WAPatchName::RegularLow],
            Some(generation),
            Some((SyncSettles::InitialSync, generation)),
            None,
        );
        client
            .connection_generation
            .store(generation + 1, Ordering::SeqCst);
        let prepared = client.close_retry_and_prepare_successor(
            &retired,
            Some(generation),
            Some(generation),
            &[WAPatchName::RegularLow],
            None,
            CollectionSet::default(),
        );
        assert_eq!(prepared.live_generation, generation + 1);
        assert_eq!(
            prepared.stranded_generation, None,
            "a retired fact surfaces nothing"
        );
        assert_eq!(prepared.successor_settles, SyncSettles::JustTheCollections);

        // Fresh authority, old fatal evidence. The worker last rebound
        // on the old generation, then a fresh report merged before
        // closure sampled the new one. The old fatal boolean must not
        // seed the fresh successor or its split obligation.
        let fresh = RetrySchedulerShared::new();
        {
            let mut claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            claims.entries.insert(
                SyncRegistryKey::Claim(RetryClaimKey::Batched(WAPatchName::Regular)),
                SyncRegistryEntry::Claim(Arc::clone(&fresh)),
            );
        }
        let fresh_obligation = SplitSettlement::new(generation + 1, 2);
        fresh.merge(
            &[WAPatchName::Regular],
            None,
            Some((SyncSettles::InitialSync, generation + 1)),
            None,
        );
        assert!(fresh.merge_settlement(
            Arc::clone(&fresh_obligation),
            [WAPatchName::Regular].into_iter().collect()
        ));
        let prepared = client.close_retry_and_prepare_successor(
            &fresh,
            None,
            Some(generation),
            &[WAPatchName::Regular],
            None,
            CollectionSet::default(),
        );
        assert_eq!(prepared.live_generation, generation + 1);
        assert_eq!(prepared.successor_settles, SyncSettles::InitialSync);
        assert!(
            !prepared.successor_seed,
            "old-generation fatal evidence cannot seed fresh authority"
        );
        assert_eq!(prepared.stranded_generation, None);
        let successor = prepared.successor_shared.expect("fresh successor prepared");
        {
            let state = successor.lock_state();
            assert!(
                state
                    .settlement
                    .as_ref()
                    .is_some_and(|pending| Arc::ptr_eq(pending, &fresh_obligation)),
                "the exact fresh obligation transfers"
            );
            assert_eq!(state.stranded_generation, None);
        }

        // Same-generation control. Fatal evidence tagged with the live
        // generation still seeds and surfaces.
        let same_gen = RetrySchedulerShared::new();
        {
            let mut claims = client
                .app_state_syncing
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            claims.entries.insert(
                SyncRegistryKey::Claim(RetryClaimKey::Batched(WAPatchName::RegularLow)),
                SyncRegistryEntry::Claim(Arc::clone(&same_gen)),
            );
        }
        same_gen.merge(
            &[WAPatchName::RegularLow],
            None,
            Some((SyncSettles::InitialSync, generation + 1)),
            None,
        );
        let prepared = client.close_retry_and_prepare_successor(
            &same_gen,
            None,
            Some(generation + 1),
            &[WAPatchName::RegularLow],
            None,
            CollectionSet::default(),
        );
        assert_eq!(prepared.live_generation, generation + 1);
        assert_eq!(prepared.successor_settles, SyncSettles::InitialSync);
        assert!(
            prepared.successor_seed,
            "same-generation fatal evidence still seeds"
        );
        assert_eq!(prepared.stranded_generation, Some(generation + 1));
    }

    /// Drives a plain two-name carrier through seven refused rounds,
    /// each asking both collections in one frame, and stops with the
    /// final backoff sleep registered.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn drive_two_name_carrier_to_final_backoff(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        clock: &Arc<SignalingClock>,
    ) {
        report_retryable(
            client,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            SyncSettles::JustTheCollections,
        );
        for frame in 0..7 {
            await_sleep_registered(clock).await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            crate::test_utils::poll_until("a carrier frame", || transport.sent().len() > frame)
                .await;
            let mut asked = asked_collections(transport, frame).await;
            asked.sort();
            assert_eq!(asked, ["regular", "regular_high"]);
            answer_frame_at(
                client,
                transport,
                frame,
                &[("regular", Some("500")), ("regular_high", Some("500"))],
            )
            .await;
        }
        await_sleep_registered(clock).await;
    }

    /// Answers the carrier eighth frame, identified by asking about
    /// regular_high, with a global IQ error.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn answer_carrier_eighth_with_global_error(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        start: usize,
    ) {
        let mut index = start;
        while !asked_collections(transport, index)
            .await
            .contains(&"regular_high".to_string())
        {
            index += 1;
        }
        let frame = crate::test_utils::decode_sent_iq(transport, index).await;
        let frame = frame.get().to_owned();
        let frame_id = frame
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", &frame_id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "boom")
                .build()])
            .build();
        crate::test_utils::answer_iq(client, &frame_id, &response).await;
    }

    /// Partial coverage at handoff. A plain carrier for Regular and
    /// RegularHigh receives a bootstrap report for both plus a fresh
    /// sibling during its final backoff, then a plain duplicate for
    /// Regular only after admission. The eighth fetch fails globally,
    /// so both names stay owed, but only Regular rides the successor.
    /// The split obligation must resolve dirty over the omitted
    /// RegularHigh instead of transferring whole to Regular alone.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_partial_late_coverage_resolves_the_split_obligation_dirty() {
        for sibling_first in [true, false] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let scope = client.sync_scope(None);
            assert!(
                client
                    .needs_initial_full_sync
                    .settle(scope.generation(), true)
            );
            drive_two_name_carrier_to_final_backoff(&client, &transport, &clock).await;

            let bootstrap_outcome = BatchedSyncOutcome {
                retryable: vec![
                    WAPatchName::Regular,
                    WAPatchName::RegularHigh,
                    WAPatchName::RegularLow,
                ],
                ..Default::default()
            };
            let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
            client.report_background_attempt(
                "partial coverage bootstrap test",
                client.sync_scope(None),
                SyncSettles::InitialSync,
                &[
                    WAPatchName::Regular,
                    WAPatchName::RegularHigh,
                    WAPatchName::RegularLow,
                ],
                (bootstrap_outcome, None),
            );
            crate::test_utils::poll_until("the sibling sleep to register", || {
                clock.sleeps.load(Ordering::Relaxed) > sleeps_before
            })
            .await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            crate::test_utils::poll_until("the eighth frames", || transport.sent().len() >= 9)
                .await;
            let dying = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
                .expect("carrier owner");
            report_retryable(
                &client,
                &[WAPatchName::Regular],
                SyncSettles::JustTheCollections,
            );
            answer_carrier_eighth_with_global_error(&client, &transport, 7).await;

            witness_successor_sleep(&client, &clock, &dying).await;
            clock.inner.advance(Duration::from_secs(1)).unwrap();
            crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 10)
                .await;
            assert_eq!(asked_collections(&transport, 9).await, ["regular"]);

            if sibling_first {
                answer_frame_for_from(&client, &transport, 7, "regular_low", None).await;
                crate::test_utils::poll_until("the sibling claim to be released", || {
                    retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
                })
                .await;
                assert!(
                    client.needs_initial_full_sync.is_armed(),
                    "the carrier slice is still outstanding"
                );
                answer_frame_at(&client, &transport, 9, &[("regular", None)]).await;
            } else {
                answer_frame_at(&client, &transport, 9, &[("regular", None)]).await;
                crate::test_utils::poll_until("the successor claim to be released", || {
                    retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).is_none()
                })
                .await;
                assert!(
                    client.needs_initial_full_sync.is_armed(),
                    "the sibling slice is still outstanding"
                );
                answer_frame_for_from(&client, &transport, 7, "regular_low", None).await;
            }
            crate::test_utils::poll_until("all claims to be released", || {
                batched_owner_count(&client) == 0
            })
            .await;
            assert!(
                client.needs_initial_full_sync.is_armed(),
                "the omitted RegularHigh keeps the gate armed"
            );
            assert_eq!(transport.sent().len(), 10);
        }
    }

    /// Full coverage control. The late duplicate covers both carrier
    /// names, so the exact obligation transfers to the successor and
    /// resolves clean with its sibling.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_full_late_coverage_transfers_the_split_obligation_to_the_successor() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_two_name_carrier_to_final_backoff(&client, &transport, &clock).await;

        let bootstrap_outcome = BatchedSyncOutcome {
            retryable: vec![
                WAPatchName::Regular,
                WAPatchName::RegularHigh,
                WAPatchName::RegularLow,
            ],
            ..Default::default()
        };
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        client.report_background_attempt(
            "full coverage bootstrap test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[
                WAPatchName::Regular,
                WAPatchName::RegularHigh,
                WAPatchName::RegularLow,
            ],
            (bootstrap_outcome, None),
        );
        crate::test_utils::poll_until("the sibling sleep to register", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the eighth frames", || transport.sent().len() >= 9).await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("carrier");
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            SyncSettles::JustTheCollections,
        );
        answer_carrier_eighth_with_global_error(&client, &transport, 7).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 10).await;
        let mut asked = asked_collections(&transport, 9).await;
        asked.sort();
        assert_eq!(asked, ["regular", "regular_high"]);
        assert!(client.needs_initial_full_sync.is_armed());
        answer_frame_at(
            &client,
            &transport,
            9,
            &[("regular", None), ("regular_high", None)],
        )
        .await;
        answer_frame_for_from(&client, &transport, 7, "regular_low", None).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "full coverage settles clean through the transferred obligation"
        );
        assert_eq!(transport.sent().len(), 10);
    }

    /// Fresh-generation authority for Regular alone. The carrier also
    /// owes RegularHigh from its retired plain generation, but that
    /// unrelated older plain work is not G+1 bootstrap debt. The
    /// successor inherits the G+1 authority for Regular and settles
    /// the live gate when it lands clean.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_fresh_partial_late_authority_settles_only_its_own_name() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_two_name_carrier_to_final_backoff(&client, &transport, &clock).await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the eighth frame", || transport.sent().len() >= 8).await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("carrier");

        rotate_generation(&client, client.sync_scope(None));
        let live_scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(live_scope.generation(), true)
        );
        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        client.report_background_attempt(
            "fresh partial test",
            live_scope,
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (late_outcome, None),
        );
        answer_carrier_eighth_with_global_error(&client, &transport, 7).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "only the G+1 Regular authority settles; retired plain RegularHigh is not its debt"
        );
        assert_eq!(transport.sent().len(), 9);
    }

    /// Genuine unsplit partial coverage. The live bootstrap report
    /// covers both carrier names before admission, the eighth fetch
    /// fails globally, and only Regular is duplicated after admission.
    /// RegularHigh really is owed by the live authority, so the gate
    /// stays armed after the plain successor lands clean.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_genuine_unsplit_partial_coverage_keeps_the_gate_armed() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_two_name_carrier_to_final_backoff(&client, &transport, &clock).await;

        let bootstrap_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular, WAPatchName::RegularHigh],
            ..Default::default()
        };
        client.report_background_attempt(
            "genuine unsplit partial test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            (bootstrap_outcome, None),
        );
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the eighth frame", || transport.sent().len() >= 8).await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("carrier");
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        answer_carrier_eighth_with_global_error(&client, &transport, 7).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        assert!(client.needs_initial_full_sync.is_armed());
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "RegularHigh is live bootstrap work and stays owed"
        );
        assert_eq!(transport.sent().len(), 9);
    }

    /// Across-admissions coverage, unsplit. The first InitialSync
    /// arrives during the seventh flight and drains after it. The
    /// eighth admission covers that work, so a plain duplicate during
    /// the clean eighth flight settles from the original slice at
    /// exhaustion, before the duplicate successor lands.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn an_initial_sync_absorbed_before_the_eighth_admission_settles_at_the_eighth_result() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        for frame in 0..6 {
            await_sleep_registered(&clock).await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            crate::test_utils::poll_until("a plain frame", || transport.sent().len() > frame).await;
            answer_frame_at(&client, &transport, frame, &[("regular", Some("500"))]).await;
        }
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the seventh frame", || transport.sent().len() >= 7).await;
        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        client.report_background_attempt(
            "seventh flight late test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (late_outcome, None),
        );
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_at(&client, &transport, 6, &[("regular", None)]).await;
        crate::test_utils::poll_until("the owner to park for the eighth round", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the seventh result predates the authority"
        );
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the eighth frame", || transport.sent().len() >= 8).await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the eighth admission covered the absorbed authority"
        );
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(!client.needs_initial_full_sync.is_armed());
        assert_eq!(transport.sent().len(), 9);
    }

    /// Across-admissions coverage, split. The split authority arrives
    /// during the seventh flights and drains on both owners. The
    /// eighth admissions cover it, so the Regular slice resolves its
    /// share at exhaustion before its plain duplicate successor lands.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_split_absorbed_before_the_eighth_admission_settles_at_the_eighth_result() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        for round in 0..6 {
            let start = 2 * round;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            crate::test_utils::poll_until("a lockstep round", || {
                transport.sent().len() >= start + 2
            })
            .await;
            let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
            answer_frame_for_from(&client, &transport, start, "regular", Some("500")).await;
            answer_frame_for_from(&client, &transport, start, "regular_low", Some("500")).await;
            crate::test_utils::poll_until("both owners to park", || {
                clock.sleeps.load(Ordering::Relaxed) >= sleeps_before + 2
            })
            .await;
        }
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the seventh frames", || transport.sent().len() >= 14).await;
        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular, WAPatchName::RegularLow],
            ..Default::default()
        };
        client.report_background_attempt(
            "seventh flight split test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            (late_outcome, None),
        );
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_for_from(&client, &transport, 12, "regular", None).await;
        answer_frame_for_from(&client, &transport, 12, "regular_low", None).await;
        crate::test_utils::poll_until("both owners to park again", || {
            clock.sleeps.load(Ordering::Relaxed) >= sleeps_before + 2
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the seventh results predate the split authority"
        );

        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the eighth frames", || transport.sent().len() >= 16).await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        answer_frame_for_from(&client, &transport, 14, "regular_low", None).await;
        crate::test_utils::poll_until("the sibling claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
        })
        .await;
        answer_frame_for_from(&client, &transport, 14, "regular", None).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 17).await;
        assert_eq!(asked_collections(&transport, 16).await, ["regular"]);
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the eighth admissions covered the drained split authority"
        );
        answer_frame_at(&client, &transport, 16, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert_eq!(transport.sent().len(), 17);
    }

    /// First InitialSync authority arriving during the eighth flight of
    /// a plain owner binds only to a covering attempt. The clean eighth
    /// result does not settle it, a failed successor keeps the gate
    /// armed, and the covering retry settles it.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_post_admission_first_initial_sync_waits_for_a_covering_attempt() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_regular_owner_to_eighth_frame(
            &client,
            &transport,
            &clock,
            SyncSettles::JustTheCollections,
        )
        .await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        client.report_background_attempt(
            "post admission first initial test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (late_outcome, None),
        );
        answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the eighth fetch predates the authority and cannot settle it"
        );
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_at(&client, &transport, 8, &[("regular", Some("500"))]).await;
        crate::test_utils::poll_until("the successor to park again", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        assert!(client.needs_initial_full_sync.is_armed());
        clock.inner.advance(Duration::from_secs(2)).unwrap();
        crate::test_utils::poll_until("the covering frame", || transport.sent().len() >= 10).await;
        assert_eq!(asked_collections(&transport, 9).await, ["regular"]);
        answer_frame_at(&client, &transport, 9, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the covering attempt settles the first bootstrap approval"
        );
        assert_eq!(transport.sent().len(), 10);
    }

    /// Earlier-round control for post-admission authority. The same
    /// arrival during round three is covered by the next round of the
    /// same owner, which then settles normally.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_post_admission_initial_sync_on_an_earlier_round_settles_on_the_next_round() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        for frame in 0..2 {
            await_sleep_registered(&clock).await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            crate::test_utils::poll_until("a plain frame", || transport.sent().len() > frame).await;
            answer_frame_at(&client, &transport, frame, &[("regular", Some("500"))]).await;
        }
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the third frame", || transport.sent().len() >= 3).await;
        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        client.report_background_attempt(
            "earlier round late test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (late_outcome, None),
        );
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_at(&client, &transport, 2, &[("regular", None)]).await;
        crate::test_utils::poll_until("the owner to park for the covering round", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "settlement waits for the covering round"
        );
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the covering frame", || transport.sent().len() >= 4).await;
        assert_eq!(asked_collections(&transport, 3).await, ["regular"]);
        answer_frame_at(&client, &transport, 3, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(!client.needs_initial_full_sync.is_armed());
        assert_eq!(transport.sent().len(), 4);
    }

    /// Same-generation fresh split arriving post-admission. The drained
    /// obligation transfers to the successor only because it covers the
    /// whole carrier slice, and it settles after the successor covering
    /// fetch, not at the clean final result.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_post_admission_fresh_split_waits_for_the_covering_successor() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_regular_owner_to_eighth_frame(
            &client,
            &transport,
            &clock,
            SyncSettles::JustTheCollections,
        )
        .await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular, WAPatchName::RegularLow],
            ..Default::default()
        };
        client.report_background_attempt(
            "post admission fresh split test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            (late_outcome, None),
        );
        answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("both covering frames", || transport.sent().len() >= 10)
            .await;
        let mut covering_frames = [
            asked_collections(&transport, 8).await,
            asked_collections(&transport, 9).await,
        ];
        covering_frames.sort();
        assert_eq!(covering_frames, [["regular"], ["regular_low"]]);
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the clean eighth result predates the split authority"
        );
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_for_from(&client, &transport, 8, "regular", Some("500")).await;
        crate::test_utils::poll_until("the successor to park again", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        answer_frame_for_from(&client, &transport, 8, "regular_low", None).await;
        crate::test_utils::poll_until("the sibling claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow)).is_none()
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the failed covering fetch keeps the gate armed"
        );
        clock.inner.advance(Duration::from_secs(2)).unwrap();
        crate::test_utils::poll_until("the covering retry frame", || transport.sent().len() >= 11)
            .await;
        assert_eq!(asked_collections(&transport, 10).await, ["regular"]);
        answer_frame_at(&client, &transport, 10, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(!client.needs_initial_full_sync.is_armed());
        assert_eq!(transport.sent().len(), 11);
    }

    /// Combined admitted-debt case. A plain two-name carrier receives
    /// a same-generation InitialSync for RegularHigh before its final
    /// admission, so that slice is live authorized debt. A second
    /// same-generation InitialSync for Regular arrives after the seal.
    /// The eighth answer leaves Regular only in the successor while
    /// RegularHigh stays retryable or fatal, and the gate must stay
    /// armed after the clean successor because the transfer must never
    /// drop the already admitted slice. When RegularHigh answers clean
    /// it is no longer debt, and only Regular's covering attempt
    /// remains before the gate may clear.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_late_second_initial_sync_never_clears_admitted_regular_high_debt() {
        for high_code in [Some("500"), Some("404"), None] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let scope = client.sync_scope(None);
            assert!(
                client
                    .needs_initial_full_sync
                    .settle(scope.generation(), true)
            );
            drive_two_name_carrier_to_final_backoff(&client, &transport, &clock).await;

            let admitted_outcome = BatchedSyncOutcome {
                retryable: vec![WAPatchName::RegularHigh],
                ..Default::default()
            };
            client.report_background_attempt(
                "admitted regular high test",
                client.sync_scope(None),
                SyncSettles::InitialSync,
                &[WAPatchName::RegularHigh],
                (admitted_outcome, None),
            );
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            crate::test_utils::poll_until("the eighth frame", || transport.sent().len() >= 8).await;
            let mut asked = asked_collections(&transport, 7).await;
            asked.sort();
            assert_eq!(asked, ["regular", "regular_high"]);
            let dying = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
                .expect("carrier");

            let late_outcome = BatchedSyncOutcome {
                retryable: vec![WAPatchName::Regular],
                ..Default::default()
            };
            client.report_background_attempt(
                "late regular test",
                client.sync_scope(None),
                SyncSettles::InitialSync,
                &[WAPatchName::Regular],
                (late_outcome, None),
            );
            answer_frame_at(
                &client,
                &transport,
                7,
                &[("regular", None), ("regular_high", high_code)],
            )
            .await;

            witness_successor_sleep(&client, &clock, &dying).await;
            clock.inner.advance(Duration::from_secs(1)).unwrap();
            crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9)
                .await;
            assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
            assert!(
                client.needs_initial_full_sync.is_armed(),
                "admitted RegularHigh debt keeps the gate armed"
            );
            answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
            crate::test_utils::poll_until("all claims to be released", || {
                batched_owner_count(&client) == 0
            })
            .await;
            assert_eq!(
                client.needs_initial_full_sync.is_armed(),
                high_code.is_some(),
                "only an uncompleted RegularHigh keeps admitted debt armed"
            );
            assert_eq!(transport.sent().len(), 9);
        }
    }

    /// A first InitialSync merged during the final backoff is admitted
    /// by the eighth seal but never drained when that fetch fails
    /// globally. The still-undrained upgrade rides the successor when
    /// the successor covers the full outstanding debt, and settles
    /// there instead of leaving the gate armed forever.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_pre_admission_initial_sync_on_a_global_error_transfers_to_the_successor() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        for frame in 0..7 {
            await_sleep_registered(&clock).await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            crate::test_utils::poll_until("a plain frame", || transport.sent().len() > frame).await;
            assert_eq!(asked_collections(&transport, frame).await, ["regular"]);
            answer_frame_at(&client, &transport, frame, &[("regular", Some("500"))]).await;
        }
        await_sleep_registered(&clock).await;

        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        client.report_background_attempt(
            "pre admission initial test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (late_outcome, None),
        );
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the eighth frame", || transport.sent().len() >= 8).await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        let frame = crate::test_utils::decode_sent_iq(&transport, 7).await;
        let frame = frame.get().to_owned();
        let frame_id = frame
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", &frame_id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "boom")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &frame_id, &response).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        assert!(client.needs_initial_full_sync.is_armed());
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the undrained admitted upgrade settles through the successor"
        );
        assert_eq!(transport.sent().len(), 9);
    }

    /// A final fatal refusal predates the first InitialSync, which a
    /// synchronous failure callback merges during dispatch. The
    /// refusal must not seed the successor covering the new authority,
    /// so its clean fetch settles the gate.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_callback_first_initial_sync_after_a_final_fatal_does_not_inherit_the_refusal() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let (handler, _subscription) = subscribe_first_initial_sync_on_failure(&client);
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        drive_regular_owner_to_eighth_frame(
            &client,
            &transport,
            &clock,
            SyncSettles::JustTheCollections,
        )
        .await;
        let dying =
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular)).expect("owner");
        handler.armed.store(true, Ordering::SeqCst);
        answer_frame_at(&client, &transport, 7, &[("regular", Some("404"))]).await;

        witness_successor_sleep(&client, &clock, &dying).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9).await;
        assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
        assert!(client.needs_initial_full_sync.is_armed());
        answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the pre-authority refusal does not seed the covering successor"
        );
        assert_eq!(transport.sent().len(), 9);
    }

    /// Earlier-round twin of the callback case. The fatal refusal and
    /// the first InitialSync merge land in dispatch during round
    /// three, and the covering round four fetch settles clean because
    /// the refusal predates the authority it is charged against.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_callback_first_initial_sync_after_an_early_fatal_settles_on_the_covering_round() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let (handler, _subscription) = subscribe_first_initial_sync_on_failure(&client);
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        for frame in 0..2 {
            await_sleep_registered(&clock).await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            crate::test_utils::poll_until("a plain frame", || transport.sent().len() > frame).await;
            answer_frame_at(&client, &transport, frame, &[("regular", Some("500"))]).await;
        }
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the third frame", || transport.sent().len() >= 3).await;
        handler.armed.store(true, Ordering::SeqCst);
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_at(&client, &transport, 2, &[("regular", Some("404"))]).await;
        crate::test_utils::poll_until("the owner to park for the covering round", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "settlement waits for the covering round"
        );
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the covering frame", || transport.sent().len() >= 4).await;
        assert_eq!(asked_collections(&transport, 3).await, ["regular"]);
        answer_frame_at(&client, &transport, 3, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the pre-authority refusal does not poison the covering round"
        );
        assert_eq!(transport.sent().len(), 4);
    }

    /// A fired attempt signal with the generation unchanged must not
    /// drop work merged during the fetch or the settlement authority
    /// that arrived with it. The atomic closure hands both to a
    /// successor, and the retired socket's fatal applies nowhere.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn fired_signal_mid_fetch_hands_late_work_and_authority_to_successor() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the owner frame", || !transport.sent().is_empty()).await;
        assert_eq!(asked_collections(&transport, 0).await, ["regular"]);
        let dying = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
            .expect("the plain owner claim");

        // A late InitialSync duplicate for the same name lands during
        // the fetch, carrying settlement authority with it.
        client.schedule_app_state_retry(
            vec![WAPatchName::Regular],
            client.sync_scope(None),
            SyncSettles::InitialSync,
            false,
        );
        // Subscribed after setup reports, which dispatch their own
        // retryable records before the raced fetch even starts.
        let recorder = crate::test_utils::AppStateFailureRecorder::default();
        let _subscription = recorder.subscribe(&client);
        answer_frame_at(&client, &transport, 0, &[("regular", Some("404"))]).await;
        client.notify_connection_shutdown();

        witness_successor_sleep(&client, &clock, &dying).await;
        assert!(
            recorder.records().is_empty(),
            "the retired socket's fatal must not dispatch: {:?}",
            recorder.records()
        );
        // The replacement connection signal arrives on the same
        // generation, so the successor can bind and send while the
        // transferred InitialSync authority is still live. (A generation
        // move would revoke that authority by design, as every rebind
        // does; the replacement bootstrap owns settlement then.)
        client.reset_connection_shutdown();
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 2).await;
        assert_eq!(asked_collections(&transport, 1).await, ["regular"]);
        answer_frame_at(&client, &transport, 1, &[("regular", None)]).await;
        crate::test_utils::poll_until("the bootstrap to settle", || {
            !client.needs_initial_full_sync.is_armed()
        })
        .await;
        assert!(
            recorder.records().is_empty(),
            "no stale fatal at any point: {:?}",
            recorder.records()
        );
    }

    /// Two critical owners, one of which already carries a split
    /// settlement with a third owner. The refused-critical schedule
    /// must join that obligation atomically — background included —
    /// instead of creating a second one beside it.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn carried_split_setup() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<SignalingClock>,
        SyncScope,
        SplitSettlementAttach,
    ) {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        report_retryable(
            &client,
            &[WAPatchName::CriticalBlock],
            SyncSettles::JustTheCollections,
        );
        report_retryable(
            &client,
            &[WAPatchName::RegularHigh],
            SyncSettles::JustTheCollections,
        );
        // The pre-existing split: CriticalBlock's owner and
        // RegularHigh's owner settle together through one obligation.
        client.schedule_app_state_retry(
            vec![WAPatchName::CriticalBlock, WAPatchName::RegularHigh],
            scope,
            SyncSettles::InitialSync,
            false,
        );
        report_retryable(
            &client,
            &[WAPatchName::CriticalUnblockLow],
            SyncSettles::JustTheCollections,
        );
        let obligation = client
            .schedule_refused_critical_floor(
                vec![WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
                scope,
                Duration::from_secs(3600),
                false,
            )
            .expect("the background slice joins the carried obligation");
        (client, transport, clock, scope, obligation)
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn drive_carried_slices(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        clock: &Arc<SignalingClock>,
        scope: SyncScope,
        obligation: &SplitSettlementAttach,
        fail_unblock: bool,
    ) {
        // Let every owner register its budget sleep at the frozen
        // instant before advancing, so their deadlines are computed
        // from it rather than from whenever they first poll.
        crate::test_utils::poll_until("all three owner budget sleeps to register", || {
            clock.sleeps.load(Ordering::Relaxed) >= 3
        })
        .await;
        clock.inner.advance(Duration::from_secs(7200)).unwrap();
        crate::test_utils::poll_until("all three owner frames", || transport.sent().len() >= 3)
            .await;
        answer_frame_for(client, transport, "critical_block", None).await;
        crate::test_utils::poll_until("the carried owner to finish", || {
            retry_shared(client, RetryClaimKey::Batched(WAPatchName::CriticalBlock)).is_none()
        })
        .await;
        answer_frame_for(client, transport, "regular_high", None).await;
        crate::test_utils::poll_until("the split sibling to finish", || {
            retry_shared(client, RetryClaimKey::Batched(WAPatchName::RegularHigh)).is_none()
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the carried split must not settle while the background slice is outstanding"
        );
        answer_frame_for(
            client,
            transport,
            "critical_unblock_low",
            fail_unblock.then_some("404"),
        )
        .await;
        crate::test_utils::poll_until("the floored owner to finish", || {
            retry_shared(
                client,
                RetryClaimKey::Batched(WAPatchName::CriticalUnblockLow),
            )
            .is_none()
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the background slice is still outstanding"
        );
        if let Some(outstanding) = obligation.report(false, scope.generation()) {
            client.settle_bootstrap(scope, outstanding);
        }
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn carried_split_settles_only_after_every_slice_and_background() {
        let (client, transport, clock, scope, obligation) = carried_split_setup().await;
        drive_carried_slices(&client, &transport, &clock, scope, &obligation, false).await;
        crate::test_utils::poll_until("the bootstrap to settle", || {
            !client.needs_initial_full_sync.is_armed()
        })
        .await;
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn carried_split_with_a_failed_slice_stays_armed() {
        let (client, transport, clock, scope, obligation) = carried_split_setup().await;
        drive_carried_slices(&client, &transport, &clock, scope, &obligation, true).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "a failed floored slice poisons the settlement"
        );
    }

    /// Background retryable regulars already owned by a scheduler
    /// carrying a different split. Joining that split to the floored
    /// critical obligation must make one shared completion: every
    /// slice counts once, in either completion order, and a fatal in
    /// the other split poisons the shared settlement.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn different_split_setup() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<SignalingClock>,
        SyncScope,
        SplitSettlementAttach,
    ) {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        report_retryable(
            &client,
            &[WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        client.schedule_app_state_retry(
            vec![WAPatchName::Regular, WAPatchName::RegularLow],
            scope,
            SyncSettles::InitialSync,
            false,
        );
        report_retryable(
            &client,
            &[WAPatchName::CriticalBlock],
            SyncSettles::JustTheCollections,
        );
        report_retryable(
            &client,
            &[WAPatchName::CriticalUnblockLow],
            SyncSettles::JustTheCollections,
        );
        let join = client
            .schedule_refused_critical_floor(
                vec![WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
                scope,
                Duration::from_secs(3600),
                false,
            )
            .expect("the refused partition obligation");
        // Transfer the background slice: the regular recovery report
        // joins the refused obligation for the owner that already
        // carries the other split.
        let _ = client.schedule_app_state_retry_with_floor_and_obligation(
            vec![WAPatchName::Regular],
            scope,
            SyncSettles::InitialSync,
            false,
            Duration::ZERO,
            false,
            Some(Arc::clone(&join)),
        );
        crate::test_utils::poll_until("all four owner budget sleeps to register", || {
            clock.sleeps.load(Ordering::Relaxed) >= 4
        })
        .await;
        (client, transport, clock, scope, join)
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    async fn drive_different_split(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        clock: &Arc<SignalingClock>,
        scope: SyncScope,
        join: &SplitSettlementAttach,
        order: &[(&str, Option<&str>)],
    ) {
        clock.inner.advance(Duration::from_secs(7200)).unwrap();
        crate::test_utils::poll_until("all four owner frames", || transport.sent().len() >= 4)
            .await;
        // The background vote lands right after its report, before any
        // owner completes.
        if let Some(outstanding) = join.report(false, scope.generation()) {
            client.settle_bootstrap(scope, outstanding);
        }
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "no slice has resolved the shared settlement yet"
        );
        for (index, (name, code)) in order.iter().enumerate() {
            answer_frame_for(client, transport, name, *code).await;
            let patch = match *name {
                "critical_block" => WAPatchName::CriticalBlock,
                "critical_unblock_low" => WAPatchName::CriticalUnblockLow,
                "regular" => WAPatchName::Regular,
                _ => WAPatchName::RegularLow,
            };
            crate::test_utils::poll_until("the owner to finish", || {
                retry_shared(client, RetryClaimKey::Batched(patch)).is_none()
            })
            .await;
            if index + 1 < order.len() {
                assert!(
                    client.needs_initial_full_sync.is_armed(),
                    "shared settlement must wait for every slice (after {name})"
                );
            }
        }
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn different_split_join_first_settles_only_at_the_last_slice() {
        let (client, transport, clock, scope, join) = different_split_setup().await;
        drive_different_split(
            &client,
            &transport,
            &clock,
            scope,
            &join,
            &[
                ("critical_block", None),
                ("critical_unblock_low", None),
                ("regular_low", None),
                ("regular", None),
            ],
        )
        .await;
        crate::test_utils::poll_until("the bootstrap to settle", || {
            !client.needs_initial_full_sync.is_armed()
        })
        .await;
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn different_split_other_first_settles_only_at_the_last_slice() {
        let (client, transport, clock, scope, join) = different_split_setup().await;
        drive_different_split(
            &client,
            &transport,
            &clock,
            scope,
            &join,
            &[
                ("regular", None),
                ("regular_low", None),
                ("critical_block", None),
                ("critical_unblock_low", None),
            ],
        )
        .await;
        crate::test_utils::poll_until("the bootstrap to settle", || {
            !client.needs_initial_full_sync.is_armed()
        })
        .await;
    }

    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn different_split_fatal_other_slice_stays_armed() {
        let (client, transport, clock, scope, join) = different_split_setup().await;
        drive_different_split(
            &client,
            &transport,
            &clock,
            scope,
            &join,
            &[
                ("critical_block", None),
                ("critical_unblock_low", None),
                ("regular_low", None),
                ("regular", Some("404")),
            ],
        )
        .await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the other split's fatal evidence poisons the shared settlement"
        );
    }

    /// Two owners already carry two different splits for this
    /// generation. The refused-critical schedule unions them into one
    /// shared completion: neither split settles the gate on its own,
    /// and the all-clean union settles exactly once, at the last
    /// slice including the background.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn two_carried_splits_never_settle_independently() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        report_retryable(
            &client,
            &[WAPatchName::CriticalBlock],
            SyncSettles::JustTheCollections,
        );
        report_retryable(
            &client,
            &[WAPatchName::RegularHigh],
            SyncSettles::JustTheCollections,
        );
        client.schedule_app_state_retry(
            vec![WAPatchName::CriticalBlock, WAPatchName::RegularHigh],
            scope,
            SyncSettles::InitialSync,
            false,
        );
        report_retryable(
            &client,
            &[WAPatchName::CriticalUnblockLow],
            SyncSettles::JustTheCollections,
        );
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        client.schedule_app_state_retry(
            vec![WAPatchName::CriticalUnblockLow, WAPatchName::Regular],
            scope,
            SyncSettles::InitialSync,
            false,
        );
        let obligation = client
            .schedule_refused_critical_floor(
                vec![WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
                scope,
                Duration::from_secs(3600),
                false,
            )
            .expect("the background slice joins the new partition obligation");

        crate::test_utils::poll_until("all four owner budget sleeps to register", || {
            clock.sleeps.load(Ordering::Relaxed) >= 4
        })
        .await;
        clock.inner.advance(Duration::from_secs(7200)).unwrap();
        crate::test_utils::poll_until("all four owner frames", || transport.sent().len() >= 4)
            .await;
        for name in [
            "critical_block",
            "regular_high",
            "critical_unblock_low",
            "regular",
        ] {
            answer_frame_for(&client, &transport, name, None).await;
            let patch = match name {
                "critical_block" => WAPatchName::CriticalBlock,
                "regular_high" => WAPatchName::RegularHigh,
                "critical_unblock_low" => WAPatchName::CriticalUnblockLow,
                _ => WAPatchName::Regular,
            };
            crate::test_utils::poll_until("the owner to finish", || {
                retry_shared(&client, RetryClaimKey::Batched(patch)).is_none()
            })
            .await;
            assert!(
                client.needs_initial_full_sync.is_armed(),
                "no carried split settles independently after {name}"
            );
        }
        if let Some(outstanding) = obligation.report(false, scope.generation()) {
            client.settle_bootstrap(scope, outstanding);
        }
        crate::test_utils::poll_until("the unified settlement to clear the gate", || {
            !client.needs_initial_full_sync.is_armed()
        })
        .await;
    }

    /// A plain refusal superseded by a later covering attempt. Regular
    /// is refused fatally while plain, RegularLow keeps the owner
    /// alive, and the fatal round retires Regular's claim. The first
    /// InitialSync for Regular therefore gets a fresh owner and budget
    /// during the next backoff, and its clean round supersedes the
    /// refusal for Regular without touching any other evidence.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_plain_refusal_superseded_by_a_later_covering_attempt_settles_clean() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the first frame", || !transport.sent().is_empty()).await;
        let mut asked = asked_collections(&transport, 0).await;
        asked.sort();
        assert_eq!(asked, ["regular", "regular_low"]);
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_at(
            &client,
            &transport,
            0,
            &[("regular", Some("404")), ("regular_low", Some("500"))],
        )
        .await;
        crate::test_utils::poll_until("the owner to park", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;

        let late_outcome = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        let sleeps_before_report = clock.sleeps.load(Ordering::Relaxed);
        client.report_background_attempt(
            "next backoff initial test",
            client.sync_scope(None),
            SyncSettles::InitialSync,
            &[WAPatchName::Regular],
            (late_outcome, None),
        );
        // The fresh owner's budget sleep must register before the
        // advance, or its deadline lands beyond the frozen clock.
        crate::test_utils::poll_until("the fresh owner budget sleep", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before_report
        })
        .await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("both covering frames", || transport.sent().len() >= 3).await;
        answer_frame_for(&client, &transport, "regular", None).await;
        answer_frame_for(&client, &transport, "regular_low", None).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the covering clean answer supersedes the plain Regular refusal"
        );
        assert_eq!(transport.sent().len(), 3);
    }

    /// Same-round callback with an unrelated fatal. Round three
    /// refuses both names fatally while its dispatch merges the first
    /// InitialSync for Regular only. Regular is superseded by the
    /// covering fetch, RegularLow is not covered by that authority,
    /// and its refusal keeps the gate armed after the clean cover.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_callback_upgrade_supersedes_only_the_names_it_covers() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let (handler, _subscription) = subscribe_first_initial_sync_on_failure(&client);
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        for frame in 0..2 {
            await_sleep_registered(&clock).await;
            clock.inner.advance(Duration::from_secs(3600)).unwrap();
            crate::test_utils::poll_until("a plain frame", || transport.sent().len() > frame).await;
            answer_frame_at(
                &client,
                &transport,
                frame,
                &[("regular", Some("500")), ("regular_low", Some("500"))],
            )
            .await;
        }
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the third frame", || transport.sent().len() >= 3).await;
        handler.armed.store(true, Ordering::SeqCst);
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_at(
            &client,
            &transport,
            2,
            &[("regular", Some("404")), ("regular_low", Some("404"))],
        )
        .await;
        crate::test_utils::poll_until("the owner to park for the covering round", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "settlement waits for the covering round"
        );
        clock.inner.advance(Duration::from_secs(3600)).unwrap();
        crate::test_utils::poll_until("the covering frame", || transport.sent().len() >= 4).await;
        assert_eq!(asked_collections(&transport, 3).await, ["regular"]);
        answer_frame_at(&client, &transport, 3, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the uncovered RegularLow refusal remains stranded"
        );
        assert_eq!(transport.sent().len(), 4);
    }

    /// A duplicate arriving during the eighth fetch is new work the
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_task_duplicate_during_the_eighth_fetch_gets_a_successor() {
        for late_success in [false, true] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let key = RetryClaimKey::Task {
                name: WAPatchName::Regular,
                full_sync: false,
            };
            client.schedule_app_state_task_retry(WAPatchName::Regular, false);
            await_sleep_registered(&clock).await;
            let mut delay = Duration::from_secs(1);
            for index in 0..7usize {
                clock.inner.advance(delay).unwrap();
                crate::test_utils::poll_until("a task attempt frame", || {
                    transport.sent().len() > index
                })
                .await;
                let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
                answer_frame_at(&client, &transport, index, &[("regular", Some("500"))]).await;
                crate::test_utils::poll_until("the owner to park again", || {
                    clock.sleeps.load(Ordering::Relaxed) > sleeps_before
                })
                .await;
                delay *= 2;
            }
            clock.inner.advance(delay).unwrap();
            crate::test_utils::poll_until("the eighth task frame", || transport.sent().len() >= 8)
                .await;
            client.schedule_app_state_task_retry(WAPatchName::Regular, false);
            let sleeps_before = clock.sleeps.load(Ordering::Relaxed);

            if late_success {
                answer_frame_at(&client, &transport, 7, &[("regular", None)]).await;
            } else {
                answer_frame_at(&client, &transport, 7, &[("regular", Some("500"))]).await;
            }
            crate::test_utils::poll_until("the successor to park", || {
                clock.sleeps.load(Ordering::Relaxed) > sleeps_before
            })
            .await;
            clock.inner.advance(Duration::from_secs(1)).unwrap();
            crate::test_utils::poll_until("the successor frame", || transport.sent().len() >= 9)
                .await;
            assert_eq!(asked_collections(&transport, 8).await, ["regular"]);
            answer_frame_at(&client, &transport, 8, &[("regular", None)]).await;
            crate::test_utils::poll_until("the successor claim to be released", || {
                retry_shared(&client, key).is_none()
            })
            .await;
            assert_eq!(transport.sent().len(), 9);
        }

        // Control: no duplicate during the eighth fetch, no successor.
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        client.schedule_app_state_task_retry(WAPatchName::Regular, false);
        await_sleep_registered(&clock).await;
        let mut delay = Duration::from_secs(1);
        for index in 0..8usize {
            clock.inner.advance(delay).unwrap();
            crate::test_utils::poll_until("a task attempt frame", || {
                transport.sent().len() > index
            })
            .await;
            let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
            answer_frame_at(&client, &transport, index, &[("regular", Some("500"))]).await;
            if index < 7 {
                crate::test_utils::poll_until("the owner to park again", || {
                    clock.sleeps.load(Ordering::Relaxed) > sleeps_before
                })
                .await;
            }
            delay *= 2;
        }
        crate::test_utils::poll_until("the claim to be released", || {
            retry_shared(
                &client,
                RetryClaimKey::Task {
                    name: WAPatchName::Regular,
                    full_sync: false,
                },
            )
            .is_none()
        })
        .await;
        clock.inner.advance(Duration::from_secs(129)).unwrap();
        spin_yields(1000).await;
        assert_eq!(transport.sent().len(), 8, "a lone trigger rearms nothing");
    }

    /// A name joining while its owner waits out a holder, before any fetch
    /// reached the server, joins that same owner. It must not start a
    /// separate scheduler merely because the attempt boundary passed while
    /// the holder wait was still running.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_name_joining_during_the_holder_wait_shares_the_owner() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("hold regular first");

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        let regular = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
            .expect("regular owner");
        let regular_low = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow))
            .expect("regular_low owner");
        assert!(
            Arc::ptr_eq(&regular, &regular_low),
            "a name joining before the first fetch shares the waiting owner"
        );

        drop(held);
        crate::test_utils::poll_until("the first fetch frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(
            asked_collections(&transport, 0).await,
            ["regular", "regular_low"],
            "the joined name rides the same owner's first fetch"
        );
        answer_frame_at(
            &client,
            &transport,
            0,
            &[("regular", None), ("regular_low", None)],
        )
        .await;
        crate::test_utils::poll_until("the shared claim to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
    }

    /// A floor raised while the owner waits out a holder is honoured
    /// after the wait, before any fetch. The deferred attempt spends no
    /// server attempt, holds no reservation against free writers, and
    /// sends exactly one covered frame once the floor expires.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_floor_raised_during_the_holder_wait_defers_the_first_fetch() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("hold regular first");

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        await_sleep_registered(&clock).await;
        client.schedule_app_state_retry_with_delay_floor(
            vec![WAPatchName::Regular],
            client.sync_scope(None),
            SyncSettles::JustTheCollections,
            false,
            Duration::from_secs(10),
        );

        drop(held);
        clock.inner.advance(Duration::from_secs(9)).unwrap();
        spin_yields(1000).await;
        assert!(
            transport.sent().is_empty(),
            "no frame may leave ahead of the raised floor"
        );
        let writer = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("a free writer proceeds while the retry is floored");
        drop(writer);

        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the floored fetch frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(asked_collections(&transport, 0).await, ["regular"]);
        answer_frame_at(&client, &transport, 0, &[("regular", None)]).await;
        crate::test_utils::poll_until("the claim to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert_eq!(transport.sent().len(), 1);
    }

    /// A long-held collection must not starve its free sibling. The
    /// holder wait runs out for the held name, the free name fetches in
    /// the same round, and the held name recovers on a later round.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_long_held_name_does_not_starve_its_free_sibling() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("hold regular first");

        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(450)).unwrap();
        crate::test_utils::poll_until("the free sibling frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(asked_collections(&transport, 0).await, ["regular_low"]);
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_at(&client, &transport, 0, &[("regular_low", None)]).await;
        crate::test_utils::poll_until("the owner to park again", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;

        drop(held);
        clock.inner.advance(Duration::from_secs(2)).unwrap();
        crate::test_utils::poll_until("the held name frame", || transport.sent().len() >= 2).await;
        assert_eq!(asked_collections(&transport, 1).await, ["regular"]);
        answer_frame_at(&client, &transport, 1, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
    }

    /// A floor raised while the owner waits out a later holder is honoured
    /// after that wait, before any fetch. The deferred attempt spends no
    /// server attempt and holds no reservation against free writers.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_floor_raised_during_the_later_holder_wait_defers_the_fetch() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let held_regular = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("hold regular first");
        let held_low = client
            .app_state_syncing
            .try_begin_as(WAPatchName::RegularLow, SyncHolder::PatchSend)
            .expect("hold regular_low second");

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        let regular = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
            .expect("regular owner");
        let regular_low = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow))
            .expect("regular_low owner");
        assert!(
            Arc::ptr_eq(&regular, &regular_low),
            "a name joining during the holder wait shares the owner"
        );
        // Witness the second holder wait before raising the floor. The
        // owner is parked in the Regular wait, so a new sleep registration
        // after releasing Regular can only be the RegularLow wait that
        // the joined admission opened.
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        drop(held_regular);
        crate::test_utils::poll_until("the second holder wait to register", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;

        client.schedule_app_state_retry_with_delay_floor(
            vec![WAPatchName::Regular],
            client.sync_scope(None),
            SyncSettles::JustTheCollections,
            false,
            Duration::from_secs(10),
        );

        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        drop(held_low);
        crate::test_utils::poll_until("the floor sleep to register", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        clock.inner.advance(Duration::from_secs(9)).unwrap();
        assert!(
            transport.sent().is_empty(),
            "no frame may leave ahead of the raised floor"
        );
        let writer = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("a free writer proceeds while the retry is floored");
        drop(writer);

        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the floored fetch frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(
            asked_collections(&transport, 0).await,
            ["regular", "regular_low"]
        );
        answer_frame_at(
            &client,
            &transport,
            0,
            &[("regular", None), ("regular_low", None)],
        )
        .await;
        crate::test_utils::poll_until("the claim to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert_eq!(transport.sent().len(), 1);
    }

    /// A name first covered after the owner's first IQ is on the wire
    /// takes its own scheduler, even while that IQ is still unanswered.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_name_added_after_the_first_iq_gets_independent_ownership() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the first fetch frame", || !transport.sent().is_empty())
            .await;

        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularHigh],
            SyncSettles::JustTheCollections,
        );
        let regular = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
            .expect("regular owner");
        let regular_high = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularHigh))
            .expect("regular_high owner");
        assert!(
            !Arc::ptr_eq(&regular, &regular_high),
            "a name covered after the first IQ must not ride the sealed budget"
        );
        assert_eq!(batched_owner_count(&client), 2);

        // Frame 0 stays unanswered while the independent owner runs its
        // course, so the two owners' sleep registrations never alias.
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("the independent owner to park", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the independent frame", || transport.sent().len() >= 2)
            .await;
        assert_eq!(asked_collections(&transport, 1).await, ["regular_high"]);
        answer_frame_at(&client, &transport, 1, &[("regular_high", None)]).await;
        crate::test_utils::poll_until("the independent claim to be released", || {
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularHigh)).is_none()
        })
        .await;
        assert!(
            retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
                .is_some_and(|shared| shared.lock_state().extra.contains(&WAPatchName::Regular)),
            "the original owner still carries the duplicate from its fetch"
        );

        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        answer_frame_at(&client, &transport, 0, &[("regular", None)]).await;
        crate::test_utils::poll_until("the original owner to park again", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;
        clock.inner.advance(Duration::from_secs(2)).unwrap();
        crate::test_utils::poll_until("the original owner's second frame", || {
            transport.sent().len() >= 3
        })
        .await;
        assert_eq!(asked_collections(&transport, 2).await, ["regular"]);
        answer_frame_at(&client, &transport, 2, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
    }

    /// Initial bootstrap through retaken holders. The holder outlasts the
    /// bounded wait twice, the name stays pending instead of being
    /// dropped as skipped, and a later clean fetch settles the gate.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_bootstrap_retaken_holder_eventually_settles_cleanly() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .needs_initial_full_sync
                .settle(scope.generation(), true)
        );
        let held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("hold regular first");

        report_retryable(&client, &[WAPatchName::Regular], SyncSettles::InitialSync);
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(450)).unwrap();
        spin_yields(1000).await;
        assert!(
            transport.sent().is_empty(),
            "no frame leaves while every name is held"
        );
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(450)).unwrap();
        spin_yields(1000).await;
        assert!(transport.sent().is_empty());
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "retaken holders keep the bootstrap owed"
        );

        drop(held);
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        crate::test_utils::poll_until("the recovered fetch frame", || !transport.sent().is_empty())
            .await;
        answer_frame_at(&client, &transport, 0, &[("regular", None)]).await;
        crate::test_utils::poll_until("the claim to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "the eventual clean fetch settles the bootstrap"
        );
    }

    /// Joined work must survive an error return and a rebind drop. B joins
    /// during A's holder wait and rides the first A+B fetch; when that
    /// fetch fails globally, the next attempt still carries both names.
    /// The rebind variant drops the A+B outcome the same way.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn joined_work_survives_an_error_return_and_a_rebind_drop() {
        for drop_outcome in [false, true] {
            let clock = signaling_clock();
            let (client, transport) = virtual_coalescing_client(clock.clone()).await;
            let held = client
                .app_state_syncing
                .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
                .expect("hold regular first");

            report_retryable(
                &client,
                &[WAPatchName::Regular],
                SyncSettles::JustTheCollections,
            );
            await_sleep_registered(&clock).await;
            clock.inner.advance(Duration::from_secs(1)).unwrap();
            await_sleep_registered(&clock).await;
            report_retryable(
                &client,
                &[WAPatchName::Regular, WAPatchName::RegularLow],
                SyncSettles::JustTheCollections,
            );
            let regular = retry_shared(&client, RetryClaimKey::Batched(WAPatchName::Regular))
                .expect("regular owner");
            let regular_low =
                retry_shared(&client, RetryClaimKey::Batched(WAPatchName::RegularLow))
                    .expect("regular_low owner");
            assert!(
                Arc::ptr_eq(&regular, &regular_low),
                "the joined name shares the waiting owner"
            );

            drop(held);
            crate::test_utils::poll_until("the joined fetch frame", || {
                !transport.sent().is_empty()
            })
            .await;
            assert_eq!(
                asked_collections(&transport, 0).await,
                ["regular", "regular_low"]
            );

            let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
            if drop_outcome {
                let scope = client.sync_scope(None);
                rotate_generation(&client, scope);
                answer_frame_at(
                    &client,
                    &transport,
                    0,
                    &[("regular", None), ("regular_low", None)],
                )
                .await;
            } else {
                let (_, frame_id) = {
                    let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
                    let sent = sent.get().to_owned();
                    let id = sent
                        .attrs()
                        .optional_string("id")
                        .expect("every IQ carries an id")
                        .into_owned();
                    (sent, id)
                };
                let response = NodeBuilder::new("iq")
                    .attr("type", "error")
                    .attr("id", &frame_id)
                    .attr("from", "s.whatsapp.net")
                    .children([NodeBuilder::new("error")
                        .attr("code", "500")
                        .attr("text", "boom")
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&client, &frame_id, &response).await;
            }
            crate::test_utils::poll_until("the owner to park again", || {
                clock.sleeps.load(Ordering::Relaxed) > sleeps_before
            })
            .await;

            clock.inner.advance(Duration::from_secs(4)).unwrap();
            crate::test_utils::poll_until("the recovery fetch frame", || {
                transport.sent().len() >= 2
            })
            .await;
            assert_eq!(
                asked_collections(&transport, 1).await,
                ["regular", "regular_low"],
                "the next attempt still contains both joined names"
            );
            answer_frame_at(
                &client,
                &transport,
                1,
                &[("regular", None), ("regular_low", None)],
            )
            .await;
            crate::test_utils::poll_until("all claims to be released", || {
                batched_owner_count(&client) == 0
            })
            .await;
        }
    }

    /// A free name joining while every initial name is held must progress
    /// after one bounded holder wait, without sealing the held attempt.
    /// The held name follows on a later round once released.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_free_name_joining_a_held_only_batch_progresses_without_sealing() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::PatchSend)
            .expect("hold regular first");

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_secs(1)).unwrap();
        await_sleep_registered(&clock).await;
        report_retryable(
            &client,
            &[WAPatchName::Regular, WAPatchName::RegularLow],
            SyncSettles::JustTheCollections,
        );
        assert_eq!(
            batched_owner_count(&client),
            1,
            "the free name joins the waiting owner"
        );

        clock.inner.advance(Duration::from_secs(450)).unwrap();
        crate::test_utils::poll_until("the free sibling frame", || !transport.sent().is_empty())
            .await;
        assert_eq!(asked_collections(&transport, 0).await, ["regular_low"]);
        answer_frame_at(&client, &transport, 0, &[("regular_low", None)]).await;
        let sleeps_before = clock.sleeps.load(Ordering::Relaxed);
        crate::test_utils::poll_until("the owner to park again", || {
            clock.sleeps.load(Ordering::Relaxed) > sleeps_before
        })
        .await;

        drop(held);
        clock.inner.advance(Duration::from_secs(2)).unwrap();
        crate::test_utils::poll_until("the held name frame", || transport.sent().len() >= 2).await;
        assert_eq!(asked_collections(&transport, 1).await, ["regular"]);
        answer_frame_at(&client, &transport, 1, &[("regular", None)]).await;
        crate::test_utils::poll_until("all claims to be released", || {
            batched_owner_count(&client) == 0
        })
        .await;
        assert_eq!(transport.sent().len(), 2, "no name was fetched twice");
    }

    /// A retryable server_sync recheck hands its mark to the retry
    /// collection, that handoff merges into the existing sequence instead
    /// of spawning a second one beside it: one fetch at the owner's
    /// backoff, none at the handoff's own.
    #[cfg(all(
        feature = "instance-clock",
        feature = "tokio-runtime",
        not(target_arch = "wasm32")
    ))]
    #[tokio::test]
    async fn a_retryable_recheck_merges_into_an_existing_retry_owner() {
        let clock = signaling_clock();
        let (client, transport) = virtual_coalescing_client(clock.clone()).await;
        let generation = client.connection_generation.load(Ordering::SeqCst);
        let key = RetryClaimKey::Batched(WAPatchName::Regular);

        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        await_sleep_registered(&clock).await;
        clock.inner.advance(Duration::from_millis(400)).unwrap();

        assert_eq!(
            client.app_state_syncing.claim_server_sync_recheck(
                WAPatchName::Regular,
                2,
                generation,
                &client.connection_generation,
            ),
            Some(2)
        );
        // The recheck attempt's own report, in the runner's order: report
        // first (which schedules the retry), then discharge the mark at
        // u64::MAX so the runner cannot duplicate the scheduler's attempt.
        report_retryable(
            &client,
            &[WAPatchName::Regular],
            SyncSettles::JustTheCollections,
        );
        assert_eq!(
            client.app_state_syncing.finish_server_sync_recheck(
                WAPatchName::Regular,
                generation,
                u64::MAX
            ),
            None
        );
        assert!(
            !client
                .app_state_syncing
                .has_server_sync_mark(WAPatchName::Regular),
            "the handoff clears the mark"
        );
        assert_eq!(
            batched_owner_count(&client),
            1,
            "the handoff merges into the existing owner instead of spawning another"
        );

        clock.inner.advance(Duration::from_millis(600)).unwrap();
        crate::test_utils::poll_until("the existing owner's frame", || {
            !transport.sent().is_empty()
        })
        .await;
        assert_eq!(asked_collections(&transport, 0).await, ["regular"]);
        answer_frame_for(&client, &transport, "regular", Some("500")).await;
        await_sleep_registered(&clock).await;

        // A second scheduler spawned by the handoff would fire 1s after it,
        // inside this window. The existing owner's next round is at +2s.
        clock.inner.advance(Duration::from_millis(400)).unwrap();
        assert_eq!(
            transport.sent().len(),
            1,
            "no second sequence may send beside the existing owner"
        );
        clock.inner.advance(Duration::from_millis(1600)).unwrap();
        crate::test_utils::poll_until("the owner's second frame", || transport.sent().len() >= 2)
            .await;
        assert_eq!(asked_collections(&transport, 1).await, ["regular"]);
        let frame = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let id = frame
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(&id, &[("regular", None)]);
        crate::test_utils::answer_iq(&client, &id, &response).await;
        crate::test_utils::poll_until("the retry claim to be released", || {
            retry_shared(&client, key).is_none()
        })
        .await;
        assert_eq!(transport.sent().len(), 2);
    }
}

#[cfg(test)]
mod retry_gate_tests {
    use super::*;

    /// The bootstrap gate stands down on proof of sync, not on an empty
    /// retryable bucket. A round that ends in a refusal, or behind another sync,
    /// also leaves nothing to retry while the collection is still not synced,
    /// and clearing there lets the next connection skip the only thing that
    /// guarantees another attempt.
    #[test]
    fn only_a_fully_synced_outcome_settles_the_bootstrap() {
        let mut fatal = BatchedSyncOutcome::default();
        fatal.fatal.push(WAPatchName::CriticalBlock);
        assert!(fatal.retryable.is_empty(), "nothing left to retry");
        assert!(
            !fatal.all_synced(),
            "but the collection is not synced, so the gate must stay armed"
        );

        let mut skipped = BatchedSyncOutcome::default();
        skipped.skipped.push(WAPatchName::CriticalBlock);
        assert!(skipped.retryable.is_empty());
        assert!(
            !skipped.all_synced(),
            "another sync holding it is not proof it succeeded"
        );

        let mut synced = BatchedSyncOutcome::default();
        synced.synced.push(WAPatchName::CriticalBlock);
        assert!(synced.all_synced(), "this is the only case that settles it");
    }

    // Not covered: that the scheduler refuses to run for a retired generation.
    // Two attempts at it passed with the guard removed — the gate stays armed
    // because the wrongly-attempted sync fails anyway on a socketless client,
    // and the attempt never reaches the capturing transport either. Asserting
    // on the gate or on the wire both hold for the wrong reason, and a test
    // that passes without the fix is worse than none. It needs a connected
    // fixture that can complete a sync, which the report-path test below
    // already has for its own case.

    /// The backoff doubles from the minimum and clamps, matching the syncd
    /// spacing WA Web applies to the same case.
    #[test]
    fn retry_backoff_doubles_then_clamps() {
        assert_eq!(app_state_retry_backoff(0), APP_STATE_RETRY_BACKOFF_MIN);
        assert_eq!(app_state_retry_backoff(1), APP_STATE_RETRY_BACKOFF_MIN * 2);
        assert_eq!(app_state_retry_backoff(3), APP_STATE_RETRY_BACKOFF_MIN * 8);
        assert_eq!(
            app_state_retry_backoff(u32::MAX),
            APP_STATE_RETRY_BACKOFF_MAX,
            "an absurd round must clamp, not overflow"
        );
    }
}

#[cfg(test)]
mod collection_order_tests {
    use super::*;
    use crate::client::app_state::batched_sync_outcome_tests::batch_result;

    /// The order the batch reserves in is the order the `<collection>` children
    /// go out in, so it is pinned on the wire rather than on the vector: a
    /// change here is a change the server sees.
    #[tokio::test]
    async fn a_shuffled_batch_reaches_the_wire_in_reservation_order() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let sync = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                let scope = client.sync_scope(None);
                client
                    .sync_collections_batched(
                        vec![
                            WAPatchName::RegularLow,
                            WAPatchName::Regular,
                            WAPatchName::CriticalUnblockLow,
                            WAPatchName::RegularHigh,
                            WAPatchName::CriticalBlock,
                        ],
                        scope,
                    )
                    .await
            })
        };

        let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let request = request.get().to_owned();
        let sync_node = request
            .get_optional_child("sync")
            .expect("the batch is a `<sync>` IQ");
        let asked: Vec<String> = sync_node
            .get_children_by_tag("collection")
            .map(|collection| {
                collection
                    .attrs()
                    .optional_string("name")
                    .expect("every `<collection>` is named")
                    .into_owned()
            })
            .collect();

        assert_eq!(
            asked,
            [
                "critical_block",
                "critical_unblock_low",
                "regular",
                "regular_high",
                "regular_low",
            ]
        );

        let id = request
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(
            &id,
            &[
                ("critical_block", None),
                ("critical_unblock_low", None),
                ("regular", None),
                ("regular_high", None),
                ("regular_low", None),
            ],
        );
        crate::test_utils::answer_iq(&client, &id, &response).await;
        let outcome = sync
            .await
            .expect("the sync task should not panic")
            .expect("a clean batch is not a transport failure");

        assert_eq!(
            outcome.synced,
            vec![
                WAPatchName::CriticalBlock,
                WAPatchName::CriticalUnblockLow,
                WAPatchName::Regular,
                WAPatchName::RegularHigh,
                WAPatchName::RegularLow,
            ]
        );
    }

    /// The dedup runs before the ordering, so a repeated collection must not
    /// reach the wire twice or push the rest out of order.
    #[tokio::test]
    async fn a_repeated_collection_is_asked_for_once_and_still_in_order() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let sync = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                let scope = client.sync_scope(None);
                client
                    .sync_collections_batched(
                        vec![
                            WAPatchName::Regular,
                            WAPatchName::CriticalBlock,
                            WAPatchName::Regular,
                        ],
                        scope,
                    )
                    .await
            })
        };

        let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let request = request.get().to_owned();
        let asked: Vec<String> = request
            .get_optional_child("sync")
            .expect("the batch is a `<sync>` IQ")
            .get_children_by_tag("collection")
            .map(|collection| {
                collection
                    .attrs()
                    .optional_string("name")
                    .expect("every `<collection>` is named")
                    .into_owned()
            })
            .collect();

        assert_eq!(asked, ["critical_block", "regular"]);

        sync.abort();
    }
}

#[cfg(test)]
mod request_hygiene_tests {
    use super::*;
    use crate::client::app_state::batched_sync_outcome_tests::sync_against;

    /// A `server_sync` notification can repeat a `<collection>` child. Reserving
    /// the name once and then tripping over our own reservation on the second
    /// pass filed one collection under both `synced` and `skipped`, which made
    /// `all_synced()` false and published a failure blaming a writer that never
    /// existed.
    #[tokio::test]
    async fn a_collection_requested_twice_is_reserved_once() {
        let (outcome, _) = sync_against(
            vec![WAPatchName::Regular, WAPatchName::Regular],
            &[("regular", None)],
        )
        .await;

        assert_eq!(outcome.synced, vec![WAPatchName::Regular]);
        assert!(
            outcome.skipped.is_empty(),
            "the only holder was this same call"
        );
        assert!(outcome.all_synced());
    }

    /// Nothing reserved a collection we did not ask for, so applying it can
    /// interleave with a concurrent writer for that collection — and it would
    /// dispatch mutations nobody requested.
    #[tokio::test]
    async fn an_unrequested_collection_in_the_response_is_dropped() {
        let (outcome, _) = sync_against(
            vec![WAPatchName::Regular],
            &[("regular", None), ("critical_block", None)],
        )
        .await;

        assert_eq!(outcome.synced, vec![WAPatchName::Regular]);
        assert!(
            !outcome.synced.contains(&WAPatchName::CriticalBlock),
            "an unrequested collection must not be applied or reported"
        );
        assert!(outcome.all_synced());
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    /// An expired deadline stops the batch before it reserves anything, so no
    /// collection is reported synced and nothing reaches the wire.
    ///
    /// Covers the pre-reservation check only. The second check — after the IQ
    /// returns and before the response is applied — needs a deadline that
    /// expires mid-round, which takes a responder driving a paused clock; that
    /// path is unasserted.
    #[tokio::test]
    async fn an_expired_deadline_stops_the_batch_before_it_reserves() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;

        let sync = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                let scope = client.sync_scope(Some(wacore::time::Instant::now()));
                client
                    .sync_collections_batched(vec![WAPatchName::Regular], scope)
                    .await
            })
        };

        let outcome = tokio::time::timeout(Duration::from_secs(5), sync)
            .await
            .expect("an expired deadline must not block")
            .expect("the sync task should not panic")
            .expect("a deadline is an outcome, not a transport failure");

        assert_eq!(outcome.retryable, vec![WAPatchName::Regular]);
        assert!(outcome.synced.is_empty());
        assert!(
            transport.sent().is_empty(),
            "nothing may reach the wire past the deadline"
        );
    }
}

#[cfg(test)]
mod sync_scope_tests {
    use super::*;

    /// The predicate every boundary asks. Both answers matter and they are not
    /// interchangeable: a retired scope must never write or publish, while an
    /// expired one is simply out of time on a connection that is still live.
    #[tokio::test]
    async fn a_scope_stops_admitting_when_its_connection_or_clock_goes() {
        let client = crate::test_utils::create_test_client_with_name("scope-admits").await;

        let live = client.sync_scope(None);
        assert_eq!(client.admits(live), Ok(()));

        let expired = client.sync_scope(Some(wacore::time::Instant::now()));
        assert_eq!(client.admits(expired), Err(ScopeLost::Expired));

        let generous = client.sync_scope(Some(
            wacore::time::Instant::now() + Duration::from_secs(600),
        ));
        assert_eq!(client.admits(generous), Ok(()));

        client.set_generation_for_test(live.generation() + 1, Ordering::SeqCst);
        assert_eq!(client.admits(live), Err(ScopeLost::Retired));
        assert_eq!(
            client.admits(generous),
            Err(ScopeLost::Retired),
            "a retired connection outranks having time left"
        );
    }

    /// The bootstrap gate is shared across connections, so a task from a retired
    /// one must not touch it in either direction: clearing lets the live
    /// connection skip a bootstrap it still needs, arming costs it one it does
    /// not. Routing every write through `settle_bootstrap` is what makes that
    /// check impossible to forget — it was forgotten twice when it was the
    /// caller's job.
    #[tokio::test]
    async fn a_retired_scope_cannot_move_the_bootstrap_gate() {
        let client = crate::test_utils::create_test_client_with_name("scope-gate").await;
        let retired = client.sync_scope(None);
        client.set_generation_for_test(retired.generation() + 1, Ordering::SeqCst);

        for armed in [true, false] {
            // Seeded as the connection that is live at seeding time, so the
            // retired scope below is genuinely outranked rather than merely
            // equal to the tag it left behind.
            client
                .needs_initial_full_sync
                .settle(client.connection_generation.load(Ordering::SeqCst), armed);
            client.settle_bootstrap(retired, !armed);
            assert_eq!(
                client.needs_initial_full_sync.is_armed(),
                armed,
                "a retired scope must leave the gate exactly as it found it"
            );
        }

        // The live connection still owns it, both ways.
        let live = client.sync_scope(None);
        client.settle_bootstrap(live, true);
        assert!(client.needs_initial_full_sync.is_armed());
        client.settle_bootstrap(live, false);
        assert!(!client.needs_initial_full_sync.is_armed());
    }

    /// An expired scope still owns its connection, so it may settle the gate —
    /// running out of time is exactly when the bootstrap needs to stay armed.
    #[tokio::test]
    async fn an_expired_scope_may_still_arm_the_gate() {
        let client = crate::test_utils::create_test_client_with_name("scope-expired-gate").await;
        let expired = client.sync_scope(Some(wacore::time::Instant::now()));
        client
            .needs_initial_full_sync
            .settle(expired.generation(), false);

        client.settle_bootstrap(expired, true);
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "an expired bootstrap is unfinished, and must say so"
        );
    }

    /// Rebinding is what lets work outlive a planned reconnect, and it reports
    /// whether it moved so the caller can drop the authority that does not
    /// carry over with it.
    #[tokio::test]
    async fn rebinding_reports_whether_the_connection_moved() {
        let client = crate::test_utils::create_test_client_with_name("scope-rebind").await;
        let mut scope = client.sync_scope(None);
        let original = scope.generation();

        assert!(!scope.rebind(original), "same connection is not a move");
        assert_eq!(client.admits(scope), Ok(()));

        assert!(scope.rebind(original + 1), "a different connection is");
        assert_eq!(scope.generation(), original + 1);
    }

    /// A scope with no deadline is a background trigger; one with a deadline is
    /// the bootstrap. That distinction decides whether the batch waits behind an
    /// equivalent sync or skips it, so it has to be readable from the scope
    /// alone rather than re-derived at each call site.
    #[tokio::test]
    async fn only_a_deadline_marks_the_bootstrap() {
        let client = crate::test_utils::create_test_client_with_name("scope-kind").await;
        assert!(!client.sync_scope(None).is_bootstrap());
        assert!(
            client
                .sync_scope(Some(wacore::time::Instant::now()))
                .is_bootstrap()
        );
    }
}

#[cfg(test)]
mod task_retry_tests {
    use super::*;

    /// `process_app_state_sync_task` answers `Ok(())` at its own shutdown guard
    /// without contacting the server, and `expected_disconnect` makes that guard
    /// true for an ordinary reconnect as well as a stop. A retry that attempted
    /// there would read the no-op as a completed sync and drop the consumer's
    /// request — a `full_sync` snapshot included — without ever asking for it.
    #[tokio::test]
    async fn a_planned_reconnect_is_not_a_completed_sync() {
        let client = crate::test_utils::create_test_client_with_name("task-retry-reconnect").await;

        // A live client with a planned reconnect in flight: the run loop is up,
        // and only `expected_disconnect` is set. This is the state
        // `reconnect_immediately()` leaves behind, and the one the retry loop
        // used to walk straight through.
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client.expect_session_disconnect();
        assert!(
            client.driver_running(Ordering::Relaxed),
            "the retry loop's own guard still admits this state"
        );
        assert!(
            client.is_shutting_down(),
            "but it does make the callee's shutdown guard true"
        );
        assert!(
            client
                .process_app_state_sync_task(WAPatchName::Regular, true)
                .await
                .is_ok(),
            "the callee reports Ok without doing anything, which is the trap"
        );

        client.clear_expected_session_disconnect();
        assert!(
            !client.is_shutting_down(),
            "and the hold lifts once the reconnect settles"
        );
    }
}

#[cfg(test)]
mod apply_boundary_tests {
    use super::*;
    use crate::client::app_state::batched_sync_outcome_tests::sync_against;

    /// `process_one_patch_list` persists the version and mutation MACs before it
    /// returns, so once a collection is applied its cursor has moved and the
    /// server will not send those mutations again. Declining it after that point
    /// loses them for good — `setting_pushName` and the NCT salt included — so
    /// the admission check has to sit before the apply, and dispatching after it
    /// is not optional.
    ///
    /// Asserted as the property that matters: a collection the batch applied is
    /// reported synced, never retryable, because "retry" cannot recover it.
    ///
    /// This pins the invariant, not the race that violated it. Reproducing that
    /// needs the scope to be lost between two collections' applies, and the only
    /// hook for it would be inside the loop; a scope retired any earlier is
    /// caught by the pre-apply check and nothing is applied at all.
    #[tokio::test]
    async fn an_applied_collection_is_never_reported_retryable() {
        let (outcome, _) = sync_against(
            vec![WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
            &[
                ("critical_block", None),
                ("critical_unblock_low", Some("500")),
            ],
        )
        .await;

        assert_eq!(
            outcome.synced,
            vec![WAPatchName::CriticalBlock],
            "an applied collection is synced"
        );
        assert!(
            !outcome.retryable.contains(&WAPatchName::CriticalBlock),
            "and must never also be queued for a retry that cannot re-fetch it"
        );
        assert_eq!(outcome.retryable, vec![WAPatchName::CriticalUnblockLow]);
    }
}

#[cfg(test)]
mod bootstrap_gate_tests {
    use super::*;

    /// The tag only moves forward, so a write on behalf of an older connection
    /// can never overwrite one made for a newer. This is the half that the
    /// admission check cannot provide: by the time a stale writer is inside
    /// `settle`, the replacement may already have had its say.
    #[test]
    fn an_older_connection_cannot_overwrite_a_newer_one() {
        let gate = BootstrapGate::new(false);

        assert!(gate.settle(7, true), "the newest writer wins");
        assert!(gate.is_armed());

        assert!(
            !gate.settle(6, false),
            "an older connection is refused outright"
        );
        assert!(gate.is_armed(), "and leaves the newer answer standing");

        assert!(
            gate.settle(7, false),
            "the same connection may revise itself"
        );
        assert!(!gate.is_armed());

        assert!(gate.settle(8, true), "and a newer one always may");
        assert!(gate.is_armed());
    }

    /// A fresh pairing owes a bootstrap whatever the live connection concluded,
    /// and only the connection that comes *after* it may say otherwise.
    ///
    /// Both halves have been wrong here. Arming above every generation left the
    /// gate unclearable and re-ran the 180s critical bootstrap on every connect
    /// forever; arming at zero let a scope already in flight on the pairing
    /// connection clear it before the forced reconnect, so the connection that
    /// was supposed to run the sync found nothing owed.
    #[test]
    fn pairing_arms_over_live_connections_but_not_the_next_one() {
        let gate = BootstrapGate::new(false);
        assert!(gate.settle(9, false));
        assert!(!gate.is_armed());

        // `pair-success` arrives while connection 9 is live.
        gate.arm_for_pairing(9);
        assert!(gate.is_armed());

        assert!(
            !gate.settle(9, false),
            "a bootstrap already in flight on the pairing connection must not \
             answer for the sync pairing just asked for"
        );
        assert!(gate.is_armed(), "so the arm survives it");

        assert!(
            gate.settle(10, false),
            "and the connection the forced 515 brings up can clear it"
        );
        assert!(
            !gate.is_armed(),
            "a pairing that outranked every connection would never clear, and the \
             client would re-run the critical bootstrap forever"
        );
    }

    /// The arm is a floor, never an assignment.
    ///
    /// `current_generation` is a sample, and the tag is shared with `settle`. An
    /// unconditional store could lower a tag a newer connection had already set,
    /// which is the one way arming could make the gate *easier* to clear than it
    /// was. It also broke the rule `settle_bootstrap` leans on — that the tag
    /// only ever moves forward — for one of the two writers.
    #[test]
    fn pairing_never_lowers_the_gate() {
        let gate = BootstrapGate::new(false);
        assert!(gate.settle(20, false));

        // A `pair-success` carrying a sample from well before that.
        gate.arm_for_pairing(3);

        assert!(gate.is_armed(), "pairing always owes a bootstrap");
        assert!(
            !gate.settle(20, false),
            "and connection 20 still cannot answer for it"
        );
        assert!(gate.settle(21, false), "only something newer can");
        assert!(!gate.is_armed());
    }

    /// The flag survives the round trip through the tag, which is the only part
    /// readers see.
    #[test]
    fn the_armed_bit_round_trips() {
        let gate = BootstrapGate::new(true);
        assert!(gate.is_armed());
        let gate = BootstrapGate::new(false);
        assert!(!gate.is_armed());
    }
}

#[cfg(test)]
mod lifecycle_signal_tests {
    use super::*;

    /// The predicate app-state retries end on. It has to mean "finished", not
    /// "not currently connected": a planned reconnect, or a direct-connect
    /// client that never starts the supervision loop, must not look terminal or
    /// the retries throw away work nothing else will redo.
    #[tokio::test]
    async fn only_a_finished_client_looks_terminal() {
        let client = crate::test_utils::create_test_client_with_name("lifecycle-terminal").await;

        // A direct-connect client never runs the supervision loop. Reading
        // `is_running` here would call a perfectly healthy client stopped.
        assert!(
            !client.driver_running(Ordering::Relaxed),
            "the fixture models a client that never called run()"
        );
        assert!(!client.is_terminal(), "which is not the same as finished");

        // A planned reconnect is not the end either.
        client.expect_session_disconnect();
        assert!(
            client.is_shutting_down(),
            "the old predicate cannot tell this apart"
        );
        assert!(!client.is_terminal(), "the new one can");
        client.clear_expected_session_disconnect();

        // Turning auto-reconnect off is a preference an application may express
        // on a healthy connection — "do not come back after this one ends" — and
        // the run loop does not act on it until the socket exits. On its own it
        // says nothing about the session being over, so the supervision loop has
        // to be up for the scenario to be the one described.
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client.session_state.store(false, Ordering::Relaxed);
        assert!(
            !client.is_terminal(),
            "a reconnect preference is not a verdict on the current session"
        );

        // The stream errors that really do end one — conflict, 516, an
        // unrecoverable connect failure — set both, and the pair is what
        // separates them from the preference above.
        client.expect_session_disconnect();
        assert!(client.is_terminal());
        client.clear_expected_session_disconnect();

        // And the run loop's own exit: it stops by clearing `is_running` alone,
        // without firing the notifier or setting `expected_disconnect`, so that
        // pairing has to count too or retries wait for a connection that is
        // never coming. `cleanup_connection_state` has already run by then, which
        // is why the socket is down here.
        client.set_driver_running_for_test(false, Ordering::Relaxed);
        client.set_connected_for_test(false);
        assert!(
            client.is_terminal(),
            "the supervision loop ending with auto-reconnect off is terminal"
        );

        // But `is_running` is false for a direct-connect client too, which never
        // had a loop to end. One of those with a live socket is not finished, and
        // reading it as finished is what the first version of this predicate did.
        client.set_connected_for_test(true);
        assert!(
            !client.is_terminal(),
            "a live direct-connect client never started the loop that would have ended"
        );
        client.set_connected_for_test(false);

        client.session_state.store(true, Ordering::Relaxed);
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        assert!(!client.is_terminal());

        // And an explicit shutdown, which reconnects deliberately leave alone.
        client.signal_shutdown_sync();
        assert!(client.is_terminal());
    }
}

#[cfg(test)]
mod connection_guard_tests {
    use super::*;

    /// The guards ask whether the client is finished and whether there is a
    /// socket, rather than `is_shutting_down()`.
    ///
    /// The point is the reconnect: `is_shutting_down()` is true for a planned
    /// one, so a task reading it stops for a connection that is coming back.
    ///
    /// Not a claim about direct-connect clients. `connect()` without `run()`
    /// leaves `is_running` false, and `send_and_wait_iq` rejects every IQ in
    /// that state (`request.rs`), so no such client can reach the server at all
    /// — for app state or anything else. An earlier version of this test
    /// asserted the sync errored and called that support; it errored one layer
    /// down, for that reason, and proved nothing.
    #[tokio::test]
    async fn a_planned_reconnect_does_not_look_like_a_stop() {
        let client = crate::test_utils::create_test_client_with_name("conn-guard").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client.set_connected_for_test(true);

        assert!(!client.is_terminal() && client.is_socket_connected());

        // The state `reconnect_immediately()` leaves behind.
        client.expect_session_disconnect();
        assert!(
            client.is_shutting_down(),
            "which the old guard could not tell from a stop"
        );
        assert!(
            !client.is_terminal(),
            "so work that outlives a connection stays alive"
        );
    }
}

#[cfg(test)]
mod await_connection_tests {
    use super::*;

    /// A notification that does not leave a live connection must not end the
    /// wait. The socket can be announced and gone again before the check reads
    /// it, and treating that as an answer dropped the retry while the client was
    /// still perfectly able to reconnect.
    #[tokio::test]
    async fn a_stale_notification_does_not_end_the_wait() {
        let client = crate::test_utils::create_test_client_with_name("await-stale").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        let waiter = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.await_connection().await })
        };

        crate::test_utils::poll_until("the waiter to park on the notifier", || {
            client.socket_ready_notifier.total_listeners() >= 1
        })
        .await;

        // Announced, but nothing is connected: the wait has to carry on.
        client.socket_ready_notifier.notify(usize::MAX);
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(
            !waiter.is_finished(),
            "an event without a connection is not an answer"
        );

        // Nor is a socket on its own. `connect()` announces one before login, and
        // an IQ sent in that gap is answered by nobody and retired by the
        // `<success>` that follows.
        client.set_connected_for_test(true);
        client.socket_ready_notifier.notify(usize::MAX);
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(
            !waiter.is_finished(),
            "a socket without an authenticated session is not one either"
        );

        // Both stores that `handle_success` makes, in that order: the session,
        // then the generation it is authenticated under. Only the pair is an
        // answer — the marker alone would leave the wait on a socket that has
        // not authenticated, which is the state above.
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        client.notify_session_state();
        assert!(
            tokio::time::timeout(Duration::from_secs(5), waiter)
                .await
                .expect("a usable connection must end the wait")
                .expect("the waiter should not panic"),
            "and it reports that one arrived"
        );
    }

    /// The wait has no duration bound, so the terminal state is the only thing
    /// that ends it when no connection is coming. Every duration tried here was
    /// wrong in one direction or the other.
    ///
    /// Shutdown alone has to end it. An earlier version of this test nudged
    /// `socket_ready_notifier` afterwards and passed on that nudge, hiding a wait
    /// that in production had nothing left to wake it — no socket is ever
    /// announced again after a shutdown, and the parked task holds the
    /// `Arc<Client>` whose drop would otherwise have been the way out.
    #[tokio::test]
    async fn a_finished_client_ends_the_wait() {
        let client = crate::test_utils::create_test_client_with_name("await-terminal").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        let waiter = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.await_connection().await })
        };

        crate::test_utils::poll_until("the waiter to park on the notifier", || {
            client.socket_ready_notifier.total_listeners() >= 1
        })
        .await;

        client.signal_shutdown_sync();
        assert!(
            !tokio::time::timeout(Duration::from_secs(5), waiter)
                .await
                .expect("a finished client must end the wait, with nothing else nudging it")
                .expect("the waiter should not panic"),
            "and it reports that none arrived"
        );
    }

    /// A pause must not end the wait: nothing on the next connection re-issues a
    /// consumer's task, so giving up would drop a full-sync request rather than
    /// defer it. It must not read as a live connection either, or the retry
    /// sends on a socket the application has just asked to have closed. Waiting,
    /// and reporting unreachable while it waits, is the pair that holds.
    #[tokio::test]
    async fn a_paused_client_keeps_the_wait_but_is_not_reachable() {
        let client = crate::test_utils::create_test_client_with_name("await-paused").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        // Everything a reachable connection needs, so only the pause can be
        // what makes the answer no.
        client.set_connected_for_test(true);
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        assert!(client.can_reach_server(), "reachable before the pause");

        client.pause().await;

        assert!(
            !client.can_reach_server(),
            "a paused client must not answer as reachable, teardown window included"
        );
        assert!(
            !client.is_terminal(),
            "which is not the same as the client being finished"
        );

        let waiter = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.await_connection().await })
        };
        crate::test_utils::poll_until("the waiter to park on the notifier", || {
            client.socket_ready_notifier.total_listeners() >= 1
        })
        .await;
        assert!(
            !waiter.is_finished(),
            "and the wait carries on, because the pause is meant to end"
        );
        waiter.abort();
    }

    /// The run loop's own exit is the terminal transition with no signal of its
    /// own: it fires no notifier and announces no socket, so a wait parked
    /// through it is parked for good unless that branch says so itself.
    #[tokio::test]
    async fn the_run_loop_giving_up_ends_the_wait() {
        let client = crate::test_utils::create_test_client_with_name("await-runloop").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        let waiter = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.await_connection().await })
        };

        crate::test_utils::poll_until("the waiter to park on the notifier", || {
            client.socket_ready_notifier.total_listeners() >= 1
        })
        .await;

        // The branch itself, not a re-enactment of it: `run()` reads this flag
        // and calls exactly this, and a version of the transition that forgets
        // to announce itself fails here.
        client.session_state.store(false, Ordering::Relaxed);
        client.stop_supervision_loop();

        assert!(
            !tokio::time::timeout(Duration::from_secs(5), waiter)
                .await
                .expect("the supervision loop ending must end the wait")
                .expect("the waiter should not panic"),
            "and it reports that none arrived"
        );
    }

    /// A direct-connect client is not finished — its connection is fine and its
    /// application may still use it — but no `<success>` will ever arrive without
    /// a reader, so waiting for one is waiting forever.
    #[tokio::test]
    async fn a_client_without_a_reader_is_not_worth_waiting_for() {
        let client = crate::test_utils::create_test_client_with_name("await-direct").await;
        client.set_connected_for_test(true);

        assert!(
            !client.is_terminal(),
            "a live direct-connect client is fine"
        );
        assert!(
            !tokio::time::timeout(Duration::from_secs(5), client.await_connection())
                .await
                .expect("the wait must not park on a connection that cannot answer"),
            "it just cannot carry the work"
        );
    }
}

#[cfg(test)]
mod sync_outcome_tests {
    use super::*;
    use wacore::types::labels::ChatLabelsSyncState;

    async fn answer_empty_snapshot_pages(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        preceding_version: Option<u64>,
    ) {
        for (frame, version) in preceding_version.into_iter().chain([0]).enumerate() {
            let request = crate::test_utils::decode_sent_iq(transport, frame).await;
            let id = request.get().attrs().optional_string("id").unwrap();
            let mut collection = NodeBuilder::new("collection")
                .attr("name", WAPatchName::Regular.as_str())
                .attr("version", version);
            if preceding_version.is_some() && frame == 0 {
                collection = collection.attr("has_more_patches", "true");
            }
            let response = NodeBuilder::new("iq")
                .attr("type", "result")
                .attr("id", id.as_ref())
                .attr("from", "s.whatsapp.net")
                .children([NodeBuilder::new("sync")
                    .children([collection.build()])
                    .build()])
                .build();
            crate::test_utils::answer_iq(client, &id, &response).await;
        }
    }

    #[tokio::test]
    async fn batched_snapshot_zero_preserves_the_unserved_version() {
        for preceding_version in [Some(42), None] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            crate::test_utils::authenticate_iq_test_client(&client);
            let name = WAPatchName::Regular;
            let (outcome, ()) = tokio::join!(
                client.sync_collections_batched(vec![name], client.sync_scope(None)),
                answer_empty_snapshot_pages(&client, &transport, preceding_version),
            );
            let outcome = outcome.unwrap();
            let view = client
                .persistence_manager
                .backend()
                .read_chat_labels()
                .await
                .unwrap();
            if preceding_version.is_some() {
                assert_eq!(outcome.retryable, [name]);
                assert!(outcome.synced.is_empty());
                assert_eq!(view.sync_state, ChatLabelsSyncState::Uninitialized);
            } else {
                assert!(outcome.all_synced());
                assert!(view.is_complete_empty());
            }
        }
    }

    #[tokio::test]
    async fn single_snapshot_zero_preserves_the_unserved_version() {
        for preceding_version in [Some(42), None] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            crate::test_utils::authenticate_iq_test_client(&client);
            crate::test_utils::authenticate_iq_test_client(&client);
            let (outcome, ()) = tokio::join!(
                client.process_app_state_sync_task(WAPatchName::Regular, true),
                answer_empty_snapshot_pages(&client, &transport, preceding_version),
            );
            let view = client
                .persistence_manager
                .backend()
                .read_chat_labels()
                .await
                .unwrap();
            if preceding_version.is_some() {
                assert!(matches!(
                    outcome.unwrap_err().kind(),
                    AppStateSyncFailureKind::SyncRefusedRetryable { .. }
                ));
                assert_eq!(view.sync_state, ChatLabelsSyncState::Uninitialized);
            } else {
                assert_eq!(outcome.unwrap(), SyncOutcome::Completed);
                assert!(view.is_complete_empty());
            }
        }
    }

    #[tokio::test]
    async fn explicit_full_sync_needs_a_new_baseline_after_an_empty_reply() {
        use wacore::appstate::hash::HashState;

        for stored in [
            None,
            Some(HashState {
                version: 42,
                hash: [7; 128],
                bootstrapped: true,
                ..Default::default()
            }),
        ] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            crate::test_utils::authenticate_iq_test_client(&client);
            let backend = client.persistence_manager.backend();
            let name = WAPatchName::Regular;
            if let Some(state) = &stored {
                backend
                    .set_version(name.as_str(), state.clone())
                    .await
                    .unwrap();
            }
            let server = async {
                let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
                let id = request.get().attrs().optional_string("id").unwrap();
                let response = batch_result(&id, &[(name.as_str(), None)]);
                crate::test_utils::answer_iq(&client, &id, &response).await;
            };
            let (result, ()) = tokio::join!(client.process_app_state_sync_task(name, true), server);
            let expected = if let Some(state) = &stored {
                assert_eq!(
                    backend
                        .get_version(name.as_str())
                        .await
                        .unwrap()
                        .unwrap()
                        .hash,
                    state.hash
                );
                SyncOutcome::Deferred
            } else {
                let state = backend.get_version(name.as_str()).await.unwrap().unwrap();
                assert_eq!(state.version, 0);
                assert!(state.bootstrapped);
                SyncOutcome::Completed
            };
            assert_eq!(result.unwrap(), expected);
        }
    }

    /// Sets up a client that can reach the server, so a test can then take one
    /// signal away and see what the guard makes of it.
    async fn reachable_client(name: &str) -> Arc<Client> {
        let client = crate::test_utils::create_test_client_with_name(name).await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client.set_connected_for_test(true);
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        assert!(client.can_reach_server(), "the fixture itself is usable");
        client
    }

    /// The case every lifecycle-flag proxy missed, because it is the one state
    /// none of them modelled: rate-limited, still connected, still supervised,
    /// no `expected_disconnect` and no generation change — and no session.
    ///
    /// `Ok(())` here read as a completed sync, and the caller returned. The
    /// trigger was consumed by then and nothing asks a second time.
    #[tokio::test]
    async fn a_rate_limited_session_defers_rather_than_completes() {
        let client = reachable_client("outcome-429").await;

        // Exactly what `handle_stream_error` does for 429 and 503.
        client.set_logged_in_for_test(false, Ordering::Relaxed);

        assert!(
            !client.is_terminal(),
            "a rate limit is not the client being finished"
        );
        assert!(
            !client.is_shutting_down(),
            "nor is it anything the old proxy could see"
        );
        assert_eq!(
            client
                .process_app_state_sync_task(WAPatchName::Regular, true)
                .await
                .expect("skipping is not an error"),
            SyncOutcome::Deferred,
            "nothing was asked, so nothing was completed"
        );
    }

    /// A planned reconnect reaches the same guard by a different route, and has
    /// to answer the same way.
    #[tokio::test]
    async fn a_reconnect_defers_rather_than_completes() {
        let client = reachable_client("outcome-reconnect").await;
        client.set_connected_for_test(false);

        assert_eq!(
            client
                .process_app_state_sync_task(WAPatchName::Regular, false)
                .await
                .expect("skipping is not an error"),
            SyncOutcome::Deferred
        );
    }

    /// Terminal and reachable are not mutually exclusive: the stream-error paths
    /// set the terminal flags before they clear the session and close the
    /// socket. Asking about reachability first hands out that window.
    #[tokio::test]
    async fn a_terminal_client_is_not_a_usable_one() {
        let client = reachable_client("verdict-order").await;

        // A conflict or 516: both flags set together, and the socket not yet
        // torn down. This used to be a window where `is_terminal()` and
        // `can_reach_server()` were both true, which is why the verdict checks
        // terminal first.
        client.session_state.store(false, Ordering::Relaxed);
        client.expect_session_disconnect();

        assert!(client.is_terminal());
        assert_eq!(client.reachability(), Reachability::Finished);

        // The window is now closed at the source rather than ordered around:
        // `can_reach_server()` rejects a socket marked for retirement, and every
        // route into `is_terminal()` marks one — `expected_disconnect` here,
        // `is_running` cleared by shutdown, a dead socket for the run loop's
        // exit. The ordering stays as belt and braces; this is what makes it
        // moot, and what fails if the retirement check is dropped.
        assert!(
            !client.can_reach_server(),
            "a finished client is never a reachable one"
        );

        client.clear_expected_session_disconnect();
        client.signal_shutdown_sync();
        assert!(client.is_terminal() && !client.can_reach_server());
    }

    /// `<success>` sets `is_logged_in` one step before it increments the
    /// generation, because that store is the duplicate guard. A caller that
    /// binds a scope in between binds a generation the next instruction retires,
    /// and every attempt it then makes is rejected.
    #[tokio::test]
    async fn the_gap_inside_success_is_not_an_authenticated_connection() {
        let client = crate::test_utils::create_test_client_with_name("auth-window").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        client.set_connected_for_test(true);

        // First half of the window: `handle_success` has set `is_logged_in` and
        // has not yet incremented the generation. The marker here is whatever
        // the constructor left, unretouched — and a marker that starts at a real
        // generation equals the one a fresh client is on, so equality alone
        // admits the window on the very first connection.
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        assert!(
            client.is_logged_in() && client.is_socket_connected(),
            "which is why the flags alone said yes"
        );
        assert!(
            !client.can_reach_server(),
            "this connection has not authenticated anything yet"
        );

        // Second half: generation incremented, marker not yet stored.
        let current = client.advance_generation_for_test(1, Ordering::SeqCst) + 1;
        assert!(!client.can_reach_server());
        assert_eq!(
            client.reachability(),
            Reachability::Reconnecting,
            "the wait carries on"
        );

        // And once `<success>` finishes publishing, it is a real connection.
        client
            .authenticated_generation
            .store(current, Ordering::SeqCst);
        assert_eq!(client.reachability(), Reachability::Reachable);
    }
}

#[cfg(test)]
mod sync_owed_tests {
    use super::*;

    /// Only a completed sync discharges the request.
    ///
    /// The first version of this seam listed the ways to fail and requeued for
    /// those — which put the deferral next to an `Err` branch that still only
    /// logged, so a connection lost while the collection IQ was in flight was
    /// reported by `send_iq` as an error and dropped there. Every list of
    /// failure modes written so far has been one short; this asks the other
    /// question, which has one answer.
    #[test]
    fn everything_that_is_not_a_completed_sync_is_still_owed() {
        assert!(!sync_still_owed(&Ok::<_, std::io::Error>(
            SyncOutcome::Completed
        )));
        assert!(sync_still_owed(&Ok::<_, std::io::Error>(
            SyncOutcome::Deferred
        )));
        assert!(sync_still_owed(&Err(std::io::Error::other(
            "the socket died under the collection IQ"
        ))));
    }
}

#[cfg(test)]
mod terminal_wake_tests {
    use super::*;

    /// A fatal stream error — conflict, 516, 401, 409 — makes the client
    /// terminal by setting two flags and then firing only the per-connection
    /// shutdown. Nothing else on that path announces anything.
    ///
    /// The wait must end there, not when the run loop eventually unwinds far
    /// enough to notice. The invariant on `is_terminal` is that every transition
    /// into it announces itself; "some other loop gets there first" is not that,
    /// and if that loop is what is wedged, it never gets there at all.
    #[tokio::test]
    async fn a_fatal_stream_error_ends_the_wait() {
        let client = crate::test_utils::create_test_client_with_name("await-fatal").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        let waiter = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.await_connection().await })
        };

        crate::test_utils::poll_until("the waiter to park on the notifier", || {
            client.socket_ready_notifier.total_listeners() >= 1
        })
        .await;

        // Exactly what `handle_stream_error` does, in its order.
        client.expect_session_disconnect();
        client.session_state.store(false, Ordering::Relaxed);
        client.notify_connection_shutdown();

        assert!(
            !tokio::time::timeout(Duration::from_secs(5), waiter)
                .await
                .expect("a fatal stream error must end the wait where it happens")
                .expect("the waiter should not panic"),
            "and it reports that no connection arrived"
        );
    }
}

#[cfg(test)]
mod reconnect_wake_tests {
    use super::*;

    /// A teardown that a reconnect follows wakes the wait and must not end it.
    ///
    /// The wake carries no verdict: it only says the state is worth re-reading.
    /// A parked waiter is parked *because* `can_reach_server()` was false, and
    /// nothing about a teardown makes it true — so the re-read parks it again.
    ///
    /// The reverse case cannot arise either. For the wake to release a waiter
    /// onto a dying socket, the state would have to go unusable → usable while
    /// it was parked; every transition that does that announces itself, and the
    /// waiter would have left on that announcement, when the connection really
    /// was usable.
    #[tokio::test]
    async fn a_planned_reconnect_teardown_does_not_end_the_wait() {
        let client = crate::test_utils::create_test_client_with_name("await-replan").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);

        let waiter = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.await_connection().await })
        };

        crate::test_utils::poll_until("the waiter to park on the notifier", || {
            client.session_state_notifier.total_listeners() >= 1
        })
        .await;

        // What `reconnect_immediately()` does: a planned teardown, auto-reconnect
        // still on, so the client is not finished and a socket is coming back.
        client.expect_session_disconnect();
        client.notify_connection_shutdown();
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(
            !waiter.is_finished(),
            "a teardown is not a connection, however loudly it is announced"
        );

        // And the replacement still ends it.
        client.clear_expected_session_disconnect();
        client.set_connected_for_test(true);
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        client.notify_session_state();
        assert!(
            tokio::time::timeout(Duration::from_secs(5), waiter)
                .await
                .expect("the replacement connection must end the wait")
                .expect("the waiter should not panic")
        );
    }
}

#[cfg(test)]
mod retiring_socket_tests {
    use super::*;

    /// A socket already marked for retirement is not one work can be sent on.
    ///
    /// `reconnect_immediately()` sets `expected_disconnect` before its bounded
    /// flushes and closes the transport only afterwards. Every other signal
    /// still reads healthy through that window — socket up, session
    /// authenticated, generation final — so a wait released there hands its IQ
    /// to a connection the run loop has already decided to retire. The server
    /// answers, `handle_success` on the replacement retires the scope, the
    /// answer is dropped and the attempt is charged anyway.
    #[tokio::test]
    async fn a_socket_marked_for_reconnect_cannot_carry_work() {
        let client = crate::test_utils::create_test_client_with_name("retiring").await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client.set_connected_for_test(true);
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        assert!(client.can_reach_server(), "healthy to begin with");

        // The first thing `reconnect_immediately()` does, before any teardown.
        client.expect_session_disconnect();

        assert!(
            client.is_socket_connected() && client.is_logged_in(),
            "and every other signal still says the socket is fine"
        );
        assert!(
            !client.can_reach_server(),
            "but it is going away, so nothing sent on it comes back"
        );
        assert!(
            !client.is_terminal(),
            "which is not the same as the client being finished"
        );
        assert_eq!(
            client.reachability(),
            Reachability::Reconnecting,
            "so the wait carries on to the replacement"
        );
    }
}

#[cfg(test)]
mod batched_attempt_tests {
    use super::*;

    /// Only a round that sent a collection IQ may spend an attempt.
    ///
    /// The first version of this asked the outcome buckets — "anything in
    /// `synced`, `fatal` or `retryable` means the wire was reached" — and that
    /// is false. `retryable` also collects the collections a scope loss or a
    /// `ReservationSkip::WaitTimedOut` dropped *before* the send, and the
    /// timeout is exactly the case this predicate exists for: a long patch send
    /// holding the collection. The bucket test called that a real attempt and
    /// burned the budget anyway.
    ///
    /// So the flag is recorded at the send and nowhere else. Buckets describe
    /// what happened to each collection; only the send knows whether anything
    /// was asked.
    #[test]
    fn only_a_sent_iq_counts_as_reaching_the_server() {
        // What a batch whose every reservation timed out looks like. Under the
        // bucket test this said true.
        let timed_out = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular, WAPatchName::RegularHigh],
            ..Default::default()
        };
        assert!(
            !timed_out.reached_server(),
            "a reservation timeout never reached the wire, whatever bucket it lands in"
        );

        // Nor does a scope lost before reserving, which lands in the same one.
        let scope_lost = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        assert!(!scope_lost.reached_server());

        // And an equivalent sync holding it, which lands in `skipped`.
        let held = BatchedSyncOutcome {
            skipped: vec![WAPatchName::Regular],
            ..Default::default()
        };
        assert!(!held.reached_server());
        assert!(!BatchedSyncOutcome::default().reached_server());

        // The send is the only thing that sets it, and it survives whatever the
        // response turns out to be — including an error, which spent the
        // attempt just as much as an answer did.
        let mut sent = BatchedSyncOutcome {
            retryable: vec![WAPatchName::Regular],
            ..Default::default()
        };
        sent.note_reached_server();
        assert!(sent.reached_server());
    }
}

#[cfg(test)]
mod critical_bootstrap_tests {
    use super::batched_sync_outcome_tests::batch_result;
    use super::*;
    use crate::types::events::{EventHandler, EventInterest, EventKind};

    /// Retires the connection from inside the `Connected` handler, the way a
    /// consumer that disconnects the moment it connects does.
    struct RetireOnConnected(Arc<AtomicU64>);

    impl EventHandler for RetireOnConnected {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::Connected(_)) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        fn interest(&self) -> EventInterest {
            EventInterest::of(&[EventKind::Connected])
        }
    }

    #[derive(Default)]
    struct BootstrapRecorder {
        connected: AtomicU64,
        /// The `connected` flag of every `AppStateSyncFailed`, in order.
        failures: std::sync::Mutex<Vec<bool>>,
    }

    impl EventHandler for BootstrapRecorder {
        fn handle_event(&self, event: Arc<Event>) {
            match &*event {
                Event::Connected(_) => {
                    self.connected.fetch_add(1, Ordering::Relaxed);
                }
                Event::AppStateSyncFailed(failed) => self
                    .failures
                    .lock()
                    .expect("recorded failures mutex")
                    .push(failed.connected),
                _ => {}
            }
        }

        fn interest(&self) -> EventInterest {
            EventInterest::of(&[EventKind::Connected, EventKind::AppStateSyncFailed])
        }
    }

    /// A client with a recorder attached, holding the subscription alive.
    ///
    /// Reachable, because the bootstrap only announces a connection that still
    /// is: a fixture that skipped the flags would have passed no matter what the
    /// announce guard asked.
    async fn recording_client(
        name: &str,
    ) -> (
        Arc<Client>,
        Arc<BootstrapRecorder>,
        crate::types::events::Subscription,
    ) {
        let client = crate::test_utils::create_test_client_with_name(name).await;
        client.set_driver_running_for_test(true, Ordering::Relaxed);
        client.set_connected_for_test(true);
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        assert!(
            client.can_reach_server(),
            "the fixture itself is announceable"
        );
        let recorder = Arc::new(BootstrapRecorder::default());
        let subscription = client.subscribe(recorder.interest(), Arc::clone(&recorder) as _);
        (client, recorder, subscription)
    }

    fn outcome(
        synced: &[WAPatchName],
        fatal: &[WAPatchName],
        retryable: &[WAPatchName],
        skipped: &[WAPatchName],
        reached_server: bool,
    ) -> BatchedSyncOutcome {
        BatchedSyncOutcome {
            synced: synced.to_vec(),
            fatal: fatal.to_vec(),
            retryable: retryable.to_vec(),
            skipped: skipped.to_vec(),
            retry_floored: Vec::new(),
            reached_server,
        }
    }

    struct Case {
        what: &'static str,
        outcome: BatchedSyncOutcome,
        expected: CriticalSyncPlan,
    }

    fn plan(retry: &[WAPatchName], stranded: bool) -> CriticalSyncPlan {
        CriticalSyncPlan {
            retry: retry.to_vec(),
            stranded,
        }
    }

    /// Every shape a batched sync can come back in, and what each one costs the
    /// bootstrap. The buckets are the whole surface, so a bucket added to
    /// `BatchedSyncOutcome` without a decision fails to compile in
    /// `CriticalSyncPlan::from_outcome` before it reaches this table. A third
    /// collection appears where all three buckets have to be non-empty at once,
    /// which two names cannot express.
    fn cases() -> Vec<Case> {
        use WAPatchName::{CriticalBlock as CB, CriticalUnblockLow as CUL, Regular};
        vec![
            Case {
                what: "everything synced",
                outcome: outcome(&[CB, CUL], &[], &[], &[], true),
                expected: plan(&[], false),
            },
            Case {
                what: "one collection refused",
                outcome: outcome(&[CUL], &[CB], &[], &[], true),
                expected: plan(&[], true),
            },
            Case {
                what: "one collection retryable",
                outcome: outcome(&[CUL], &[], &[CB], &[], true),
                expected: plan(&[CB], false),
            },
            Case {
                what: "one collection held by another writer",
                outcome: outcome(&[CUL], &[], &[], &[CB], true),
                expected: plan(&[CB], false),
            },
            Case {
                what: "refused alongside a retryable",
                outcome: outcome(&[], &[CB], &[CUL], &[], true),
                expected: plan(&[CUL], true),
            },
            Case {
                what: "refused alongside a held one",
                outcome: outcome(&[], &[CB], &[], &[CUL], true),
                expected: plan(&[CUL], true),
            },
            Case {
                what: "retryable alongside a held one",
                outcome: outcome(&[], &[], &[CB], &[CUL], true),
                expected: plan(&[CB, CUL], false),
            },
            Case {
                what: "every bucket at once",
                outcome: outcome(&[], &[CB], &[CUL], &[Regular], true),
                expected: plan(&[CUL, Regular], true),
            },
            Case {
                what: "nothing reached the server",
                outcome: outcome(&[], &[], &[], &[CB, CUL], false),
                expected: plan(&[CB, CUL], false),
            },
        ]
    }

    /// The invariant the bootstrap owes a connection that has already left
    /// passive mode: whatever the sync came back with, the session is announced.
    /// Two of these shapes used to return in silence with the socket still
    /// delivering stanzas.
    #[tokio::test]
    async fn every_sync_outcome_announces_the_connection() {
        for (index, case) in cases().into_iter().enumerate() {
            let (client, recorder, _subscription) =
                recording_client(&format!("critical-plan-{index}")).await;
            let scope = client.sync_scope(None);

            let plan = CriticalSyncPlan::from_outcome(&case.outcome);
            assert_eq!(plan, case.expected, "plan for {}", case.what);

            assert!(
                client
                    .finish_critical_bootstrap(scope, &plan, &case.outcome)
                    .await,
                "the generation is live for {}",
                case.what
            );

            assert_eq!(
                recorder.connected.load(Ordering::Relaxed),
                1,
                "{} must still announce the connection",
                case.what
            );
            assert_eq!(
                recorder
                    .failures
                    .lock()
                    .expect("recorded failures mutex")
                    .as_slice(),
                if plan.outstanding() {
                    [true].as_slice()
                } else {
                    &[]
                },
                "failure report for {}",
                case.what
            );
            assert_eq!(
                client.needs_initial_full_sync.is_armed(),
                plan.outstanding(),
                "bootstrap gate for {}",
                case.what
            );
        }
    }

    /// A batch that blew up before producing buckets still has to say so.
    /// Announcing without the report would read as a clean startup to a consumer
    /// whose session may be missing the push name and the blocklist.
    #[tokio::test]
    async fn a_failed_batch_reports_everything_it_asked_for() {
        let requested = [WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow];
        let synthesized = BatchedSyncOutcome::all_retryable(&requested);
        assert_eq!(synthesized.retryable, requested);
        assert!(
            !synthesized.reached_server(),
            "a batch that failed outright must not charge an attempt"
        );

        let plan = CriticalSyncPlan::from_outcome(&synthesized);
        assert_eq!(plan, self::plan(&requested, false));

        let (client, recorder, _subscription) = recording_client("critical-plan-error").await;
        let scope = client.sync_scope(None);
        assert!(
            client
                .finish_critical_bootstrap(scope, &plan, &synthesized)
                .await
        );

        assert_eq!(recorder.connected.load(Ordering::Relaxed), 1);
        assert_eq!(
            recorder
                .failures
                .lock()
                .expect("recorded failures mutex")
                .as_slice(),
            [true].as_slice(),
            "the gap has to reach the consumer, not just the log"
        );
        assert!(client.needs_initial_full_sync.is_armed());
    }

    /// The symptom: a fresh pairing whose critical sync came back retryable left
    /// the consumer with no connection event at all, while the socket, already
    /// out of passive mode, kept delivering stanzas. The outcome here comes
    /// from a server answering the real collection IQ with a 500.
    #[tokio::test]
    async fn a_retryable_critical_sync_still_announces_the_connection() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        let recorder = Arc::new(BootstrapRecorder::default());
        let _subscription = client.subscribe(recorder.interest(), Arc::clone(&recorder) as _);

        let scope = client.sync_scope(None);
        let mut sync = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .sync_collections_batched(
                        vec![WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
                        scope,
                    )
                    .await
            })
        };

        let server = async {
            let mut frame = 0usize;
            loop {
                let node = crate::test_utils::decode_sent_iq(&transport, frame).await;
                let node = node.get().to_owned();
                let id = node
                    .attrs()
                    .optional_string("id")
                    .expect("every IQ carries an id")
                    .into_owned();
                let response = batch_result(
                    &id,
                    &[
                        ("critical_block", Some("500")),
                        ("critical_unblock_low", Some("500")),
                    ],
                );
                crate::test_utils::answer_iq(&client, &id, &response).await;
                frame += 1;
            }
        };
        futures::pin_mut!(server);
        let outcome = {
            use futures::FutureExt;
            futures::select! {
                result = (&mut sync).fuse() => result
                    .expect("the sync task should not panic")
                    .expect("a per-collection error is an outcome, not a transport failure"),
                () = server.as_mut().fuse() => unreachable!("the responder never completes"),
            }
        };
        assert_eq!(
            outcome.retryable,
            vec![WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
            "a 500 is retryable, which is the shape that used to stay silent"
        );

        let plan = CriticalSyncPlan::from_outcome(&outcome);
        assert!(
            client
                .finish_critical_bootstrap(scope, &plan, &outcome)
                .await
        );

        assert_eq!(
            recorder.connected.load(Ordering::Relaxed),
            1,
            "the connection must be announced even though the sync did not close"
        );
        assert_eq!(
            recorder
                .failures
                .lock()
                .expect("recorded failures mutex")
                .as_slice(),
            [true].as_slice(),
            "and reported as degraded-but-usable, not as still-retrying"
        );
    }

    /// A `Connected` from a dead connection is worse than none: the consumer
    /// would mark itself open on a socket that is already gone.
    #[tokio::test]
    async fn a_retired_generation_announces_nothing() {
        let (client, recorder, _subscription) = recording_client("critical-plan-retired").await;
        let scope = client.sync_scope(None);
        let stranded = outcome(&[], &[], &[WAPatchName::CriticalBlock], &[], true);
        let plan = CriticalSyncPlan::from_outcome(&stranded);

        client.set_generation_for_test(scope.generation() + 1, Ordering::SeqCst);

        assert!(
            !client
                .finish_critical_bootstrap(scope, &plan, &stranded)
                .await,
            "the caller must be told to stop"
        );
        assert_eq!(recorder.connected.load(Ordering::Relaxed), 0);
        assert!(
            recorder
                .failures
                .lock()
                .expect("recorded failures mutex")
                .is_empty()
        );
        assert!(
            !client.needs_initial_full_sync.is_armed(),
            "and it must not touch a gate that now belongs to the replacement"
        );
    }

    /// The bootstrap is not finished when the critical collections land: the
    /// non-critical ones are still owed, and the background sync that fetches
    /// them is what stands the gate down. Clearing it here would let a reconnect
    /// in that window skip the rest of the initial sync.
    #[tokio::test]
    async fn a_clean_critical_sync_leaves_the_gate_to_the_background_sync() {
        let (client, _recorder, _subscription) = recording_client("critical-plan-clean").await;
        client
            .needs_initial_full_sync
            .arm_for_pairing(client.connection_generation.load(Ordering::SeqCst));
        let scope = client.sync_scope(None);

        let clean = outcome(
            &[WAPatchName::CriticalBlock, WAPatchName::CriticalUnblockLow],
            &[],
            &[],
            &[],
            true,
        );
        let plan = CriticalSyncPlan::from_outcome(&clean);
        assert!(client.finish_critical_bootstrap(scope, &plan, &clean).await);

        assert!(
            client.needs_initial_full_sync.is_armed(),
            "the critical half closing is not the bootstrap closing"
        );
    }

    /// A 429 or 503 clears `is_logged_in` inline and falls through without
    /// retiring the connection, so the generation check alone still admits it.
    /// Announcing there would set `session_ready_reached` on a session the client has already
    /// stopped treating as authenticated, and the reconnect that follows is what
    /// gets to announce. The gap is still reported and still retried, because
    /// the collections are no less owed for the socket having gone bad.
    #[tokio::test]
    async fn a_de_authenticated_connection_announces_nothing() {
        let (client, recorder, _subscription) = recording_client("critical-plan-429").await;
        let scope = client.sync_scope(None);
        let stalled = outcome(&[], &[], &[WAPatchName::CriticalBlock], &[], true);
        let plan = CriticalSyncPlan::from_outcome(&stalled);

        // Exactly what `handle_stream_error` does for 429 and 503.
        client.set_logged_in_for_test(false, Ordering::Relaxed);

        assert!(
            client
                .finish_critical_bootstrap(scope, &plan, &stalled)
                .await,
            "the generation is intact, so the leftovers still go to the background sync"
        );
        assert_eq!(
            recorder.connected.load(Ordering::Relaxed),
            0,
            "an unauthenticated session must not be announced"
        );
        assert_eq!(
            recorder
                .failures
                .lock()
                .expect("recorded failures mutex")
                .as_slice(),
            [false].as_slice(),
            "and the report has to say the connection never happened"
        );
        assert!(client.needs_initial_full_sync.is_armed());
    }

    /// A pause does not retire the generation, so the bootstrap runs to the end
    /// on a connection the application has just asked to have closed. It must
    /// not announce that, and it must still hand the leftovers over: the sync
    /// parks on `await_connection` and picks them up after the resume, which is
    /// the whole reason the return value tracks retirement rather than
    /// publication.
    #[tokio::test]
    async fn a_paused_connection_announces_nothing_but_keeps_its_retries() {
        let (client, recorder, _subscription) = recording_client("critical-plan-paused").await;
        let scope = client.sync_scope(None);
        let stalled = outcome(&[], &[], &[WAPatchName::CriticalBlock], &[], true);
        let plan = CriticalSyncPlan::from_outcome(&stalled);

        client.pause().await;
        assert_eq!(
            client.sync_scope(None).generation(),
            scope.generation(),
            "a pause must not retire the generation, or this proves nothing"
        );

        assert!(
            client
                .finish_critical_bootstrap(scope, &plan, &stalled)
                .await,
            "the leftovers still belong to the background sync"
        );
        assert_eq!(
            recorder.connected.load(Ordering::Relaxed),
            0,
            "a session being taken offline must not be announced"
        );
        assert_eq!(
            recorder
                .failures
                .lock()
                .expect("recorded failures mutex")
                .as_slice(),
            [false].as_slice()
        );
        assert!(client.needs_initial_full_sync.is_armed());
    }

    /// Publishing runs consumer handlers synchronously, so one that disconnects
    /// retires the generation between the announcement and the report. The
    /// report is deliberately withheld there rather than published to whatever
    /// took the connection's place: a consumer's documented response to a
    /// refusal is to log out or force a recovery, and that would land on the
    /// wrong session. Nothing is lost, because the gate was armed before the
    /// announcement and the replacement connection runs the bootstrap again.
    #[tokio::test]
    async fn a_handler_that_disconnects_takes_the_report_with_it() {
        let (client, recorder, _subscription) = recording_client("critical-plan-reentrant").await;
        let retire = Arc::new(RetireOnConnected(Arc::clone(&client.connection_generation)));
        let _retire_subscription = client.subscribe(retire.interest(), retire as _);

        let scope = client.sync_scope(None);
        let stalled = outcome(&[], &[], &[WAPatchName::CriticalBlock], &[], true);
        let plan = CriticalSyncPlan::from_outcome(&stalled);

        assert!(
            !client
                .finish_critical_bootstrap(scope, &plan, &stalled)
                .await,
            "the caller must not start background work for a retired connection"
        );
        assert_eq!(
            recorder.connected.load(Ordering::Relaxed),
            1,
            "the announcement is what ran the handler"
        );
        assert!(
            recorder
                .failures
                .lock()
                .expect("recorded failures mutex")
                .is_empty(),
            "the outcome belongs to a connection that no longer exists"
        );
        assert!(
            client.needs_initial_full_sync.is_armed(),
            "and the replacement inherits the work through the gate"
        );
    }

    fn pn_for_lid_mutation(lid: Option<&str>, pn: Option<&str>) -> crate::appstate_sync::Mutation {
        let mut value = wa::SyncActionValue::default();
        value.pn_for_lid_chat_action.get_or_insert_default().pn_jid = pn.map(str::to_owned);
        let mut index = vec!["pnForLidChat".into()];
        if let Some(lid) = lid {
            index.push(lid.into());
        }
        crate::appstate_sync::Mutation {
            index,
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some(value),
        }
    }

    #[tokio::test]
    async fn pn_for_lid_chat_rejects_malformed_and_non_set_mutations() {
        let client = crate::test_utils::create_test_client().await;
        for (lid, pn) in [
            (None, Some("12025550111@s.whatsapp.net")),
            (Some("100000001@lid"), None),
            (Some("not a jid"), Some("12025550111@s.whatsapp.net")),
            (
                Some("12025550111@s.whatsapp.net"),
                Some("12025550112@s.whatsapp.net"),
            ),
            (Some("100000001@lid"), Some("100000002@lid")),
            (Some("100000001@lid"), Some("123-456@g.us")),
            (Some("@lid"), Some("12025550111@s.whatsapp.net")),
            (Some("100000001@lid"), Some("abc@s.whatsapp.net")),
            (Some("100000001@lid"), Some("0@s.whatsapp.net")),
            (Some("100000001:7@lid"), Some("12025550111@s.whatsapp.net")),
            (Some("100000001@lid"), Some("12025550111:7@s.whatsapp.net")),
            (Some("100000001@lid"), Some("12025550111.1@s.whatsapp.net")),
        ] {
            let mut mutation = pn_for_lid_mutation(lid, pn);
            assert_eq!(
                client
                    .dispatch_app_state_mutation(
                        &mut mutation,
                        false,
                        (WAPatchName::Regular, 8, 1, 1)
                    )
                    .await,
                AppStateDispatchOutcome::Malformed("LidPnMappingStored")
            );
        }
        let mut missing_action = pn_for_lid_mutation(Some("100000001@lid"), None);
        missing_action.action_value = None;
        assert_eq!(
            client
                .dispatch_app_state_mutation(
                    &mut missing_action,
                    false,
                    (WAPatchName::Regular, 8, 1, 1)
                )
                .await,
            AppStateDispatchOutcome::Malformed("LidPnMappingStored")
        );
        let mut mutation =
            pn_for_lid_mutation(Some("100000001@lid"), Some("12025550111@s.whatsapp.net"));
        mutation.operation = wa::syncd_mutation::SyncdOperation::Remove;
        assert_eq!(
            client
                .dispatch_app_state_mutation(&mut mutation, false, (WAPatchName::Regular, 8, 1, 1))
                .await,
            AppStateDispatchOutcome::Unclaimed
        );
        assert!(
            client
                .get_lid_pn_entry(&Jid::lid("100000001"))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn pn_for_lid_chat_page_reuses_the_observational_conflict_policy() {
        use crate::lid_pn_cache::LearningSource;
        let client = crate::test_utils::create_test_client().await;
        client
            .add_lid_pn_mapping("100000001", "12025550111", LearningSource::Usync)
            .await
            .unwrap();
        let mutations = [
            pn_for_lid_mutation(Some("100000001@lid"), Some("12025550112@s.whatsapp.net")),
            pn_for_lid_mutation(Some("100000002@lid"), Some("12025550113@s.whatsapp.net")),
            pn_for_lid_mutation(Some("100000002@lid"), Some("12025550113@s.whatsapp.net")),
            pn_for_lid_mutation(Some("100000003@lid"), None),
        ];
        let pairs = mutations
            .iter()
            .filter_map(wacore::appstate_sync::pn_for_lid_chat_pair)
            .map(|(lid, pn)| (lid.user.to_string(), pn.user.to_string()))
            .collect();
        AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: client.persistence_manager.clone(),
        }
        .persist_lid_pn_mappings(pairs)
        .await
        .unwrap();
        let known = client
            .get_lid_pn_entry(&Jid::lid("100000001"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(known.phone_number.as_ref(), "12025550111");
        let fresh = client
            .get_lid_pn_entry(&Jid::lid("100000002"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fresh.phone_number.as_ref(), "12025550113");
        assert_eq!(fresh.learning_source, LearningSource::Other);
        assert!(
            client
                .get_lid_pn_entry(&Jid::lid("100000003"))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_lid_mapping("100000002")
                .await
                .unwrap()
                .unwrap()
                .phone_number,
            "12025550113"
        );
    }

    #[tokio::test]
    async fn pn_for_lid_chat_learns_durable_public_mapping() {
        let client = crate::test_utils::create_test_client().await;
        let mut value = wa::SyncActionValue::default();
        value.pn_for_lid_chat_action.get_or_insert_default().pn_jid =
            Some("12025550111@s.whatsapp.net".into());
        let mut mutation = crate::appstate_sync::Mutation {
            index: vec!["pnForLidChat".into(), "100000001@lid".into()],
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some(value),
        };
        let (lid, pn) = wacore::appstate_sync::pn_for_lid_chat_pair(&mutation).unwrap();
        AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: client.persistence_manager.clone(),
        }
        .persist_lid_pn_mappings(vec![(lid.user.to_string(), pn.user.to_string())])
        .await
        .unwrap();
        for full_sync in [true, false] {
            assert_eq!(
                client
                    .dispatch_app_state_mutation(
                        &mut mutation,
                        full_sync,
                        (WAPatchName::Regular, 8, 1, 1)
                    )
                    .await,
                AppStateDispatchOutcome::Event("LidPnMappingStored")
            );
            let mapping = client
                .get_lid_pn_entry(&"100000001@lid".parse().unwrap())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(mapping.phone_number.as_ref(), "12025550111");
            assert_eq!(
                mapping.learning_source,
                crate::lid_pn_cache::LearningSource::Other
            );
            client.lid_pn_cache.clear().await;
            assert_eq!(
                client
                    .get_lid_pn_entry(&Jid::pn("12025550111"))
                    .await
                    .unwrap()
                    .unwrap()
                    .lid
                    .as_ref(),
                "100000001"
            );
            assert_eq!(
                client
                    .persistence_manager
                    .backend()
                    .get_lid_mapping("100000001")
                    .await
                    .unwrap()
                    .unwrap()
                    .phone_number,
                "12025550111"
            );
        }
    }

    #[tokio::test]
    async fn wasa_root_secret_persists_before_cursor_and_clears_on_inactive() {
        use wa::sync_action_value::wasa_root_secret_action::{
            RootSecretEntry, root_secret_entry::Status,
        };
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000010"))))
            .await;

        let bot_jid = format!("{}@bot", MUSE_BOT_USER);
        let mk_entry = |id: &str, byte: u8, epoch: i64, status: Option<Status>| {
            let mut e = RootSecretEntry::default();
            e.id = Some(id.to_owned());
            e.root_secret = Some(vec![byte; 32]);
            e.epoch = Some(epoch);
            e.status = status;
            e
        };
        let mk_mutation = |entries: Vec<RootSecretEntry>| {
            let mut act = wa::sync_action_value::WASARootSecretAction::default();
            act.secrets = entries;
            let mut val = wa::SyncActionValue::default();
            val.wasa_root_secret_action = waproto::protobuf::MessageField::some(act);
            crate::appstate_sync::Mutation {
                index: vec!["wasa_root_secret".into(), bot_jid.clone()],
                operation: wa::syncd_mutation::SyncdOperation::Set,
                action_value: Some(val),
            }
        };

        // Live distribution should be persisted and cleanly superseded by AppState epoch=1.
        let backend = client.persistence_manager.backend();
        client
            .wasa()
            .apply_update(
                backend.as_ref(),
                &bot_jid,
                wacore::store::traits::WasaRootUpdate::Live {
                    root_id: "live-0".into(),
                    sender_jid: "100000010@lid".into(),
                    secret: wacore::store::traits::MessageSecret::from_bytes([0x10; 32]),
                    live_ts: 10,
                },
                10,
            )
            .await
            .unwrap();
        let mut active_mut = mk_mutation(vec![
            mk_entry("r-old", 0x11, 2, Some(Status::INACTIVE)),
            mk_entry("", 0x12, 99, Some(Status::ACTIVE)),
            mk_entry("r-unspec", 0x13, 99, None),
            mk_entry("r-active", 0x22, 1, Some(Status::ACTIVE)),
            mk_entry("r-active-second", 0x23, 1, Some(Status::ACTIVE)),
        ]);
        let (parsed_bot, parsed_act) =
            wacore::appstate_sync::wasa_root_secret_action(&active_mut).unwrap();
        AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: client.persistence_manager.clone(),
        }
        .persist_wasa_root_secrets(vec![wacore::appstate_sync::WasaRootMutation {
            bot: parsed_bot,
            action: parsed_act.clone(),
            revision: wacore::store::traits::WasaAppStateRevision::complete(1),
        }])
        .await
        .unwrap();

        let active_after = client.wasa().cached(&bot_jid).expect("active root cached");
        assert_eq!(
            active_after
                .state
                .active
                .as_ref()
                .map(|a| a.root_id.as_str()),
            Some("r-active")
        );
        assert_eq!(active_after.state.epoch, Some(99));
        assert_eq!(active_after.state.live_ts, Some(10));

        // Older AppState epoch must be rejected in BOTH backend and memory (even if cache was empty).
        client.wasa().clear_cache(&bot_jid);
        let older_mut = mk_mutation(vec![mk_entry("r-stale", 0x44, 0, Some(Status::ACTIVE))]);
        let (stale_bot, stale_act) =
            wacore::appstate_sync::wasa_root_secret_action(&older_mut).unwrap();
        AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: client.persistence_manager.clone(),
        }
        .persist_wasa_root_secrets(vec![wacore::appstate_sync::WasaRootMutation {
            bot: stale_bot,
            action: stale_act.clone(),
            revision: wacore::store::traits::WasaAppStateRevision::complete(2),
        }])
        .await
        .unwrap();
        assert_eq!(
            client
                .wasa()
                .cached(&bot_jid)
                .and_then(|h| h.state.active.map(|a| a.root_id)),
            Some("r-active".into())
        );
        assert_eq!(
            backend
                .get_wasa_active_root_with_secret(&bot_jid)
                .await
                .unwrap()
                .and_then(|h| h.state.active.map(|a| (a.root_id, h.state.epoch))),
            Some(("r-active".into(), Some(99)))
        );

        // Per-bot async lock serializes revocation vs cache-miss hydration: while revocation holds
        // the bot lock, hydration cannot read and reinstall a stale pre-revocation pointer.
        client.wasa().clear_cache(&bot_jid);
        let lock_for_task = client.wasa().bot_lock(&bot_jid);
        let revoking_guard = lock_for_task.lock().await;
        let client_clone = Arc::clone(&client);
        let bot_jid_clone = bot_jid.clone();
        let hydration_task = tokio::spawn(async move {
            let mut msg = wa::Message::default();
            msg.conversation = Some("concurrent race check".into());
            client_clone
                .encrypt_wasa_message(&bot_jid_clone.parse().unwrap(), "M-RACE", &msg, None)
                .await
        });
        tokio::task::yield_now().await;
        backend
            .apply_wasa_root_update(
                &bot_jid,
                &wacore::store::traits::WasaRootUpdate::AppState {
                    revision: wacore::store::traits::WasaAppStateRevision::complete(3),
                    sender_jid: "100000010@lid".into(),
                    entries: vec![],
                },
                20,
            )
            .await
            .unwrap();
        client.wasa().clear_cache(&bot_jid);
        drop(revoking_guard);
        assert!(
            matches!(
                hydration_task.await.unwrap(),
                Err(crate::send::SendError::Internal(_))
            ),
            "hydration unblocked after revocation must see revoked backend state instead of reviving stale root"
        );
        assert_eq!(
            client.wasa().cached(&bot_jid).and_then(|h| h.state.active),
            None
        );

        // A newer AppState version may reselect the active root even at the same root epoch.
        let (parsed_bot2, parsed_act2) =
            wacore::appstate_sync::wasa_root_secret_action(&active_mut).unwrap();
        AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: client.persistence_manager.clone(),
        }
        .persist_wasa_root_secrets(vec![wacore::appstate_sync::WasaRootMutation {
            bot: parsed_bot2,
            action: parsed_act2.clone(),
            revision: wacore::store::traits::WasaAppStateRevision::complete(4),
        }])
        .await
        .unwrap();

        // Simulate restart by clearing volatile map: send path hydrates from backend.
        client.wasa().clear_cache(&bot_jid);
        let mut msg = wa::Message::default();
        msg.conversation = Some("hello muse".into());
        let wrapped = client
            .encrypt_wasa_message(&bot_jid.parse().unwrap(), "M1", &msg, None)
            .await
            .expect("restart hydration should succeed");
        let wrapped = waproto::codec::message_decode(&wrapped).unwrap();
        let sem = wrapped.secret_encrypted_message.as_option().unwrap();
        assert_eq!(
            sem.target_message_key
                .as_option()
                .and_then(|k| k.id.as_deref()),
            Some("r-active")
        );

        // Only an explicit ACTIVE entry selects the outgoing root.
        let revoked_mut = mk_mutation(vec![
            mk_entry("r-revoked", 0x33, 100, Some(Status::INACTIVE)),
            mk_entry("r-unspecified", 0x34, 100, None),
        ]);
        let (parsed_bot, parsed_act) =
            wacore::appstate_sync::wasa_root_secret_action(&revoked_mut).unwrap();
        AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: client.persistence_manager.clone(),
        }
        .persist_wasa_root_secrets(vec![wacore::appstate_sync::WasaRootMutation {
            bot: parsed_bot,
            action: parsed_act.clone(),
            revision: wacore::store::traits::WasaAppStateRevision::complete(5),
        }])
        .await
        .unwrap();
        assert_eq!(
            client.wasa().cached(&bot_jid).and_then(|h| h.state.active),
            None
        );
        let stored_after_revoke = backend
            .get_wasa_active_root_with_secret(&bot_jid)
            .await
            .unwrap()
            .expect("ordering state must be retained after revocation");
        assert_eq!(stored_after_revoke.state.active, None);
        assert_eq!(stored_after_revoke.state.epoch, Some(100));
        assert_eq!(stored_after_revoke.state.live_ts, Some(10));

        // Dispatch outcome works cleanly.
        assert_eq!(
            client
                .dispatch_app_state_mutation(
                    &mut active_mut,
                    false,
                    (WAPatchName::RegularHigh, 1, 1, 1)
                )
                .await,
            AppStateDispatchOutcome::Event("WasaRootSecretStored")
        );
    }

    #[tokio::test]
    async fn wasa_root_secret_respects_disabled_msg_secret_policy() {
        use wa::sync_action_value::wasa_root_secret_action::{
            RootSecretEntry, root_secret_entry::Status,
        };
        let client = crate::test_utils::create_test_client_with_config(
            "wasa_disabled_policy",
            Arc::new(crate::test_utils::MockHttpClient),
            CacheConfig {
                msg_secret_policy: crate::cache_config::MsgSecretPolicy::Disabled,
                ..Default::default()
            },
        )
        .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000010"))))
            .await;
        let bot_jid = format!("{}@bot", MUSE_BOT_USER);
        let mut act = wa::sync_action_value::WASARootSecretAction::default();
        let mut entry = RootSecretEntry::default();
        entry.id = Some("r-disabled".into());
        entry.root_secret = Some(vec![0x55; 32]);
        entry.epoch = Some(1);
        entry.status = Some(Status::ACTIVE);
        act.secrets = vec![entry];
        let mut val = wa::SyncActionValue::default();
        val.wasa_root_secret_action = waproto::protobuf::MessageField::some(act);
        let m = crate::appstate_sync::Mutation {
            index: vec!["wasa_root_secret".into(), bot_jid.clone()],
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some(val),
        };
        let (parsed_bot, parsed_act) = wacore::appstate_sync::wasa_root_secret_action(&m).unwrap();
        AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: client.persistence_manager.clone(),
        }
        .persist_wasa_root_secrets(vec![wacore::appstate_sync::WasaRootMutation {
            bot: parsed_bot,
            action: parsed_act.clone(),
            revision: wacore::store::traits::WasaAppStateRevision::complete(1),
        }])
        .await
        .unwrap();
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_wasa_active_root_with_secret(&bot_jid)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_stored_msg_secret(&bot_jid, "100000010@lid", "r-disabled")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn wasa_root_app_state_replay_preserves_live_root_after_cache_eviction() {
        use wa::sync_action_value::wasa_root_secret_action::{
            RootSecretEntry, root_secret_entry::Status,
        };
        use wacore::appstate_sync::WasaRootMutation;
        use wacore::store::traits::{MessageSecret, WasaAppStateRevision, WasaRootUpdate};

        let client = crate::test_utils::create_test_client().await;
        let lid = Jid::lid("100000010");
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(lid.clone())))
            .await;
        let bot: Jid = format!("{}@bot", MUSE_BOT_USER).parse().unwrap();
        let mut root = RootSecretEntry::default();
        root.id = Some("root-a".into());
        root.root_secret = Some(vec![1; 32]);
        root.epoch = Some(1);
        root.status = Some(Status::ACTIVE);
        let mut action = wa::sync_action_value::WASARootSecretAction::default();
        action.secrets.push(root);
        let app_update = || WasaRootMutation {
            bot: bot.clone(),
            revision: WasaAppStateRevision::complete(12),
            action: action.clone(),
        };
        let persistence = AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: client.persistence_manager.clone(),
        };
        persistence
            .persist_wasa_root_secrets(vec![app_update()])
            .await
            .unwrap();
        client
            .wasa()
            .apply_update(
                client.persistence_manager.backend().as_ref(),
                &bot.to_string(),
                WasaRootUpdate::Live {
                    root_id: "root-b".into(),
                    sender_jid: lid.to_string(),
                    secret: MessageSecret::from_bytes([2; 32]),
                    live_ts: 200,
                },
                200,
            )
            .await
            .unwrap();

        client.wasa().clear_cache(&bot.to_string());
        persistence
            .persist_wasa_root_secrets(vec![app_update()])
            .await
            .unwrap();
        let mut prompt = wa::Message::default();
        prompt.conversation = Some("synthetic prompt".into());
        let envelope = client
            .encrypt_wasa_message(&bot, "REPLAY", &prompt, None)
            .await
            .unwrap();
        let envelope = waproto::codec::message_decode(&envelope).unwrap();
        assert_eq!(
            envelope
                .secret_encrypted_message
                .target_message_key
                .id
                .as_deref(),
            Some("root-b")
        );
    }

    #[tokio::test]
    async fn wasa_root_secret_does_not_block_app_state_on_unsupported_backend() {
        use wa::sync_action_value::wasa_root_secret_action::{
            RootSecretEntry, root_secret_entry::Status,
        };
        use wacore::store::traits::MsgSecretStore;
        let backend = Arc::new(crate::appstate_sync::tests::MockBackend::default());
        assert!(!backend.supports_wasa_active_root());
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000010"))))
            .await;

        let bot_jid = format!("{}@bot", MUSE_BOT_USER);
        let mut entry = RootSecretEntry::default();
        entry.id = Some("r-unsupported".into());
        entry.root_secret = Some(vec![0x77; 32]);
        entry.epoch = Some(1);
        entry.status = Some(Status::ACTIVE);
        let mut act = wa::sync_action_value::WASARootSecretAction::default();
        act.secrets = vec![entry];

        // Direct WASA storage calls still fail closed on unsupported backends.
        assert!(
            backend
                .get_wasa_active_root_with_secret(&bot_jid)
                .await
                .is_err()
        );

        // AppState persistence completes cleanly without failing the collection sync.
        AppStateClientPersistence {
            client: Arc::downgrade(&client),
            persistence: client.persistence_manager.clone(),
        }
        .persist_wasa_root_secrets(vec![wacore::appstate_sync::WasaRootMutation {
            bot: bot_jid.parse().unwrap(),
            action: act,
            revision: wacore::store::traits::WasaAppStateRevision::complete(1),
        }])
        .await
        .expect("unsupported WASA backend must not block AppState sync");
        assert_eq!(
            client
                .wasa()
                .cached(&bot_jid)
                .and_then(|h| h.state.active.map(|a| a.root_id)),
            Some("r-unsupported".into())
        );
    }

    #[tokio::test]
    async fn label_sublist_set_and_remove_reach_the_event_bus() {
        use std::sync::{Arc, Mutex};
        use wacore::types::events::{Event, EventHandler, EventInterest};

        struct Recorder(Mutex<Vec<Arc<Event>>>);
        impl EventHandler for Recorder {
            fn handle_event(&self, event: Arc<Event>) {
                self.0.lock().unwrap().push(event);
            }
            fn interest(&self) -> EventInterest {
                EventInterest::ALL
            }
        }

        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        let _subscription = client.core.event_bus.subscribe_handler(recorder.clone());
        for operation in [
            wa::syncd_mutation::SyncdOperation::Set,
            wa::syncd_mutation::SyncdOperation::Remove,
        ] {
            let mut value = wa::SyncActionValue::default().with_timestamp(0);
            if operation == wa::syncd_mutation::SyncdOperation::Set {
                value
                    .label_sublist_action
                    .get_or_insert_default()
                    .sub_list_id = Some(2);
            }
            let mut mutation = crate::appstate_sync::Mutation {
                index: vec![
                    "label_sublist".into(),
                    "11".into(),
                    "12025550111@s.whatsapp.net".into(),
                ],
                operation,
                action_value: Some(value),
            };
            // Recovery may log a snapshot at TRACE without claiming full-sync
            // event provenance. The label handler must use event_full_sync.
            let outcome = client
                .dispatch_app_state_mutation_inner(&mut mutation, false, true, None)
                .await;
            assert_eq!(
                outcome,
                AppStateDispatchOutcome::Event("LabelSublistUpdate")
            );
        }
        let events = recorder.0.lock().unwrap();
        assert_eq!(events.len(), 2);
        let set = serde_json::to_value(&*events[0]).unwrap();
        let remove = serde_json::to_value(&*events[1]).unwrap();
        assert_eq!(
            set["LabelSublistUpdate"]["change"],
            serde_json::json!({"Upsert": {"sub_list_id": 2}})
        );
        assert_eq!(remove["LabelSublistUpdate"]["change"], "Remove");
        for event in [set, remove] {
            let update = &event["LabelSublistUpdate"];
            assert_eq!(update["predefined_id"], 11);
            assert_eq!(update["action_timestamp"], 0);
            assert_eq!(update["from_full_sync"], false);
        }
    }

    /// `note_edit` must be claimed by the client dispatcher, not fall through
    /// to `Unclaimed`: the wiring the feature-module tests cannot see.
    #[tokio::test]
    async fn note_edit_is_claimed_by_the_client_dispatcher() {
        use std::sync::{Arc, Mutex};
        use wacore::types::events::{Event, EventHandler, EventInterest};

        struct Recorder(Mutex<Vec<Arc<Event>>>);
        impl EventHandler for Recorder {
            fn handle_event(&self, event: Arc<Event>) {
                self.0.lock().expect("recorder mutex").push(event);
            }
            fn interest(&self) -> EventInterest {
                EventInterest::ALL
            }
        }

        let client = crate::test_utils::create_test_client_with_name("note_edit_dispatch").await;
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        let _subscription = client
            .core
            .event_bus
            .subscribe_handler(Arc::clone(&recorder) as _);

        let mut mutation = crate::appstate_sync::Mutation {
            index: vec!["note_edit".into(), "1700000000000".into()],
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some({
                let mut proto = wa::SyncActionValue::default();
                proto.note_edit_action = waproto::protobuf::MessageField::some({
                    let mut proto = wa::sync_action_value::NoteEditAction::default();
                    proto.chat_jid = Some("15550000001@s.whatsapp.net".into());
                    proto.unstructured_content = Some("note body".into());
                    proto.deleted = Some(false);
                    proto
                });
                proto.timestamp = Some(1_700_000_000_000);
                proto
            }),
        };
        let outcome = client
            .dispatch_app_state_mutation(&mut mutation, true, (WAPatchName::RegularLow, 7, 1, 1))
            .await;
        assert_eq!(outcome, AppStateDispatchOutcome::Event("NoteEditUpdate"));
        let events = recorder.0.lock().expect("recorder mutex");
        assert_eq!(events.len(), 1);
        match &*events[0] {
            Event::NoteEditUpdate(update) => {
                assert_eq!(update.id, "1700000000000");
                assert!(update.from_full_sync);
                assert_eq!(
                    update.action.unstructured_content.as_deref(),
                    Some("note body")
                );
            }
            other => panic!("expected NoteEditUpdate, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn status_privacy_sync_persists_and_emits_full_action() {
        use std::sync::{Arc, Mutex};
        use wa::sync_action_value::status_privacy_action::{
            CustomList, StatusDistributionMode as Mode,
        };
        use wacore::types::events::{Event, EventHandler, EventInterest};

        struct Recorder(Mutex<Vec<Arc<Event>>>);
        impl EventHandler for Recorder {
            fn handle_event(&self, event: Arc<Event>) {
                self.0.lock().expect("recorder mutex").push(event);
            }
            fn interest(&self) -> EventInterest {
                EventInterest::ALL
            }
        }

        let client = crate::test_utils::create_test_client_with_name("status_privacy_sync").await;
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        let _subscription = client
            .core
            .event_bus
            .subscribe_handler(Arc::clone(&recorder) as _);
        assert!(client.status().audience().is_none());

        let action = {
            let mut proto = wa::sync_action_value::StatusPrivacyAction::default();
            proto.mode = Some(Mode::CUSTOM_LIST.into());
            proto.user_jid = vec!["120363000000000042@lid".into()];
            proto.custom_lists = vec![{
                let mut proto = CustomList::default();
                proto.list_id = Some("friends".into());
                proto.name = Some("Friends".into());
                proto.user_jid = vec!["120363000000000043@lid".into()];
                proto.is_selected = Some(true);
                proto
            }];
            proto.modes = vec![Mode::CLOSE_FRIENDS.into(), Mode::CUSTOM_LIST.into()];
            proto.share_to_fb = Some(false);
            proto.share_to_ig = Some(true);
            proto
        };
        let make_mutation =
            |action: wa::sync_action_value::StatusPrivacyAction| crate::appstate_sync::Mutation {
                index: vec!["status_privacy".into()],
                operation: wa::syncd_mutation::SyncdOperation::Set,
                action_value: Some({
                    let mut proto = wa::SyncActionValue::default();
                    proto.status_privacy = waproto::protobuf::MessageField::some(action);
                    proto.timestamp = Some(1_700_000_000_000);
                    proto
                }),
            };
        let mut mutation = make_mutation(action.clone());
        client
            .persistence_manager
            .persist_status_privacy(&action)
            .await
            .unwrap();
        let outcome = client
            .dispatch_app_state_mutation(&mut mutation, true, (WAPatchName::RegularHigh, 7, 1, 1))
            .await;
        assert_eq!(
            outcome,
            AppStateDispatchOutcome::Event("StatusPrivacyUpdate")
        );
        assert_eq!(client.status().audience().as_deref(), Some(&action));
        let held_audience = client.status().audience().expect("stored audience");
        let memory = client.memory_report().await;
        assert_eq!(memory.status_privacy.entries, 3);
        assert!(memory.status_privacy.bytes > 0);
        assert_eq!(
            client.memory_report().await.status_privacy.bytes,
            memory.status_privacy.bytes,
            "sharing the audience must not count its payload twice"
        );
        drop(held_audience);
        {
            let events = recorder.0.lock().expect("recorder mutex");
            assert_eq!(events.len(), 1);
            match &*events[0] {
                Event::StatusPrivacyUpdate(update) => {
                    assert_eq!(update.action.as_ref(), &action);
                    assert!(update.from_full_sync);
                }
                other => panic!("expected StatusPrivacyUpdate, got {other:?}"),
            }
        }

        let unknown = waproto::codec::status_privacy_action_decode(&[0x08, 0x63])
            .expect("decode unknown status privacy mode");
        let mut unknown_mode = make_mutation(unknown.clone());
        client
            .persistence_manager
            .persist_status_privacy(&unknown)
            .await
            .unwrap();
        assert_eq!(
            client
                .dispatch_app_state_mutation(
                    &mut unknown_mode,
                    false,
                    (WAPatchName::RegularHigh, 8, 1, 1)
                )
                .await,
            AppStateDispatchOutcome::Event("StatusPrivacyUpdate")
        );
        assert_eq!(
            client.status().audience().as_deref(),
            Some(&unknown),
            "unknown mode must replace the previous allowed audience"
        );
        let unknown_memory = client.memory_report().await.status_privacy;
        assert_eq!(unknown_memory.entries, 0);
        assert!(unknown_memory.bytes > 0);
        {
            let events = recorder.0.lock().expect("recorder mutex");
            assert_eq!(events.len(), 2);
            match &*events[1] {
                Event::StatusPrivacyUpdate(update) => {
                    assert_eq!(update.action.as_ref(), &unknown);
                }
                other => panic!("expected StatusPrivacyUpdate, got {other:?}"),
            }
        }

        let mut missing_mode = make_mutation({
            let mut proto = wa::sync_action_value::StatusPrivacyAction::default();
            proto.mode = None;
            proto
        });
        assert_eq!(
            client
                .dispatch_app_state_mutation(
                    &mut missing_mode,
                    false,
                    (WAPatchName::RegularHigh, 9, 1, 1)
                )
                .await,
            AppStateDispatchOutcome::Malformed("StatusPrivacyUpdate")
        );
        assert_eq!(client.status().audience().as_deref(), Some(&unknown));
        assert_eq!(recorder.0.lock().expect("recorder mutex").len(), 2);
    }

    /// A 409 conflict absorb replays a snapshot's worth of mutations at TRACE
    /// volume — but the events it emits are conflict resolutions, not a full
    /// sync. The base passed `event_full_sync=false` here unconditionally,
    /// and this PR is observability-only, so the split dispatch must keep
    /// `ArchiveUpdate.from_full_sync == false` while `log_full_sync=true`.
    /// Guards the `event_full_sync`/`log_full_sync` split in
    /// `dispatch_app_state_mutation_inner` against reunification.
    #[tokio::test]
    async fn snapshot_conflict_logging_does_not_change_event_full_sync_provenance() {
        use std::sync::{Arc, Mutex};
        use wacore::types::events::{Event, EventHandler, EventInterest};

        struct Recorder(Mutex<Vec<Arc<Event>>>);
        impl EventHandler for Recorder {
            fn handle_event(&self, event: Arc<Event>) {
                self.0.lock().expect("recorder mutex").push(event);
            }
            fn interest(&self) -> EventInterest {
                EventInterest::ALL
            }
        }

        let client =
            crate::test_utils::create_test_client_with_name("appstate_conflict_provenance").await;
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        // `subscribe_handler` registers the handler's `ALL` interest;
        // `_subscription` holds the lease alive for the dispatch below.
        let _subscription = client
            .core
            .event_bus
            .subscribe_handler(Arc::clone(&recorder) as _);

        let mut m = crate::appstate_sync::Mutation {
            index: vec!["archive".to_string(), "120363000000000042@g.us".to_string()],
            operation: wa::syncd_mutation::SyncdOperation::SET,
            action_value: Some({
                let mut proto = wa::SyncActionValue::default();
                proto.archive_chat_action = waproto::protobuf::MessageField::some({
                    let mut proto = wa::sync_action_value::ArchiveChatAction::default();
                    proto.archived = Some(true);
                    proto
                });
                proto.timestamp = Some(1_700_000_000_000);
                proto
            }),
        };
        let outcome = client
            .dispatch_app_state_mutation_inner(
                &mut m,
                false, // event provenance: a conflict absorb is not a full sync
                true,  // logging mode: snapshot replays stay at TRACE
                Some((WAPatchName::RegularLow, 42, 1, 1)),
            )
            .await;
        assert_eq!(outcome, AppStateDispatchOutcome::Event("ArchiveUpdate"));
        let events = recorder.0.lock().expect("recorder mutex").clone();
        assert_eq!(events.len(), 1, "one archive mutation emits one event");
        match &*events[0] {
            Event::ArchiveUpdate(update) => assert!(
                !update.from_full_sync,
                "conflict-absorb replay must not claim from_full_sync"
            ),
            other => panic!("expected ArchiveUpdate, got {other:?}"),
        }
    }
}

#[cfg(test)]
#[path = "app_state/download_memory_tests.rs"]
mod download_memory_tests;

#[cfg(test)]
#[path = "app_state/future_layout_tests.rs"]
mod future_layout_tests;

#[cfg(test)]
mod validation_prefetch_tests {
    use super::*;
    #[tokio::test]
    async fn invalid_patch_metadata_cannot_reserve_a_download_budget() {
        let client =
            crate::test_utils::create_test_client_with_name("appstate-validation-prefetch").await;
        let mut reference = wa::ExternalBlobReference::default();
        reference.direct_path = Some("/synthetic-appstate".into());
        reference.media_key = Some(vec![1; 32]);
        reference.file_sha256 = Some(vec![2; 32]);
        reference.file_enc_sha256 = Some(vec![3; 32]);
        let mut patch = wa::SyncdPatch::default();
        let mut version = wa::SyncdVersion::default();
        version.version = Some(1);
        patch.version = version.into();
        patch.snapshot_mac = Some(vec![4; 32]);
        // patchMac is missing; the external reference itself is complete.
        patch.external_mutations = reference.into();
        let mut key = wa::KeyId::default();
        key.id = Some(vec![5]);
        patch.key_id = key.into();
        let list = wacore::appstate::patch_decode::PatchList {
            name: WAPatchName::Regular,
            has_more_patches: false,
            patches: vec![patch],
            snapshot: None,
            snapshot_ref: None,
            error: None,
        };
        assert!(
            client
                .cache_config
                .app_state_downloads
                .budget
                .get()
                .is_none()
        );
        let (returned, blobs) = client.pre_download_one_external_blobs(list).await;
        assert!(blobs.is_empty());
        assert_eq!(returned.list().patches.len(), 1);
        assert!(
            client
                .cache_config
                .app_state_downloads
                .budget
                .get()
                .is_none()
        );
    }
}
