//! User device list synchronization.
//!
//! Device list IQ specification is defined in `wacore::iq::usync`.

use crate::client::{Client, SignalMaintenance};
use crate::request::IqError;
use log::{debug, warn};
use wacore::iq::usync::{DeviceListResponse, DeviceListSpec};
use wacore_binary::{Jid, JidExt as _};

/// Spawn one follow-up offline flush. A free function so the flush
/// future does not recursively contain its own opaque type through
/// the requeue guard, which would make it `!Send`.
fn spawn_pending_device_sync_flush(client: std::sync::Arc<Client>) {
    let runtime = std::sync::Arc::clone(&client.runtime);
    let generation = client
        .connection_generation
        .load(std::sync::atomic::Ordering::SeqCst);
    runtime.spawn_detached(Box::pin(async move {
        // The replacement connection's own offline flush is the
        // deferred trigger (ib offline + delay). A follow-up that
        // runs before that connection's offline drain completes
        // would issue the device-list IQ ahead of the drain, so
        // wait for completion first. The wait also ends on timeout
        // or shutdown; only completion on the generation captured
        // here may flush — anything else leaves the users for the
        // normal offline trigger of whichever connection is live.
        client.wait_for_offline_delivery_end().await;
        if client
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst)
            == generation
            && client
                .offline_sync_completed
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            client.flush_pending_device_sync().await;
        }
    }));
}

/// Settles a retained-cleanup drain on drop: finished work leaves
/// the in-flight set, unfinished work (error or cancellation
/// mid-drain) is re-retained, so cleanup whose roster already
/// committed cannot be lost or read as completed by a concurrent
/// refresh.
#[allow(clippy::box_collection)]
struct RetainedCleanupRestore {
    client: std::sync::Arc<Client>,
    account: Option<Jid>,
    epoch: u64,
    account_revision: u64,
    // Boxed so this guard, held across the cleanup drain inside the
    // scoped refresh future, stays smaller than the inline set it
    // carries. The box is taken once when a drain begins, never on
    // the no-debt path that never builds this guard.
    users: Box<std::collections::HashSet<Jid>>,
    items: Vec<crate::pending_device_sync::RetainedDeviceCleanup>,
}

impl Drop for RetainedCleanupRestore {
    fn drop(&mut self) {
        let items = std::mem::take(&mut self.items);
        self.client.pending_device_sync.settle_cleanup(
            &self.users,
            items,
            self.account.as_ref(),
            self.epoch,
            self.account_revision,
            || self.client.device_sync_account_and_revision(),
        );
    }
}

#[cfg(test)]
#[path = "usync/hosted_recovery_tests.rs"]
mod hosted_recovery_tests;

#[cfg(test)]
mod group_cache_progress_tests;
#[cfg(test)]
mod ordinary_recovery_tests;

/// An authoritative refresh retries when a newer registry mutation wins while
/// its IQ is in flight. Bound retries so a continuously changing account never
/// turns one send into an unbounded request loop.
const DEVICE_REFRESH_MAX_ATTEMPTS: usize = 3;

/// Largest user list one device-list query may carry. The binary
/// encoder rejects list lengths above `u16::MAX`, and the query content
/// list holds one entry per user, so a flush chunks its taken batch at
/// that bound instead of building one unbounded query.
const DEVICE_SYNC_CHUNK_MAX: usize = u16::MAX as usize;

/// Retire resolved users from the front window of `work` in place,
/// keeping unresolved window entries ahead of the untouched tail.
/// Returns how many window entries remain (the new deferred count
/// grows by that amount). Synchronous, so the guard owns every entry
/// again before the next await.
fn retire_chunk(
    work: &mut Vec<Jid>,
    deferred: usize,
    chunk_end: usize,
    resolved: &std::collections::HashSet<Jid>,
) -> usize {
    // Partition first: unresolved window members swap into
    // [deferred, write) inside the window only, leaving the deferred
    // prefix untouched. Then swap-remove just the resolved range
    // [write, chunk_end) in reverse. Each removal pulls the last
    // untouched entry into a slot at or after the new deferred
    // boundary, so untouched work is attempted exactly once later and
    // the tail is never copied. The vector always holds exactly the
    // unresolved plus untouched work, so cancellation requeues precise
    // work (deferred prefix plus untouched suffix).
    let mut write = deferred;
    for read in deferred..chunk_end {
        if !resolved.contains(&work[read]) {
            work.swap(write, read);
            write += 1;
        }
    }
    let kept = write - deferred;
    for read in (write..chunk_end).rev() {
        work.swap_remove(read);
    }
    kept
}

/// Bound sequential key recovery IQs across all topology retries of one group.
const GROUP_ADV_RECOVERY_LIMIT: usize = 8;

struct GroupAdvRecoveryBudget {
    remaining: usize,
    attempted: std::collections::HashSet<Jid>,
}

impl GroupAdvRecoveryBudget {
    fn take(&mut self, user: &Jid) -> bool {
        if self.remaining == 0 || !self.attempted.insert(user.to_non_ad()) {
            return false;
        }
        self.remaining -= 1;
        true
    }
}

/// A failed list never authorizes replacing the account's trusted identity.
#[derive(thiserror::Error)]
#[error("device list ADV signature verification failed for {user} (hosted={hosted})")]
pub(crate) struct DeviceListAdvError {
    user: Jid,
    hosted: bool,
    response: DeviceListResponse,
    topology_generation: u64,
    authentication_epoch: Option<u64>,
}

impl std::fmt::Debug for DeviceListAdvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Report the failed identity, without dumping the rest of the batch.
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceListApplyMode {
    CachePreferred,
    StrictRefresh,
    GroupRefresh,
    StrictGroupRefresh,
}

impl DeviceListApplyMode {
    fn is_group(self) -> bool {
        matches!(self, Self::GroupRefresh | Self::StrictGroupRefresh)
    }
}

#[derive(Clone, Copy)]
enum PreparedAccountIdentity {
    Trusted([u8; 32]),
    /// Keep a rejected group contact out of this publication even if trust changes.
    Rejected,
}

type PreparedDeviceListIdentities = Vec<(Jid, PreparedAccountIdentity)>;

struct DeviceListAuthentication {
    prepared: PreparedDeviceListIdentities,
    primary_epoch: Option<u64>,
    scope: Option<DeviceRefreshScope>,
}

#[derive(Clone)]
struct VerifiedDeviceListEnvelope {
    decoded: wacore::adv::DecodedKeyIndex,
    key: [u8; 32],
}

/// Proofs stay positionally bound to these owned, immutable accepted rows.
struct StagedDeviceLists {
    response: DeviceListResponse,
    proofs: Vec<Option<VerifiedDeviceListEnvelope>>,
}

#[derive(Default)]
struct StagedAccounts {
    index: std::collections::HashMap<Jid, usize>,
    rows: Vec<StagedAccount>,
    rejected: usize,
}

struct StagedAccount {
    user: Jid,
    identity: Option<[u8; 32]>,
    prepared: Option<[u8; 32]>,
    desired: Option<[u8; 32]>,
    rejected: bool,
    empty: bool,
    requires_maintenance: bool,
}

impl StagedAccounts {
    #[inline(never)]
    fn track(&mut self, user: &Jid) -> usize {
        if let Some(index) = self.index.get(user) {
            return *index;
        }
        let index = self.rows.len();
        self.index.insert(user.clone(), index);
        self.rows.push(StagedAccount {
            user: user.clone(),
            identity: None,
            prepared: None,
            desired: None,
            rejected: false,
            empty: false,
            requires_maintenance: false,
        });
        index
    }

    #[inline(never)]
    fn reject(&mut self, user: &Jid) {
        let index = self.track(user);
        let row = &mut self.rows[index];
        if !row.rejected {
            row.rejected = true;
            self.rejected += 1;
        }
    }

    #[inline(never)]
    fn row(&self, user: &Jid) -> Option<&StagedAccount> {
        self.index.get(user).map(|index| &self.rows[*index])
    }
}

// Share collection probes without changing the full JID hash/equality or
// the caller's alias priority, identity selection and rejection rules.
#[inline(never)]
fn staged_mapping<'a>(
    mappings: &'a std::collections::HashMap<Jid, Jid>,
    user: &Jid,
) -> Option<&'a Jid> {
    mappings.get(user)
}

#[inline(never)]
fn staged_identity(keys: &StagedAccounts, user: &Jid) -> Option<[u8; 32]> {
    keys.row(user).and_then(|row| row.identity)
}

#[inline(never)]
fn staged_rejected(rejected: &StagedAccounts, user: &Jid) -> bool {
    rejected.row(user).is_some_and(|row| row.rejected)
}

fn project_adv_devices(
    list: &wacore::usync::UserDeviceList,
    decoded: Option<&wacore::adv::DecodedKeyIndex>,
    previous: Option<&wacore::store::traits::DeviceListRecord>,
) -> Vec<wacore::store::traits::DeviceInfo> {
    list.devices
        .iter()
        .filter_map(|device| {
            let index = device.key_index.or_else(|| {
                previous.and_then(|record| {
                    record
                        .devices
                        .iter()
                        .find(|old| old.device_id() == device.device)
                        .and_then(|old| old.key_index())
                })
            });
            let valid = device.device == 0
                || decoded.is_none_or(|decoded| {
                    index.is_some_and(|index| {
                        decoded.valid_indexes.contains(&index)
                            || index > decoded.current_index
                                && previous.is_some_and(|record| {
                                    record.devices.iter().any(|old| {
                                        old.device_id() == device.device
                                            && old.key_index() == Some(index)
                                    })
                                })
                    })
                });
            valid.then(|| {
                wacore::store::traits::DeviceInfo::new(device.device, index)
                    .with_hosting(device.is_hosted)
            })
        })
        .collect()
}

fn device_requires_cleanup(
    previous: &wacore::store::traits::DeviceInfo,
    current: &[wacore::store::traits::DeviceInfo],
    decoded: Option<&wacore::adv::DecodedKeyIndex>,
    retained: &std::collections::HashSet<u16>,
) -> bool {
    !retained.contains(&previous.device_id())
        || current.iter().any(|device| {
            device.device_id() == previous.device_id() && device.is_hosted() != previous.is_hosted()
        })
        || (previous.device_id() != 0
            && decoded.is_some_and(|decoded| {
                !wacore::adv::is_key_index_valid(previous.key_index(), decoded)
            }))
}

fn projection_requires_maintenance(
    previous: Option<&wacore::store::traits::DeviceListRecord>,
    current: &[wacore::store::traits::DeviceInfo],
    decoded: Option<&wacore::adv::DecodedKeyIndex>,
    mode: DeviceListApplyMode,
    retained: &mut std::collections::HashSet<u16>,
) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    let raw_changed = previous
        .raw_id
        .zip(decoded.map(|decoded| decoded.raw_id))
        .is_some_and(|(old, new)| old != new);
    if current.is_empty() {
        return raw_changed && mode == DeviceListApplyMode::CachePreferred;
    }
    if raw_changed {
        return true;
    }
    retained.clear();
    retained.extend(current.iter().map(|device| device.device_id()));
    previous
        .devices
        .iter()
        .any(|device| device_requires_cleanup(device, current, decoded, retained))
}

/// Group partial success applies only to trust conflicts, never storage faults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DeviceListIdentityConflict {
    #[error("conflicting account alias during ADV verification")]
    Alias,
    #[error("conflicting primary identities during ADV verification")]
    Primary,
    #[error("primary identity changed during ADV bootstrap")]
    Bootstrap,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DeviceListIdentityError {
    #[error("{0}")]
    Cached(#[from] crate::prekeys::CachedAdvIdentityError),
    #[error("{0}")]
    Conflict(#[from] DeviceListIdentityConflict),
}

pub(crate) struct DeviceSyncError(Box<DeviceSyncErrorKind>);

impl DeviceSyncError {
    pub(crate) fn new(kind: DeviceSyncErrorKind) -> Self {
        Self(Box::new(kind))
    }

    pub(crate) fn kind(&self) -> &DeviceSyncErrorKind {
        &self.0
    }

    fn is_maintenance_required(&self) -> bool {
        matches!(self.kind(), DeviceSyncErrorKind::MaintenanceRequired(_))
    }

    fn is_ownership_busy(&self) -> bool {
        matches!(self.kind(), DeviceSyncErrorKind::OwnershipBusy(_))
    }

    fn is_eviction_alias_changed(&self) -> bool {
        matches!(self.kind(), DeviceSyncErrorKind::EvictionAliasChanged(_))
    }

    fn is_adv_error(&self) -> bool {
        matches!(self.kind(), DeviceSyncErrorKind::AdvVerification(_))
    }

    pub(crate) fn into_adv_error(self) -> Result<DeviceListAdvError, Self> {
        match *self.0 {
            DeviceSyncErrorKind::AdvVerification(error) => Ok(error),
            other => Err(Self::new(other)),
        }
    }

    pub(crate) fn into_iq(self) -> Result<IqError, Self> {
        match *self.0 {
            DeviceSyncErrorKind::Iq(error) => Ok(error),
            other => Err(Self::new(other)),
        }
    }
}

impl std::fmt::Display for DeviceSyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&*self.0, f)
    }
}

impl std::fmt::Debug for DeviceSyncError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for DeviceSyncError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.0)
    }
}

#[derive(thiserror::Error)]
pub(crate) enum DeviceSyncErrorKind {
    #[error("{0}")]
    Iq(#[from] IqError),
    #[error("{0}")]
    Store(#[from] wacore::store::error::StoreError),
    #[error("{0}")]
    SignalMaintenance(#[from] crate::client::SignalMaintenanceError),
    #[error("{0}")]
    AdvVerification(#[from] DeviceListAdvError),
    #[error("{0}")]
    MaintenanceRequired(#[from] DeviceListMaintenanceRequired),
    #[error("{0}")]
    OwnershipBusy(#[from] DeviceListOwnershipBusy),
    #[error("{0}")]
    EvictionAliasChanged(#[from] DeviceListEvictionAliasChanged),
    #[error("{0}")]
    MappingLearning(#[from] crate::client::MappingLearningError),
    #[error("{0}")]
    DeviceIdentity(#[from] DeviceListIdentityError),
    #[error("{0}")]
    CachedAdvIdentity(#[from] crate::prekeys::CachedAdvIdentityError),
    #[error("{0}")]
    AdvIdentityQuery(#[from] crate::prekeys::AdvIdentityQueryError),
    #[error("{0}")]
    AdvBootstrap(#[from] crate::prekeys::AdvBootstrapError),
    #[error("{0}")]
    IdentityPersistence(#[from] wacore::store::signal_cache::IdentityPersistenceError),
    #[error("{0}")]
    AdvIdentityPersistence(#[from] AdvIdentityPersistenceError),
    #[error("{0}")]
    Cache(#[from] wacore::store::cache::CacheError),
    #[error("device registry kept changing while a group refresh was in flight")]
    GroupRegistryRefreshConflict,
    #[error("device registry kept changing while an authoritative refresh was in flight")]
    AuthoritativeRefreshConflict,
    #[error("unchecked device response was stale")]
    StaleDeviceResponse,
    #[error("client ownership unavailable during {0}")]
    ClientOwnershipUnavailable(&'static str),
    #[error("device topology changed during ADV identity recovery")]
    DeviceTopologyChangedDuringRecovery,
    #[error("device registry no longer contains {0} after ADV recovery")]
    MissingUserAfterRecovery(Jid),
    #[error("account alias changed during ADV recovery")]
    AccountAliasChangedDuringRecovery,
    #[error("conflicting primary identities during ADV recovery")]
    ConflictingPrimaryIdentitiesDuringRecovery,
    #[error("invalid recovery alias namespaces")]
    InvalidRecoveryAliasNamespaces,
    #[error("durable account alias changed during ADV recovery")]
    DurableAccountAliasChangedDuringRecovery,
    #[error("ADV recovery cannot replace our paired primary through an alias")]
    CannotReplaceOwnPrimaryThroughAlias,
    #[error("account aliases changed during ADV lock acquisition")]
    AccountAliasesChangedDuringLockAcquisition,
    #[error("primary identity retired during ADV recovery")]
    PrimaryIdentityRetiredDuringRecovery,
    #[error("primary identity retired before ADV publication")]
    PrimaryIdentityRetiredBeforePublication,
    #[error("primary identity changed during ADV recovery")]
    PrimaryIdentityChangedDuringRecovery,
    #[error("primary identity changed during ADV preparation")]
    PrimaryIdentityChangedDuringPreparation,
    #[error("primary identity changed during hosted ADV verification for {0}")]
    PrimaryIdentityChangedDuringHostedVerification(Jid),
    #[error("companion device list omits ADV signature")]
    CompanionDeviceListOmitsAdvSignature,
    #[error("device-list refresh left no valid devices for {0}")]
    EmptyDeviceListForUser(Jid),
    #[error("conflicting account identities in ADV response")]
    ConflictingAccountIdentitiesInResponse,
    #[error("conflicting hosted identities in one device-list response")]
    ConflictingHostedIdentitiesInResponse,
    #[error("owned ordinary device sync worker stopped")]
    OwnedOrdinaryWorkerStopped,
    #[error("owned ADV device sync worker stopped")]
    OwnedAdvWorkerStopped,
    #[error("ADV eviction lacks an owned maintenance scope")]
    AdvEvictionMissingMaintenanceScope,
    #[error("device-list state changed during ADV cache eviction")]
    DeviceListStateChangedDuringEviction,
    #[error("unreadable device registry entry after ADV cache eviction")]
    UnreadableRegistryAfterEviction,
    #[error("device registry repeatedly refilled during ADV cache eviction")]
    DeviceRegistryRefilledDuringEviction,
    #[error("device list account identity unavailable")]
    AccountIdentityUnavailable,
    #[error("hosted list cannot replace our paired primary identity")]
    HostedListCannotReplaceOwnPrimary,
    #[error("ADV publication lacks reaction ownership")]
    AdvPublicationLacksReactionOwnership,
    #[error("ADV publication must own its maintenance scope")]
    AdvPublicationMustOwnMaintenanceScope,
    #[error("Cannot send a LID-addressed DM before the device LID is known")]
    MissingOwnLidForLidDm,
    #[error("invalid stored Signal address during hosted identity recovery")]
    InvalidStoredSignalAddress,
    #[error("invalid stored Signal device during hosted identity recovery")]
    InvalidStoredSignalDevice,
}

impl std::fmt::Debug for DeviceSyncErrorKind {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

macro_rules! device_sync_error_from {
    ($($source:ty => $variant:ident),+ $(,)?) => {
        $(impl From<$source> for DeviceSyncError {
            fn from(error: $source) -> Self {
                Self::new(DeviceSyncErrorKind::$variant(error))
            }
        })+
    };
}

device_sync_error_from!(
    IqError => Iq,
    wacore::store::error::StoreError => Store,
    crate::client::SignalMaintenanceError => SignalMaintenance,
    DeviceListAdvError => AdvVerification,
    DeviceListMaintenanceRequired => MaintenanceRequired,
    DeviceListOwnershipBusy => OwnershipBusy,
    DeviceListEvictionAliasChanged => EvictionAliasChanged,
    crate::client::MappingLearningError => MappingLearning,
    DeviceListIdentityError => DeviceIdentity,
    crate::prekeys::CachedAdvIdentityError => CachedAdvIdentity,
    crate::prekeys::AdvIdentityQueryError => AdvIdentityQuery,
    crate::prekeys::AdvBootstrapError => AdvBootstrap,
    wacore::store::signal_cache::IdentityPersistenceError => IdentityPersistence,
    AdvIdentityPersistenceError => AdvIdentityPersistence,
    wacore::store::cache::CacheError => Cache,
);

impl From<DeviceListIdentityConflict> for DeviceSyncError {
    fn from(error: DeviceListIdentityConflict) -> Self {
        Self::new(DeviceSyncErrorKind::DeviceIdentity(error.into()))
    }
}

impl From<DeviceSyncErrorKind> for DeviceSyncError {
    fn from(kind: DeviceSyncErrorKind) -> Self {
        Self::new(kind)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum AdvIdentityPersistenceError {
    #[error("{0}")]
    Account(#[from] DeviceListIdentityError),
    #[error("{0}")]
    Conflict(#[from] DeviceListIdentityConflict),
    #[error("{0}")]
    Persistence(#[from] wacore::store::signal_cache::IdentityPersistenceError),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum AdvBootstrapPersistenceError {
    #[error("client ownership unavailable during bootstrap")]
    ClientOwnershipUnavailable,
    #[error("bootstrap identity worker stopped")]
    WorkerStopped,
    #[error("connection changed during ADV bootstrap")]
    ScopeChanged,
    #[error("ADV persistence admission closed")]
    AdmissionClosed,
    #[error("{0}")]
    Persistence(#[from] AdvIdentityPersistenceError),
}

fn is_group_identity_rejection(error: &crate::prekeys::AdvBootstrapError) -> bool {
    use crate::error::ErrorChainExt;

    error.sources().any(|cause| {
        cause.is::<DeviceListIdentityConflict>()
            || cause.is::<crate::prekeys::AdvPrimaryBundleError>()
    })
}

#[derive(Clone, Copy, Default)]
struct DeviceListIdentityContext<'a> {
    prepared: &'a [(Jid, PreparedAccountIdentity)],
    recovered: Option<&'a RecoveredAccountIdentity>,
    publication_started: Option<&'a std::sync::atomic::AtomicBool>,
    refresh_scope: Option<&'a DeviceRefreshScope>,
    authentication_epoch: Option<u64>,
    reactions: Option<&'a AdvIdentityReactions>,
}

#[derive(Default)]
struct AdvIdentityReactions(std::sync::Mutex<Vec<DeferredAdvIdentityChange>>);

struct DeferredAdvIdentityChange {
    user: Jid,
    previous: [u8; 32],
    current: [u8; 32],
}

/// Borrow the admission lifetime without sharing the non-Sync save guard.
#[derive(Clone, Copy)]
struct DeviceListOwnershipProof<'a>(std::marker::PhantomData<&'a ()>);

impl<'a> DeviceListOwnershipProof<'a> {
    fn new(_: &'a crate::store::persistence_manager::DeviceOwnershipGuard<'_>) -> Self {
        Self(std::marker::PhantomData)
    }
}

impl AdvIdentityReactions {
    /// Deliver host reactions only after publication has released its guards.
    fn dispatch(self, client: &Client) {
        for DeferredAdvIdentityChange {
            user,
            previous,
            current,
        } in self.0.into_inner().unwrap_or_else(|p| p.into_inner())
        {
            use crate::types::events::{Event, EventKind};
            client
                .core
                .event_bus
                .dispatch_with(EventKind::IdentityChange, || {
                    Event::IdentityChange(
                        crate::types::events::IdentityChange::builder()
                            .user(user.to_non_ad())
                            .implicit(true)
                            .previous_identity_key(previous)
                            .current_identity_key(current)
                            .build(),
                    )
                });
            if !user.is_bot()
                && !user.is_status_broadcast()
                && let Some(owner) = client.self_weak.get().and_then(|weak| weak.upgrade())
            {
                client
                    .runtime
                    .spawn(Box::pin(async move {
                        owner.reissue_tc_token_after_identity_change(&user).await;
                    }))
                    .detach();
            }
        }
    }
}

struct RecoveredAccountIdentity {
    user: Jid,
    identity: [u8; 32],
    snapshot: AdvRecoverySnapshot,
}

struct AdvRecoverySnapshot {
    primary_epoch: Option<u64>,
    observed_alias: Option<Jid>,
    publication_alias: Option<Jid>,
    identities: Vec<(Jid, Option<[u8; 32]>)>,
}

impl AdvRecoverySnapshot {
    #[inline(never)]
    fn validate_primary_epoch(
        &self,
        continuity: &wacore::store::signal_cache::IdentityContinuity,
    ) -> Result<(), DeviceSyncError> {
        if !continuity.unchanged_primary_for(
            self.primary_epoch,
            self.identities.iter().map(|(jid, _)| jid.user.as_str()),
        ) {
            return Err(DeviceSyncErrorKind::PrimaryIdentityRetiredDuringRecovery.into());
        }
        Ok(())
    }

    fn matches_observed_alias(&self, root: &Jid, user: &Jid, alias: Option<&Jid>) -> bool {
        if user == root {
            alias == self.observed_alias.as_ref()
        } else if self.publication_alias.as_ref() == Some(user) {
            alias == self.observed_alias.as_ref().map(|_| root)
        } else {
            true
        }
    }
}

/// A replay may publish only the relation whose endpoints were captured before
/// primary authentication, never another edge incident to either endpoint.
fn validate_recovery_mappings(
    response: &DeviceListResponse,
    user: &Jid,
    alias: Option<&Jid>,
) -> Result<(), DeviceSyncError> {
    for mapping in &response.lid_mappings {
        let pn = Jid::pn(mapping.phone_number.as_str());
        let lid = Jid::lid(mapping.lid.as_str());
        if (pn == *user || lid == *user || alias.is_some_and(|alias| pn == *alias || lid == *alias))
            && !alias.is_some_and(|alias| {
                (pn == *user && lid == *alias) || (lid == *user && pn == *alias)
            })
        {
            return Err(DeviceSyncErrorKind::AccountAliasChangedDuringRecovery.into());
        }
    }
    Ok(())
}

/// Retry outside topology guards when a response needs Signal mutation.
#[derive(Debug, thiserror::Error)]
#[error("device-list response requires Signal maintenance")]
pub(crate) struct DeviceListMaintenanceRequired;

#[derive(Debug, thiserror::Error)]
#[error("device ownership is busy during ADV publication")]
pub(crate) struct DeviceListOwnershipBusy;

#[derive(Debug, thiserror::Error)]
#[error("account alias changed during ADV cache eviction")]
pub(crate) struct DeviceListEvictionAliasChanged;

/// A verified account trust change staged until the complete batch is accepted.
struct AdvIdentityUpdate<'a> {
    authentication_epoch: Option<u64>,
    user: &'a Jid,
    identity: [u8; 32],
    previous_identity: Option<[u8; 32]>,
    identities: Vec<(
        wacore::libsignal::protocol::ProtocolAddress,
        Option<[u8; 32]>,
    )>,
    previous_record: Option<wacore::store::traits::DeviceListRecord>,
    reset_primary_session: bool,
}

impl AdvIdentityUpdate<'_> {
    fn changes_trust(&self) -> bool {
        self.identities
            .iter()
            .any(|(_, previous)| previous.is_some_and(|previous| previous != self.identity))
    }
}

struct PendingIdentityReset<'a> {
    user: &'a Jid,
    previous: wacore::store::traits::DeviceListRecord,
    replacement: Option<wacore::store::traits::DeviceListRecord>,
    invalidate_registry: bool,
    /// Index of this row's record in the plan, when it writes one.
    /// A later alias row for the same canonical account supersedes
    /// this row's roster, and its cleanup must not run against the
    /// final roster.
    record_position: Option<usize>,
}

struct DeviceListCommitFailure {
    cleanup: DeviceSyncError,
    backend: Option<wacore::store::error::StoreError>,
}

/// The content of one planned device record, extracted before the
/// publish call moves the records. A backend-error partial commit is
/// proven per user by comparing this against the durable row: device
/// ids alone would also match an old row whose raw identity, key
/// indexes, or hosting flags the already-rejected replacement was
/// meant to supersede. Timestamp is excluded because backends do not
/// all store it verbatim (SQLite narrows it to i32).
struct PlannedDeviceRecord {
    devices: Vec<(u16, Option<u32>, bool)>,
    raw_id: Option<u32>,
    phash: Option<Box<str>>,
}

impl PlannedDeviceRecord {
    fn from_record(record: &wacore::store::traits::DeviceListRecord) -> Self {
        let mut devices: Vec<(u16, Option<u32>, bool)> = record
            .devices
            .iter()
            .map(|device| (device.device_id(), device.key_index(), device.is_hosted()))
            .collect();
        devices.sort_unstable();
        Self {
            devices,
            raw_id: record.raw_id,
            phash: record.phash.clone(),
        }
    }

    fn matches(&self, row: &wacore::store::traits::DeviceListRecord) -> bool {
        if row.raw_id != self.raw_id || row.phash != self.phash {
            return false;
        }
        let mut stored: Vec<(u16, Option<u32>, bool)> = row
            .devices
            .iter()
            .map(|device| (device.device_id(), device.key_index(), device.is_hosted()))
            .collect();
        stored.sort_unstable();
        stored == self.devices
    }
}

struct DeviceListPlan<'a> {
    fetched_devices: Vec<Jid>,
    device_records: Vec<wacore::store::traits::DeviceListRecord>,
    /// Every accepted record's user (plus reset-only users), so a
    /// cache-only publish failure can requeue the affected users for
    /// the offline device sync even in group mode, where
    /// `fetched_devices` carries nothing.
    planned_users: Vec<Jid>,
    identity_updates: Vec<AdvIdentityUpdate<'a>>,
    pending_identity_resets: Vec<PendingIdentityReset<'a>>,
    /// `(record position, user, device, planned key index)`; see
    /// [`PendingIdentityReset::record_position`].
    pending_removals: Vec<(Option<usize>, &'a Jid, u16, Option<u32>)>,
}

impl From<crate::cache::Freshness> for DeviceListApplyMode {
    fn from(freshness: crate::cache::Freshness) -> Self {
        match freshness {
            crate::cache::Freshness::CachePreferred => Self::CachePreferred,
            crate::cache::Freshness::Refresh => Self::StrictRefresh,
        }
    }
}

#[inline]
/// Every user a device-list response speaks for, in both namespaces, as the
/// member set a topology change is checked against.
fn device_response_users(
    response: &DeviceListResponse,
) -> crate::client::member_index::MemberIndex {
    crate::client::member_index::MemberIndex::from_users(
        response
            .device_lists
            .iter()
            .map(|device_list| device_list.user.user.as_str())
            .chain(
                response
                    .lid_mappings
                    .iter()
                    .flat_map(|mapping| [mapping.phone_number.as_str(), mapping.lid.as_str()]),
            ),
    )
}

/// Partition a response into the account units a topology touch must drop
/// together. A LID mapping binds its two users into one unit, so a touch on
/// either namespace drops the mapping and both users' device lists: the
/// canonical record a list would publish under depends on the binding.
/// `known_edges` carries bindings the local cache already knows but this
/// response did not echo, so the same account is still guarded as one unit
/// in the other namespace too. Lists with no echoed or known mapping are
/// single-user units. With no `known_edges` this partitions exactly the
/// identifiers [`device_response_users`] unions.
fn device_response_units<'a>(
    response: &'a DeviceListResponse,
    known_edges: &'a [(String, String)],
) -> Vec<Vec<&'a str>> {
    use std::collections::HashMap;

    fn find(parent: &mut [usize], mut node: usize) -> usize {
        while parent[node] != node {
            let next = parent[node];
            parent[node] = parent[next];
            node = next;
        }
        node
    }

    fn intern<'a>(
        index_of: &mut HashMap<&'a str, usize>,
        users: &mut Vec<&'a str>,
        user: &'a str,
    ) -> usize {
        if let Some(&index) = index_of.get(user) {
            return index;
        }
        let index = users.len();
        users.push(user);
        index_of.insert(user, index);
        index
    }

    let mut index_of: HashMap<&'a str, usize> = HashMap::new();
    let mut users: Vec<&'a str> = Vec::new();
    for list in &response.device_lists {
        intern(&mut index_of, &mut users, list.user.user.as_str());
    }
    let mut mapping_indexes = Vec::with_capacity(response.lid_mappings.len() + known_edges.len());
    for mapping in &response.lid_mappings {
        let phone = intern(&mut index_of, &mut users, mapping.phone_number.as_str());
        let lid = intern(&mut index_of, &mut users, mapping.lid.as_str());
        mapping_indexes.push((phone, lid));
    }
    for (user, alias) in known_edges {
        let user = intern(&mut index_of, &mut users, user.as_str());
        let alias = intern(&mut index_of, &mut users, alias.as_str());
        mapping_indexes.push((user, alias));
    }
    let mut parent: Vec<usize> = (0..users.len()).collect();
    for (phone, lid) in mapping_indexes {
        let (phone_root, lid_root) = (find(&mut parent, phone), find(&mut parent, lid));
        if phone_root != lid_root {
            parent[lid_root] = phone_root;
        }
    }
    let mut units_by_root: HashMap<usize, Vec<&'a str>> = HashMap::new();
    for (index, &user) in users.iter().enumerate() {
        let root = find(&mut parent, index);
        units_by_root.entry(root).or_default().push(user);
    }
    units_by_root.into_values().collect()
}

pub use wacore::iq::usync::{
    UsyncAddressingMode, UsyncBotCommand, UsyncBotProfessionalType, UsyncBotProfileResult,
    UsyncBotPrompt, UsyncBusinessResult, UsyncContactResult, UsyncContext, UsyncDeviceListResult,
    UsyncDeviceResult, UsyncDeviceSyncHint, UsyncDevicesResult, UsyncDisappearingModeResult,
    UsyncFeature, UsyncFeatureResult, UsyncKeyIndexResult, UsyncMode, UsyncOutcome, UsyncProtocol,
    UsyncProtocolKind, UsyncProtocolResult, UsyncProtocolState, UsyncQuery, UsyncResponse,
    UsyncStatusResult, UsyncSubprotocolError, UsyncTextStatusResult, UsyncUser, UsyncUserResult,
    UsyncValidationError,
};

/// One consistent origin for a device refresh: the connection captured
/// before any registry lookup, plus the account binding the work was
/// claimed or taken under. Refresh tasks carry it through the registry
/// read, the query send, retries, and the success check, so work that
/// waited on storage or network IO cannot land on a replacement
/// connection or commit after retirement.
#[derive(Clone)]
pub(crate) struct DeviceRefreshScope {
    client: std::sync::Weak<Client>,
    generation: u64,
    shutdown: wacore::runtime::ShutdownSignal,
    socket: std::sync::Weak<crate::socket::NoiseSocket>,
    account: Option<Jid>,
    epoch: u64,
    account_revision: u64,
}

impl DeviceRefreshScope {
    #[inline(never)]
    pub(crate) fn is_live(&self, client: &Client) -> bool {
        std::ptr::eq(self.client.as_ptr(), client)
            && self.connection_for(client).ensure_current().is_ok()
            && client.device_sync_binding_current(&self.account, self.epoch, self.account_revision)
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn shutdown_signal(&self) -> &wacore::runtime::ShutdownSignal {
        &self.shutdown
    }

    pub(crate) fn connection_for<'a>(
        &self,
        client: &'a Client,
    ) -> crate::client::BoundConnection<'a> {
        crate::client::BoundConnection {
            client,
            generation: self.generation,
            socket: self.socket.clone(),
            shutdown: self.shutdown.clone(),
            account_binding: Some(crate::client::AccountBinding {
                account: self.account.clone(),
                epoch: self.epoch,
                account_revision: self.account_revision,
            }),
        }
    }
}

impl Client {
    /// Executes a typed USync query.
    ///
    /// The client generates the protocol `sid` independently from the IQ ID,
    /// matching WhatsApp Web. This neutral operation only returns decoded wire
    /// data; cache and persistence effects remain in specialized client APIs.
    pub async fn query_usync(&self, query: UsyncQuery) -> Result<UsyncResponse, IqError> {
        let sid = self.generate_request_id();
        let spec = wacore::iq::usync::UsyncQuerySpec::new(query, sid)
            .map_err(|error| IqError::EncodeError(error.into()))?;
        self.execute(spec).await
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.usync.get_user_devices", level = "debug", skip_all, fields(users = jids.len()), err(Debug)))]
    pub(crate) async fn get_user_devices(&self, jids: &[Jid]) -> Result<Vec<Jid>, DeviceSyncError> {
        self.get_user_devices_owned(jids.to_vec()).await
    }

    pub(crate) async fn get_user_devices_owned(
        &self,
        jids: Vec<Jid>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        self.get_user_devices_cached_first(jids, false)
            .await
            .map(|(devices, _)| devices)
    }

    /// Direct fetch bound to one refresh scope, bypassing cache reads
    /// for satisfaction. Refresh callers keep their previous records
    /// until a verified reply replaces them, so a failed or omitted
    /// reply never destroys the roster the publish path needs for
    /// verification and cleanup. The scope is rechecked at send time
    /// inside the streaming executor and before a response is
    /// accepted, so a refresh that waited cannot issue or commit on a
    /// replacement connection.
    #[inline(never)]
    pub(crate) async fn get_user_devices_scoped(
        self: &std::sync::Arc<Self>,
        jids: &[Jid],
        scope: &DeviceRefreshScope,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        let mut users: Vec<Jid> = jids.iter().map(|jid| jid.to_non_ad()).collect();
        wacore::types::jid::sort_dedup_by_user(&mut users);
        // Cleanup retained from an earlier commit whose roster already
        // landed cannot be replanned from that roster. Drain it under
        // this scope's binding before querying, so this refresh cannot
        // succeed (and the flush cannot retire the user) while a
        // sender-key deletion or identity reset is still owed.
        // Take the retained work only after the maintenance and
        // registry waits, with the scope rechecked behind them: an
        // error or cancellation during a wait then leaves it
        // retained, and an account change during a wait cannot let
        // the old account's cleanup delete current state.
        // Retained cleanup is keyed by the namespace the committing
        // response used, which can be the verified alias of the
        // requested user; match both namespaces so a PN refresh
        // cannot succeed over debt retained under its LID (or the
        // reverse). Equal digits in unrelated namespaces stay
        // distinct: only a verified mapping expands the set.
        let cleanup_users = self.cleanup_users_with_aliases(&users).await;
        if self.pending_device_sync.has_cleanup(
            &cleanup_users,
            scope.account.as_ref(),
            scope.epoch,
            scope.account_revision,
        ) {
            if !scope.is_live(self) {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            let maintenance = self.begin_signal_maintenance().await?;
            let guard = self.device_topology.lock_registry().await;
            if !scope.is_live(self) {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            let mut restore = RetainedCleanupRestore {
                client: std::sync::Arc::clone(self),
                account: scope.account.clone(),
                epoch: scope.epoch,
                account_revision: scope.account_revision,
                users: Box::new(cleanup_users),
                items: Vec::new(),
            };
            restore.items = self.pending_device_sync.begin_cleanup(
                &restore.users,
                scope.account.as_ref(),
                scope.epoch,
                scope.account_revision,
            );
            // On error or cancellation the unfinished work stays in
            // `restore.items` and its drop settles it back under the
            // origin binding. Entries another drain already owns
            // stay in flight here; the publication recheck in the
            // commit below keeps this refresh from succeeding over
            // them.
            let cleanup_result = self
                .run_device_list_cleanup(
                    &mut restore.items,
                    Some(&maintenance),
                    &guard,
                    Some(scope),
                )
                .await;
            drop(restore);
            if cleanup_result.is_err() {
                // The fallback fetch publishes under the same registry
                // lock this drain holds; drop both guards first or the
                // flush waits on itself (and holds every message permit
                // while parked).
                drop(guard);
                drop(maintenance);
                // One user's failed cleanup must not block the chunk:
                // query only users with no cleanup still owed. The
                // failed users stay queued — their cleanup was
                // re-retained by the settle on drop above — for the
                // next flush.
                let mut queryable = Vec::with_capacity(users.len());
                for user in &users {
                    let expanded = self
                        .cleanup_users_with_aliases(std::slice::from_ref(user))
                        .await;
                    if !self.pending_device_sync.has_cleanup(
                        &expanded,
                        scope.account.as_ref(),
                        scope.epoch,
                        scope.account_revision,
                    ) {
                        queryable.push(user.clone());
                    }
                }
                if queryable.is_empty() {
                    return Ok(Vec::new());
                }
                return self.fetch_user_devices(queryable, Some(scope)).await;
            }
        }
        self.fetch_user_devices(users, Some(scope)).await
    }

    /// Group fanout: a contact whose PN and LID carry conflicting primaries is
    /// rejected alone (keeping its old record) instead of failing the send
    /// for every other participant. The flag is false when a fetched user came
    /// back without devices, so callers must not memoize that partial view.
    pub(crate) async fn get_group_user_devices_owned(
        &self,
        jids: Vec<Jid>,
    ) -> Result<(Vec<Jid>, bool), DeviceSyncError> {
        self.get_user_devices_cached_first(jids, true).await
    }

    /// Primary wids for group participants the sync left without devices.
    /// WA Web's fanout list keeps the primary wid for such a user
    /// (`WAWebDBDeviceListFanout.getFanOutList`), so the send still attempts
    /// the `<key reason="identity">` fetch the retry path uses instead of
    /// dropping the member until a retry receipt arrives. Only a user with
    /// no stored account identity in either namespace qualifies: a stored
    /// anchor means trust state exists to conflict with, and those users
    /// stay out exactly as the conflict rejection left them.
    async fn group_primary_fallback_devices(&self, candidates: Vec<Jid>) -> Vec<Jid> {
        use futures::StreamExt as _;
        let mut fallbacks: Vec<Jid> = futures::stream::iter(candidates)
            .map(|user| async move {
                match self.device_list_account_identity(&user).await {
                    Ok(None) => Some(user.to_non_ad()),
                    _ => None,
                }
            })
            .buffer_unordered(16)
            .filter_map(|fallback| async move { fallback })
            .collect()
            .await;
        wacore::types::jid::sort_dedup_by_user(&mut fallbacks);
        fallbacks
    }

    /// The unresolved requested users worth a primary fallback: a user
    /// namespace with devices in this addressing form, and none resolved yet.
    fn group_primary_fallback_candidates(requested: &[Jid], devices: &[Jid]) -> Vec<Jid> {
        use wacore_binary::Server;
        if requested.len() < 64 || devices.len() < 32 {
            return requested
                .iter()
                .filter(|j| {
                    let server = j.server.user_server();
                    matches!(server, Server::Pn | Server::Lid)
                        && !devices
                            .iter()
                            .any(|d| d.user == j.user && d.server.user_server() == server)
                })
                .cloned()
                .collect();
        }

        // Index only the requested users. The same digits can belong to both
        // a phone number and a LID, including on their hosted servers.
        let phone_count = requested.iter().filter(|j| j.server.is_pn_family()).count();
        let mut phones = std::collections::HashSet::with_capacity(phone_count);
        let mut lids = std::collections::HashSet::with_capacity(requested.len() - phone_count);
        for user in requested {
            match user.server.user_server() {
                Server::Pn => phones.insert(&user.user),
                Server::Lid => lids.insert(&user.user),
                _ => continue,
            };
        }
        for device in devices {
            match device.server.user_server() {
                Server::Pn => phones.remove(&device.user),
                Server::Lid => lids.remove(&device.user),
                _ => continue,
            };
            if phones.is_empty() && lids.is_empty() {
                return Vec::new();
            }
        }
        requested
            .iter()
            .filter(|j| match j.server.user_server() {
                Server::Pn => phones.contains(&j.user),
                Server::Lid => lids.contains(&j.user),
                _ => false,
            })
            .cloned()
            .collect()
    }

    async fn get_user_devices_cached_first(
        &self,
        jids: Vec<Jid>,
        group: bool,
    ) -> Result<(Vec<Jid>, bool), DeviceSyncError> {
        // One batched registry pass: the cache answers per user, and every
        // user it cannot answer goes to the backend in ONE read. The
        // previous per-user fan-out (16 concurrent `get_devices`) bought
        // nothing, because the backend read is on the single write permit
        // and the permit re-serialized them. Order is irrelevant (phash
        // sorts, encrypt fan-out is order-agnostic). An unresolved user is
        // one with no usable record anywhere (WA Web always keeps device 0,
        // so an empty record counts as none) and falls through to the
        // network below.
        let jids: Vec<Jid> = jids.into_iter().map(Jid::into_non_ad).collect();
        let (mut all_devices, mut jids_to_fetch) = self.get_devices_from_registry_batch(jids).await;

        if !jids_to_fetch.is_empty() {
            wacore::types::jid::sort_dedup_by_user(&mut jids_to_fetch);
            debug!(
                "get_user_devices: Cache miss, fetching from network for {} unique users",
                jids_to_fetch.len()
            );
            let (fetched, group_users) = if group {
                // Group sends only, in the one boxed branch so DM
                // lookups do not carry this future: CachePreferred is
                // shared with public, receive, and VoIP resolves, so
                // ordinary resolution keeps its fresh cascade. The
                // registry already answered above, so a newly learned
                // record always wins. The absent fast path skips the
                // fetch only when every unresolved member is confirmed
                // under guards; a mixed batch fetches whole, so an
                // install during the query cannot drop a member whose
                // fallback was already decided. Sequential misses only;
                // overlapping resolves still race.
                let (fetched, users, skipped) = Box::pin(async move {
                    if self.has_remembered_group_miss() {
                        let generation = self
                            .connection_generation
                            .load(std::sync::atomic::Ordering::Acquire);
                        if self
                            .group_absent_confirmed(&jids_to_fetch, generation)
                            .await
                        {
                            return Ok::<_, DeviceSyncError>((
                                Vec::<Jid>::new(),
                                jids_to_fetch,
                                true,
                            ));
                        }
                    }
                    let fetched = self
                        .fetch_group_user_devices(
                            &jids_to_fetch,
                            crate::cache::Freshness::CachePreferred,
                        )
                        .await?;
                    Ok::<_, DeviceSyncError>((fetched, jids_to_fetch, false))
                })
                .await?;
                if skipped {
                    all_devices.extend(users);
                    return Ok((all_devices, false));
                }
                (fetched, Some(users))
            } else {
                (self.fetch_user_devices(jids_to_fetch, None).await?, None)
            };
            // Counting is enough: every resolved user keeps device 0, and an
            // undercount (e.g. PN and LID collapsing) only costs a memo miss.
            let complete = match group_users.as_deref() {
                None => true,
                Some([_]) => fetched
                    .first()
                    .is_some_and(|first| fetched.iter().all(|device| device.user == first.user)),
                Some(users) => {
                    let mut resolved =
                        std::collections::HashSet::with_capacity(users.len().min(fetched.len()));
                    for device in &fetched {
                        resolved.insert(&device.user);
                    }
                    resolved.len() == users.len()
                }
            };
            self.remove_superseded_cached_devices(&mut all_devices, &fetched)
                .await;
            all_devices.extend(fetched);
            if let Some(users) = group_users {
                // After `complete` is settled: a primary fallback is still a
                // partial view and must not be memoized as complete.
                let candidates = Self::group_primary_fallback_candidates(&users, &all_devices);
                let fallbacks = self.group_primary_fallback_devices(candidates).await;
                all_devices.extend(fallbacks);
            }
            return Ok((all_devices, complete));
        }

        Ok((all_devices, true))
    }

    pub(crate) async fn refresh_user_devices(
        &self,
        mut jids: Vec<Jid>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        for jid in &mut jids {
            jid.agent = 0;
            jid.device = 0;
        }
        wacore::types::jid::sort_dedup_by_user(&mut jids);
        self.fetch_user_devices_with_freshness(jids, crate::cache::Freshness::Refresh, None)
            .await
    }

    /// Publish successful group sync results, then read the complete local fanout.
    /// An omitted or invalid user keeps its previous registry record.
    pub(crate) async fn refresh_group_user_devices(
        &self,
        jids: Vec<Jid>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        let mut users: Vec<_> = jids.iter().map(Jid::to_non_ad).collect();
        wacore::types::jid::sort_dedup_by_user(&mut users);
        let mut devices = self
            .fetch_group_user_devices(&users, crate::cache::Freshness::Refresh)
            .await?;
        let candidates = Self::group_primary_fallback_candidates(&jids, &devices);
        let fallbacks = self.group_primary_fallback_devices(candidates).await;
        devices.extend(fallbacks);
        Ok(devices)
    }

    async fn fetch_group_user_devices(
        &self,
        jids: &[Jid],
        freshness: crate::cache::Freshness,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        if jids.is_empty() {
            return Ok(Vec::new());
        }
        let mut recovery_budget = GroupAdvRecoveryBudget {
            remaining: GROUP_ADV_RECOVERY_LIMIT,
            attempted: std::collections::HashSet::new(),
        };
        let mut pending = None;
        for _ in 0..DEVICE_REFRESH_MAX_ATTEMPTS {
            let generation = self.device_topology.current();
            let authentication_epoch = self.signal_cache.identity_continuity.primary_snapshot();
            let response = self
                .execute_device_list_query(
                    DeviceListSpec::new(
                        pending.take().unwrap_or_else(|| jids.to_vec()),
                        self.generate_request_id(),
                    ),
                    false,
                    None,
                )
                .await?;
            self.recover_group_adv_identities(&response, &mut recovery_budget)
                .await;
            if let Some(devices) = self
                .try_process_group_device_list_response_in_epoch(
                    &response,
                    jids,
                    generation,
                    authentication_epoch,
                    freshness,
                )
                .await?
            {
                return Ok(devices);
            }
            if freshness == crate::cache::Freshness::CachePreferred {
                // A concurrent publication can satisfy the original cache miss.
                // Keep its current records and query only the unresolved accounts.
                let (devices, missing) = self.get_devices_from_registry_batch(jids.to_vec()).await;
                if missing.is_empty() {
                    return Ok(devices);
                }
                pending = Some(missing);
            }
        }
        Err(DeviceSyncErrorKind::GroupRegistryRefreshConflict.into())
    }

    /// Recover rotated contacts individually before the group topology CAS.
    /// A successful recovery invalidates the old batch generation; failures
    /// leave that contact's old record available while valid peers still apply.
    async fn recover_group_adv_identities(
        &self,
        response: &DeviceListResponse,
        budget: &mut GroupAdvRecoveryBudget,
    ) {
        for list in &response.device_lists {
            if list.devices.iter().any(|device| device.is_hosted) {
                continue;
            }
            let Some(bytes) = list.key_index_bytes.as_deref() else {
                continue;
            };
            let identity = {
                let Ok((_sessions, _mapping)) = self
                    .device_list_identity_guards(
                        std::slice::from_ref(&list.user),
                        #[cfg(feature = "metrics")]
                        None,
                    )
                    .await
                else {
                    continue;
                };
                let Ok(Some(identity)) = self.device_list_account_identity(&list.user).await else {
                    continue;
                };
                identity
            };
            if wacore::adv::verify_key_index_list(bytes, &identity).is_some()
                || wacore::adv::decode_key_index_list(bytes).is_none()
            {
                continue;
            }
            let snapshot = self.persistence_manager.get_device_snapshot();
            if snapshot
                .pn
                .iter()
                .chain(snapshot.lid.iter())
                .any(|own| own.is_same_chat_as(&list.user))
                || !budget.take(&list.user)
            {
                continue;
            }
            if let Err(error) = Box::pin(self.fetch_user_devices_with_freshness(
                vec![list.user.clone()],
                crate::cache::Freshness::Refresh,
                None,
            ))
            .await
            {
                let category = if error.is_adv_error() {
                    "signature verification"
                } else {
                    "request or persistence"
                };
                warn!(
                    "Group ADV recovery failed for {} ({category}); retaining previous devices",
                    list.user.observe()
                );
            }
        }
    }

    /// Keep partial group results and omitted members under one topology CAS.
    #[cfg(test)]
    async fn try_process_group_device_list_response(
        &self,
        response: &DeviceListResponse,
        users: &[Jid],
        topology_generation: u64,
    ) -> Result<Option<Vec<Jid>>, DeviceSyncError> {
        self.try_process_group_device_list_response_in_epoch(
            response,
            users,
            topology_generation,
            self.signal_cache.identity_continuity.primary_snapshot(),
            crate::cache::Freshness::CachePreferred,
        )
        .await
    }

    async fn try_process_group_device_list_response_in_epoch(
        &self,
        response: &DeviceListResponse,
        users: &[Jid],
        topology_generation: u64,
        authentication_epoch: Option<u64>,
        freshness: crate::cache::Freshness,
    ) -> Result<Option<Vec<Jid>>, DeviceSyncError> {
        let mode = match freshness {
            crate::cache::Freshness::CachePreferred => DeviceListApplyMode::GroupRefresh,
            crate::cache::Freshness::Refresh => DeviceListApplyMode::StrictGroupRefresh,
        };
        self.apply_device_list_response_in_epoch(
            response,
            mode,
            Some(topology_generation),
            Some(users),
            authentication_epoch,
            None,
        )
        .await
    }

    async fn fetch_user_devices(
        &self,
        jids: Vec<Jid>,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        self.fetch_user_devices_with_freshness(jids, crate::cache::Freshness::CachePreferred, scope)
            .await
    }

    /// Retry one failed ADV identity authoritatively, then rebuild its batch.
    #[inline(never)]
    fn fetch_user_devices_with_freshness<'s>(
        &'s self,
        jids: Vec<Jid>,
        freshness: crate::cache::Freshness,
        scope: Option<&'s DeviceRefreshScope>,
    ) -> wacore::runtime::BoxFuture<'s, Result<Vec<Jid>, DeviceSyncError>> {
        // Cache misses and explicit refreshes reuse one retry/recovery body.
        Box::pin(async move {
            match self.fetch_user_devices_once(jids, freshness, scope).await {
                Ok(devices) => Ok(devices),
                Err(error) => {
                    let failure = error.into_adv_error()?;
                    let user = failure.user.into_non_ad();
                    // Strict refresh bypasses the cached list. Keep the previous
                    // record until verification so normal application can compare
                    // devices/raw_id and clean up removed devices and identity resets.
                    let refreshed = self
                        .fetch_user_devices_once(
                            vec![user.clone()],
                            crate::cache::Freshness::Refresh,
                            scope,
                        )
                        .await;
                    let refreshed = match refreshed {
                        Ok(devices) => devices,
                        Err(error) => {
                            Box::pin(self.recover_ordinary_adv_identity(error, scope)).await?
                        }
                    };
                    if failure.response.device_lists.len() == 1 {
                        return Ok(refreshed);
                    }
                    let response_users = failure
                        .response
                        .device_lists
                        .into_iter()
                        .map(|list| list.user)
                        .collect();
                    let mut devices = self
                        .fetch_user_devices_once(response_users, freshness, scope)
                        .await?;
                    if !self.device_list_contains_user(&devices, &user).await {
                        // Partial replies may omit an unchanged user. Read its
                        // current record, since notifications may have superseded
                        // the targeted refresh while this batch was in flight.
                        let (current, missing) = self
                            .get_devices_from_registry_batch(vec![user.clone()])
                            .await;
                        if scope.is_some_and(|scope| !scope.is_live(self)) {
                            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
                        }
                        if !missing.is_empty() {
                            return Err(DeviceSyncErrorKind::MissingUserAfterRecovery(user).into());
                        }
                        devices.extend(current);
                    }
                    Ok(devices)
                }
            }
        })
    }

    /// A second ordinary failure can mean a missed primary identity rotation.
    /// Authenticate both the fresh primary prekey and the complete refreshed list
    /// before publishing trust. Never use the list's embedded key as an anchor.
    #[cold]
    #[inline(never)]
    fn recover_ordinary_adv_identity<'s>(
        &'s self,
        error: DeviceSyncError,
        scope: Option<&'s DeviceRefreshScope>,
    ) -> wacore::runtime::BoxFuture<'s, Result<Vec<Jid>, DeviceSyncError>> {
        // Group and individual refreshes share the full authenticated recovery
        // state machine, including its network request and owned publication.
        Box::pin(async move {
            let DeviceSyncErrorKind::AdvVerification(failure) = error.kind() else {
                return Err(error);
            };
            if failure.hosted {
                return Err(error);
            }
            if scope.is_some_and(|scope| !scope.is_live(self)) {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            self.ensure_signal_maintenance_context()?;
            let user = &failure.user;
            let snapshot = self.persistence_manager.get_device_snapshot();
            if snapshot
                .pn
                .iter()
                .chain(snapshot.lid.iter())
                .any(|own| own.is_same_chat_as(&wacore::types::jid::adv_account_jid(user)))
            {
                return Err(error);
            }
            let Some(bytes) = failure
                .response
                .device_lists
                .iter()
                .find(|list| list.user == *user)
                .and_then(|list| list.key_index_bytes.as_deref())
            else {
                return Err(error);
            };
            // Malformed input is not evidence of identity rotation.
            if wacore::adv::decode_key_index_list(bytes).is_none() {
                return Err(error);
            }
            let snapshot = self
                .capture_adv_recovery_snapshot(user, &failure.response)
                .await?;
            // The snapshot awaited locks. Recheck before the identity
            // query, fetch it on the bound socket when scoped, and
            // recheck again before accepting the reply. A retirement
            // during either wait fails stale instead of publishing
            // trust from a reply that landed on a replacement
            // connection.
            if scope.is_some_and(|scope| !scope.is_live(self)) {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            let identity = match scope {
                Some(scope) => {
                    let connection = scope.connection_for(self);
                    self.fetch_adv_account_identity_in_scope(user, &connection)
                        .await?
                }
                None => self.fetch_adv_account_identity(user).await?,
            };
            if scope.is_some_and(|scope| !scope.is_live(self)) {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            if wacore::adv::verify_key_index_list(bytes, &identity).is_none() {
                return Err(error);
            }
            let client = self.self_weak.get().and_then(|weak| weak.upgrade()).ok_or(
                DeviceSyncErrorKind::ClientOwnershipUnavailable("ADV recovery"),
            )?;
            let response = failure.response.clone();
            let generation = failure.topology_generation;
            let recovered = RecoveredAccountIdentity {
                user: user.clone(),
                identity,
                snapshot,
            };
            client
                .apply_owned_device_list_response(
                    response,
                    DeviceListApplyMode::StrictRefresh,
                    Some(generation),
                    None,
                    DeviceListAuthentication {
                        prepared: Vec::new(),
                        primary_epoch: failure.authentication_epoch,
                        scope: scope.cloned(),
                    },
                    Some(recovered),
                )
                .await?
                .ok_or_else(|| DeviceSyncErrorKind::DeviceTopologyChangedDuringRecovery.into())
        })
    }

    /// Capture a first response-supplied alias without learning it or trusting
    /// its envelope. All endpoint locks are released before the primary IQ.
    async fn capture_adv_recovery_snapshot(
        &self,
        user: &Jid,
        response: &DeviceListResponse,
    ) -> Result<AdvRecoverySnapshot, DeviceSyncError> {
        let primary_epoch = self.signal_cache.identity_continuity.primary_snapshot();
        let mut proposed = None;
        for mapping in &response.lid_mappings {
            let pn = Jid::pn(mapping.phone_number.as_str());
            let lid = Jid::lid(mapping.lid.as_str());
            let candidate = if pn == *user {
                Some(lid)
            } else if lid == *user {
                Some(pn)
            } else {
                None
            };
            if let Some(candidate) = candidate {
                if proposed
                    .as_ref()
                    .is_some_and(|previous| *previous != candidate)
                {
                    return Err(DeviceSyncErrorKind::AccountAliasChangedDuringRecovery.into());
                }
                proposed = Some(candidate);
            }
        }
        // Only observe relationships here. Release mapping before acquiring any
        // sessions, and reject an occupied candidate without locking its owner.
        let basis = {
            let _mapping = self.lid_pn_cache.lock_mutation().await;
            let observed_alias = self.device_list_identity_alias(user).await;
            if let Some(alias) = &observed_alias
                && (self.device_list_identity_alias(alias).await.as_ref() != Some(user)
                    || proposed.as_ref().is_some_and(|proposed| proposed != alias))
            {
                return Err(DeviceSyncErrorKind::AccountAliasChangedDuringRecovery.into());
            }
            let publication_alias = proposed.or_else(|| observed_alias.clone());
            self.validate_adv_recovery_ownership(user, publication_alias.as_ref())?;
            self.validate_adv_recovery_durable_alias(user, publication_alias.as_ref(), &_mapping)
                .await?;
            validate_recovery_mappings(response, user, publication_alias.as_ref())?;
            if observed_alias.is_none()
                && let Some(alias) = &publication_alias
                && self.device_list_identity_alias(alias).await.is_some()
            {
                return Err(DeviceSyncErrorKind::AccountAliasChangedDuringRecovery.into());
            }
            AdvRecoverySnapshot {
                primary_epoch,
                observed_alias,
                publication_alias,
                identities: Vec::new(),
            }
        };
        let users: Vec<_> = std::iter::once(user.clone())
            .chain(basis.publication_alias.iter().cloned())
            .collect();
        let (_sessions, _mapping) = self
            .device_list_identity_guards_with_recovery(
                &users,
                Some((user, &basis)),
                None,
                #[cfg(feature = "metrics")]
                None,
            )
            .await?;
        self.validate_adv_recovery_ownership(user, basis.publication_alias.as_ref())?;
        self.validate_adv_recovery_durable_alias(user, basis.publication_alias.as_ref(), &_mapping)
            .await?;
        let primary = self.cached_adv_account_identity(user).await?;
        let mut identities = vec![(user.clone(), primary)];
        if let Some(alias) = &basis.publication_alias {
            let previous = self.cached_adv_account_identity(alias).await?;
            let valid = if basis.observed_alias.is_none() {
                previous.is_none() || previous == primary
            } else {
                primary.is_none() || previous.is_none() || primary == previous
            };
            if !valid {
                return Err(DeviceSyncErrorKind::ConflictingPrimaryIdentitiesDuringRecovery.into());
            }
            identities.push((alias.clone(), previous));
        }
        Ok(AdvRecoverySnapshot {
            identities,
            ..basis
        })
    }

    /// Cache eviction is not evidence that a proposed alias has no owner.
    /// Learning owns this same lock from recording through the backend ACK,
    /// so an older detached write cannot finish behind these reads.
    async fn validate_adv_recovery_durable_alias(
        &self,
        user: &Jid,
        alias: Option<&Jid>,
        _mapping: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> Result<(), DeviceSyncError> {
        use wacore_binary::jid::Server;
        let Some(alias) = alias else {
            return Ok(());
        };
        let (phone, lid) = match (user.server, alias.server) {
            (Server::Pn, Server::Lid) => (user, alias),
            (Server::Lid, Server::Pn) => (alias, user),
            _ => return Err(DeviceSyncErrorKind::InvalidRecoveryAliasNamespaces.into()),
        };
        let backend = self.persistence_manager.backend();
        let candidate = backend.get_lid_mapping(&lid.user).await?;
        if let Some(entry) = &candidate
            && (entry.phone_number != phone.user.as_str() || entry.lid != lid.user.as_str())
        {
            return Err(DeviceSyncErrorKind::DurableAccountAliasChangedDuringRecovery.into());
        }
        if let Some(entry) = backend.get_pn_mapping(&phone.user).await? {
            if entry.phone_number != phone.user.as_str() {
                return Err(DeviceSyncErrorKind::DurableAccountAliasChangedDuringRecovery.into());
            }
            if entry.lid != lid.user.as_str() {
                // Historical LIDs are retained. A seconds-resolution tie in
                // get_pn_mapping cannot overrule the live, durably ACKed pair.
                // This exception proves ownership from the candidate's own
                // durable row; cold/cache-only aliases and newer rows still fail.
                let owns_pair = candidate
                    .as_ref()
                    .is_some_and(|row| row.updated_at == entry.updated_at)
                    && self
                        .lid_pn_cache
                        .get_current_lid(&phone.user)
                        .await
                        .as_deref()
                        == Some(lid.user.as_str())
                    && self
                        .lid_pn_cache
                        .get_phone_number(&lid.user)
                        .await
                        .as_deref()
                        == Some(phone.user.as_str())
                    && self.lid_pn_cache.is_persisted(&phone.user, &lid.user).await;
                if !owns_pair {
                    return Err(
                        DeviceSyncErrorKind::DurableAccountAliasChangedDuringRecovery.into(),
                    );
                }
            }
        }
        Ok(())
    }

    fn validate_adv_recovery_ownership(
        &self,
        user: &Jid,
        alias: Option<&Jid>,
    ) -> Result<(), DeviceSyncError> {
        let own = self.persistence_manager.get_device_snapshot();
        if std::iter::once(user).chain(alias).any(|alias| {
            own.pn
                .iter()
                .chain(own.lid.iter())
                .any(|jid| jid.is_same_chat_as(alias))
        }) {
            return Err(DeviceSyncErrorKind::CannotReplaceOwnPrimaryThroughAlias.into());
        }
        Ok(())
    }

    /// Send one device-list IQ, scoped or unscoped, partial or complete.
    /// Cold and shared so the streaming executor state machine and its
    /// drop glue exist once for these query shapes instead of at every
    /// call site in the fetch branches.
    #[inline(never)]
    async fn execute_device_list_query(
        &self,
        spec: DeviceListSpec,
        require_complete: bool,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<DeviceListResponse, IqError> {
        let connection = scope.map(|scope| scope.connection_for(self));
        if require_complete {
            self.execute_streaming_scoped(spec.require_complete_response(), connection.as_ref())
                .await
        } else {
            self.execute_streaming_scoped(spec, connection.as_ref())
                .await
        }
    }

    /// Fetch and verify a device list without starting ADV recovery recursively.
    #[inline(never)]
    fn fetch_user_devices_once<'s>(
        &'s self,
        mut jids: Vec<Jid>,
        freshness: crate::cache::Freshness,
        scope: Option<&'s DeviceRefreshScope>,
    ) -> wacore::runtime::BoxFuture<'s, Result<Vec<Jid>, DeviceSyncError>> {
        // Initial lookup, targeted refresh and batch rebuild all poll the same
        // query/application implementation instead of embedding three copies.
        Box::pin(async move {
            if jids.is_empty() {
                return Ok(Vec::new());
            }
            if freshness == crate::cache::Freshness::CachePreferred {
                if scope.is_some_and(|scope| !scope.is_live(self)) {
                    return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
                }
                // A scoped reply publishes only if no newer commit touched
                // these users since the query. Capture the stamp before
                // the IQ, as the refresh branch does; unscoped callers
                // keep the previous unstamped application.
                let topology_generation = scope.map(|_| self.device_topology.current());
                let sid = self.generate_request_id();
                let authentication_epoch = self.signal_cache.identity_continuity.primary_snapshot();
                let response = self
                    .execute_device_list_query(DeviceListSpec::new(jids, sid), false, scope)
                    .await?;
                if scope.is_some_and(|scope| !scope.is_live(self)) {
                    return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
                }
                return self
                    .process_device_list_response_in_epoch(
                        &response,
                        freshness,
                        topology_generation,
                        authentication_epoch,
                        scope,
                    )
                    .await;
            }

            for attempt in 0..DEVICE_REFRESH_MAX_ATTEMPTS {
                if scope.is_some_and(|scope| !scope.is_live(self)) {
                    return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
                }
                let topology_generation = self.device_topology.current();
                let sid = self.generate_request_id();
                let authentication_epoch = self.signal_cache.identity_continuity.primary_snapshot();
                let response = self
                    .execute_device_list_query(DeviceListSpec::new(jids, sid), true, scope)
                    .await?;
                if scope.is_some_and(|scope| !scope.is_live(self)) {
                    return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
                }

                if let Some(devices) = self
                    .try_process_refreshed_device_list_response_in_epoch(
                        &response,
                        freshness,
                        topology_generation,
                        authentication_epoch,
                        scope,
                    )
                    .await?
                {
                    return Ok(devices);
                }

                if attempt + 1 == DEVICE_REFRESH_MAX_ATTEMPTS {
                    return Err(DeviceSyncErrorKind::AuthoritativeRefreshConflict.into());
                }

                // The complete response contains every requested identity. Move its
                // canonical JIDs into the next attempt only on this rare race path;
                // the ordinary refresh performs no duplicate query-vector clone.
                jids = response
                    .device_lists
                    .into_iter()
                    .map(|user| user.user)
                    .collect();
            }

            unreachable!("bounded device refresh loop always returns")
        })
    }

    async fn learn_device_list_mappings_guarded(
        &self,
        response: &DeviceListResponse,
        guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> Result<(), DeviceSyncError> {
        // Learn LID↔PN mappings via the same batched, guarded learner routing_info
        // uses (one detached transaction, skipping already-durable pairs), so
        // per-mapping DB writes stay off the send's critical path. Client
        // construction always installs `self_weak`; failing the impossible
        // upgrade keeps mapping and registry publication atomic.
        //
        // Ordering: the old per-mapping path AWAITED migrate_signal_sessions_on_lid_discovery.
        // Detaching it can let a standalone usync (sync_own_device_list /
        // flush_pending_device_sync) that is the FIRST learner of a LID for a
        // contact with prior PN Signal state encrypt before the PN-wins migration
        // runs — but the per-address session_lock_for both take is the real
        // barrier (they can't interleave). The group-send path is unchanged:
        // routing_info already learns these same pairs detached upstream.
        if response.lid_mappings.is_empty() {
            return Ok(());
        }
        let client = self.self_weak.get().and_then(|weak| weak.upgrade()).ok_or(
            DeviceSyncErrorKind::ClientOwnershipUnavailable("device sync"),
        )?;
        let mappings: Vec<(String, String)> = response
            .lid_mappings
            .iter()
            .map(|mapping| (mapping.lid.to_string(), mapping.phone_number.to_string()))
            .collect();
        client
            .learn_lid_pn_mappings_batch_guarded(
                mappings,
                crate::lid_pn_cache::LearningSource::Usync,
                false,
                guard,
            )
            .await?;
        Ok(())
    }

    /// Apply a usync device-list response to the registry: persist LID mappings,
    /// rebuild each returned user's `DeviceListRecord` (preserving key indices and
    /// handling raw_id identity changes), and batch-write them. Returns the
    /// resolved device JIDs for the users present in the response.
    ///
    /// Users the server OMITS — unchanged ones, when we sent a `device_hash` — are
    /// simply absent here, so their cached records are left untouched (the
    /// merge-safe behavior the `device_hash` optimization depends on).
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.usync.process_device_list", level = "debug", skip_all, fields(users = response.device_lists.len())))]
    #[cfg(test)]
    async fn process_device_list_response(
        &self,
        response: &DeviceListResponse,
        freshness: crate::cache::Freshness,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        self.process_device_list_response_in_epoch(
            response,
            freshness,
            None,
            self.signal_cache.identity_continuity.primary_snapshot(),
            None,
        )
        .await
    }

    async fn process_device_list_response_in_epoch(
        &self,
        response: &DeviceListResponse,
        freshness: crate::cache::Freshness,
        topology_generation: Option<u64>,
        authentication_epoch: Option<u64>,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        self.apply_device_list_response_in_epoch(
            response,
            freshness.into(),
            topology_generation,
            None,
            authentication_epoch,
            scope,
        )
        .await
        .and_then(|devices| devices.ok_or_else(|| DeviceSyncErrorKind::StaleDeviceResponse.into()))
    }

    /// Apply an authoritative result only if its queried topology is still current.
    #[cfg(test)]
    async fn try_process_refreshed_device_list_response(
        &self,
        response: &DeviceListResponse,
        freshness: crate::cache::Freshness,
        topology_generation: u64,
    ) -> Result<Option<Vec<Jid>>, DeviceSyncError> {
        self.try_process_refreshed_device_list_response_in_epoch(
            response,
            freshness,
            topology_generation,
            self.signal_cache.identity_continuity.primary_snapshot(),
            None,
        )
        .await
    }

    async fn try_process_refreshed_device_list_response_in_epoch(
        &self,
        response: &DeviceListResponse,
        freshness: crate::cache::Freshness,
        topology_generation: u64,
        authentication_epoch: Option<u64>,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<Option<Vec<Jid>>, DeviceSyncError> {
        self.apply_device_list_response_in_epoch(
            response,
            freshness.into(),
            Some(topology_generation),
            None,
            authentication_epoch,
            scope,
        )
        .await
    }

    /// Finish hosted trust changes even if the requesting send is cancelled.
    /// Workers retain their guards and writes through ACK. Ordinary responses
    /// carry hook admission explicitly across their owned-task boundary.
    #[inline(never)]
    #[cfg(test)]
    fn apply_device_list_response<'a>(
        &'a self,
        response: &'a DeviceListResponse,
        mode: DeviceListApplyMode,
        topology_generation: Option<u64>,
        group_users: Option<&'a [Jid]>,
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<Vec<Jid>>, DeviceSyncError>> {
        self.apply_device_list_response_in_epoch(
            response,
            mode,
            topology_generation,
            group_users,
            self.signal_cache.identity_continuity.primary_snapshot(),
            None,
        )
    }

    /// The token belongs to the request, including when continuity was unavailable.
    #[inline(never)]
    fn apply_device_list_response_in_epoch<'a>(
        &'a self,
        response: &'a DeviceListResponse,
        mode: DeviceListApplyMode,
        topology_generation: Option<u64>,
        group_users: Option<&'a [Jid]>,
        authentication_epoch: Option<u64>,
        scope: Option<&'a DeviceRefreshScope>,
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<Vec<Jid>>, DeviceSyncError>> {
        // Share admission and hosted-worker dispatch across strict, cached and
        // group response callers, just as the guarded publication body is shared.
        Box::pin(async move {
            let prepared = DeviceListAuthentication {
                // Boxed: identity preparation is a large cold state
                // machine; embedding it inflates every apply future.
                prepared: Box::pin(self.prepare_device_list_identities(response, mode, scope))
                    .await?,
                primary_epoch: authentication_epoch,
                scope: scope.cloned(),
            };
            let client = self.self_weak.get().and_then(|weak| weak.upgrade()).ok_or(
                DeviceSyncErrorKind::ClientOwnershipUnavailable("device sync"),
            )?;
            if !response
                .device_lists
                .iter()
                .any(|list| list.devices.iter().any(|device| device.is_hosted))
            {
                // Poll-scoped durability-hook restrictions do not follow a
                // spawned task. Carry admission explicitly across that boundary.
                let admission = self.ensure_signal_maintenance_context();
                return client
                    .apply_owned_ordinary_device_list_response(
                        response.clone(),
                        mode,
                        topology_generation,
                        group_users.map(<[Jid]>::to_vec),
                        prepared,
                        admission,
                    )
                    .await;
            }
            self.ensure_signal_maintenance_context()?;
            client
                .apply_owned_device_list_response(
                    response.clone(),
                    mode,
                    topology_generation,
                    group_users.map(<[Jid]>::to_vec),
                    prepared,
                    None,
                )
                .await
        })
    }

    /// Preserve metadata-only admission in hooks that already own the drain
    /// permit. Destructive planning still requires the caller's admission proof.
    #[inline(never)]
    fn apply_ordinary_device_list_response<'a>(
        self: &'a std::sync::Arc<Self>,
        response: &'a DeviceListResponse,
        mode: DeviceListApplyMode,
        topology_generation: Option<u64>,
        group_users: Option<&'a [Jid]>,
        identities: DeviceListIdentityContext<'a>,
        admission: Result<(), crate::client::SignalMaintenanceError>,
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<Vec<Jid>>, DeviceSyncError>> {
        Box::pin(async move {
            let mapping_has_history = self
                .device_mapping_has_registry_history(&response.lid_mappings)
                .await;
            if !mapping_has_history {
                let result = self
                    .apply_device_list_response_inner(
                        response,
                        mode,
                        topology_generation,
                        group_users,
                        identities,
                        None,
                    )
                    .await;
                if !matches!(&result, Err(error) if error.is_maintenance_required()) {
                    return result;
                }
            }
            admission?;
            let maintenance = self.begin_signal_maintenance().await?;
            self.apply_device_list_response_inner(
                response,
                mode,
                topology_generation,
                group_users,
                identities,
                Some(&maintenance),
            )
            .await
        })
    }

    /// Ordinary responses own their in-flight store write even when the
    /// initiating hook/send is cancelled. They do not inherit hosted admission.
    #[inline(never)]
    fn apply_owned_ordinary_device_list_response(
        self: std::sync::Arc<Self>,
        response: DeviceListResponse,
        mode: DeviceListApplyMode,
        topology_generation: Option<u64>,
        group_users: Option<Vec<Jid>>,
        prepared: DeviceListAuthentication,
        admission: Result<(), crate::client::SignalMaintenanceError>,
    ) -> wacore::runtime::BoxFuture<'static, Result<Option<Vec<Jid>>, DeviceSyncError>> {
        Box::pin(async move {
            let (mut send, receive) = futures::channel::oneshot::channel();
            let runtime = self.runtime.clone();
            runtime.spawn_detached(Box::pin(async move {
                let started = std::sync::atomic::AtomicBool::new(false);
                let result = {
                    // This branch has neither hosted lists nor a recovered
                    // identity, so it cannot enter account-key replacement.
                    let future = self.apply_ordinary_device_list_response(
                        &response,
                        mode,
                        topology_generation,
                        group_users.as_deref(),
                        DeviceListIdentityContext {
                            prepared: &prepared.prepared,
                            recovered: None,
                            publication_started: Some(&started),
                            refresh_scope: prepared.scope.as_ref(),
                            authentication_epoch: prepared.primary_epoch,
                            reactions: None,
                        },
                        admission,
                    );
                    futures::pin_mut!(future);
                    futures::future::poll_fn(|cx| {
                        // Before registry admission there is no publication
                        // effect to retain. Cancellation must release partial
                        // Session/Map guards even if Registry remains blocked.
                        if !started.load(std::sync::atomic::Ordering::Acquire)
                            && send.poll_canceled(cx).is_ready()
                        {
                            return std::task::Poll::Ready(None);
                        }
                        future.as_mut().poll(cx).map(Some)
                    })
                    .await
                };
                let Some(result) = result else {
                    return;
                };
                if let Err(Err(error)) = send.send(result) {
                    warn!("Owned ordinary device sync failed after caller cancellation: {error}");
                }
            }));
            receive
                .await
                .map_err(|_| DeviceSyncErrorKind::OwnedOrdinaryWorkerStopped)?
        })
    }

    /// Share cancellation-safe publication for hosted lists and ordinary
    /// recovery. The worker owns admission, account fences and all input data.
    #[inline(never)]
    fn apply_owned_device_list_response(
        self: std::sync::Arc<Self>,
        response: DeviceListResponse,
        mode: DeviceListApplyMode,
        topology_generation: Option<u64>,
        group_users: Option<Vec<Jid>>,
        prepared: DeviceListAuthentication,
        recovered: Option<RecoveredAccountIdentity>,
    ) -> wacore::runtime::BoxFuture<'static, Result<Option<Vec<Jid>>, DeviceSyncError>> {
        Box::pin(async move {
            self.ensure_signal_maintenance_context()?;
            let (send, receive) = futures::channel::oneshot::channel();
            let runtime = self.runtime.clone();
            runtime.spawn_detached(Box::pin(async move {
                let reactions = AdvIdentityReactions::default();
                let result = async {
                    for attempt in 0..DEVICE_REFRESH_MAX_ATTEMPTS {
                        let result = async {
                            self.apply_device_list_response_inner(
                                &response,
                                mode,
                                topology_generation,
                                group_users.as_deref(),
                                DeviceListIdentityContext {
                                    prepared: &prepared.prepared,
                                    recovered: recovered.as_ref(),
                                    publication_started: None,
                                    refresh_scope: prepared.scope.as_ref(),
                                    authentication_epoch: prepared.primary_epoch,
                                    reactions: Some(&reactions),
                                },
                                None,
                            )
                            .await
                        }
                        .await;
                        if matches!(&result, Err(error) if error.is_ownership_busy())
                            && attempt + 1 < DEVICE_REFRESH_MAX_ATTEMPTS
                        {
                            // The complete attempt, including maintenance and
                            // topology guards, has returned. Never wait for a
                            // host modifier while retaining its mapping locks.
                            drop(self.persistence_manager.lock_device_ownership().await);
                            continue;
                        }
                        return result;
                    }
                    unreachable!("bounded device publication loop always returns")
                }
                .await;
                reactions.dispatch(&self);
                if let Err(Err(error)) = send.send(result) {
                    warn!("Owned ADV device sync failed after caller cancellation: {error}");
                }
            }));
            receive
                .await
                .map_err(|_| DeviceSyncErrorKind::OwnedAdvWorkerStopped)?
        })
    }

    /// Hold mapping and topology guards through CAS, cleanup and publication.
    /// Share one boxed state machine between ordinary and owned hosted callers.
    #[inline(never)]
    /// Plan under account locks, evict outside them, then revalidate and commit
    /// in the owned worker so cancellation cannot abandon a host write.
    fn apply_device_list_response_inner<'a>(
        self: &'a std::sync::Arc<Self>,
        response: &'a DeviceListResponse,
        mode: DeviceListApplyMode,
        topology_generation: Option<u64>,
        group_users: Option<&'a [Jid]>,
        identities: DeviceListIdentityContext<'a>,
        borrowed_maintenance: Option<&'a SignalMaintenance<'a>>,
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<Vec<Jid>>, DeviceSyncError>> {
        Box::pin(async move {
            // A scoped refresh that retired before publication must not
            // start writes. The under-guard recheck below is the last
            // gate before publication_started; this entry check keeps a
            // stale detached worker from taking maintenance or identity
            // locks at all.
            if let Some(scope) = identities.refresh_scope
                && !scope.is_live(self)
            {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            let recovered_identity = identities.recovered;
            let mut owned_maintenance = if identities.reactions.is_some() {
                if borrowed_maintenance.is_some() {
                    return Err(DeviceSyncErrorKind::AdvPublicationMustOwnMaintenanceScope.into());
                }
                Some(self.begin_signal_maintenance().await?)
            } else {
                None
            };
            let maintenance = owned_maintenance.as_ref().or(borrowed_maintenance);
            if let Some(maintenance) = maintenance {
                maintenance.ensure_current()?;
            }
            // Serialize both mutation classes across the CAS and publication. The
            // response's own mappings are deliberately learned only after the CAS.
            let mut users: Vec<_> = response
                .device_lists
                .iter()
                .map(|list| list.user.with_device(0))
                .collect();
            for mapping in &response.lid_mappings {
                // Recovery must reject a response-restored alias outside its
                // captured identity set before waiting on that alias's mutex.
                if recovered_identity.is_some_and(|recovered| {
                    recovered.user == Jid::pn(mapping.phone_number.as_str())
                        || recovered.user == Jid::lid(mapping.lid.as_str())
                }) {
                    continue;
                }
                users.push(Jid::pn(mapping.phone_number.as_str()));
                users.push(Jid::lid(mapping.lid.as_str()));
            }
            if let Some(recovered) = recovered_identity {
                users.extend(
                    recovered
                        .snapshot
                        .identities
                        .iter()
                        .map(|(jid, _)| jid.with_device(0)),
                );
            }
            let (mut session_guards, mut mapping_guard) = self
                .device_list_identity_guards_with_recovery(
                    &users,
                    recovered_identity.map(|recovered| (&recovered.user, &recovered.snapshot)),
                    None,
                    #[cfg(feature = "metrics")]
                    None,
                )
                .await?;
            if let Some(recovered) = recovered_identity {
                self.validate_adv_recovery_publication(response, recovered, &mapping_guard)
                    .await?;
            }
            let mut registry_guard = self.device_topology.lock_registry().await;
            if let Some(scope) = identities.refresh_scope
                && !scope.is_live(self)
            {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            if let Some(started) = identities.publication_started {
                // Mapping and registry publication can initiate host writes.
                // Retain ordering through every ACK despite cancellation.
                started.store(true, std::sync::atomic::Ordering::Release);
            }
            let mut filtered_response: Option<DeviceListResponse> = None;
            let mut filtered_prepared: Option<PreparedDeviceListIdentities> = None;
            let mut dropped_group_users: Vec<Jid> = Vec::new();
            if let Some(generation) = topology_generation {
                if mode.is_group() {
                    // Fast path first: on the uncontended path the current
                    // generation still equals the request stamp, so neither
                    // the per-unit partition nor any per-member index is
                    // built. A changed generation only earns the aggregate
                    // check, which still publishes the whole batch when
                    // every change missed this response (and its known
                    // aliases). Per-unit state is built only for a batch a
                    // change provably touched.
                    if self.device_topology.current() != generation {
                        let mut probe_users: Vec<&str> = response
                            .device_lists
                            .iter()
                            .map(|list| list.user.user.as_str())
                            .chain(response.lid_mappings.iter().flat_map(|mapping| {
                                [mapping.phone_number.as_str(), mapping.lid.as_str()]
                            }))
                            .collect();
                        probe_users.sort_unstable();
                        probe_users.dedup();
                        // Probe both directions rather than trusting each
                        // identifier's namespace, matching the memo member
                        // walk: a mapping missed here is a touch the
                        // aggregate check could not prove unrelated.
                        let mut known_edges: Vec<(String, String)> = Vec::new();
                        let mut aggregate = crate::client::member_index::MemberIndex::builder(
                            probe_users.len() * 2,
                        );
                        for user in &probe_users {
                            aggregate.insert(user);
                        }
                        for user in &probe_users {
                            if let Some(phone) =
                                self.lid_pn_cache.get_phone_number_compact(user).await
                            {
                                aggregate.insert(&phone);
                                known_edges.push(((*user).to_string(), phone.to_string()));
                            }
                            if let Some(lid) = self.lid_pn_cache.get_current_lid(user).await {
                                aggregate.insert(&lid);
                                known_edges.push(((*user).to_string(), lid.to_string()));
                            }
                        }
                        if !self
                            .device_topology
                            .unchanged_for(generation, &aggregate.build())
                        {
                            // A topology touch does not date any surviving
                            // cache entry. Refresh must retry the query.
                            if mode == DeviceListApplyMode::StrictGroupRefresh {
                                return Ok(None);
                            }
                            let units = device_response_units(response, &known_edges);
                            let candidates: Vec<_> = units
                                .iter()
                                .map(|unit| {
                                    crate::client::member_index::MemberIndex::from_users(
                                        unit.iter().copied(),
                                    )
                                })
                                .collect();
                            let Some(touched) =
                                self.device_topology.touched_since(generation, &candidates)
                            else {
                                return Ok(None);
                            };
                            if !touched.is_empty() && touched.iter().all(|&is_touched| is_touched) {
                                return Ok(None);
                            }
                            if touched.iter().any(|&is_touched| is_touched) {
                                let dropped: std::collections::HashSet<&str> = units
                                    .iter()
                                    .zip(&touched)
                                    .filter(|(_, is_touched)| **is_touched)
                                    .flat_map(|(unit, _)| unit.iter().copied())
                                    .collect();
                                if let Some(users) = group_users {
                                    dropped_group_users = users
                                        .iter()
                                        .filter(|user| dropped.contains(user.user.as_str()))
                                        .cloned()
                                        .collect();
                                }
                                let mut filtered = response.clone();
                                filtered
                                    .device_lists
                                    .retain(|list| !dropped.contains(list.user.user.as_str()));
                                filtered.lid_mappings.retain(|mapping| {
                                    !dropped.contains(mapping.phone_number.as_str())
                                        && !dropped.contains(mapping.lid.as_str())
                                });
                                debug!(
                                    "group device-list refresh publishing {} of {} lists after a concurrent change",
                                    filtered.device_lists.len(),
                                    response.device_lists.len()
                                );
                                filtered_prepared = Some(
                                    identities
                                        .prepared
                                        .iter()
                                        .filter(|(user, _)| !dropped.contains(user.user.as_str()))
                                        .cloned()
                                        .collect(),
                                );
                                filtered_response = Some(filtered);
                            }
                        }
                    }
                } else if !self
                    .device_topology
                    .unchanged_for(generation, &device_response_users(response))
                {
                    return Ok(None);
                }
            }
            let identities = if let Some(prepared) = filtered_prepared.as_deref() {
                DeviceListIdentityContext {
                    prepared,
                    ..identities
                }
            } else {
                identities
            };
            let response = filtered_response
                .as_ref()
                .map_or(response, |filtered| filtered);
            let staged = if response.lid_mappings.is_empty()
                && !response
                    .device_lists
                    .iter()
                    .any(|list| list.devices.iter().any(|device| device.is_hosted))
            {
                None
            } else {
                Some(
                    Box::pin(self.stage_device_list_identities(
                        response,
                        mode,
                        &identities,
                        &mapping_guard,
                        &registry_guard,
                        maintenance.is_none(),
                    ))
                    .await?,
                )
            };
            let response = staged.as_ref().map_or(response, |staged| &staged.response);
            if let Some(recovered) = recovered_identity {
                recovered
                    .snapshot
                    .validate_primary_epoch(&self.signal_cache.identity_continuity)?;
            }
            // Staging above awaited alias and identity reads. Learning
            // the response mappings is the first mutation after that
            // planning, so the full origin is revalidated here too.
            if let Some(scope) = identities.refresh_scope
                && !scope.is_live(self)
            {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            self.learn_device_list_mappings_guarded(response, &mapping_guard)
                .await?;
            if let Some(recovered) = recovered_identity {
                recovered
                    .snapshot
                    .validate_primary_epoch(&self.signal_cache.identity_continuity)?;
            }
            let mut rejected = Vec::new();
            for (user, identity) in identities.prepared {
                if let PreparedAccountIdentity::Trusted(identity) = identity {
                    match self.device_list_account_identity(user).await {
                        Ok(current) if current == Some(*identity) => continue,
                        Err(error)
                            if !mode.is_group()
                                || !matches!(&error, DeviceListIdentityError::Conflict(_)) =>
                        {
                            return Err(error.into());
                        }
                        _ => {}
                    }
                }
                if !mode.is_group() {
                    return Err(DeviceSyncErrorKind::PrimaryIdentityChangedDuringPreparation.into());
                }
                rejected.push(user);
            }
            // Rejected group contacts retain their old fanout. Never let a
            // later read turn a rejected preparation into newly accepted trust.
            let accepted = if rejected.is_empty() {
                std::borrow::Cow::Borrowed(response)
            } else {
                let mut accepted = response.clone();
                accepted
                    .device_lists
                    .retain(|list| !rejected.contains(&&list.user));
                std::borrow::Cow::Owned(accepted)
            };
            let proofs = staged.as_ref().map(|staged| {
                staged
                    .response
                    .device_lists
                    .iter()
                    .zip(&staged.proofs)
                    .filter(|(list, _)| !rejected.contains(&&list.user))
                    .map(|(_, proof)| proof.clone())
                    .collect::<Vec<_>>()
            });
            let plan = Box::pin(self.plan_device_list_response_guarded(
                &accepted,
                mode,
                &registry_guard,
                identities,
                maintenance,
                proofs.as_deref(),
            ))
            .await?;
            let mut eviction_keys = Vec::new();
            for update in plan
                .identity_updates
                .iter()
                .filter(|update| update.changes_trust())
            {
                eviction_keys.extend(self.device_registry_lookup_keys(&update.user.user).await);
            }
            eviction_keys.sort_unstable();
            eviction_keys.dedup();
            if !eviction_keys.is_empty() {
                if owned_maintenance.is_none() {
                    return Err(DeviceSyncErrorKind::AdvEvictionMissingMaintenanceScope.into());
                }
                let maintenance_generation = maintenance
                    .ok_or(DeviceListMaintenanceRequired)?
                    .generation();
                let mut aliases = Vec::with_capacity(users.len());
                for user in &users {
                    aliases.push(self.device_list_identity_alias(user).await);
                }
                // A durable fallback can refill the local cache while the host
                // delete callback runs. Retry only after all continuity checks
                // pass, with a fixed bound so a persistently refilling store
                // cannot keep publication alive indefinitely.
                for eviction_attempt in 0..3 {
                    // Planning and the eviction-key lookups above awaited;
                    // a scope that retired meanwhile must not start an
                    // eviction. Completion recording below still runs for
                    // an eviction an earlier attempt already admitted.
                    if let Some(scope) = identities.refresh_scope
                        && !scope.is_live(self)
                    {
                        return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
                    }
                    // Invalidate memos even when the selected L1 row was ahead of
                    // durable storage. Keep that row in the plan for later cleanup.
                    self.device_topology
                        .record_registry(&registry_guard, eviction_keys.iter().map(String::as_str));
                    let generation = self.device_topology.current();
                    drop(registry_guard);
                    drop(mapping_guard);
                    drop(session_guards);
                    drop(owned_maintenance.take());
                    let mut eviction_result = Ok(());
                    for key in &eviction_keys {
                        if let Err(error) = self
                            .device_registry_cache
                            .evict_before_identity_update(key)
                            .await
                        {
                            eviction_result = Err(error);
                            break;
                        }
                    }
                    let eviction_guard = self.device_topology.lock_registry().await;
                    let unchanged_during_eviction = self
                        .device_topology
                        .unchanged_for(generation, &device_response_users(response));
                    // Record completion even on deletion or maintenance failure.
                    // A memo created during the unlocked callback must recompute.
                    self.device_topology
                        .record_registry(&eviction_guard, eviction_keys.iter().map(String::as_str));
                    let generation = self.device_topology.current();
                    drop(eviction_guard);
                    eviction_result?;
                    owned_maintenance = Some(self.begin_signal_maintenance().await?);
                    let guards = self
                        .device_list_identity_guards_with_recovery(
                            &users,
                            None,
                            Some(&aliases),
                            #[cfg(feature = "metrics")]
                            None,
                        )
                        .await;
                    if mode == DeviceListApplyMode::StrictRefresh
                        && matches!(&guards, Err(error) if error.is_eviction_alias_changed())
                    {
                        return Ok(None);
                    }
                    (session_guards, mapping_guard) = guards?;
                    registry_guard = self.device_topology.lock_registry().await;
                    if let Some(scope) = identities.refresh_scope
                        && !scope.is_live(self)
                    {
                        return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
                    }
                    let mut unchanged = owned_maintenance
                        .as_ref()
                        .is_some_and(|scope| scope.generation() == maintenance_generation)
                        && unchanged_during_eviction
                        && self
                            .device_topology
                            .unchanged_for(generation, &device_response_users(response));
                    for (user, alias) in users.iter().zip(&aliases) {
                        unchanged &= self.device_list_identity_alias(user).await == *alias;
                    }
                    for update in &plan.identity_updates {
                        for (address, expected) in &update.identities {
                            unchanged &= self
                                .signal_cache
                                .get_identity(address, self.persistence_manager.backend_ref())
                                .await?
                                .as_deref()
                                == expected.as_ref().map(|key| key.as_slice());
                        }
                    }
                    for (user, prepared) in identities.prepared {
                        if let PreparedAccountIdentity::Trusted(expected) = prepared {
                            unchanged &=
                                self.device_list_account_identity(user).await? == Some(*expected);
                        }
                    }
                    if !unchanged {
                        if mode == DeviceListApplyMode::StrictRefresh {
                            return Ok(None);
                        }
                        return Err(
                            DeviceSyncErrorKind::DeviceListStateChangedDuringEviction.into()
                        );
                    }
                    if let Some(recovered) = recovered_identity {
                        self.validate_adv_recovery_state(recovered, &mapping_guard)
                            .await?;
                    }
                    let mut absent = true;
                    for key in &eviction_keys {
                        if !self
                            .device_registry_cache
                            .is_absent_after_eviction(key)
                            .await?
                        {
                            if self.device_registry_cache.get(key).await.is_none() {
                                return Err(
                                    DeviceSyncErrorKind::UnreadableRegistryAfterEviction.into()
                                );
                            }
                            absent = false;
                        }
                    }
                    if absent {
                        break;
                    }
                    if eviction_attempt >= 2 {
                        return Err(
                            DeviceSyncErrorKind::DeviceRegistryRefilledDuringEviction.into()
                        );
                    }
                }
            }
            let maintenance = owned_maintenance.as_ref().or(borrowed_maintenance);
            let devices = Box::pin(self.commit_device_list_plan(
                plan,
                &registry_guard,
                identities,
                maintenance,
            ))
            .await?;
            drop(session_guards);
            if let Some(users) = group_users {
                // Include omitted group users under the same publication guards.
                let (devices, missing) = self
                    .get_devices_from_registry_batch_guarded(users.to_vec(), &registry_guard)
                    .await;
                // For cache-preferred calls, retry only accounts whose
                // response we dropped and whose cache cannot answer.
                if dropped_group_users.iter().any(|dropped| {
                    missing.iter().any(|absent| {
                        absent.user == dropped.user && absent.server == dropped.server
                    })
                }) {
                    debug!(
                        "group device-list refresh retrying after a dropped member stayed absent"
                    );
                    return Ok(None);
                }
                Ok(Some(devices))
            } else {
                Ok(Some(devices))
            }
        })
    }

    /// Revalidate every recovery before mappings or cleanup, including replies
    /// without mappings, which do not need prospective graph staging.
    async fn validate_adv_recovery_publication(
        &self,
        response: &DeviceListResponse,
        recovered: &RecoveredAccountIdentity,
        mapping_guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> Result<(), DeviceSyncError> {
        self.validate_adv_recovery_state(recovered, mapping_guard)
            .await?;
        let expected = recovered.snapshot.observed_alias.as_ref();
        if self
            .device_list_identity_alias(&recovered.user)
            .await
            .as_ref()
            != expected
        {
            return Err(DeviceSyncErrorKind::AccountAliasChangedDuringRecovery.into());
        }
        if expected.is_none()
            && let Some(alias) = &recovered.snapshot.publication_alias
            && self.device_list_identity_alias(alias).await.is_some()
        {
            return Err(DeviceSyncErrorKind::AccountAliasChangedDuringRecovery.into());
        }
        validate_recovery_mappings(
            response,
            &recovered.user,
            recovered.snapshot.publication_alias.as_ref(),
        )
    }

    /// Check original primary continuity and current cached/durable ownership
    /// after an unlocked callback, without replaying pre-learning alias checks.
    async fn validate_adv_recovery_state(
        &self,
        recovered: &RecoveredAccountIdentity,
        mapping_guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
    ) -> Result<(), DeviceSyncError> {
        recovered
            .snapshot
            .validate_primary_epoch(&self.signal_cache.identity_continuity)?;
        self.validate_adv_recovery_ownership(
            &recovered.user,
            recovered.snapshot.publication_alias.as_ref(),
        )?;
        self.validate_adv_recovery_durable_alias(
            &recovered.user,
            recovered.snapshot.publication_alias.as_ref(),
            mapping_guard,
        )
        .await?;
        for (jid, previous) in &recovered.snapshot.identities {
            if self.cached_adv_account_identity(jid).await? != *previous {
                return Err(DeviceSyncErrorKind::PrimaryIdentityChangedDuringRecovery.into());
            }
        }
        Ok(())
    }

    /// Validate the prospective account graph before publishing mappings or
    /// scheduling migration. Rejection is monotonic across a batch: removing a
    /// bad list must also remove the binding that could redirect its old fanout.
    async fn stage_device_list_identities(
        &self,
        response: &DeviceListResponse,
        mode: DeviceListApplyMode,
        identities: &DeviceListIdentityContext<'_>,
        _mapping_guard: &crate::lid_pn_cache::LidPnMutationGuard<'_>,
        registry_guard: &crate::client::device_topology::DeviceRegistryMutationGuard<'_>,
        metadata_only: bool,
    ) -> Result<StagedDeviceLists, DeviceSyncError> {
        use std::collections::HashMap;
        let mut accounts = StagedAccounts::default();
        for list in &response.device_lists {
            accounts.track(&list.user.with_device(0));
        }
        let mut proposed = HashMap::new();
        let mut edges = Vec::new();
        for mapping in &response.lid_mappings {
            let pn = Jid::pn(mapping.phone_number.as_str());
            let lid = Jid::lid(mapping.lid.as_str());
            // A cold cache is not proof that this LID is unowned. Historical
            // LIDs for this PN remain allowed; another durable PN owner does not.
            if let Some(owner) = self
                .persistence_manager
                .backend_ref()
                .get_lid_mapping(&lid.user)
                .await?
                && (owner.lid != lid.user.as_str() || owner.phone_number != pn.user.as_str())
            {
                accounts.reject(&pn);
                accounts.reject(&lid);
            }
            accounts.track(&pn);
            accounts.track(&lid);
            edges.push((pn.clone(), lid.clone()));
            for (user, alias) in [(pn.clone(), lid.clone()), (lid, pn)] {
                if let Some(previous) = proposed.insert(user.clone(), alias.clone())
                    && previous != alias
                {
                    for rejected in [user, alias, previous] {
                        accounts.reject(&rejected);
                    }
                }
            }
        }
        let mut current = HashMap::new();
        let initial_users: Vec<_> = accounts.rows.iter().map(|row| row.user.clone()).collect();
        for user in initial_users {
            if let Some(alias) = self.device_list_identity_alias(&user).await {
                if self.device_list_identity_alias(&alias).await.as_ref() == Some(&user) {
                    edges.push((user.clone(), alias.clone()));
                    current.insert(alias.clone(), user.clone());
                }
                accounts.track(&alias);
                current.insert(user, alias);
            }
        }
        for row in &mut accounts.rows {
            row.identity = self.cached_adv_account_identity(&row.user).await?;
        }
        let alias_for =
            |user: &Jid| staged_mapping(&proposed, user).or_else(|| staged_mapping(&current, user));
        for mapping in &response.lid_mappings {
            let pn = Jid::pn(mapping.phone_number.as_str());
            let lid = Jid::lid(mapping.lid.as_str());
            if staged_mapping(&current, &pn) == Some(&lid)
                && staged_mapping(&current, &lid) == Some(&pn)
            {
                // A hosted signature may repair/rotate this already known pair.
                continue;
            }
            let mut anchor = None;
            for address in [&pn, &lid]
                .into_iter()
                .chain(staged_mapping(&current, &pn))
                .chain(staged_mapping(&current, &lid))
            {
                if let Some(key) = staged_identity(&accounts, address) {
                    if anchor.is_some_and(|anchor| anchor != key) {
                        accounts.reject(&pn);
                        accounts.reject(&lid);
                    }
                    anchor = Some(key);
                }
            }
        }
        for (user, prepared) in identities.prepared {
            let user = user.with_device(0);
            let PreparedAccountIdentity::Trusted(expected) = prepared else {
                accounts.reject(&user);
                continue;
            };
            let primary = staged_identity(&accounts, &user);
            let mut live = primary;
            if let Some(alias) = alias_for(&user) {
                if alias_for(alias) != Some(&user) {
                    accounts.reject(&user);
                }
                let other = staged_identity(&accounts, alias);
                if primary.is_some() && other.is_some() && primary != other {
                    accounts.reject(&user);
                }
                live = primary.or(other);
            }
            if live != Some(*expected) {
                accounts.reject(&user);
            }
        }
        for (jid, key) in identities.prepared {
            if let PreparedAccountIdentity::Trusted(key) = key {
                let index = accounts.track(jid);
                accounts.rows[index].prepared.get_or_insert(*key);
            }
        }
        let projection_users: Vec<_> = response
            .device_lists
            .iter()
            .map(|list| &list.user)
            .collect();
        let mut projection_records = self
            .load_device_records_batch_projected_checked(
                &projection_users,
                &proposed,
                registry_guard,
            )
            .await?
            .into_iter();
        let mut proofs = vec![None; response.device_lists.len()];
        let mut retained = std::collections::HashSet::new();
        for (position, list) in response.device_lists.iter().enumerate() {
            let previous_record = projection_records.next().flatten();
            let Some(bytes) = list.key_index_bytes.as_deref() else {
                if metadata_only && previous_record.is_some() {
                    let devices = project_adv_devices(list, None, previous_record.as_ref());
                    let index = accounts.track(&list.user.with_device(0));
                    accounts.rows[index].requires_maintenance |= projection_requires_maintenance(
                        previous_record.as_ref(),
                        &devices,
                        None,
                        mode,
                        &mut retained,
                    );
                }
                if list.devices.iter().any(|device| device.device != 0) {
                    if !mode.is_group() {
                        return Err(
                            DeviceSyncErrorKind::CompanionDeviceListOmitsAdvSignature.into()
                        );
                    }
                    accounts.reject(&list.user.with_device(0));
                }
                if list.devices.is_empty() {
                    if mode == DeviceListApplyMode::StrictRefresh {
                        return Err(
                            DeviceSyncErrorKind::EmptyDeviceListForUser(list.user.clone()).into(),
                        );
                    }
                    if mode == DeviceListApplyMode::CachePreferred {
                        let index = accounts.track(&list.user.with_device(0));
                        accounts.rows[index].empty = true;
                    } else {
                        accounts.reject(&list.user.with_device(0));
                    }
                }
                continue;
            };
            let user = list.user.with_device(0);
            if let Some(alias) = alias_for(&user)
                && alias_for(alias) != Some(&user)
            {
                accounts.reject(&user);
            }
            let hosted = list.devices.iter().any(|device| device.is_hosted);
            if hosted
                && !self.signal_cache.identity_continuity.unchanged_primary_for(
                    identities.authentication_epoch,
                    std::iter::once(user.user.as_str())
                        .chain(alias_for(&user).map(|alias| alias.user.as_str())),
                )
            {
                if !mode.is_group() {
                    return Err(DeviceSyncErrorKind::PrimaryIdentityRetiredBeforePublication.into());
                }
                accounts.reject(&user);
                continue;
            }
            let verified = if hosted {
                wacore::adv::verify_hosted_key_index_list(bytes)
            } else {
                let primary = staged_identity(&accounts, &user);
                let other = alias_for(&user).and_then(|alias| staged_identity(&accounts, alias));
                if primary.is_some() && other.is_some() && primary != other {
                    accounts.reject(&user);
                }
                let key = identities
                    .recovered
                    .filter(|recovered| recovered.user == list.user)
                    .map(|recovered| recovered.identity)
                    .or_else(|| accounts.row(&list.user).and_then(|row| row.prepared))
                    .or(primary.or(other));
                key.and_then(|key| {
                    wacore::adv::verify_key_index_list(bytes, &key).map(|decoded| (decoded, key))
                })
            };
            let Some((decoded, key)) = verified else {
                if mode.is_group() {
                    accounts.reject(&user);
                    continue;
                }
                return Err(DeviceListAdvError {
                    user: list.user.clone(),
                    hosted: list.devices.iter().any(|device| device.is_hosted),
                    response: response.clone(),
                    topology_generation: self.device_topology.current(),
                    authentication_epoch: identities.authentication_epoch,
                }
                .into());
            };
            let replacement = hosted
                || identities
                    .recovered
                    .is_some_and(|recovered| recovered.user == list.user);
            let changes_key = replacement
                && std::iter::once(&user)
                    .chain(alias_for(&user))
                    .any(|jid| staged_identity(&accounts, jid).is_some_and(|old| old != key));
            let discard_previous = changes_key
                || previous_record
                    .as_ref()
                    .and_then(|record| record.raw_id)
                    .is_some_and(|raw| raw != decoded.raw_id);
            let devices = project_adv_devices(
                list,
                Some(&decoded),
                if discard_previous {
                    None
                } else {
                    previous_record.as_ref()
                },
            );
            if metadata_only {
                let index = accounts.track(&user);
                accounts.rows[index].requires_maintenance |= projection_requires_maintenance(
                    previous_record.as_ref(),
                    &devices,
                    Some(&decoded),
                    mode,
                    &mut retained,
                );
            }
            if devices.is_empty() {
                if mode == DeviceListApplyMode::StrictRefresh {
                    return Err(
                        DeviceSyncErrorKind::EmptyDeviceListForUser(list.user.clone()).into(),
                    );
                }
                if mode == DeviceListApplyMode::CachePreferred {
                    let index = accounts.track(&user);
                    accounts.rows[index].empty = true;
                    // Keep the authenticated row for raw-id cleanup. It cannot
                    // authorize a new mapping or become a published fanout.
                    proofs[position] = Some(VerifiedDeviceListEnvelope { decoded, key });
                } else {
                    accounts.reject(&user);
                }
                continue;
            }
            proofs[position] = Some(VerifiedDeviceListEnvelope { decoded, key });
            for address in std::iter::once(&user).chain(alias_for(&user)) {
                let index = accounts.track(address);
                if let Some(previous) = accounts.rows[index].desired.replace(key)
                    && previous != key
                {
                    accounts.reject(&user);
                    accounts.reject(address);
                }
            }
        }
        loop {
            let before = accounts.rejected;
            for (user, alias) in &edges {
                if staged_rejected(&accounts, user) || staged_rejected(&accounts, alias) {
                    accounts.reject(user);
                    accounts.reject(alias);
                }
            }
            if accounts.rejected == before {
                break;
            }
        }
        if accounts.rejected != 0 && !mode.is_group() {
            return Err(DeviceSyncErrorKind::ConflictingAccountIdentitiesInResponse.into());
        }
        let mut accepted = response.clone();
        accepted
            .device_lists
            .retain(|list| !staged_rejected(&accounts, &list.user.with_device(0)));
        accepted.lid_mappings.retain(|mapping| {
            [
                Jid::pn(mapping.phone_number.as_str()),
                Jid::lid(mapping.lid.as_str()),
            ]
            .iter()
            .all(|user| {
                !staged_rejected(&accounts, user) && accounts.row(user).is_none_or(|row| !row.empty)
            })
        });
        if metadata_only {
            // Cold mapped contacts can share a response with a different peer
            // that acquired history while the IQ was in flight. Admission must
            // cover that whole batch before any mapping reaches its write ACK.
            if identities.recovered.is_some()
                || accepted
                    .device_lists
                    .iter()
                    .any(|list| list.devices.iter().any(|device| device.is_hosted))
            {
                return Err(DeviceListMaintenanceRequired.into());
            }
            if accepted.lid_mappings.len() != response.lid_mappings.len() {
                // Empty cached projections suppress their own mappings. Replan
                // against the aliases that will actually be learned, not those
                // discarded during trust/empty-row filtering.
                proposed.retain(|user, alias| {
                    [user, alias].into_iter().all(|user| {
                        !staged_rejected(&accounts, user)
                            && accounts.row(user).is_none_or(|row| !row.empty)
                    })
                });
                for row in &mut accounts.rows {
                    row.requires_maintenance = false;
                }
                let records = self
                    .load_device_records_batch_projected_checked(
                        &projection_users,
                        &proposed,
                        registry_guard,
                    )
                    .await?;
                for ((list, proof), previous) in
                    response.device_lists.iter().zip(&proofs).zip(records)
                {
                    let user = list.user.with_device(0);
                    if staged_rejected(&accounts, &user) {
                        continue;
                    }
                    let decoded = proof.as_ref().map(|proof| &proof.decoded);
                    let raw_changed = previous
                        .as_ref()
                        .and_then(|previous| previous.raw_id)
                        .zip(decoded.map(|decoded| decoded.raw_id))
                        .is_some_and(|(old, new)| old != new);
                    let devices = project_adv_devices(
                        list,
                        decoded,
                        if raw_changed { None } else { previous.as_ref() },
                    );
                    let index = accounts.track(&user);
                    accounts.rows[index].requires_maintenance |= projection_requires_maintenance(
                        previous.as_ref(),
                        &devices,
                        decoded,
                        mode,
                        &mut retained,
                    );
                }
            }
            if accounts
                .rows
                .iter()
                .any(|row| !row.rejected && row.requires_maintenance)
            {
                return Err(DeviceListMaintenanceRequired.into());
            }
        }
        let proofs = response
            .device_lists
            .iter()
            .zip(proofs)
            .filter(|(list, _)| !staged_rejected(&accounts, &list.user.with_device(0)))
            .map(|(_, proof)| proof)
            .collect();
        Ok(StagedDeviceLists {
            response: accepted,
            proofs,
        })
    }

    /// Lock every known primary before mappings or registry, matching migration.
    /// Recheck aliases after acquiring the locks: a mapping can change while we wait.
    pub(crate) async fn device_list_identity_guards(
        &self,
        users: &[Jid],
        #[cfg(feature = "metrics")] diag_sink: Option<&crate::diag::GuardStageSink>,
    ) -> Result<
        (
            Vec<async_lock::MutexGuardArc<()>>,
            crate::lid_pn_cache::LidPnMutationGuard<'_>,
        ),
        DeviceSyncError,
    > {
        self.device_list_identity_guards_with_recovery(
            users,
            None,
            None,
            #[cfg(feature = "metrics")]
            diag_sink,
        )
        .await
    }

    /// Recovery cannot adopt a newly discovered alias while waiting for locks.
    /// Check its observed relations before collecting addresses and once locked.
    async fn device_list_identity_guards_with_recovery(
        &self,
        users: &[Jid],
        recovery: Option<(&Jid, &AdvRecoverySnapshot)>,
        publication_aliases: Option<&[Option<Jid>]>,
        #[cfg(feature = "metrics")] diag_sink: Option<&crate::diag::GuardStageSink>,
    ) -> Result<
        (
            Vec<async_lock::MutexGuardArc<()>>,
            crate::lid_pn_cache::LidPnMutationGuard<'_>,
        ),
        DeviceSyncError,
    > {
        for _ in 0..DEVICE_REFRESH_MAX_ATTEMPTS {
            #[cfg(feature = "metrics")]
            let diag_attempt_start = self.runtime.monotonic_time();
            #[cfg(feature = "metrics")]
            let (mut diag_alias, mut diag_session, mut diag_mapping) = (
                std::time::Duration::ZERO,
                std::time::Duration::ZERO,
                std::time::Duration::ZERO,
            );
            let mut aliases = Vec::with_capacity(users.len());
            let mut addresses: Vec<_> = users
                .iter()
                .map(wacore::types::jid::adv_account_jid)
                .collect();
            for (position, user) in users.iter().enumerate() {
                let alias = self.device_list_identity_alias(user).await;
                // A continuation has already learned its own accepted mappings.
                // Reject any later relation before waiting on its session lock.
                if !publication_aliases
                    .is_none_or(|expected| expected.get(position) == Some(&alias))
                {
                    return Err(DeviceListEvictionAliasChanged.into());
                }
                if !recovery.is_none_or(|(root, snapshot)| {
                    snapshot.matches_observed_alias(root, user, alias.as_ref())
                }) {
                    return Err(DeviceSyncErrorKind::AccountAliasChangedDuringRecovery.into());
                }
                addresses.extend(alias.iter().map(wacore::types::jid::adv_account_jid));
                aliases.push(alias);
            }
            #[cfg(feature = "metrics")]
            {
                diag_alias += self
                    .runtime
                    .monotonic_time()
                    .saturating_duration_since(diag_attempt_start);
            }
            addresses.sort_unstable_by(wacore::types::jid::cmp_for_lock_order);
            addresses.dedup_by(|a, b| wacore::types::jid::cmp_for_lock_order(a, b).is_eq());
            #[cfg(feature = "metrics")]
            let diag_stage_start = self.runtime.monotonic_time();
            let sessions = self.session_guards_for(&addresses).await;
            #[cfg(feature = "metrics")]
            {
                diag_session += self
                    .runtime
                    .monotonic_time()
                    .saturating_duration_since(diag_stage_start);
            }
            #[cfg(feature = "metrics")]
            let diag_stage_start = self.runtime.monotonic_time();
            let mapping = self.lid_pn_cache.lock_mutation().await;
            #[cfg(feature = "metrics")]
            {
                diag_mapping += self
                    .runtime
                    .monotonic_time()
                    .saturating_duration_since(diag_stage_start);
            }
            #[cfg(feature = "metrics")]
            let diag_stage_start = self.runtime.monotonic_time();
            let mut unchanged = true;
            for (user, alias) in users.iter().zip(&aliases) {
                let current = self.device_list_identity_alias(user).await;
                if !recovery.is_none_or(|(root, snapshot)| {
                    snapshot.matches_observed_alias(root, user, current.as_ref())
                }) {
                    return Err(DeviceSyncErrorKind::AccountAliasChangedDuringRecovery.into());
                }
                unchanged &= current == *alias;
            }
            #[cfg(feature = "metrics")]
            {
                diag_alias += self
                    .runtime
                    .monotonic_time()
                    .saturating_duration_since(diag_stage_start);
            }
            // Only atomic adds reach the sink here, while the guards are
            // held. The preparation caller emits after releasing them.
            #[cfg(feature = "metrics")]
            if let Some(diag_sink) = diag_sink {
                diag_sink.add(diag_alias, diag_session, diag_mapping);
            }
            if unchanged {
                return Ok((sessions, mapping));
            }
        }
        Err(DeviceSyncErrorKind::AccountAliasesChangedDuringLockAcquisition.into())
    }

    /// Only a known reciprocal alias can carry the same trusted primary across
    /// migration. Never resolve a conflict by choosing one stored key over another.
    /// Callers hold the mapping mutation guard through the live reads and
    /// publication or cold CAS/ACK. That same guard excludes companion bootstrap
    /// without reacquiring session locks its caller may already own.
    pub(crate) async fn device_list_account_identity(
        &self,
        user: &Jid,
    ) -> Result<Option<[u8; 32]>, DeviceListIdentityError> {
        let primary = self.cached_adv_account_identity(user).await?;
        let Some(alias) = self.device_list_identity_alias(user).await else {
            return Ok(primary);
        };
        if self.device_list_identity_alias(&alias).await.as_ref() != Some(&user.with_device(0)) {
            return Err(DeviceListIdentityConflict::Alias.into());
        }
        let other = self.cached_adv_account_identity(&alias).await?;
        if primary.is_some() && other.is_some() && primary != other {
            return Err(DeviceListIdentityConflict::Primary.into());
        }
        Ok(primary.or(other))
    }

    /// First-contact writes share publication's fence, but never reacquire
    /// session locks: companion fetchers may already hold them. Network fetch
    /// and authentication finish before entering this write scope.
    #[cfg(test)]
    pub(crate) async fn persist_adv_bootstrap_identity(
        &self,
        primary: &Jid,
        key: &[u8; 32],
    ) -> Result<bool, AdvBootstrapPersistenceError> {
        self.persist_adv_bootstrap_identity_in_epoch(
            primary,
            key,
            self.signal_cache.identity_continuity.primary_snapshot(),
        )
        .await
    }

    pub(crate) async fn persist_adv_bootstrap_identity_in_epoch(
        &self,
        primary: &Jid,
        key: &[u8; 32],
        epoch: Option<u64>,
    ) -> Result<bool, AdvBootstrapPersistenceError> {
        self.persist_adv_bootstrap_identity_with_alias_in_epoch(primary, key, epoch, None, None)
            .await
    }

    /// [`Self::persist_adv_bootstrap_identity_in_epoch`] with the alias the
    /// key was queried under. The owned worker rechecks that exact alias
    /// under the mapping lock before writing.
    pub(crate) async fn persist_adv_bootstrap_identity_with_alias_in_epoch(
        &self,
        primary: &Jid,
        key: &[u8; 32],
        epoch: Option<u64>,
        queried_alias: Option<Jid>,
        scope: Option<DeviceRefreshScope>,
    ) -> Result<bool, AdvBootstrapPersistenceError> {
        let client = self
            .self_weak
            .get()
            .and_then(|weak| weak.upgrade())
            .ok_or(AdvBootstrapPersistenceError::ClientOwnershipUnavailable)?;
        let primary = primary.clone();
        let key = *key;
        let (send, receive) = futures::channel::oneshot::channel();
        self.runtime.spawn_detached(Box::pin(async move {
            let result = client
                .persist_adv_bootstrap_identity_inner_with_alias(
                    &primary,
                    &key,
                    epoch,
                    queried_alias.as_ref(),
                    scope.as_ref(),
                )
                .await
                .map_err(Into::into);
            if let Err(Err(error)) = send.send(result) {
                warn!("Owned ADV bootstrap failed after caller cancellation: {error:#}");
            }
        }));
        receive
            .await
            .map_err(|_| AdvBootstrapPersistenceError::WorkerStopped)?
    }

    /// Persist a first-contact anchor only while reciprocal aliases and the
    /// captured identity epoch remain valid. When `queried_alias` is present, the current alias under the mapping
    /// guard must still be that alias. A moved mapping rejects the write
    /// with `Ok(false)` so a superseded answer never anchors the primary.
    pub(crate) async fn persist_adv_bootstrap_identity_inner_with_alias(
        &self,
        primary: &Jid,
        key: &[u8; 32],
        epoch: Option<u64>,
        queried_alias: Option<&Jid>,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<bool, AdvIdentityPersistenceError> {
        use wacore::types::jid::JidExt;
        // A scoped refresh that retired before this write must not
        // anchor the key. Checked again under the mapping lock below,
        // immediately before the persist call.
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return Ok(false);
        }
        let _mapping = self.lid_pn_cache.lock_mutation().await;
        // Retain the paired-account fallback check. The cache transaction below
        // repeats both live Signal anchors after waiting for durable ordering.
        if self
            .device_list_account_identity(primary)
            .await?
            .is_some_and(|current| current != *key)
        {
            return Ok(false);
        }
        let alias = self.device_list_identity_alias(primary).await;
        if let Some(alias) = &alias
            && self.device_list_identity_alias(alias).await.as_ref()
                != Some(&primary.with_device(0))
        {
            return Err(DeviceListIdentityConflict::Alias.into());
        }
        if let Some(queried_alias) = queried_alias
            && alias.as_ref() != Some(queried_alias)
        {
            return Ok(false);
        }
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return Ok(false);
        }
        let alias = alias.map(|alias| alias.to_protocol_address());
        let backend = self.persistence_manager.backend();
        // The scope is rechecked inside the cache transaction after
        // its awaited identity loads, before anything is staged or
        // written. Unscoped callers admit unconditionally, as before.
        // Native keeps the exact closure over `&Client`. On wasm32
        // `Client` is not `Send + Sync` (its dyn Runtime/transport/
        // HTTP fields drop those bounds there), so the wasm closure
        // captures decomposed scope values and the cloned live
        // handles instead and rechecks generation, shutdown, and
        // account-binding state at call time. The scope-to-client
        // identity check is already discharged by the `is_live`
        // checks above, which ran under the mapping lock moments
        // earlier; session-state reachability and current-socket
        // identity cannot be read without `&Client`, and every
        // retirement path that flips either also fires the
        // connection shutdown or advances the generation (a socket
        // is published only under a fresh shutdown with the
        // authenticated generation reset), both checked here.
        #[cfg(not(target_arch = "wasm32"))]
        let admit = {
            let client = self;
            move || scope.is_none_or(|scope| scope.is_live(client))
        };
        #[cfg(target_arch = "wasm32")]
        let admit = {
            // `&DeviceRefreshScope` itself cannot cross the bound on
            // wasm32: it carries `Weak<Client>` and `Weak<NoiseSocket>`,
            // and neither `Client` nor `NoiseSocket` is `Send + Sync`
            // there. Decompose the scope into owned values first. The
            // socket contributes only whether it was still alive at
            // decomposition: its currency at call time cannot be
            // rechecked without a `NoiseSocket`-typed handle, and a
            // replacement socket is published only alongside a fresh
            // shutdown and a generation advance, both checked below.
            let scoped = scope.map(|scope| {
                (
                    scope.generation,
                    scope.shutdown.clone(),
                    scope.socket.upgrade().is_some(),
                    scope.account.clone(),
                    scope.epoch,
                    scope.account_revision,
                )
            });
            let connection_generation = self.connection_generation.clone();
            let authenticated_generation = &self.authenticated_generation;
            let persistence_manager = self.persistence_manager.clone();
            let pending_device_sync = &self.pending_device_sync;
            move || {
                let Some((generation, shutdown, socket_alive, account, epoch, account_revision)) =
                    &scoped
                else {
                    return true;
                };
                if !socket_alive
                    || shutdown.is_fired()
                    || connection_generation.load(std::sync::atomic::Ordering::SeqCst)
                        != *generation
                    || authenticated_generation.load(std::sync::atomic::Ordering::SeqCst)
                        != *generation
                {
                    return false;
                }
                let (snapshot, revision) =
                    persistence_manager.get_device_snapshot_and_account_revision();
                revision == *account_revision
                    && crate::store::persistence_manager::effective_paired_identity(
                        snapshot.pn.as_ref(),
                        snapshot.lid.as_ref(),
                    )
                    .map(|jid| jid.to_non_ad())
                    .as_ref()
                        == account.as_ref()
                    && pending_device_sync.epoch_current(*epoch)
            }
        };
        Ok(self
            .signal_cache
            .persist_identity_and_alias_in_epoch_guarded(
                &primary.to_protocol_address(),
                alias.as_ref(),
                key,
                backend.as_ref(),
                epoch,
                &admit,
            )
            .await?)
    }

    /// Batch form of [`Self::persist_adv_bootstrap_identity_with_alias_in_epoch`]
    /// for a group refresh's parked keys, under the same owned-worker
    /// cancellation ownership. Entries the batch skips keep no verdict
    /// here: their per-account bootstrap re-asks and surfaces any
    /// conflict itself.
    pub(crate) async fn persist_parked_identities_batch(
        &self,
        entries: Vec<(Jid, crate::prekeys::QueriedAccountIdentity)>,
        generation: u64,
        shutdown: wacore::runtime::ShutdownSignal,
    ) -> Result<(), AdvBootstrapPersistenceError> {
        // Same admission as the ordinary bootstrap: the worker retains
        // the drain ticket until storage finishes, so shutdown cannot
        // overtake a batch write it admitted.
        let work = self
            .inbound_queues()
            .work
            .try_track()
            .ok_or(AdvBootstrapPersistenceError::AdmissionClosed)?;
        let client = self
            .self_weak
            .get()
            .and_then(|weak| weak.upgrade())
            .ok_or(AdvBootstrapPersistenceError::ClientOwnershipUnavailable)?;
        let (send, receive) = futures::channel::oneshot::channel();
        let caller_shutdown = shutdown.clone();
        self.runtime.spawn_detached(Box::pin(async move {
            let _work = work;
            let result = client
                .persist_parked_identities_batch_inner(&entries, generation, &shutdown)
                .await;
            if let Err(Err(error)) = send.send(result) {
                warn!("Owned ADV bootstrap batch failed after caller cancellation: {error:#}");
            }
        }));
        use futures::FutureExt as _;
        // The admitted worker keeps its ticket and finishes its chunk;
        // the caller stops waiting at shutdown, as the ordinary
        // bootstrap does.
        futures::select_biased! {
            _ = wacore::runtime::wait_for_shutdown(&caller_shutdown).fuse() => {
                Err(AdvBootstrapPersistenceError::ScopeChanged)
            },
            result = receive.fuse() => result
                .map_err(|_| AdvBootstrapPersistenceError::WorkerStopped)?,
        }
    }

    #[inline(never)]
    async fn persist_parked_identities_batch_inner(
        &self,
        entries: &[(Jid, crate::prekeys::QueriedAccountIdentity)],
        generation: u64,
        shutdown: &wacore::runtime::ShutdownSignal,
    ) -> Result<(), AdvBootstrapPersistenceError> {
        use wacore::types::jid::JidExt;
        // One mapping guard for the whole batch: alias provenance is
        // rechecked under it per entry, exactly as the single write
        // rechecks its own, without reacquiring per member.
        let _mapping = self.lid_pn_cache.lock_mutation().await;
        // The wait above can span a reconnect; answers fetched on the
        // captured connection must not anchor under a new one.
        let current_generation = self.connection_generation.clone();
        let admit = move || {
            !shutdown.is_fired()
                && current_generation.load(std::sync::atomic::Ordering::Acquire) == generation
        };
        if !admit() {
            return Err(AdvBootstrapPersistenceError::ScopeChanged);
        }
        let mut writes = Vec::with_capacity(entries.len());
        for (primary, queried) in entries {
            if self
                .device_list_account_identity(primary)
                .await
                .is_ok_and(|current| current.is_none_or(|key| key == queried.key))
            {
                let alias = self.device_list_identity_alias(primary).await;
                let reciprocal = match &alias {
                    Some(alias) => {
                        self.device_list_identity_alias(alias).await.as_ref()
                            == Some(&primary.with_device(0))
                    }
                    None => true,
                };
                if reciprocal
                    && queried
                        .alias
                        .as_ref()
                        .is_none_or(|queried_alias| alias.as_ref() == Some(queried_alias))
                {
                    writes.push(wacore::store::signal_cache::BootstrapIdentityWrite {
                        address: primary.to_protocol_address(),
                        alias: alias.map(|alias| alias.to_protocol_address()),
                        key: queried.key,
                        // Parked keys always carry their batch epoch; an
                        // absent one fails closed in the CAS below.
                        epoch: queried.parked_epoch.unwrap_or(None),
                    });
                }
            }
        }
        let backend = self.persistence_manager.backend();
        self.signal_cache
            .persist_bootstrap_identities_batch(&writes, backend.as_ref(), &admit)
            .await
            .map_err(|error| match error {
                wacore::store::signal_cache::IdentityPersistenceError::BatchAdmissionClosed => {
                    AdvBootstrapPersistenceError::ScopeChanged
                }
                other => AdvIdentityPersistenceError::from(other).into(),
            })?;
        if !admit() {
            return Err(AdvBootstrapPersistenceError::ScopeChanged);
        }
        Ok(())
    }

    /// Load ordinary account anchors before taking mapping/registry guards.
    /// A device notification on the read loop may need those guards before the
    /// IQ reply is read. Hosted lists carry their separately verified anchor.
    async fn prepare_device_list_identities(
        &self,
        response: &DeviceListResponse,
        mode: DeviceListApplyMode,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<PreparedDeviceListIdentities, DeviceSyncError> {
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        use futures::{StreamExt, TryStreamExt};
        let users: Vec<_> = response
            .device_lists
            .iter()
            .filter(|list| {
                list.key_index_bytes.is_some()
                    && !list.devices.iter().any(|device| device.is_hosted)
            })
            .map(|list| list.user.clone())
            .collect();
        #[cfg(feature = "metrics")]
        let diag_summary =
            std::sync::Arc::new(std::sync::Mutex::new(crate::diag::PrepareSummary::default()));
        #[cfg(feature = "metrics")]
        let diag_guard = crate::diag::PrepareDiagGuard::new(
            || self.runtime.monotonic_time(),
            if mode.is_group() { "group" } else { "strict" },
            crate::diag::prepare_size_bucket(users.len()),
            diag_summary.clone(),
        );
        if mode.is_group() {
            #[cfg(feature = "metrics")]
            let diag_stage_start = self.runtime.monotonic_time();
            self.park_cold_identity_keys(&users).await;
            #[cfg(feature = "metrics")]
            wacore::telemetry::diag_prepare_stage(
                wacore::telemetry::DiagPrepareStage::Prefetch,
                self.runtime
                    .monotonic_time()
                    .saturating_duration_since(diag_stage_start),
            );
            #[cfg(feature = "metrics")]
            let diag_stage_start = self.runtime.monotonic_time();
            let parked = self.persist_parked_cold_identities(&users).await;
            #[cfg(feature = "metrics")]
            wacore::telemetry::diag_prepare_stage(
                wacore::telemetry::DiagPrepareStage::ParkedPersist,
                self.runtime
                    .monotonic_time()
                    .saturating_duration_since(diag_stage_start),
            );
            #[cfg(feature = "metrics")]
            if parked.is_err() {
                diag_guard.finish(wacore::telemetry::DiagPrepareOutcome::Error);
            }
            parked?;
        }
        // Limit queued account work as well as active IQs. Ordered results keep
        // duplicate rows in response order. Strict callers stop at the first error.
        let concurrency = if mode.is_group() {
            crate::prekeys::ADV_BOOTSTRAP_CONCURRENCY
        } else {
            1
        };
        #[cfg(feature = "metrics")]
        let diag_phase_start = self.runtime.monotonic_time();
        let collected = futures::stream::iter(users)
            .map(|user| {
                self.prepare_device_list_identity(
                    user,
                    mode,
                    scope,
                    #[cfg(feature = "metrics")]
                    Some(diag_summary.clone()),
                    #[cfg(feature = "metrics")]
                    Some(diag_phase_start),
                )
            })
            .buffered(concurrency)
            .try_collect()
            .await;
        #[cfg(feature = "metrics")]
        diag_guard.finish(match &collected {
            Ok(_) => wacore::telemetry::DiagPrepareOutcome::Ok,
            Err(_) => wacore::telemetry::DiagPrepareOutcome::Error,
        });
        collected
    }

    async fn prepare_device_list_identity(
        &self,
        user: Jid,
        mode: DeviceListApplyMode,
        scope: Option<&DeviceRefreshScope>,
        #[cfg(feature = "metrics")] diag_summary: Option<
            std::sync::Arc<std::sync::Mutex<crate::diag::PrepareSummary>>,
        >,
        #[cfg(feature = "metrics")] diag_phase_start: Option<wacore::time::Instant>,
    ) -> Result<(Jid, PreparedAccountIdentity), DeviceSyncError> {
        #[cfg(feature = "metrics")]
        if let Some(diag_phase_start) = diag_phase_start {
            let diag_queue = self
                .runtime
                .monotonic_time()
                .saturating_duration_since(diag_phase_start);
            wacore::telemetry::diag_prepare_stage(
                wacore::telemetry::DiagPrepareStage::QueueDelay,
                diag_queue,
            );
            if let Some(diag_summary) = &diag_summary {
                let mut summary = diag_summary.lock().unwrap_or_else(|p| p.into_inner());
                summary.max_buffered_queue = summary.max_buffered_queue.max(diag_queue);
            }
        }
        #[cfg(feature = "metrics")]
        let diag_sink = crate::diag::GuardStageSink::new();
        #[cfg(feature = "metrics")]
        let mut diag_read_duration: Option<std::time::Duration> = None;
        let acquire_result = {
            let guards = self
                .device_list_identity_guards(
                    std::slice::from_ref(&user),
                    #[cfg(feature = "metrics")]
                    Some(&diag_sink),
                )
                .await;
            match guards {
                Ok((_sessions, _mapping)) => {
                    #[cfg(feature = "metrics")]
                    let diag_read_start = self.runtime.monotonic_time();
                    let read = self
                        .device_list_account_identity(&user)
                        .await
                        .map_err(Into::into);
                    #[cfg(feature = "metrics")]
                    {
                        diag_read_duration = Some(
                            self.runtime
                                .monotonic_time()
                                .saturating_duration_since(diag_read_start),
                        );
                    }
                    Ok(read)
                }
                Err(error) => Err(error),
            }
        };
        // The guards are released here on both paths. Guard stage emission
        // and the summary maxima updates run only after that release, and
        // they run before an acquisition error propagates so a failed
        // preparation still publishes the waits it accumulated. The
        // identity read stage is emitted only when the read actually ran.
        #[cfg(feature = "metrics")]
        {
            let (diag_alias, diag_session, diag_mapping) = diag_sink.snapshot();
            wacore::telemetry::diag_guard_stage(
                wacore::telemetry::DiagPrepareStage::GuardAlias,
                "one",
                diag_alias,
            );
            wacore::telemetry::diag_guard_stage(
                wacore::telemetry::DiagPrepareStage::GuardSession,
                "one",
                diag_session,
            );
            wacore::telemetry::diag_guard_stage(
                wacore::telemetry::DiagPrepareStage::GuardMapping,
                "one",
                diag_mapping,
            );
            if let Some(diag_read_duration) = diag_read_duration {
                wacore::telemetry::diag_prepare_stage(
                    wacore::telemetry::DiagPrepareStage::IdentityRead,
                    diag_read_duration,
                );
            }
            if let Some(diag_summary) = &diag_summary {
                let mut summary = diag_summary.lock().unwrap_or_else(|p| p.into_inner());
                summary.max_guard_session = summary.max_guard_session.max(diag_session);
                summary.max_guard_mapping = summary.max_guard_mapping.max(diag_mapping);
                if let Some(diag_read_duration) = diag_read_duration {
                    summary.max_identity_read = summary.max_identity_read.max(diag_read_duration);
                }
            }
        }
        let cached = match acquire_result {
            Ok(read_result) => read_result,
            Err(error) => return Err(error),
        };
        // The guards above are awaits the scope can retire during.
        // Recheck before the cold identity fetch so a replacement
        // connection never serves it.
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        let identity = match cached {
            Ok(Some(identity)) => Ok(identity),
            Ok(None) => {
                #[cfg(feature = "metrics")]
                let diag_boot_start = self.runtime.monotonic_time();
                let bootstrapped = Box::pin(self.ensure_adv_account_identity_for_refresh(
                    &user,
                    mode.is_group(),
                    scope,
                ))
                .await;
                #[cfg(feature = "metrics")]
                {
                    let diag_boot = self
                        .runtime
                        .monotonic_time()
                        .saturating_duration_since(diag_boot_start);
                    wacore::telemetry::diag_prepare_stage(
                        wacore::telemetry::DiagPrepareStage::Bootstrap,
                        diag_boot,
                    );
                    if let Some(diag_summary) = &diag_summary {
                        let mut summary = diag_summary.lock().unwrap_or_else(|p| p.into_inner());
                        summary.max_bootstrap = summary.max_bootstrap.max(diag_boot);
                    }
                }
                bootstrapped
            }
            Err(error) => Err(error),
        };
        let prepared = match identity {
            Ok(identity) => PreparedAccountIdentity::Trusted(identity),
            Err(error) if mode.is_group() && is_group_identity_rejection(&error) => {
                PreparedAccountIdentity::Rejected
            }
            Err(crate::prekeys::AdvBootstrapError::Conflict(error)) => return Err(error.into()),
            Err(error) => return Err(error.into()),
        };
        Ok((user, prepared))
    }

    /// Inspect both alias directions in one registry batch before learning
    /// mappings, so a cold group does not add per-contact storage round trips.
    async fn device_mapping_has_registry_history(
        &self,
        mappings: &[wacore::usync::UsyncLidMapping],
    ) -> bool {
        let users: Vec<_> = mappings
            .iter()
            .flat_map(|mapping| {
                [
                    Jid::pn(mapping.phone_number.as_str()),
                    Jid::lid(mapping.lid.as_str()),
                ]
            })
            .collect();
        self.load_device_records_batch(&users.iter().collect::<Vec<_>>())
            .await
            .into_iter()
            .any(|record| record.is_some())
    }

    /// Retire old account state and publish trust before applying the new topology.
    /// Keep this rare reaction out of the common device-list polling loop.
    #[cold]
    #[inline(never)]
    async fn apply_adv_identity_update(
        &self,
        mut update: AdvIdentityUpdate<'_>,
        guard: &crate::client::device_topology::DeviceRegistryMutationGuard<'_>,
        maintenance: &SignalMaintenance<'_>,
        _ownership: DeviceListOwnershipProof<'_>,
        reactions: &AdvIdentityReactions,
    ) -> Result<(), DeviceSyncError> {
        maintenance.ensure_current()?;
        if !self.signal_cache.identity_continuity.unchanged_primary_for(
            update.authentication_epoch,
            update.identities.iter().map(|(address, _)| {
                address
                    .name()
                    .split(['@', ':'])
                    .next()
                    .unwrap_or(address.name())
            }),
        ) {
            return Err(DeviceSyncErrorKind::PrimaryIdentityRetiredBeforePublication.into());
        }
        let alias = self.device_list_identity_alias(update.user).await;
        self.validate_adv_recovery_ownership(update.user, alias.as_ref())?;
        let changed = update.changes_trust();
        if changed {
            // Installers can add old-primary companions while cache callbacks
            // run without account locks. Refresh live cleanup under those locks
            // and ownership, preserving the L1 history retained before eviction.
            let current = self.recover_device_cleanup_record(update.user).await?;
            if let Some(previous) = &mut update.previous_record {
                previous.edit_devices(|devices| {
                    for device in current.devices {
                        if !devices
                            .iter()
                            .any(|old| old.device_id() == device.device_id())
                        {
                            devices.push(device);
                        }
                    }
                });
            } else {
                update.previous_record = Some(current);
            }
        }
        if changed {
            // Re-adding primary membership requires a fresh SKDM. Ordinary
            // prekey recovery must also retire the session tied to the old key.
            self.delete_sender_key_rows_for_device(&update.user.user, 0)
                .await?;
            if update.reset_primary_session {
                for (address, _) in &update.identities {
                    self.signal_cache.delete_session(address).await;
                    for scoped in wacore::types::jid::scoped_session_addresses(address) {
                        self.signal_cache.delete_session(&scoped).await;
                        self.signal_cache.delete_identity(&scoped).await;
                    }
                }
                maintenance.flush().await?;
            }
        }
        if let Some(previous) = update.previous_record {
            for device in &previous.devices {
                if device.device_id() != 0 {
                    self.delete_sender_key_rows_for_device(&update.user.user, device.device_id())
                        .await?;
                }
            }
            // This scope propagates persistence failure, so one flush is the
            // durable retirement barrier before publishing replacement trust.
            maintenance
                .clear_device_record(&update.user.user, &previous)
                .await?;
        }
        if changed {
            // Host-cache deletion completed outside every guard. Registry
            // exclusion now keeps it absent through durable retirement and CAS.
            let keys = self.device_registry_lookup_keys(&update.user.user).await;
            for key in &keys {
                self.persistence_manager
                    .backend_ref()
                    .delete_devices(key)
                    .await?;
            }
            self.device_topology
                .record_registry(guard, keys.iter().map(String::as_str));
        }
        let backend = self.persistence_manager.backend();
        maintenance.ensure_current()?;
        if !self
            .signal_cache
            .persist_identities_if_equal_in_epoch(
                &update.identities,
                &update.identity,
                backend,
                self.runtime.as_ref(),
                update.authentication_epoch,
            )
            .await?
        {
            return Err(
                DeviceSyncErrorKind::PrimaryIdentityChangedDuringHostedVerification(
                    update.user.clone(),
                )
                .into(),
            );
        }
        if let Some(previous) = update.previous_identity
            && previous != update.identity
        {
            // Host callbacks run only after all publication guards are released,
            // even when a later registry write fails after this committed change.
            reactions
                .0
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(DeferredAdvIdentityChange {
                    user: update.user.clone(),
                    previous,
                    current: update.identity,
                });
        }
        Ok(())
    }

    /// Validate every row before starting cleanup or trust replacement.
    #[inline(never)]
    async fn plan_device_list_response_guarded<'a>(
        &self,
        response: &'a DeviceListResponse,
        mode: DeviceListApplyMode,
        guard: &crate::client::device_topology::DeviceRegistryMutationGuard<'_>,
        context: DeviceListIdentityContext<'a>,
        maintenance: Option<&SignalMaintenance<'_>>,
        proofs: Option<&[Option<VerifiedDeviceListEnvelope>]>,
    ) -> Result<DeviceListPlan<'a>, DeviceSyncError> {
        let recovered_identity = context.recovered;
        let mut fetched_devices = Vec::new();
        if !mode.is_group() {
            fetched_devices.reserve(response.device_lists.len());
        }
        let mut device_records: Vec<wacore::store::traits::DeviceListRecord> =
            Vec::with_capacity(response.device_lists.len());
        let track_subjects = !mode.is_group() && response.device_lists.len() > 1;
        let mut accepted_subjects = Vec::new();
        if track_subjects {
            accepted_subjects.reserve(response.device_lists.len());
        }
        // Identity changes are rare, so this stays allocation-free for the
        // ordinary response. More importantly, deferring the destructive work
        // lets an authoritative refresh validate every user before any prior
        // Signal sessions or registry snapshot are discarded.
        let mut pending_identity_resets = Vec::new();
        let mut identity_updates = Vec::new();
        let mut pending_removals = Vec::new();
        let mut planned_users = Vec::new();
        let mut retained_ids = std::collections::HashSet::new();

        // The existing records for the whole response in one alias-aware
        // (LID <-> PN) batch, so a response covering a large group does not
        // pay a serialized backend read per member before it can be applied.
        let users: Vec<&Jid> = response
            .device_lists
            .iter()
            .map(|user_list| &user_list.user)
            .collect();
        let mut existing_records = self
            .load_device_records_batch_checked(&users, guard)
            .await?
            .into_iter();

        for (position, user_list) in response.device_lists.iter().enumerate() {
            // Update device registry (single source of truth for device lists).
            // Preserve key_index values from existing records (set via account_sync)
            let mut existing_record = existing_records.next().flatten();

            let hosted = user_list.devices.iter().any(|device| device.is_hosted);
            let proof = proofs
                .and_then(|proofs| proofs.get(position))
                .and_then(Option::as_ref);
            let mut verified_identity = None;
            let decoded_key_index = if let Some(bytes) = user_list.key_index_bytes.as_deref() {
                let decoded = if hosted {
                    proof
                        .map(|proof| (proof.decoded.clone(), proof.key))
                        .or_else(|| wacore::adv::verify_hosted_key_index_list(bytes))
                        .map(|(decoded, identity)| {
                            verified_identity = Some(identity);
                            decoded
                        })
                } else {
                    let identity = if let Some(recovered) = recovered_identity
                        && recovered.user == user_list.user
                    {
                        self.validate_adv_recovery_ownership(
                            &recovered.user,
                            recovered.snapshot.publication_alias.as_ref(),
                        )?;
                        for (jid, previous) in &recovered.snapshot.identities {
                            if self.cached_adv_account_identity(jid).await? != *previous {
                                return Err(
                                    DeviceSyncErrorKind::PrimaryIdentityChangedDuringRecovery
                                        .into(),
                                );
                            }
                        }
                        if self
                            .device_list_identity_alias(&user_list.user)
                            .await
                            .as_ref()
                            != recovered.snapshot.publication_alias.as_ref()
                        {
                            return Err(
                                DeviceSyncErrorKind::AccountAliasChangedDuringRecovery.into()
                            );
                        }
                        if let Some(alias) = &recovered.snapshot.publication_alias
                            && self.device_list_identity_alias(alias).await.as_ref()
                                != Some(&recovered.user)
                        {
                            return Err(
                                DeviceSyncErrorKind::AccountAliasChangedDuringRecovery.into()
                            );
                        }
                        verified_identity = Some(recovered.identity);
                        recovered.identity
                    } else {
                        self.device_list_account_identity(&user_list.user)
                            .await?
                            .ok_or(DeviceSyncErrorKind::AccountIdentityUnavailable)?
                    };
                    if let Some(proof) = proof {
                        // Envelope authentication is reusable; live primary
                        // continuity is still checked under publication guards.
                        (proof.key == identity).then(|| proof.decoded.clone())
                    } else {
                        wacore::adv::verify_key_index_list(bytes, &identity)
                    }
                };
                if decoded.is_none() {
                    if mode.is_group() {
                        continue;
                    }
                    return Err(DeviceListAdvError {
                        user: user_list.user.clone(),
                        hosted,
                        response: response.clone(),
                        topology_generation: self.device_topology.current(),
                        authentication_epoch: context.authentication_epoch,
                    }
                    .into());
                }
                decoded
            } else {
                if user_list.devices.iter().any(|device| device.device != 0) {
                    if mode.is_group() {
                        continue;
                    }
                    return Err(DeviceSyncErrorKind::CompanionDeviceListOmitsAdvSignature.into());
                }
                None
            };

            // A hosted signature or authenticated primary recovery can authorize
            // a different key with unchanged raw_id. Retire the old trust epoch.
            let identity_update = if let Some(identity) = verified_identity {
                let previous_identity = self.cached_adv_account_identity(&user_list.user).await?;
                let snapshot = self.persistence_manager.get_device_snapshot();
                let is_self = snapshot.pn.iter().chain(snapshot.lid.iter()).any(|own| {
                    own.is_same_chat_as(&wacore::types::jid::adv_account_jid(&user_list.user))
                });
                if is_self && previous_identity != Some(identity) && mode.is_group() {
                    continue;
                }
                if is_self && previous_identity != Some(identity) {
                    return Err(DeviceSyncErrorKind::HostedListCannotReplaceOwnPrimary.into());
                }
                let mut identities = Vec::with_capacity(2);
                use wacore::types::jid::JidExt as _;
                identities.push((
                    wacore::types::jid::adv_account_jid(&user_list.user).to_protocol_address(),
                    previous_identity,
                ));
                if !is_self {
                    let alias = if let Some(recovered) = recovered_identity
                        && recovered.user == user_list.user
                    {
                        recovered.snapshot.publication_alias.clone()
                    } else {
                        self.device_list_identity_alias(&user_list.user).await
                    };
                    if let Some(alias) = alias {
                        let previous = self.cached_adv_account_identity(&alias).await?;
                        identities.push((alias.to_protocol_address(), previous));
                    }
                }
                let changed = identities
                    .iter()
                    .any(|(_, previous)| previous.is_some_and(|previous| previous != identity));
                if is_self
                    || identities
                        .iter()
                        .all(|(_, previous)| *previous == Some(identity))
                {
                    None
                } else {
                    Some(AdvIdentityUpdate {
                        authentication_epoch: recovered_identity
                            .filter(|recovered| recovered.user == user_list.user)
                            .map_or(context.authentication_epoch, |recovered| {
                                recovered.snapshot.primary_epoch
                            }),
                        user: &user_list.user,
                        identity,
                        previous_identity: identities
                            .iter()
                            .filter_map(|(_, previous)| *previous)
                            .find(|previous| *previous != identity)
                            .or(previous_identity),
                        identities,
                        reset_primary_session: !hosted,
                        previous_record: if changed {
                            Some(match existing_record.take() {
                                Some(mut record) => {
                                    // A selected registry row is not a complete
                                    // history of sessions under both aliases.
                                    let orphans =
                                        self.recover_device_cleanup_record(&user_list.user).await?;
                                    let mut devices = record.devices.into_vec();
                                    for device in orphans.devices {
                                        if !devices
                                            .iter()
                                            .any(|old| old.device_id() == device.device_id())
                                        {
                                            devices.push(device);
                                        }
                                    }
                                    record.devices = devices.into_boxed_slice();
                                    record
                                }
                                None => {
                                    match self.recover_device_cleanup_record(&user_list.user).await
                                    {
                                        Ok(record) => record,
                                        Err(error) if mode.is_group() => {
                                            warn!(
                                                "Skipping hosted user after orphan cleanup recovery failed: {error:#}"
                                            );
                                            continue;
                                        }
                                        Err(error) => return Err(error),
                                    }
                                }
                            })
                        } else {
                            None
                        },
                    })
                }
            } else {
                None
            };

            // Check raw_id mismatch for identity change detection
            // TODO: also check advAccountType mismatch (see patch_device_add TODO)
            let mut raw_id = decoded_key_index.as_ref().map(|d| d.raw_id);
            let pending_identity_reset = if let Some(ref decoded) = decoded_key_index
                && let Some(ref existing) = existing_record
                && let Some(stored_raw_id) = existing.raw_id
                && stored_raw_id != decoded.raw_id
            {
                log::info!(
                    "raw_id mismatch for user {} in usync: stored={stored_raw_id}, received={}. Scheduling record reset.",
                    user_list.user.user,
                    decoded.raw_id
                );
                existing_record.take()
            } else {
                None
            };

            // Preserve raw_id from existing when usync didn't provide one
            // (no key-index-list). An identity change takes the old record out
            // above, so its raw_id and key indices cannot leak into the new one.
            if raw_id.is_none() {
                raw_id = existing_record
                    .as_ref()
                    .filter(|record| !record.devices.is_empty())
                    .and_then(|record| record.raw_id);
            }

            let devices = project_adv_devices(
                user_list,
                decoded_key_index.as_ref(),
                existing_record.as_ref(),
            );

            // An empty device list is never valid — WA Web always keeps the primary
            // (device 0), so a usync returning no devices for a user is transient or
            // corrupt. Persisting it would clobber a good cached record, or store an
            // empty one that get_user_devices then re-fetches on every send.
            if devices.is_empty() {
                if mode == DeviceListApplyMode::StrictRefresh {
                    return Err(DeviceSyncErrorKind::EmptyDeviceListForUser(
                        user_list.user.clone(),
                    )
                    .into());
                }
                if mode.is_group() {
                    continue;
                }
                if let Some(previous) = pending_identity_reset {
                    planned_users.push(user_list.user.to_non_ad());
                    pending_identity_resets.push(PendingIdentityReset {
                        user: &user_list.user,
                        previous,
                        // No replacement record will be written. Keeping the old
                        // snapshot would pair a new identity with stale devices
                        // and suppress the next authoritative network fetch.
                        replacement: None,
                        invalidate_registry: true,
                        record_position: None,
                    });
                }
                continue;
            }

            if let Some(previous) = existing_record.as_ref() {
                retained_ids.clear();
                retained_ids.extend(devices.iter().map(|device| device.device_id()));
                for device in &previous.devices {
                    // The same response can reuse an ID whose old key index
                    // was revoked. Its replacement must not inherit a warm mark.
                    if device_requires_cleanup(
                        device,
                        &devices,
                        decoded_key_index.as_ref(),
                        &retained_ids,
                    ) {
                        pending_removals.push((
                            Some(device_records.len()),
                            &user_list.user,
                            device.device_id(),
                            device.key_index(),
                        ));
                    }
                }
            }

            if let Some(previous) = pending_identity_reset {
                pending_identity_resets.push(PendingIdentityReset {
                    user: &user_list.user,
                    previous,
                    replacement: Some(wacore::store::traits::DeviceListRecord {
                        user: std::sync::Arc::from(user_list.user.user.as_str()),
                        devices: devices.clone().into_boxed_slice(),
                        timestamp: 0,
                        phash: user_list.phash.clone().map(Box::<str>::from),
                        raw_id,
                    }),
                    invalidate_registry: false,
                    record_position: Some(device_records.len()),
                });
            }

            if let Some(update) = identity_update {
                if let Some(earlier) =
                    identity_updates
                        .iter()
                        .find(|earlier: &&AdvIdentityUpdate<'_>| {
                            earlier.identities.iter().any(|(address, _)| {
                                update.identities.iter().any(|(other, _)| address == other)
                            })
                        })
                {
                    if earlier.identity != update.identity {
                        return Err(
                            DeviceSyncErrorKind::ConflictingHostedIdentitiesInResponse.into()
                        );
                    }
                } else {
                    identity_updates.push(update);
                }
            }

            // Convert filtered DeviceInfo list back to JIDs for return
            if !mode.is_group() {
                let user_jid = &user_list.user;
                for d in &devices {
                    fetched_devices
                        .push(user_jid.with_device_hosting(d.device_id(), d.is_hosted()));
                }
            }

            planned_users.push(user_list.user.to_non_ad());
            device_records.push(wacore::store::traits::DeviceListRecord {
                user: std::sync::Arc::from(user_list.user.user.as_str()),
                devices: devices.into_boxed_slice(),
                timestamp: self.runtime.wall_time_secs(),
                phash: user_list.phash.clone().map(Box::<str>::from),
                raw_id,
            });
            if track_subjects {
                accepted_subjects.push(Some(&user_list.user));
            }
        }

        if track_subjects && device_records.len() > 1 {
            // Storage and cache keep the last row for each canonical account.
            // Verify every row first, then return exactly that same snapshot.
            let mut last_by_account =
                std::collections::HashMap::with_capacity(device_records.len());
            let mut duplicate = false;
            for (position, record) in device_records.iter().enumerate() {
                let key = self.canonical_device_record_key(&record.user).await;
                if let Some(previous) = last_by_account.insert(key, position) {
                    accepted_subjects[previous] = None;
                    duplicate = true;
                }
            }
            if duplicate {
                // Cleanup and storage follow the final canonical
                // roster, not every alias row: a superseded row's
                // removals and reset were planned against a roster
                // that never lands, and running them would delete
                // state for devices the final roster still lists.
                // Collapse the records with their cleanup, so a
                // partial backend write cannot commit a superseded
                // row whose cleanup was already filtered away.
                pending_removals.retain(|(position, _, _, _)| {
                    position.is_none_or(|position| accepted_subjects[position].is_some())
                });
                pending_identity_resets.retain(|reset| {
                    reset
                        .record_position
                        .is_none_or(|position| accepted_subjects[position].is_some())
                });
                let mut position = 0;
                device_records.retain(|_| {
                    let accepted = accepted_subjects[position].is_some();
                    position += 1;
                    accepted
                });
                planned_users.retain(|user| {
                    accepted_subjects
                        .iter()
                        .flatten()
                        .any(|subject| subject.to_non_ad() == *user)
                        || pending_identity_resets.iter().any(|reset| {
                            reset.record_position.is_none() && reset.user.to_non_ad() == *user
                        })
                });
                fetched_devices.clear();
                for (subject, record) in
                    accepted_subjects.into_iter().flatten().zip(&device_records)
                {
                    fetched_devices.extend(record.devices.iter().map(|device| {
                        subject.with_device_hosting(device.device_id(), device.is_hosted())
                    }));
                }
            }
        }

        // A reset-only invalidation must not delete a roster a
        // sibling alias row in this same response publishes under
        // the same canonical key. When a sibling replacement
        // exists, the reset rides on it instead of invalidating.
        if pending_identity_resets
            .iter()
            .any(|reset| reset.record_position.is_none() && reset.invalidate_registry)
            && !device_records.is_empty()
        {
            let mut record_keys = Vec::with_capacity(device_records.len());
            for record in &device_records {
                record_keys.push(self.canonical_device_record_key(&record.user).await);
            }
            for reset in &mut pending_identity_resets {
                if reset.record_position.is_some() || !reset.invalidate_registry {
                    continue;
                }
                let key = self.canonical_device_record_key(&reset.user.user).await;
                if let Some(position) = record_keys.iter().position(|record_key| *record_key == key)
                {
                    reset.replacement = Some(device_records[position].clone());
                    reset.invalidate_registry = false;
                }
            }
        }

        if maintenance.is_none()
            && (!identity_updates.is_empty()
                || !pending_identity_resets.is_empty()
                || !pending_removals.is_empty())
        {
            return Err(DeviceListMaintenanceRequired.into());
        }

        Ok(DeviceListPlan {
            fetched_devices,
            device_records,
            planned_users,
            identity_updates,
            pending_identity_resets,
            pending_removals,
        })
    }

    /// Apply the accepted plan only after nonblocking device ownership admission;
    /// eviction callbacks and planning finish before new trust is stored.
    async fn commit_device_list_plan(
        &self,
        plan: DeviceListPlan<'_>,
        guard: &crate::client::device_topology::DeviceRegistryMutationGuard<'_>,
        context: DeviceListIdentityContext<'_>,
        maintenance: Option<&SignalMaintenance<'_>>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        let DeviceListPlan {
            fetched_devices,
            device_records,
            planned_users,
            identity_updates,
            pending_identity_resets,
            pending_removals,
        } = plan;
        // Last gate before the first mutation of this commit. Planning
        // above this call awaited mapping and identity reads after the
        // registry admission check, so a scope that retired during
        // planning stops here, before any trust or registry write.
        if let Some(scope) = context.refresh_scope
            && !scope.is_live(self)
        {
            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        // Keep the durable old topology until every companion removal finishes.
        // It is the retry record if any cleanup operation fails. Only then may
        // invalidation and the verified identity replacement consume that history.
        if !identity_updates.is_empty() {
            // Admit the whole key-update batch before its first cleanup. A
            // failed try must return through every topology guard before the
            // worker can await ownership. Staging and registry cache callbacks
            // stay outside this identity-write fence, as before.
            let ownership = self
                .persistence_manager
                .try_lock_device_ownership()
                .ok_or(DeviceListOwnershipBusy)?;
            let proof = DeviceListOwnershipProof::new(&ownership);
            let reactions = context
                .reactions
                .ok_or(DeviceSyncErrorKind::AdvPublicationLacksReactionOwnership)?;
            for update in identity_updates {
                self.apply_adv_identity_update(
                    update,
                    guard,
                    maintenance.ok_or(DeviceListMaintenanceRequired)?,
                    proof,
                    reactions,
                )
                .await?;
            }
            drop(ownership);
        }

        // Lists without trust changes publish before destructive cleanup so a
        // failed write preserves their previous sessions. Key replacements above
        // already cleared and invalidated the old trust epoch. Everything here
        // runs under the mapping and registry guards.
        //
        // One batched backend write for the whole usync response — for
        // large groups this collapses N spawn_blocking SQLite hops into
        // a single transaction, which dominated the per-send wall-clock.
        if let Some(maintenance) = maintenance {
            maintenance.ensure_current()?;
        }
        // Extract the planned records before they move into the
        // publish call. On a backend error the batch may have
        // committed a prefix (the default trait impl loops per row;
        // SQLite is transactional), and this map is the only record
        // of what each user's new record was supposed to be.
        let mut planned_rosters: std::collections::HashMap<String, PlannedDeviceRecord> =
            std::collections::HashMap::new();
        if !pending_removals.is_empty() || !pending_identity_resets.is_empty() {
            for record in &device_records {
                planned_rosters.insert(
                    record.user.to_string(),
                    PlannedDeviceRecord::from_record(record),
                );
            }
        }
        // Origin binding for the cache-repair enqueue below, captured
        // before the publish await: sampling the account after it
        // would assign this refresh's users to a replacement account
        // that landed while publication was pending.
        let origin = context
            .refresh_scope
            .is_none()
            .then(|| self.device_sync_account_and_revision());
        // A cache insert failure after the durable ACK is deferred,
        // not fatal yet: the cleanup below is owed by the durable
        // commit and must run before the failure is reported for
        // retry. A backend failure is different: the batch may have
        // committed a prefix, so first determine per cleanup user
        // whether their planned roster is the durable row and run
        // the cleanup only for those users. The rest is retained,
        // not dropped: a failed read cannot prove the row did not
        // land, and a cached replacement can hide the old roster
        // from the retry's replan. The drain rechecks each retained
        // removal against the then-current roster before deleting,
        // so retaining an uncommitted plan cannot delete state the
        // surviving roster still lists.
        let mut deferred_cache_error = None;
        let mut backend_error = None;
        let mut committed_users: Option<std::collections::HashSet<Jid>> = None;
        match self
            .update_device_lists_guarded_scoped(device_records, guard, context.refresh_scope)
            .await
        {
            Ok(crate::client::device_topology::DeviceListBatchPublishOutcome::Published) => {}
            Ok(
                crate::client::device_topology::DeviceListBatchPublishOutcome::CacheFailedAfterDurable(
                    error,
                    aliases_evicted,
                ),
            ) => deferred_cache_error = Some((error, aliases_evicted)),
            Err(error) => {
                backend_error = Some(error);
                committed_users = Some(
                    self.committed_cleanup_users(
                        &pending_removals,
                        &pending_identity_resets,
                        &planned_rosters,
                    )
                    .await,
                );
            }
        }
        let (mut cleanup, retain_later) = Self::retained_cleanup(
            pending_removals,
            pending_identity_resets,
            committed_users.as_ref(),
        );
        let cleanup_result = self
            .run_device_list_cleanup(&mut cleanup, maintenance, guard, context.refresh_scope)
            .await;
        if let Err(cleanup_error) = cleanup_result {
            let mut unfinished = cleanup;
            unfinished.extend(retain_later);
            return self.fail_commit_cleanup(
                unfinished,
                DeviceListCommitFailure {
                    cleanup: cleanup_error,
                    backend: backend_error,
                },
                &deferred_cache_error,
                &planned_users,
                &context,
                &origin,
            );
        }
        if let Some(error) = backend_error {
            if !retain_later.is_empty()
                && !self.retain_unfinished_commit_cleanup(retain_later, &context, &origin)
            {
                warn!(
                    "Device-list cleanup retained after a backend publish failure \
                     was dropped with its binding after the account moved"
                );
            }
            return Err(error.into());
        }

        self.finish_device_list_commit(
            fetched_devices,
            planned_users,
            context,
            origin,
            deferred_cache_error,
        )
        .await
    }

    /// Cold tail of `commit_device_list_plan` when cleanup itself
    /// failed: retain the unfinished work under the originating
    /// binding, queue the deferred cache repair, then report the
    /// error. Outlined so the commit state machine does not carry
    /// this branch.
    #[inline(never)]
    fn fail_commit_cleanup(
        &self,
        unfinished: Vec<crate::pending_device_sync::RetainedDeviceCleanup>,
        failure: DeviceListCommitFailure,
        deferred_cache_error: &Option<(wacore::store::error::StoreError, bool)>,
        planned_users: &[Jid],
        context: &DeviceListIdentityContext<'_>,
        origin: &Option<(Option<Jid>, u64)>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        let DeviceListCommitFailure {
            cleanup: cleanup_error,
            backend: backend_error,
        } = failure;
        // The replacement roster is durable, so the unfinished
        // cleanup cannot be replanned from it. Retain it under
        // the originating binding (the scoped refresh's, or the
        // origin captured before publication) and queue the
        // users: the next scoped refresh drains it before it may
        // succeed, instead of retiring the user over a stale
        // sender-key row or an uncleared reset.
        if !self.retain_unfinished_commit_cleanup(unfinished, context, origin) {
            warn!(
                "Device-list cleanup failed after the account moved; \
                 dropping the retained cleanup with its binding: {cleanup_error:?}"
            );
        }
        // The deferred cache failure still owes its repair
        // queueing: returning here would skip
        // finish_device_list_commit, and on the unscoped path
        // nothing else queues the planned users.
        if let Some((error, _)) = deferred_cache_error {
            let (account, revision) = match context.refresh_scope {
                Some(scope) => (scope.account.clone(), scope.account_revision),
                None => origin.clone().expect("unscoped commit captured its origin"),
            };
            self.requeue_planned_for_cache_repair(planned_users, &account, revision, error);
        }
        if let Some(error) = backend_error {
            warn!(
                "Device-list cleanup for committed users failed after a backend publish \
                 failure; keeping the original backend error: {cleanup_error:?}"
            );
            return Err(error.into());
        }
        Err(cleanup_error)
    }

    /// Retain unfinished commit cleanup under the binding the commit
    /// originated under: the scoped refresh's own, or the origin
    /// captured before publication for unscoped commits. Returns
    /// whether the queue accepted the work under that binding.
    #[inline(never)]
    fn retain_unfinished_commit_cleanup(
        &self,
        cleanup: Vec<crate::pending_device_sync::RetainedDeviceCleanup>,
        context: &DeviceListIdentityContext<'_>,
        origin: &Option<(Option<Jid>, u64)>,
    ) -> bool {
        let (account, revision) = match context.refresh_scope {
            Some(scope) => (scope.account.clone(), scope.account_revision),
            None => origin.clone().expect("unscoped commit captured its origin"),
        };
        self.pending_device_sync
            .retain_cleanup(cleanup, account.as_ref(), revision, || {
                self.device_sync_account_and_revision()
            })
    }

    /// Tail of `commit_device_list_plan` after cleanup ran: report a
    /// deferred cache failure (requeueing for repair first), run the
    /// publication recheck, then return the fetched devices. Outlined
    /// so the commit state machine does not carry this branch.
    #[inline(never)]
    async fn finish_device_list_commit(
        &self,
        fetched_devices: Vec<Jid>,
        planned_users: Vec<Jid>,
        context: DeviceListIdentityContext<'_>,
        origin: Option<(Option<Jid>, u64)>,
        deferred_cache_error: Option<(wacore::store::error::StoreError, bool)>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        if let Some((error, aliases_evicted)) = deferred_cache_error {
            if context.refresh_scope.is_none() && aliases_evicted {
                // Unscoped resolution: the durable write and the
                // cleanup above succeeded and every stale alias was
                // confirmed evicted, so only cache repopulation is
                // still owed and later reads fall through to the
                // durable roster. Failing here would block a live
                // send (for example a history send) on a cache-only
                // fault; requeue the planned users for the offline
                // device sync instead, which repopulates the cache on
                // the next flush. With an eviction unconfirmed a
                // stale cache entry may still shadow the durable row
                // and a group reread could return the old device
                // list, so the error propagates below exactly as it
                // does for scoped callers, whose ACK stays withheld
                // for a scoped retry. Backend or cleanup failures
                // above still propagate for everyone.
                let (account, revision) = origin.expect("unscoped branch captured its origin");
                self.requeue_planned_for_cache_repair(&planned_users, &account, revision, &error);
                return Ok(fetched_devices);
            }
            // Scoped refreshes and unconfirmed evictions still
            // return the error, but the cache repair is queued
            // under the originating binding first: releasing the
            // claim without it would leave the stale cache row
            // shadowing the durable roster with no retry owed.
            let (account, revision) = match context.refresh_scope {
                Some(scope) => (scope.account.clone(), scope.account_revision),
                None => origin.expect("unscoped commit captured its origin"),
            };
            self.requeue_planned_for_cache_repair(&planned_users, &account, revision, &error);
            return Err(error.into());
        }

        // Publication recheck: retained cleanup another drain still
        // owns (or restored after failing) for these users means
        // this refresh cannot report success over cleanup still
        // owed, even though its own roster landed.
        if let Some(scope) = context.refresh_scope {
            let cleanup_users = self.cleanup_users_with_aliases(&planned_users).await;
            if self.pending_device_sync.has_cleanup(
                &cleanup_users,
                scope.account.as_ref(),
                scope.epoch,
                scope.account_revision,
            ) {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
        }

        Ok(fetched_devices)
    }

    /// Cold backend-failure reconciliation, outlined from the commit
    /// state machine: determine per cleanup user whether their
    /// planned roster is the durable row. The batch may have
    /// committed a prefix (the default trait impl loops per row;
    /// SQLite is transactional), and only committed users may run
    /// their cleanup.
    #[inline(never)]
    async fn committed_cleanup_users(
        &self,
        pending_removals: &[(Option<usize>, &Jid, u16, Option<u32>)],
        pending_identity_resets: &[PendingIdentityReset<'_>],
        planned_rosters: &std::collections::HashMap<String, PlannedDeviceRecord>,
    ) -> std::collections::HashSet<Jid> {
        // Membership in a set, first-seen order in the vec: a backend
        // batch failing for many distinct users must not rescan the
        // accumulated list per user.
        let mut cleanup_users: Vec<Jid> = Vec::new();
        let mut seen_cleanup_users = std::collections::HashSet::new();
        for (_, user, _, _) in pending_removals {
            let user = user.to_non_ad();
            if seen_cleanup_users.insert(user.clone()) {
                cleanup_users.push(user);
            }
        }
        for reset in pending_identity_resets {
            let user = reset.user.to_non_ad();
            if seen_cleanup_users.insert(user.clone()) {
                cleanup_users.push(user);
            }
        }
        let mut committed = std::collections::HashSet::new();
        let backend = self.persistence_manager.backend();
        for user in &cleanup_users {
            let lookup_keys = self.device_registry_lookup_keys(&user.user).await;
            // The cleanup user must be judged against its own planned
            // record, never another alias's: a mapped PN/LID pair can
            // carry two different signed rows in one batch, and the
            // canonical row landing must not authorize the other
            // alias's cleanup (its removals are derived from a roster
            // that never landed).
            let Some(planned) = planned_rosters.get(user.user.as_str()) else {
                continue;
            };
            for key in &lookup_keys {
                match backend.get_devices(key).await {
                    Ok(Some(row)) => {
                        if planned.matches(&row) {
                            committed.insert(user.clone());
                        }
                        break;
                    }
                    Ok(None) => {}
                    Err(read_error) => {
                        warn!(
                            "Failed to read the durable device roster for {} after a \
                             backend publish failure: {read_error}; treating it as \
                             uncommitted",
                            user.observe()
                        );
                        break;
                    }
                }
            }
        }
        committed
    }

    /// Cold cache-repair requeue, outlined from the commit state
    /// machine. The durable write and cleanup succeeded and every
    /// stale alias was confirmed evicted, so only cache repopulation
    /// is owed; queue the planned users under the origin binding for
    /// the next offline flush instead of failing the caller.
    #[inline(never)]
    fn requeue_planned_for_cache_repair(
        &self,
        planned_users: &[Jid],
        account: &Option<Jid>,
        revision: u64,
        error: &wacore::store::error::StoreError,
    ) {
        warn!(
            "Device registry cache write failed after the durable commit for {} \
             planned user(s); requeueing them for the offline device sync instead \
             of failing the send: {error}",
            planned_users.len()
        );
        let mut queued = std::collections::HashSet::new();
        for user in planned_users {
            if queued.insert(user.clone()) {
                self.pending_device_sync
                    .add_offline(user, account.as_ref(), revision, || {
                        self.device_sync_account_and_revision()
                    });
            }
        }
    }

    /// Group planned removals and identity resets into retained
    /// cleanup entries, one per user, split into work that may run
    /// now and work to retain. On a backend-error partial commit,
    /// `committed_users` limits running work to users whose planned
    /// roster actually landed; every other user's plan is retained
    /// (the write outcome is unknown or a cached replacement may
    /// hide the old roster from a replan) and the drain rechecks it
    /// against the then-current roster before deleting anything.
    #[inline(never)]
    fn retained_cleanup(
        pending_removals: Vec<(Option<usize>, &Jid, u16, Option<u32>)>,
        pending_identity_resets: Vec<PendingIdentityReset<'_>>,
        committed_users: Option<&std::collections::HashSet<Jid>>,
    ) -> (
        Vec<crate::pending_device_sync::RetainedDeviceCleanup>,
        Vec<crate::pending_device_sync::RetainedDeviceCleanup>,
    ) {
        use crate::pending_device_sync::{RetainedDeviceCleanup, RetainedIdentityReset};
        let mut run_now: Vec<RetainedDeviceCleanup> = Vec::new();
        let mut retain_later: Vec<RetainedDeviceCleanup> = Vec::new();
        // Indexed grouping: a full chunk can carry one removal per
        // distinct user, where a linear scan per removal is
        // quadratic under the registry guard.
        let mut run_index: std::collections::HashMap<Jid, usize> = std::collections::HashMap::new();
        let mut retain_index: std::collections::HashMap<Jid, usize> =
            std::collections::HashMap::new();
        fn entry_for<'a>(
            entries: &'a mut Vec<RetainedDeviceCleanup>,
            index: &mut std::collections::HashMap<Jid, usize>,
            user: &Jid,
        ) -> &'a mut RetainedDeviceCleanup {
            let user = user.to_non_ad();
            match index.get(&user) {
                Some(&position) => &mut entries[position],
                None => {
                    index.insert(user.clone(), entries.len());
                    entries.push(RetainedDeviceCleanup {
                        user,
                        removals: Vec::new(),
                        reset: None,
                        pending_registry_invalidation: None,
                        in_flight: false,
                    });
                    entries.last_mut().expect("entry just pushed")
                }
            }
        }
        for (_, user, device_id, key_index) in pending_removals {
            let (entries, index) = if committed_users
                .is_some_and(|committed| !committed.contains(&user.to_non_ad()))
            {
                (&mut retain_later, &mut retain_index)
            } else {
                (&mut run_now, &mut run_index)
            };
            entry_for(entries, index, user)
                .removals
                .push((device_id, key_index));
        }
        for reset in pending_identity_resets {
            let (entries, index) = if committed_users
                .is_some_and(|committed| !committed.contains(&reset.user.to_non_ad()))
            {
                (&mut retain_later, &mut retain_index)
            } else {
                (&mut run_now, &mut run_index)
            };
            entry_for(entries, index, reset.user).reset = Some(RetainedIdentityReset {
                previous: reset.previous,
                replacement: reset.replacement,
                invalidate_registry: reset.invalidate_registry,
            });
        }
        (run_now, retain_later)
    }

    /// Expand cleanup lookup users with their verified PN/LID
    /// alias, so retained cleanup keyed by the committing
    /// response's namespace is found from either side. Only a
    /// verified mapping expands the set; equal digits in unrelated
    /// namespaces stay distinct. Returns the dedup index itself, so
    /// the drain reuses this one set for its cleanup membership
    /// checks (has, begin, settle) instead of rebuilding it or
    /// scanning a user list per retained entry. An empty input
    /// returns an empty set without allocating.
    #[inline(never)]
    async fn cleanup_users_with_aliases(&self, users: &[Jid]) -> std::collections::HashSet<Jid> {
        let mut seen = std::collections::HashSet::with_capacity(users.len());
        for user in users {
            let user = user.to_non_ad();
            let alias = if user.is_pn() {
                self.lid_pn_cache
                    .get_current_lid(&user.user)
                    .await
                    .map(|lid| Jid::lid(lid.as_str()))
            } else if user.is_lid() {
                self.lid_pn_cache
                    .get_phone_number(&user.user)
                    .await
                    .map(|pn| Jid::pn(pn.as_str()))
            } else {
                None
            };
            seen.insert(user);
            if let Some(alias) = alias {
                seen.insert(alias);
            }
        }
        seen
    }

    /// Run cleanup owed by a durable publish, removing each entry
    /// (and each finished step within it) from `entries` as it
    /// completes. The replacement roster is already committed, so
    /// replanning cannot rediscover this work: on failure or
    /// cancellation the unfinished remainder stays in `entries`
    /// (the failed step included; every step is idempotent) for the
    /// caller to retain under the originating binding.
    ///
    /// Every entry is attempted once per round, in its original
    /// order: one user's failure must not block the cleanup owed to
    /// the users behind it, and reordering the queue to work around
    /// a failure would only move the blockage. The first failure is
    /// returned after the round, with only the failed entries left
    /// in `entries` in their original order. A stale refresh scope
    /// aborts the round instead, since no entry may run for an
    /// account that has moved.
    #[inline(never)]
    async fn run_device_list_cleanup(
        &self,
        entries: &mut Vec<crate::pending_device_sync::RetainedDeviceCleanup>,
        maintenance: Option<&SignalMaintenance<'_>>,
        guard: &crate::client::device_topology::DeviceRegistryMutationGuard<'_>,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<(), DeviceSyncError> {
        let mut first_error = None;
        // Failed entries compact into the front of `entries` as the
        // round advances, so the finished ones drop out in one
        // truncate at the end instead of a shifting remove per
        // entry. Completed entries between `write` and `read` only
        // hold emptied steps, so a cancellation in between retains
        // idempotent work at worst.
        let mut write = 0;
        let mut read = 0;
        while read < entries.len() {
            let result = self
                .run_one_device_list_cleanup(&mut entries[read], maintenance, guard, scope)
                .await;
            match result {
                Ok(()) => read += 1,
                Err(error) if matches!(error.kind(), DeviceSyncErrorKind::StaleDeviceResponse) => {
                    entries.drain(write..read);
                    return Err(error);
                }
                Err(error) => {
                    if write != read {
                        entries.swap(write, read);
                    }
                    write += 1;
                    read += 1;
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        entries.truncate(write);
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Run one retained cleanup entry to completion or to its first
    /// failing step.
    ///
    /// Entries a drain owns (`in_flight`) are replayed against a
    /// roster that may have moved since the plan was retained: a
    /// removal whose device the current roster lists again is
    /// dropped instead of deleting the session a later send
    /// installed for it, and a reset whose stale roster has already
    /// been replaced is dropped instead of clearing the
    /// replacement's state. Commit-path entries run against the
    /// roster they just published and need no such recheck.
    #[inline(never)]
    async fn run_one_device_list_cleanup(
        &self,
        entry: &mut crate::pending_device_sync::RetainedDeviceCleanup,
        maintenance: Option<&SignalMaintenance<'_>>,
        guard: &crate::client::device_topology::DeviceRegistryMutationGuard<'_>,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<(), DeviceSyncError> {
        if entry.in_flight {
            // Durable read, not the cache: after a failed backend
            // write with unconfirmed eviction the cache can hold
            // the new roster while the durable row still lists
            // the device — trusting the cache would delete state
            // the surviving roster owns. The backend read takes
            // no registry guard, so no reacquire deadlock. A
            // failed read is not a missing roster: the entry
            // stays queued and nothing is deleted unchecked.
            let backend = self.persistence_manager.backend();
            let mut current = None;
            for key in self.device_registry_lookup_keys(&entry.user.user).await {
                match backend.get_devices(&key).await {
                    Ok(Some(row)) => {
                        current = Some(row);
                        break;
                    }
                    Ok(None) => {}
                    Err(error) => return Err(DeviceSyncError::from(error)),
                }
            }
            // The read awaited; an account change during it
            // must not let this drain delete current state.
            if let Some(scope) = scope
                && !scope.is_live(self)
            {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            if let Some(current) = &current {
                entry.removals.retain(|(device_id, key_index)| {
                    !current.devices.iter().any(|device| {
                        device.device_id() == *device_id && device.key_index() == *key_index
                    })
                });
                // A reset's own replacement landing does not
                // prove its cleanup finished; only a roster
                // matching neither side is a later update that
                // supersedes the step. The pending invalidation
                // judges by the evidence it carried from the
                // consumed reset the same way, so a successor
                // roster is never deleted as the doomed row.
                // A reset with a replacement runs only once the saved
                // row matches that replacement: while the row still
                // matches `previous`, the replacement never landed
                // (e.g. a rejected write) and clearing the previous
                // sessions would strand the surviving roster. The
                // retry query replans the reset if the replacement
                // lands later. Reset-only entries (no replacement)
                // keep the previous-row match.
                let own_commit =
                    |reset: &crate::pending_device_sync::RetainedIdentityReset| match &reset
                        .replacement
                    {
                        Some(replacement) => {
                            PlannedDeviceRecord::from_record(replacement).matches(current)
                        }
                        None => PlannedDeviceRecord::from_record(&reset.previous).matches(current),
                    };
                if entry.reset.as_ref().is_some_and(|reset| !own_commit(reset)) {
                    entry.reset = None;
                }
                if entry
                    .pending_registry_invalidation
                    .as_ref()
                    .is_some_and(|reset| !own_commit(reset))
                {
                    entry.pending_registry_invalidation = None;
                }
            }
        }
        while let Some(&(device_id, _)) = entry.removals.first() {
            let outcome = async {
                if device_id != 0 {
                    let maintenance = maintenance.ok_or(DeviceListMaintenanceRequired)?;
                    self.delete_sessions_for_devices_unflushed(&entry.user.user, &[device_id])
                        .await;
                    maintenance.flush().await?;
                }
                self.delete_sender_key_rows_for_device(&entry.user.user, device_id)
                    .await
                    .map_err(DeviceSyncError::from)
            }
            .await;
            if let Err(error) = outcome {
                // Bias the live cache toward redistribution so a
                // removed-then-readded device cannot ride a stale
                // warm mark past the SKDM it needs.
                self.sender_key_device_cache
                    .invalidate_entries_for_device(&entry.user.user, device_id)
                    .await;
                return Err(error);
            }
            entry.removals.remove(0);
        }
        if entry.reset.is_some() {
            let outcome = async {
                let reset = entry.reset.as_ref().expect("reset checked present");
                for device in &reset.previous.devices {
                    if device.device_id() != 0
                        && let Err(e) = self
                            .delete_sender_key_rows_for_device(&entry.user.user, device.device_id())
                            .await
                    {
                        self.sender_key_device_cache
                            .invalidate_entries_for_device(&entry.user.user, device.device_id())
                            .await;
                        return Err(DeviceSyncError::from(e));
                    }
                }
                maintenance
                    .ok_or(DeviceListMaintenanceRequired)?
                    .clear_device_record(&entry.user.user, &reset.previous)
                    .await
                    .map_err(DeviceSyncError::from)
            }
            .await;
            outcome?;
            // The invalidation is its own retained step from
            // here: a failure or cancellation below must not
            // drop it with the consumed reset, and the Signal
            // cleanup above must not repeat on retry. The
            // consumed reset rides along as the evidence the
            // retry judges a successor roster against.
            if let Some(reset) = entry.reset.take().filter(|reset| reset.invalidate_registry) {
                entry.pending_registry_invalidation = Some(reset);
            }
        }
        if entry.pending_registry_invalidation.is_some() {
            self.try_invalidate_device_cache_guarded(&entry.user.user, guard)
                .await
                .map_err(DeviceSyncError::from)?;
            entry.pending_registry_invalidation = None;
        }
        Ok(())
    }

    /// Re-sync own device list from the server. Mirrors WA Web `syncMyDeviceList`:
    /// sends the cached per-user `device_hash` so the server answers "unchanged"
    /// (by omitting the user) instead of returning the full list on every reconnect.
    /// On a changed list the server returns it and we update; omitted users keep
    /// their cache.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.usync.sync_own_device_list",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub(crate) async fn sync_own_device_list(&self) -> Result<(), DeviceSyncError> {
        let device_snapshot = self.persistence_manager.get_device_snapshot();

        let mut jids = Vec::with_capacity(2);
        let mut hashes: std::collections::HashMap<Jid, (String, i64)> =
            std::collections::HashMap::new();
        for own in device_snapshot.pn.iter().chain(device_snapshot.lid.iter()) {
            let bare = own.to_non_ad();
            // Carry the cached device_hash so an unchanged list is skipped server-side.
            if let Some(record) = self.load_device_record_for_jid(&bare).await
                && let Some(phash) = record.phash
            {
                hashes.insert(bare.clone(), (String::from(phash), record.timestamp));
            }
            jids.push(bare);
        }

        if jids.is_empty() {
            return Ok(());
        }

        let sid = self.generate_request_id();
        let spec = DeviceListSpec::with_hashes(jids, sid, hashes);
        let authentication_epoch = self.signal_cache.identity_continuity.primary_snapshot();
        let response = self.execute_device_list_query(spec, false, None).await?;
        // `process_device_list_response` only touches users the server actually
        // returned, so unchanged (omitted) own devices keep their cache.
        let devices = self
            .process_device_list_response_in_epoch(
                &response,
                crate::cache::Freshness::CachePreferred,
                None,
                authentication_epoch,
                None,
            )
            .await?;
        log::info!(
            "Re-synced own device list: {} device(s) updated",
            devices.len()
        );
        Ok(())
    }

    /// Account the offline queue is bound to: the effective paired
    /// identity (PN when known, else LID) as a bare Jid. The server
    /// is part of the key, so the same digit string under the other
    /// server is a different account. Learning the non-effective
    /// pairing keeps this identity and the manager revision stable,
    /// so work queued PN-only still drains after the LID arrives.
    /// The bound account identity and manager account revision read
    /// as one coherent snapshot pair.
    #[inline(never)]
    pub(crate) fn device_sync_account_and_revision(&self) -> (Option<Jid>, u64) {
        let (snapshot, revision) = self
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        let account = crate::store::persistence_manager::effective_paired_identity(
            snapshot.pn.as_ref(),
            snapshot.lid.as_ref(),
        )
        .map(|jid| jid.to_non_ad());
        (account, revision)
    }

    /// Whether work claimed under `account` at `epoch` and `revision`
    /// may still act. The snapshot identity and revision must still
    /// match, and no bind or terminal clear may have advanced the
    /// epoch since the claim.
    #[inline(never)]
    pub(crate) fn device_sync_binding_current(
        &self,
        account: &Option<Jid>,
        epoch: u64,
        revision: u64,
    ) -> bool {
        let (current_account, current_revision) = self.device_sync_account_and_revision();
        current_account.as_ref() == account.as_ref()
            && current_revision == revision
            && self.pending_device_sync.epoch_current(epoch)
    }

    /// Capture the scope for one refresh claimed under `account` at
    /// `epoch`. `None` when no authenticated connection is live to bind
    /// to, in which case the refresh must not invalidate or query.
    pub(crate) fn capture_device_refresh_scope(
        &self,
        account: &Option<Jid>,
        epoch: u64,
        account_revision: u64,
        generation: u64,
    ) -> Option<DeviceRefreshScope> {
        let connection = self.capture_connection_scope().ok()?;
        if connection.generation != generation {
            return None;
        }
        let strong = self.self_weak.get()?.upgrade()?;
        if !std::ptr::eq(std::sync::Arc::as_ptr(&strong), self) {
            return None;
        }
        Some(DeviceRefreshScope {
            client: std::sync::Arc::downgrade(&strong),
            generation: connection.generation,
            shutdown: connection.shutdown.clone(),
            socket: connection.socket.clone(),
            account: account.clone(),
            epoch,
            account_revision,
        })
    }

    /// WA Web: `doPendingDeviceSync()` — flush batched unknown-device users.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.usync.flush_pending_device_sync",
            level = "debug",
            skip_all
        )
    )]
    #[inline(never)]
    pub(crate) async fn flush_pending_device_sync(self: &std::sync::Arc<Self>) {
        // One peek reads the binding the entries were queued under.
        // The scope binds to that queued account and epoch before the
        // conditional take, so a replacement in between cannot make
        // this flush rebind the queue back to a stale account. The
        // peek allocates nothing on the normal no-work flush.
        let Some((queued_account, epoch, queued_revision)) =
            self.pending_device_sync.queued_binding()
        else {
            return;
        };
        let generation = self
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        let Some(scope) =
            self.capture_device_refresh_scope(&queued_account, epoch, queued_revision, generation)
        else {
            return;
        };
        let Some(pending) = self.pending_device_sync.take_offline_scoped(
            queued_account.as_ref(),
            epoch,
            queued_revision,
            || self.device_sync_account_and_revision(),
        ) else {
            return;
        };
        if pending.is_empty() {
            return;
        }

        debug!("Flushing pending device sync for {} users", pending.len());

        // The taken entries are out of the queue while the flush runs, so a
        // failure or a dropped future must put them back or the work is
        // lost when the next connection cleans up. Success disarms the
        // guard. Entries queued during the flush stay queued either way,
        // and no retry is scheduled here: the next offline flush or the
        // next online arrival for a user is the retry trigger. The guard
        // carries the binding it took the entries under, so a flush
        // that finishes after an account change or terminal shutdown
        // cannot put the old account's users back. The guard closure
        // re-reads the live account and revision under the queue lock
        // at requeue time, so an identity change that made no queue
        // call (and so no rebind) still drops the held work instead
        // of accepting it and waking the replacement connection. The
        // binding is also rechecked before invalidating and before
        // querying, so this task never acts on a replacement account.
        let client = std::sync::Arc::clone(self);
        let scope_generation = scope.generation();
        let mut guard = scopeguard::guard(
            (pending, epoch, queued_revision, false),
            move |(pending, epoch, revision, committed)| {
                if !committed
                    && client
                        .pending_device_sync
                        .requeue_offline(&pending, epoch, revision, || {
                            client.device_sync_account_and_revision()
                        })
                    && client
                        .connection_generation
                        .load(std::sync::atomic::Ordering::SeqCst)
                        != scope_generation
                {
                    // This flush retired onto a replacement connection
                    // whose own offline flush may already have drained
                    // past the empty queue while this work was held.
                    // One follow-up drain on the live connection picks
                    // the requeued users up; a failure there requeues
                    // under the live generation and wakes nothing.
                    spawn_pending_device_sync_flush(std::sync::Arc::clone(&client));
                }
            },
        );

        // The scope is rechecked per user in the loop, at send time
        // inside the scoped query, and again before success disarms the
        // guard. The IB select only protects the two-second delay, and
        // the shutdown signal can fire without a generation bump, so the
        // scope carries both. Returning here drops the guard, whose
        // requeue is accepted only under the original binding.
        if !scope.is_live(self) {
            return;
        }
        // Wire-bounded chunks; the guard owns all remaining work
        // across awaits, so failure or retirement requeues exactly it.
        let taken_count = guard.0.len();
        let mut deferred = 0usize;
        let mut total_devices = 0usize;
        while deferred < guard.0.len() {
            let chunk_end = (deferred + DEVICE_SYNC_CHUNK_MAX).min(guard.0.len());
            // No pre-fetch deletion: the direct fetch bypasses cache
            // reads for satisfaction, and the previous records stay in
            // place for verification and cleanup until a reply
            // publishes over them. A failed or omitted reply therefore
            // keeps the old roster instead of erasing it.
            if !scope.is_live(self) {
                return;
            }
            let devices =
                match Box::pin(self.get_user_devices_scoped(&guard.0[deferred..chunk_end], &scope))
                    .await
                {
                    Ok(devices) => devices,
                    Err(e) => {
                        warn!(
                            "Pending device sync failed, {} users stay queued: {e:?}",
                            guard.0.len()
                        );
                        return;
                    }
                };
            if !scope.is_live(self) {
                warn!(
                    "Pending device sync finished after its connection retired, {} users stay queued",
                    guard.0.len()
                );
                return;
            }
            total_devices += devices.len();
            let resolved = self
                .chunk_resolved_users(&guard.0[deferred..chunk_end], &devices)
                .await;
            // Resolution awaited mapping reads. Recheck before
            // retiring anything from the guard's remaining work.
            if !scope.is_live(self) {
                return;
            }
            deferred += retire_chunk(&mut guard.0, deferred, chunk_end, &resolved);
        }
        if guard.0.is_empty() {
            guard.3 = true;
            debug!(
                "Pending device sync completed: {} devices across {} users",
                total_devices, taken_count
            );
        } else {
            warn!(
                "Pending device sync finished with {} users unresolved, they stay queued",
                guard.0.len()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::Freshness;
    use crate::test_utils::create_test_client;
    use wacore::libsignal::protocol::{ProtocolAddress, SessionRecord};
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};
    use wacore::types::jid::JidExt;

    #[test]
    fn primary_fallback_matches_account_family_and_keeps_requested_order() {
        use wacore_binary::Server;
        for n in [0, 8, 59, 60, 512] {
            let mut users: Vec<_> = (0..n).map(|i| Jid::lid(format!("70000{i:07}"))).collect();
            let mut devices: Vec<_> = users.iter().rev().map(|user| user.with_device(4)).collect();
            let pn = Jid::pn("12025550112");
            let lid = Jid::lid(pn.user.clone());
            let absent = Jid::new("701001", Server::HostedLid);
            users.extend([
                lid.clone(),
                pn.clone(),
                absent.clone(),
                Jid::new("101", Server::Group),
            ]);
            devices.push(Jid::new(pn.user.clone(), Server::Hosted).with_device(3));
            assert_eq!(
                Client::group_primary_fallback_candidates(&users, &devices),
                [lid, absent.clone()],
            );
            devices.push(Jid::new(pn.user.clone(), Server::HostedLid));
            devices.push(Jid::lid(absent.user));
            assert!(Client::group_primary_fallback_candidates(&users, &devices).is_empty());
        }
    }

    #[test]
    fn group_identity_rejection_includes_shared_invalid_bundles_but_not_storage_errors() {
        use crate::error::ErrorChainExt;
        use crate::prekeys::{
            AdvBootstrapError, AdvIdentityQueryError, AdvPrimaryBundleError,
            CachedAdvIdentityError, PrimaryIdentityError,
        };
        use std::sync::Arc;

        for bundle in [
            AdvPrimaryBundleError::Missing,
            AdvPrimaryBundleError::Invalid(PrimaryIdentityError::InvalidSignature),
        ] {
            let error = AdvBootstrapError::Shared(Arc::new(AdvBootstrapError::Query(
                AdvIdentityQueryError::Bundle(Box::new(bundle)),
            )));
            assert!(is_group_identity_rejection(&error));
        }
        let conflict = AdvBootstrapError::Shared(Arc::new(AdvBootstrapError::Conflict(
            DeviceListIdentityConflict::Alias,
        )));
        assert!(is_group_identity_rejection(&conflict));
        let storage = AdvBootstrapError::Persistence(AdvIdentityPersistenceError::Account(
            DeviceListIdentityError::Cached(CachedAdvIdentityError::InvalidStored),
        ));
        assert!(!is_group_identity_rejection(&storage));
        assert!(
            storage
                .sources()
                .any(|cause| cause.is::<CachedAdvIdentityError>())
        );
        let throttled = AdvBootstrapError::Shared(Arc::new(AdvBootstrapError::Query(
            AdvIdentityQueryError::Identity(Box::new(
                wacore::iq::prekeys::IdentityKeyUserError::Server {
                    code: 429,
                    text: "rate-overlimit".into(),
                },
            )),
        )));
        assert!(!is_group_identity_rejection(&throttled));
    }

    /// Sign fictitious key-index details with the shared test account.
    pub(super) fn signed_key_index_bytes(valid_indexes: Vec<u32>, current_index: u32) -> Vec<u8> {
        let key_index = {
            let mut proto_ = waproto::whatsapp::ADVKeyIndexList::default();
            proto_.raw_id = Some(1);
            proto_.timestamp = Some(1_700_000_000);
            proto_.current_index = Some(current_index);
            proto_.valid_indexes = valid_indexes;
            proto_
        };
        crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(&key_index))
    }

    /// Authenticate fixture lists, including the required hosted envelope key.
    async fn authenticated_response_fixture(
        client: &Client,
        mut response: DeviceListResponse,
    ) -> DeviceListResponse {
        for user in &mut response.device_lists {
            crate::test_utils::seed_adv_primary(client, &user.user).await;
            if let Some(bytes) = &user.key_index_bytes {
                if let Ok(signed) = waproto::codec::adv_signed_key_index_list_decode(bytes)
                    && let Some(details) = signed.details
                    && waproto::codec::adv_key_index_list_decode(&details).is_ok()
                {
                    user.key_index_bytes = Some(crate::test_utils::sign_adv_key_index(details));
                }
            } else if user.devices.iter().any(|device| device.device != 0) {
                let previous = client.load_device_record_for_jid(&user.user).await;
                for device in &mut user.devices {
                    if device.device != 0 && device.key_index.is_none() {
                        device.key_index = previous
                            .as_ref()
                            .and_then(|record| {
                                record
                                    .devices
                                    .iter()
                                    .find(|old| old.device_id() == device.device)
                                    .and_then(|old| old.key_index())
                            })
                            .or(Some(u32::from(device.device)));
                    }
                }
                let indexes: Vec<_> = user
                    .devices
                    .iter()
                    .filter_map(|device| device.key_index)
                    .collect();
                let mut list = waproto::whatsapp::ADVKeyIndexList::default();
                list.raw_id = previous
                    .as_ref()
                    .and_then(|record| record.raw_id)
                    .or(Some(1));
                list.timestamp = Some(1_700_000_000);
                list.current_index = indexes.iter().copied().max();
                list.valid_indexes = indexes;
                user.key_index_bytes = Some(crate::test_utils::sign_adv_key_index(
                    waproto::codec::adv_key_index_list_to_vec(&list),
                ));
            }
            if user.devices.iter().any(|device| device.is_hosted)
                && let Some(bytes) = user.key_index_bytes.as_mut()
                && let Ok(mut signed) = waproto::codec::adv_signed_key_index_list_decode(bytes)
            {
                signed.account_signature_key = Some(
                    crate::test_utils::adv_test_account()
                        .public_key
                        .public_key_bytes()
                        .to_vec(),
                );
                *bytes = waproto::codec::adv_signed_key_index_list_to_vec(&signed);
            }
        }
        response
    }

    /// Seed a distinguishable session for preservation and cleanup assertions.
    pub(super) async fn seed_fresh_session(client: &Client, jid: &Jid) -> ProtocolAddress {
        let address = jid.to_protocol_address();
        client
            .signal_cache
            .put_session(&address, SessionRecord::new_fresh())
            .await;
        address
    }

    /// Observe both pending cache state and the persisted session fallback.
    pub(super) async fn has_session(client: &Client, address: &ProtocolAddress) -> bool {
        let snapshot = client.persistence_manager.get_device_snapshot();
        client
            .signal_cache
            .has_session(address, &*snapshot.backend)
            .await
            .unwrap()
    }

    /// Build the standard primary-plus-companion ADV response fixture.
    pub(super) fn adv_wire_response(user: &Jid, signature: Vec<u8>) -> wacore_binary::Node {
        adv_wire_response_with_device(user, signature, 2)
    }

    /// Build a signed-list fixture with one chosen companion device.
    pub(super) fn adv_wire_response_with_device(
        user: &Jid,
        signature: Vec<u8>,
        companion: u16,
    ) -> wacore_binary::Node {
        adv_wire_response_with_hosting(user, signature, companion, false)
    }

    /// Build a wire fixture that preserves a companion's hosted addressing.
    pub(super) fn adv_wire_response_with_hosting(
        user: &Jid,
        signature: Vec<u8>,
        companion: u16,
        hosted: bool,
    ) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;
        let mut device = NodeBuilder::new("device")
            .attr("id", companion.to_string())
            .attr("key-index", "1");
        if hosted {
            device = device.attr("is_hosted", "true");
        }
        NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list")
                    .children([NodeBuilder::new("user")
                        .attr("jid", user.to_string())
                        .children([NodeBuilder::new("devices")
                            .children([
                                NodeBuilder::new("device-list")
                                    .children([
                                        NodeBuilder::new("device").attr("id", "0").build(),
                                        device.build(),
                                    ])
                                    .build(),
                                NodeBuilder::new("key-index-list")
                                    .attr("ts", "1700000000")
                                    .bytes(signature)
                                    .build(),
                            ])
                            .build()])
                        .build()])
                    .build()])
                .build()])
            .build()
    }

    /// Answer one IQ the way a server that refuses a cold contact does.
    /// `Absent` succeeds without an entry; `Errored` carries a per-user
    /// error; `Unattributed` carries an error child with no jid the
    /// public parser drops; `LidErroredOthersAbsent` errors only when
    /// the requested identity is a LID.
    #[derive(Clone, Copy)]
    pub(super) enum RefusedIdentityAnswer {
        Absent,
        Errored,
        Unattributed,
        LidErroredOthersAbsent,
    }

    pub(super) async fn answer_refused_contact_iq(
        client: &std::sync::Arc<Client>,
        transport: &std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
        identity_answer: RefusedIdentityAnswer,
    ) -> &'static str {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;
        let iq = decode_sent_iq(transport, index).await;
        let node = iq.get();
        let id = node.attrs().optional_string("id").unwrap().into_owned();
        let (kind, response) = if let Some(usync) = node.get_optional_child("usync") {
            let requested: Vec<_> = usync
                .get_optional_child("list")
                .unwrap()
                .children()
                .unwrap()
                .iter()
                .map(|user| user.attrs().optional_jid("jid").unwrap())
                .collect();
            let rows: Vec<_> = requested
                .iter()
                .map(|user| {
                    adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                        .get_optional_child("usync")
                        .unwrap()
                        .get_optional_child("list")
                        .unwrap()
                        .children()
                        .unwrap()[0]
                        .clone()
                })
                .collect();
            (
                "usync",
                NodeBuilder::new("iq")
                    .attr("type", "result")
                    .children([NodeBuilder::new("usync")
                        .children([NodeBuilder::new("list").children(rows).build()])
                        .build()])
                    .build(),
            )
        } else if node.get_optional_child("key").is_some() {
            (
                "bundle",
                NodeBuilder::new("iq")
                    .attr("id", id.as_str())
                    .attr("type", "error")
                    .attr("from", "s.whatsapp.net")
                    .children([NodeBuilder::new("error")
                        .attr("code", "400")
                        .attr("text", "bad-request")
                        .build()])
                    .build(),
            )
        } else if let Some(identity) = node.get_optional_child("identity") {
            let requested = identity
                .get_optional_child("user")
                .unwrap()
                .attrs()
                .optional_jid("jid")
                .unwrap();
            let errored = NodeBuilder::new("user")
                .attr("jid", &requested)
                .children([NodeBuilder::new("error")
                    .attr("code", "404")
                    .attr("text", "item-not-found")
                    .build()])
                .build();
            let list = match identity_answer {
                RefusedIdentityAnswer::Absent => NodeBuilder::new("list").build(),
                RefusedIdentityAnswer::Errored => {
                    NodeBuilder::new("list").children([errored]).build()
                }
                RefusedIdentityAnswer::Unattributed => NodeBuilder::new("list")
                    .children([NodeBuilder::new("user")
                        .children([NodeBuilder::new("error")
                            .attr("code", "404")
                            .attr("text", "item-not-found")
                            .build()])
                        .build()])
                    .build(),
                RefusedIdentityAnswer::LidErroredOthersAbsent => {
                    if requested.is_lid() {
                        NodeBuilder::new("list").children([errored]).build()
                    } else {
                        NodeBuilder::new("list").build()
                    }
                }
            };
            (
                "identity",
                NodeBuilder::new("iq")
                    .attr("id", id.as_str())
                    .attr("type", "result")
                    .children([list])
                    .build(),
            )
        } else {
            panic!(
                "unexpected IQ while resolving a refused contact: {}",
                node.tag.as_ref()
            )
        };
        answer_iq(client, &id, &response).await;
        kind
    }

    /// Bound recovery while preserving trusted state until verification succeeds.
    #[tokio::test]
    async fn adv_failure_refreshes_only_the_affected_user_once() {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        // Exercise both ordinary resolution and authoritative refresh. A failed
        // refresh must never restart recovery recursively or replace Signal trust.
        for freshness in [Freshness::CachePreferred, Freshness::Refresh] {
            for recover in [true, false] {
                let (client, transport) = create_iq_test_client().await;
                let user = Jid::pn("12025550130");
                let other = Jid::pn("12025550131");
                crate::test_utils::seed_adv_primary(&client, &user).await;
                let trusted = client.cached_adv_account_identity(&user).await.unwrap();
                for jid in [&user, &other] {
                    client
                        .update_device_list(DeviceListRecord {
                            user: jid.user.as_str().into(),
                            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                            timestamp: 1,
                            phash: None,
                            raw_id: Some(1),
                        })
                        .await
                        .unwrap();
                }
                let session = seed_fresh_session(&client, &user.with_device(7)).await;
                let group = "120363000000000130@g.us";
                let rows = vec![
                    (user.to_string(), true),
                    (user.with_device(7).to_string(), true),
                ];
                client
                    .persistence_manager
                    .set_sender_key_status(
                        group,
                        &[(rows[0].0.as_str(), true), (rows[1].0.as_str(), true)],
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    client
                        .skdm_device_map(group)
                        .await
                        .device_has_key(&user.user, 7),
                    Some(true)
                );
                let operation = {
                    let client = client.clone();
                    let user = user.clone();
                    tokio::spawn(async move {
                        client
                            .fetch_user_devices_with_freshness(vec![user], freshness, None)
                            .await
                    })
                };
                let first = decode_sent_iq(&transport, 0).await;
                let id = first
                    .get()
                    .attrs()
                    .optional_string("id")
                    .unwrap()
                    .into_owned();
                answer_iq(&client, &id, &adv_wire_response(&user, vec![0xff])).await;
                let retry = decode_sent_iq(&transport, 1).await;
                let node = retry.get();
                let requested = node
                    .get_optional_child("usync")
                    .unwrap()
                    .get_optional_child("list")
                    .unwrap();
                let requested = requested.children().unwrap();
                assert_eq!(requested.len(), 1);
                assert_eq!(requested[0].attrs().jid("jid"), user);
                // Bad input must not erase the history needed for cleanup after
                // a verified replacement, or discard Signal trust and sessions.
                let previous = client.load_device_record_for_jid(&user).await.unwrap();
                assert_eq!(previous.raw_id, Some(1));
                assert_eq!(previous.devices[1].device_id(), 7);
                assert!(client.load_device_record_for_jid(&other).await.is_some());
                assert!(has_session(&client, &session).await);
                let id = node.attrs().optional_string("id").unwrap().into_owned();
                let signature = if recover {
                    signed_key_index_bytes(vec![1], 1)
                } else {
                    vec![0xff]
                };
                answer_iq(&client, &id, &adv_wire_response(&user, signature)).await;
                let result = operation.await.unwrap();
                if recover {
                    assert_eq!(result.unwrap(), vec![user.clone(), user.with_device(2)]);
                    assert!(
                        !has_session(&client, &session).await,
                        "a verified replacement must remove the old device's session"
                    );
                    let stored = client
                        .persistence_manager
                        .get_sender_key_devices(group)
                        .await
                        .unwrap();
                    assert_eq!(stored, vec![(user.to_string(), true)]);
                    assert_eq!(
                        client
                            .skdm_device_map(group)
                            .await
                            .device_has_key(&user.user, 7),
                        None
                    );
                } else {
                    let error = result.unwrap_err();
                    assert!(error.is_adv_error());
                    assert!(format!("{error:#}").contains(&user.to_string()));
                    assert!(error.to_string().contains("signature verification failed"));
                    assert!(client.load_device_record_for_jid(&user).await.is_some());
                    assert!(has_session(&client, &session).await);
                    assert_eq!(
                        client
                            .persistence_manager
                            .get_sender_key_devices(group)
                            .await
                            .unwrap(),
                        rows
                    );
                    assert_eq!(
                        client
                            .skdm_device_map(group)
                            .await
                            .device_has_key(&user.user, 7),
                        Some(true)
                    );
                }
                assert_eq!(transport.sent().len(), 2, "recovery must be bounded");
                assert_eq!(
                    client.cached_adv_account_identity(&user).await.unwrap(),
                    trusted
                );
                assert!(client.load_device_record_for_jid(&other).await.is_some());
                client.signal_shutdown_sync();
            }
        }
    }

    /// Hosted USync signs with the embedded account key, even after a key change.
    /// Web 1052559453: WAWebHandleAdvKeyIndexResultApi selects
    /// verifySKeyIndexWithAccSigKey only when the returned list has isHosted.
    #[tokio::test]
    async fn hosted_usync_verifies_embedded_key_and_replaces_stale_identity() {
        use wacore::libsignal::protocol::KeyPair;
        use wacore::usync::{UserDeviceList, UsyncDevice};
        for freshness in [Freshness::CachePreferred, Freshness::Refresh] {
            for hosted in [true, false] {
                for valid in [true, false] {
                    let client = create_test_client().await;
                    let collector =
                        std::sync::Arc::new(crate::test_utils::TestEventCollector::default());
                    client.subscribe_handler(collector.clone()).detach();
                    let user = Jid::pn("12025550160");
                    crate::test_utils::seed_adv_primary(&client, &user).await;
                    let trusted = client.cached_adv_account_identity(&user).await.unwrap();
                    client
                        .update_device_list(DeviceListRecord {
                            user: user.user.as_str().into(),
                            devices: [DeviceInfo::new(0, None), DeviceInfo::new(99, Some(1))]
                                .into(),
                            timestamp: 1,
                            phash: None,
                            raw_id: Some(1),
                        })
                        .await
                        .unwrap();
                    let session = seed_fresh_session(&client, &user.with_device(99)).await;
                    let group = "120363000000000160@g.us";
                    let device_jid = user.with_device(99).to_string();
                    client
                        .persistence_manager
                        .set_sender_key_status(
                            group,
                            &[
                                (user.to_string().as_str(), true),
                                (device_jid.as_str(), true),
                            ],
                        )
                        .await
                        .unwrap();
                    assert_eq!(
                        client
                            .skdm_device_map(group)
                            .await
                            .device_has_key(&user.user, 99),
                        Some(true)
                    );
                    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
                    let mut signed = waproto::codec::adv_signed_key_index_list_decode(
                        &signed_key_index_bytes(vec![1], 1),
                    )
                    .unwrap();
                    let details = signed.details.as_ref().unwrap();
                    signed.account_signature = Some(
                        account
                            .private_key
                            .calculate_signature(
                                &[&[6, 2], details.as_slice()].concat(),
                                &mut rand::make_rng::<rand::rngs::StdRng>(),
                            )
                            .unwrap()
                            .to_vec(),
                    );
                    signed.account_signature_key =
                        Some(account.public_key.public_key_bytes().to_vec());
                    if !valid {
                        signed.account_signature.as_mut().unwrap()[0] ^= 1;
                    }
                    let response = DeviceListResponse {
                        device_lists: vec![UserDeviceList {
                            user: user.clone(),
                            // Reuse ID and raw_id: a key change must still clear old state.
                            devices: vec![
                                UsyncDevice::new(0, None),
                                UsyncDevice::new(99, Some(1)).with_hosting(hosted),
                            ],
                            phash: None,
                            key_index_bytes: Some(
                                waproto::codec::adv_signed_key_index_list_to_vec(&signed),
                            ),
                        }],
                        lid_mappings: vec![],
                    };
                    let result = client
                        .process_device_list_response(&response, freshness)
                        .await;
                    let events = collector.events();
                    let changes: Vec<_> = events
                        .iter()
                        .filter_map(|event| match &**event {
                            crate::types::events::Event::IdentityChange(change) => Some(change),
                            _ => None,
                        })
                        .collect();
                    if hosted && valid {
                        assert_eq!(changes.len(), 1);
                        assert_eq!(changes[0].previous_identity_key, trusted);
                        assert_eq!(
                            changes[0].current_identity_key,
                            Some(*account.public_key.public_key_bytes())
                        );
                        assert!(changes[0].implicit);
                        assert_eq!(
                            result.unwrap(),
                            vec![user.clone(), user.with_device_hosting(99, true)]
                        );
                        assert_eq!(
                            client.cached_adv_account_identity(&user).await.unwrap(),
                            Some(*account.public_key.public_key_bytes())
                        );
                        assert!(!has_session(&client, &session).await);
                        assert_eq!(
                            client
                                .skdm_device_map(group)
                                .await
                                .device_has_key(&user.user, 0),
                            None
                        );
                        assert!(
                            client
                                .persistence_manager
                                .get_sender_key_devices(group)
                                .await
                                .unwrap()
                                .is_empty()
                        );
                        assert_eq!(
                            client
                                .skdm_device_map(group)
                                .await
                                .device_has_key(&user.user, 99),
                            None
                        );
                        client.flush_signal_cache_batch_safe().await.unwrap();
                        assert_eq!(
                            client
                                .persistence_manager
                                .backend()
                                .load_identity(user.to_protocol_address().as_str())
                                .await
                                .unwrap(),
                            Some(*account.public_key.public_key_bytes())
                        );
                    } else {
                        assert!(changes.is_empty());
                        assert!(result.is_err());
                        assert_eq!(
                            client.cached_adv_account_identity(&user).await.unwrap(),
                            trusted
                        );
                        assert!(has_session(&client, &session).await);
                        assert_eq!(
                            client
                                .skdm_device_map(group)
                                .await
                                .device_has_key(&user.user, 0),
                            Some(true)
                        );
                        assert_eq!(
                            client
                                .skdm_device_map(group)
                                .await
                                .device_has_key(&user.user, 99),
                            Some(true)
                        );
                        assert!(
                            !client
                                .load_device_record_for_jid(&user)
                                .await
                                .unwrap()
                                .devices[1]
                                .is_hosted()
                        );
                    }
                    client.signal_shutdown_sync();
                }
            }
        }
    }

    /// Cold hosted resolution needs no primary prekey query or recovery IQ.
    #[tokio::test]
    async fn cold_hosted_usync_persists_identity_without_a_primary_fetch() {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        use wacore::usync::{UserDeviceList, UsyncDevice};
        for user in [Jid::pn("12025550163"), Jid::lid("100000000000163")] {
            let (client, transport) = create_iq_test_client().await;
            let response = authenticated_response_fixture(
                &client,
                DeviceListResponse {
                    device_lists: vec![UserDeviceList {
                        user: user.clone(),
                        devices: vec![
                            UsyncDevice::new(0, None),
                            UsyncDevice::new(99, Some(1)).with_hosting(true),
                        ],
                        phash: None,
                        key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
                    }],
                    lid_mappings: vec![],
                },
            )
            .await;
            // The fixture seeds identity for ordinary tests. Remove it here to
            // prove that a cold hosted list is sufficient on its own.
            client
                .signal_cache
                .delete_identity(&user.to_protocol_address())
                .await;
            let operation = {
                let client = client.clone();
                let user = user.clone();
                tokio::spawn(async move { client.get_user_devices_owned(vec![user]).await })
            };
            let query = decode_sent_iq(&transport, 0).await;
            let id = query
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            let wire = adv_wire_response_with_hosting(
                &user,
                response.device_lists[0].key_index_bytes.clone().unwrap(),
                99,
                true,
            );
            answer_iq(&client, &id, &wire).await;
            let devices = tokio::time::timeout(std::time::Duration::from_secs(5), operation)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(
                devices,
                vec![user.clone(), user.with_device_hosting(99, true)]
            );
            assert_eq!(transport.sent_count(), 1);
            assert_eq!(
                client
                    .get_user_devices_owned(vec![user.clone()])
                    .await
                    .unwrap(),
                devices
            );
            assert_eq!(transport.sent_count(), 1);
            let stored = client
                .persistence_manager
                .backend()
                .load_identity(user.to_protocol_address().as_str())
                .await
                .unwrap();
            assert_eq!(
                stored,
                Some(
                    *crate::test_utils::adv_test_account()
                        .public_key
                        .public_key_bytes()
                )
            );
            client.signal_shutdown_sync();
        }
    }

    /// Moving an existing ID into hosted addressing invalidates its warm mark.
    #[tokio::test]
    async fn hosted_namespace_change_clears_old_session_without_key_rotation() {
        use wacore::usync::{UserDeviceList, UsyncDevice};
        let client = create_test_client().await;
        let user = Jid::pn("12025550166");
        let response = authenticated_response_fixture(
            &client,
            DeviceListResponse {
                device_lists: vec![UserDeviceList {
                    user: user.clone(),
                    devices: vec![
                        UsyncDevice::new(0, None),
                        UsyncDevice::new(99, Some(1)).with_hosting(true),
                    ],
                    phash: None,
                    key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
                }],
                lid_mappings: vec![],
            },
        )
        .await;
        let trusted = client.cached_adv_account_identity(&user).await.unwrap();
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(99, Some(1))].into(),
                timestamp: 1,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        let session = seed_fresh_session(&client, &user.with_device(99)).await;
        let group = "120363000000000166@g.us";
        let old = user.with_device(99).to_string();
        client
            .persistence_manager
            .set_sender_key_status(group, &[(old.as_str(), true)])
            .await
            .unwrap();
        assert_eq!(
            client
                .skdm_device_map(group)
                .await
                .device_has_key(&user.user, 99),
            Some(true)
        );
        client
            .process_device_list_response(&response, Freshness::Refresh)
            .await
            .unwrap();
        assert_eq!(
            client.cached_adv_account_identity(&user).await.unwrap(),
            trusted
        );
        assert!(!has_session(&client, &session).await);
        assert_eq!(
            client
                .skdm_device_map(group)
                .await
                .device_has_key(&user.user, 99),
            None
        );
        client.signal_shutdown_sync();
    }

    /// A peer-style hosted response cannot rotate the paired account's own key.
    #[tokio::test]
    async fn hosted_usync_cannot_replace_our_paired_primary_identity() {
        use wacore::store::commands::DeviceCommand;
        use wacore::usync::{UserDeviceList, UsyncDevice};
        let client = create_test_client().await;
        let user = Jid::pn("12025550167");
        let response = authenticated_response_fixture(
            &client,
            DeviceListResponse {
                device_lists: vec![UserDeviceList {
                    user: user.clone(),
                    devices: vec![
                        UsyncDevice::new(0, None),
                        UsyncDevice::new(99, Some(1)).with_hosting(true),
                    ],
                    phash: None,
                    key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
                }],
                lid_mappings: vec![],
            },
        )
        .await;
        let paired = wacore::libsignal::protocol::KeyPair::generate(&mut rand::make_rng::<
            rand::rngs::StdRng,
        >());
        let mut account = waproto::whatsapp::ADVSignedDeviceIdentity::default();
        account.account_signature_key = Some(paired.public_key.public_key_bytes().to_vec());
        client
            .signal_cache
            .delete_identity(&user.to_protocol_address())
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(user.with_device(1))))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetAccount(Some(account)))
            .await;
        let error = client
            .process_device_list_response(&response, Freshness::Refresh)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("paired primary identity"));
        assert_eq!(
            client.cached_adv_account_identity(&user).await.unwrap(),
            Some(*paired.public_key.public_key_bytes())
        );
        assert!(client.load_device_record_for_jid(&user).await.is_none());
        client.signal_shutdown_sync();
    }

    /// Hosted-addressed refreshes must wait on the same ordinary account lock as sends and receives.
    #[tokio::test]
    async fn hosted_refresh_waits_for_the_ordinary_account_fence() {
        use std::sync::Arc;
        use wacore::usync::{UserDeviceList, UsyncDevice};
        for primary in [Jid::pn("12025550190"), Jid::lid("100000000000190")] {
            let client = create_test_client().await;
            let hosted = primary.with_device_hosting(99, true).to_non_ad();
            let response = authenticated_response_fixture(
                &client,
                DeviceListResponse {
                    device_lists: vec![UserDeviceList {
                        user: hosted.clone(),
                        devices: vec![UsyncDevice::new(99, Some(1)).with_hosting(true)],
                        phash: None,
                        key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
                    }],
                    lid_mappings: vec![],
                },
            )
            .await;
            let lock = client
                .session_lock_for(primary.to_protocol_address().as_str())
                .await;
            let guard = lock.lock().await;
            let baseline = Arc::strong_count(&lock);
            let worker = client.clone();
            let refresh = tokio::spawn(async move {
                worker
                    .process_device_list_response(&response, Freshness::Refresh)
                    .await
            });
            crate::test_utils::wait_for_lock_waiter(&lock, baseline).await;
            assert!(!refresh.is_finished());
            assert!(client.load_device_record_for_jid(&primary).await.is_none());
            drop(guard);
            tokio::time::timeout(std::time::Duration::from_secs(5), refresh)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(client.load_device_record_for_jid(&primary).await.is_some());
            client.signal_shutdown_sync();
        }
    }

    /// The hosted wire family must not hide ownership of our account anchor.
    #[tokio::test]
    async fn hosted_addressed_usync_cannot_replace_our_paired_account_anchor() {
        use wacore::store::commands::DeviceCommand;
        use wacore::usync::{UserDeviceList, UsyncDevice};
        for own in [Jid::pn("12025550188"), Jid::lid("100000000000188")] {
            let client = create_test_client().await;
            let hosted = own.with_device_hosting(99, true);
            let response = authenticated_response_fixture(
                &client,
                DeviceListResponse {
                    device_lists: vec![UserDeviceList {
                        user: hosted.to_non_ad(),
                        devices: vec![UsyncDevice::new(99, Some(1)).with_hosting(true)],
                        phash: None,
                        key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
                    }],
                    lid_mappings: vec![],
                },
            )
            .await;
            client
                .signal_cache
                .delete_identity(&own.to_protocol_address())
                .await;
            let paired = wacore::libsignal::protocol::KeyPair::generate(&mut rand::make_rng::<
                rand::rngs::StdRng,
            >());
            let mut account = waproto::whatsapp::ADVSignedDeviceIdentity::default();
            account.account_signature_key = Some(paired.public_key.public_key_bytes().to_vec());
            let command = if own.server == wacore_binary::Server::Lid {
                DeviceCommand::SetLid(Some(own.with_device(1)))
            } else {
                DeviceCommand::SetId(Some(own.with_device(1)))
            };
            client.persistence_manager.process_command(command).await;
            client
                .persistence_manager
                .process_command(DeviceCommand::SetAccount(Some(account)))
                .await;
            let error = client
                .process_device_list_response(&response, Freshness::Refresh)
                .await
                .unwrap_err();
            assert!(error.to_string().contains("paired primary identity"));
            assert_eq!(
                client.cached_adv_account_identity(&hosted).await.unwrap(),
                Some(*paired.public_key.public_key_bytes())
            );
            assert!(
                client
                    .persistence_manager
                    .backend()
                    .load_identity(hosted.with_device(0).to_protocol_address().as_str())
                    .await
                    .unwrap()
                    .is_none()
            );
            client.signal_shutdown_sync();
        }
    }

    /// A later invalid user must not commit an earlier hosted identity update.
    #[tokio::test]
    async fn rejected_usync_batch_preserves_hosted_trust_and_sessions() {
        use wacore::usync::{UserDeviceList, UsyncDevice};
        let client = create_test_client().await;
        let user = Jid::pn("12025550164");
        let other = Jid::pn("12025550165");
        let old = wacore::libsignal::protocol::KeyPair::generate(&mut rand::make_rng::<
            rand::rngs::StdRng,
        >());
        client
            .signal_cache
            .put_identity(
                &user.to_protocol_address(),
                old.public_key.public_key_bytes(),
            )
            .await;
        crate::test_utils::seed_adv_primary(&client, &other).await;
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        let mut signed =
            waproto::codec::adv_signed_key_index_list_decode(&signed_key_index_bytes(vec![1], 1))
                .unwrap();
        signed.account_signature_key = Some(
            crate::test_utils::adv_test_account()
                .public_key
                .public_key_bytes()
                .to_vec(),
        );
        let response = DeviceListResponse {
            device_lists: vec![
                UserDeviceList {
                    user: user.clone(),
                    devices: vec![
                        UsyncDevice::new(0, None),
                        UsyncDevice::new(99, Some(1)).with_hosting(true),
                    ],
                    phash: None,
                    key_index_bytes: Some(waproto::codec::adv_signed_key_index_list_to_vec(
                        &signed,
                    )),
                },
                UserDeviceList {
                    user: other,
                    devices: vec![UsyncDevice::new(0, None)],
                    phash: None,
                    key_index_bytes: Some(vec![255]),
                },
            ],
            lid_mappings: vec![],
        };
        assert!(
            client
                .process_device_list_response(&response, Freshness::Refresh)
                .await
                .is_err()
        );
        assert_eq!(
            client.cached_adv_account_identity(&user).await.unwrap(),
            Some(*old.public_key.public_key_bytes())
        );
        assert!(has_session(&client, &session).await);
        assert!(client.load_device_record_for_jid(&user).await.is_none());
        client.signal_shutdown_sync();
    }

    /// Rebuild a verified batch without invalidating unrelated users.
    #[tokio::test]
    async fn adv_recovery_rebuilds_the_full_batch_without_invalidating_other_users() {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;
        let (client, transport) = create_iq_test_client().await;
        let users = [Jid::pn("12025550132"), Jid::pn("12025550133")];
        for user in &users {
            crate::test_utils::seed_adv_primary(&client, user).await;
            client
                .update_device_list(DeviceListRecord {
                    user: user.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                    timestamp: 1,
                    phash: None,
                    raw_id: Some(1),
                })
                .await
                .unwrap();
        }
        let batch_response = |bad| {
            let responses = [
                adv_wire_response(
                    &users[0],
                    if bad {
                        vec![0xff]
                    } else {
                        signed_key_index_bytes(vec![1], 1)
                    },
                ),
                adv_wire_response(&users[1], signed_key_index_bytes(vec![1], 1)),
            ];
            NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("usync")
                    .children([NodeBuilder::new("list")
                        .children(responses.iter().map(|response| {
                            response
                                .get_optional_child("usync")
                                .unwrap()
                                .get_optional_child("list")
                                .unwrap()
                                .get_optional_child("user")
                                .unwrap()
                                .clone()
                        }))
                        .build()])
                    .build()])
                .build()
        };
        let operation = {
            let client = client.clone();
            let users = users.to_vec();
            tokio::spawn(async move { client.refresh_user_devices(users).await })
        };
        for frame in 0..3 {
            let query = decode_sent_iq(&transport, frame).await;
            let node = query.get();
            let list = node
                .get_optional_child("usync")
                .unwrap()
                .get_optional_child("list")
                .unwrap();
            assert_eq!(
                list.children().unwrap().len(),
                if frame == 1 { 1 } else { 2 }
            );
            let response = if frame == 1 {
                let previous = client.load_device_record_for_jid(&users[0]).await.unwrap();
                assert_eq!(previous.devices[1].device_id(), 7);
                let other = client.load_device_record_for_jid(&users[1]).await.unwrap();
                assert_eq!(other.devices[1].device_id(), 7);
                adv_wire_response(&users[0], signed_key_index_bytes(vec![1], 1))
            } else {
                batch_response(frame == 0)
            };
            let id = node.attrs().optional_string("id").unwrap().into_owned();
            answer_iq(&client, &id, &response).await;
        }
        let devices = operation.await.unwrap().unwrap();
        for user in users {
            assert!(devices.contains(&user));
            assert!(devices.contains(&user.with_device(2)));
        }
        assert_eq!(devices.len(), 4);
        assert_eq!(transport.sent().len(), 3);
        client.signal_shutdown_sync();
    }

    /// A partial final batch must retain the recovered user's latest fanout.
    #[tokio::test]
    async fn adv_recovery_preserves_devices_omitted_from_the_final_batch() {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;
        // The final reply either omits the user, follows a concurrent registry
        // update, or supplies a newer verified result that must take precedence.
        for (expected_companion, lid_to_pn) in [
            (0, None),
            (0, Some(false)),
            (0, Some(true)),
            (2, None),
            (4, None),
            (3, None),
            (3, Some(false)),
            (3, Some(true)),
        ] {
            let (client, transport) = create_iq_test_client().await;
            let phone = Jid::pn("12025550135");
            let lid = Jid::lid("100000000000135");
            let (user, alias) = if lid_to_pn == Some(true) {
                (lid.clone(), phone.clone())
            } else {
                (phone.clone(), lid.clone())
            };
            let users = [user, Jid::pn("12025550136")];
            if lid_to_pn.is_some() {
                client
                    .add_lid_pn_mapping(
                        &lid.user,
                        &phone.user,
                        crate::lid_pn_cache::LearningSource::Usync,
                    )
                    .await
                    .unwrap();
                // Mapping publication migrates Signal state; seed both wire
                // namespaces afterwards so the fixture never needs a key IQ.
                crate::test_utils::seed_adv_primary(&client, &alias).await;
            }
            for user in &users {
                crate::test_utils::seed_adv_primary(&client, user).await;
            }
            let operation = {
                let client = client.clone();
                let users = users.to_vec();
                tokio::spawn(async move { client.fetch_user_devices(users, None).await })
            };
            let mut frame = 0;
            let mut targeted_attempts = 0;
            loop {
                let query = decode_sent_iq(&transport, frame).await;
                let requested = query
                    .get()
                    .get_optional_child("usync")
                    .unwrap()
                    .get_optional_child("list")
                    .unwrap()
                    .children()
                    .unwrap()
                    .iter()
                    .map(|user| user.attrs().jid("jid"))
                    .collect::<Vec<_>>();
                let targeted = requested.len() == 1;
                let final_batch = frame > 0 && !targeted;
                if targeted {
                    assert_eq!(requested, vec![users[0].clone()]);
                    targeted_attempts += 1;
                    assert!(targeted_attempts <= DEVICE_REFRESH_MAX_ATTEMPTS);
                    if targeted_attempts == 1 {
                        // A topology change while the response is in flight
                        // must cause a strict retry, not consume the final batch.
                        client.device_topology.record([users[0].user.as_str()]);
                    }
                } else {
                    assert_eq!(requested, users);
                }
                let id = query
                    .get()
                    .attrs()
                    .optional_string("id")
                    .unwrap()
                    .into_owned();
                let mut replies = Vec::new();
                if !final_batch || expected_companion == 3 {
                    replies.push(adv_wire_response_with_device(
                        if final_batch && lid_to_pn.is_some() {
                            &alias
                        } else {
                            &users[0]
                        },
                        if frame == 0 {
                            vec![0xff]
                        } else {
                            signed_key_index_bytes(vec![1], 1)
                        },
                        if final_batch { 3 } else { 2 },
                    ));
                }
                if !targeted {
                    replies.push(adv_wire_response(
                        &users[1],
                        signed_key_index_bytes(vec![1], 1),
                    ));
                }
                if final_batch && expected_companion == 4 {
                    client
                        .update_device_list(DeviceListRecord {
                            user: users[0].user.as_str().into(),
                            devices: [DeviceInfo::new(0, None), DeviceInfo::new(4, Some(1))].into(),
                            timestamp: 2,
                            phash: None,
                            raw_id: Some(1),
                        })
                        .await
                        .unwrap();
                }
                if final_batch && expected_companion == 0 {
                    assert!(client.load_device_record_for_jid(&users[0]).await.is_some());
                    client.invalidate_device_cache(&users[0].user).await;
                    assert!(client.load_device_record_for_jid(&users[0]).await.is_none());
                    if lid_to_pn.is_some() {
                        assert!(client.load_device_record_for_jid(&alias).await.is_none());
                    }
                }
                let response = NodeBuilder::new("iq")
                    .attr("type", "result")
                    .children([NodeBuilder::new("usync")
                        .children([NodeBuilder::new("list")
                            .children(replies.iter().map(|reply| {
                                reply
                                    .get_optional_child("usync")
                                    .unwrap()
                                    .get_optional_child("list")
                                    .unwrap()
                                    .get_optional_child("user")
                                    .unwrap()
                                    .clone()
                            }))
                            .build()])
                        .build()])
                    .build();
                answer_iq(&client, &id, &response).await;
                if final_batch {
                    break;
                }
                frame += 1;
                assert!(frame <= DEVICE_REFRESH_MAX_ATTEMPTS + 1);
            }
            let result = operation.await.unwrap();
            if expected_companion == 0 {
                let error = result.unwrap_err();
                assert!(format!("{error:#}").contains(&users[0].to_string()));
                assert!(client.load_device_record_for_jid(&users[0]).await.is_none());
                assert!(client.load_device_record_for_jid(&users[1]).await.is_some());
                assert!(targeted_attempts >= 2);
                assert_eq!(transport.sent().len(), targeted_attempts + 2);
                client.signal_shutdown_sync();
                continue;
            }
            let mut actual = result.unwrap();
            let expected_user = if lid_to_pn.is_some() {
                &alias
            } else {
                &users[0]
            };
            let mut expected = vec![
                expected_user.clone(),
                expected_user.with_device(expected_companion),
                users[1].clone(),
                users[1].with_device(2),
            ];
            actual.sort_by_key(ToString::to_string);
            expected.sort_by_key(ToString::to_string);
            assert_eq!(actual, expected);
            assert!(
                targeted_attempts >= 2,
                "the topology change must force a retry"
            );
            assert_eq!(transport.sent().len(), targeted_attempts + 2);
            client.signal_shutdown_sync();
        }
    }

    /// Learning an alias during recovery must replace its earlier cached fanout.
    #[tokio::test]
    async fn adv_recovery_reconciles_aliases_learned_after_the_cache_read() {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;
        for cached_is_lid in [false, true] {
            let (client, transport) = create_iq_test_client().await;
            let phone = Jid::pn("12025550138");
            let lid = Jid::lid("100000000000138");
            let other = Jid::pn("12025550140");
            let cached_other = Jid::pn("12025550139");
            let (cached, queried) = if cached_is_lid {
                (lid.clone(), phone.clone())
            } else {
                (phone.clone(), lid.clone())
            };
            for (user, companion) in [(&cached, 7), (&cached_other, 9)] {
                client
                    .update_device_list(DeviceListRecord {
                        user: user.user.as_str().into(),
                        devices: [
                            DeviceInfo::new(0, None),
                            DeviceInfo::new(companion, Some(1)),
                        ]
                        .into(),
                        timestamp: 1,
                        phash: None,
                        raw_id: Some(1),
                    })
                    .await
                    .unwrap();
            }
            for user in [&phone, &lid, &other] {
                crate::test_utils::seed_adv_primary(&client, user).await;
            }
            assert!(
                client
                    .lid_pn_cache
                    .get_current_lid(&phone.user)
                    .await
                    .is_none()
            );
            let operation = {
                let client = client.clone();
                let users = vec![
                    cached.clone(),
                    queried.clone(),
                    other.clone(),
                    cached_other.clone(),
                ];
                tokio::spawn(async move { client.get_user_devices_owned(users).await })
            };
            let mut frame = 0;
            let mut targeted_attempts = 0;
            loop {
                let query = decode_sent_iq(&transport, frame).await;
                let requested: Vec<_> = query
                    .get()
                    .get_optional_child("usync")
                    .unwrap()
                    .get_optional_child("list")
                    .unwrap()
                    .children()
                    .unwrap()
                    .iter()
                    .map(|user| user.attrs().jid("jid"))
                    .collect();
                let targeted = requested.len() == 1;
                let final_batch = frame > 0 && !targeted;
                if targeted {
                    assert!(requested[0] == queried || requested[0] == lid);
                    targeted_attempts += 1;
                    assert!(targeted_attempts <= DEVICE_REFRESH_MAX_ATTEMPTS);
                } else {
                    assert_eq!(requested, vec![queried.clone(), other.clone()]);
                }
                if frame == 0 {
                    assert!(
                        client
                            .lid_pn_cache
                            .get_current_lid(&phone.user)
                            .await
                            .is_none()
                    );
                    let old = client.load_device_record_for_jid(&cached).await.unwrap();
                    assert_eq!(old.devices[1].device_id(), 7);
                }
                if final_batch {
                    assert_eq!(
                        client
                            .lid_pn_cache
                            .get_current_lid(&phone.user)
                            .await
                            .as_deref(),
                        Some(lid.user.as_str())
                    );
                    let current = client.load_device_record_for_jid(&queried).await.unwrap();
                    assert_eq!(current.devices[1].device_id(), 2);
                }
                let mut replies = Vec::new();
                if frame == 0 {
                    replies.push(
                        adv_wire_response(&queried, vec![0xff])
                            .get_optional_child("usync")
                            .unwrap()
                            .get_optional_child("list")
                            .unwrap()
                            .get_optional_child("user")
                            .unwrap()
                            .clone(),
                    );
                } else if targeted {
                    let valid = adv_wire_response(&lid, signed_key_index_bytes(vec![1], 1));
                    let devices = valid
                        .get_optional_child("usync")
                        .unwrap()
                        .get_optional_child("list")
                        .unwrap()
                        .get_optional_child("user")
                        .unwrap()
                        .get_optional_child("devices")
                        .unwrap()
                        .clone();
                    replies.push(
                        NodeBuilder::new("user")
                            .attr("jid", lid.to_string())
                            .attr("pn_jid", phone.to_string())
                            .children([devices])
                            .build(),
                    );
                }
                if !targeted {
                    replies.push(
                        adv_wire_response(&other, signed_key_index_bytes(vec![1], 1))
                            .get_optional_child("usync")
                            .unwrap()
                            .get_optional_child("list")
                            .unwrap()
                            .get_optional_child("user")
                            .unwrap()
                            .clone(),
                    );
                }
                let response = NodeBuilder::new("iq")
                    .attr("type", "result")
                    .children([NodeBuilder::new("usync")
                        .children([NodeBuilder::new("list").children(replies).build()])
                        .build()])
                    .build();
                let id = query
                    .get()
                    .attrs()
                    .optional_string("id")
                    .unwrap()
                    .into_owned();
                answer_iq(&client, &id, &response).await;
                if final_batch {
                    break;
                }
                frame += 1;
                assert!(frame <= DEVICE_REFRESH_MAX_ATTEMPTS + 1);
            }
            let mut actual = operation.await.unwrap().unwrap();
            let mut expected = vec![
                queried.clone(),
                queried.with_device(2),
                other.clone(),
                other.with_device(2),
                cached_other.clone(),
                cached_other.with_device(9),
            ];
            actual.sort_by_key(ToString::to_string);
            expected.sort_by_key(ToString::to_string);
            assert_eq!(actual, expected);
            assert!(targeted_attempts >= 1);
            assert_eq!(transport.sent().len(), targeted_attempts + 2);
            client.signal_shutdown_sync();
        }
    }

    /// The targeted recovery must require a complete authoritative response.
    #[tokio::test]
    async fn adv_recovery_rejects_an_omitted_target_user() {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;
        for freshness in [Freshness::CachePreferred, Freshness::Refresh] {
            let (client, transport) = create_iq_test_client().await;
            let user = Jid::pn("12025550137");
            crate::test_utils::seed_adv_primary(&client, &user).await;
            let trusted = client.cached_adv_account_identity(&user).await.unwrap();
            let operation = {
                let client = client.clone();
                let user = user.clone();
                tokio::spawn(async move {
                    client
                        .fetch_user_devices_with_freshness(vec![user], freshness, None)
                        .await
                })
            };
            for frame in 0..2 {
                let query = decode_sent_iq(&transport, frame).await;
                let id = query
                    .get()
                    .attrs()
                    .optional_string("id")
                    .unwrap()
                    .into_owned();
                let response = if frame == 0 {
                    adv_wire_response(&user, vec![0xff])
                } else {
                    NodeBuilder::new("iq")
                        .attr("type", "result")
                        .children([NodeBuilder::new("usync")
                            .children([NodeBuilder::new("list").build()])
                            .build()])
                        .build()
                };
                answer_iq(&client, &id, &response).await;
            }
            let error = operation.await.unwrap().unwrap_err();
            assert!(
                crate::ErrorChainExt::sources(&error).any(|cause| matches!(
                    cause.downcast_ref::<wacore::iq::usync::UsyncProjectionError>(),
                    Some(wacore::iq::usync::UsyncProjectionError::MissingUser(jid)) if jid == &user
                )),
                "{error:#}"
            );
            assert_eq!(transport.sent().len(), 2);
            assert_eq!(
                client.cached_adv_account_identity(&user).await.unwrap(),
                trusted
            );
            client.signal_shutdown_sync();
        }
    }

    /// Leave state and request count unchanged for non-ADV IQ failures.
    #[tokio::test]
    async fn ordinary_iq_failure_does_not_invalidate_devices_or_retry() {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;
        let (client, transport) = create_iq_test_client().await;
        let user = Jid::pn("12025550134");
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: 1,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        let operation = {
            let client = client.clone();
            let user = user.clone();
            tokio::spawn(async move { client.refresh_user_devices(vec![user]).await })
        };
        let query = decode_sent_iq(&transport, 0).await;
        let id = query
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let error = NodeBuilder::new("iq")
            .attr("type", "error")
            .children([NodeBuilder::new("error").attr("code", "500").build()])
            .build();
        answer_iq(&client, &id, &error).await;
        assert!(operation.await.unwrap().is_err());
        assert_eq!(transport.sent().len(), 1);
        assert!(client.load_device_record_for_jid(&user).await.is_some());
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn waiting_for_primary_identity_does_not_hold_registry_or_mapping_locks() {
        use wacore::usync::{UserDeviceList, UsyncDevice};
        let client = create_test_client().await;
        let user = Jid::pn("12025550127");
        let lock = client
            .session_lock_for(user.to_protocol_address().as_str())
            .await;
        let primary_guard = lock.lock().await;
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(0, None), UsyncDevice::new(2, Some(1))],
                phash: None,
                key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
            }],
            lid_mappings: Vec::new(),
        };
        let operation = client.process_device_list_response(&response, Freshness::Refresh);
        futures::pin_mut!(operation);
        assert!(futures::poll!(operation.as_mut()).is_pending());
        let mapping = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            client.lid_pn_cache.lock_mutation(),
        )
        .await
        .unwrap();
        let registry = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            client.device_topology.lock_registry(),
        )
        .await
        .unwrap();
        drop(registry);
        drop(mapping);
        crate::test_utils::seed_adv_primary(&client, &user).await;
        drop(primary_guard);
        assert_eq!(
            operation.await.unwrap(),
            vec![user.clone(), user.with_device(2)]
        );
        client.signal_shutdown_sync();
    }

    /// When the account alias changes during every guard acquisition
    /// attempt, preparation fails, but the waits accumulated in the sink
    /// still publish to the summary instead of leaving its guard maxima at
    /// zero. Each round holds the next alias's session lock before letting
    /// the current attempt reach its recheck, so the following attempt
    /// parks on a lock the test controls.
    #[cfg(feature = "metrics")]
    #[tokio::test]
    async fn failed_prepare_publishes_accumulated_guard_timings() {
        let client = create_test_client().await;
        let phone = Jid::pn("12025550141");
        let lid1 = Jid::lid("100000000000141");
        let lid2 = Jid::lid("100000000000142");
        let entry = |lid: &Jid, created_at: i64| wacore::types::lid_pn::LidPnEntry {
            lid: lid.user.as_str().into(),
            phone_number: phone.user.as_str().into(),
            created_at,
            learning_source: wacore::types::lid_pn::LearningSource::Usync,
        };
        client.lid_pn_cache.add(&entry(&lid1, 1)).await;
        let session_guard = |jid: &Jid| {
            let client = client.clone();
            let addr = wacore::types::jid::adv_account_jid(jid).to_protocol_address();
            async move {
                client
                    .session_lock_for(addr.as_str())
                    .await
                    .lock_arc()
                    .await
            }
        };
        let mut guard_lid1 = Some(session_guard(&lid1).await);
        let mut guard_lid2 = Some(session_guard(&lid2).await);
        let summary =
            std::sync::Arc::new(std::sync::Mutex::new(crate::diag::PrepareSummary::default()));
        let operation = client.prepare_device_list_identity(
            phone.clone(),
            DeviceListApplyMode::GroupRefresh,
            None,
            Some(summary.clone()),
            Some(client.runtime.monotonic_time()),
        );
        futures::pin_mut!(operation);
        macro_rules! parked_on_held_lock {
            () => {
                for _ in 0..1024 {
                    assert!(
                        futures::poll!(operation.as_mut()).is_pending(),
                        "preparation must park on a session lock held by the test"
                    );
                    tokio::task::yield_now().await;
                }
            };
        }

        parked_on_held_lock!();
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        client.lid_pn_cache.add(&entry(&lid2, 2)).await;
        drop(guard_lid1.take());

        parked_on_held_lock!();
        guard_lid1 = Some(session_guard(&lid1).await);
        client.lid_pn_cache.add(&entry(&lid1, 3)).await;
        drop(guard_lid2.take());

        parked_on_held_lock!();
        guard_lid2 = Some(session_guard(&lid2).await);
        client.lid_pn_cache.add(&entry(&lid2, 4)).await;
        drop(guard_lid1.take());

        let result = tokio::time::timeout(std::time::Duration::from_secs(5), operation)
            .await
            .unwrap();
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("preparation must fail when aliases change on every attempt"),
        };
        assert!(
            error
                .to_string()
                .contains("account aliases changed during ADV lock acquisition"),
            "{error}"
        );
        let summary = summary.lock().unwrap();
        assert!(
            summary.max_guard_session > std::time::Duration::ZERO,
            "failed preparation must publish accumulated session waits, got {summary:?}"
        );
        assert_eq!(
            summary.max_identity_read,
            std::time::Duration::ZERO,
            "the identity read never ran on the acquisition error path"
        );
        drop(summary);
        drop(guard_lid2.take());
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn unverified_device_lists_preserve_registry_and_cannot_add_future_indexes() {
        use wacore::usync::{UserDeviceList, UsyncDevice};
        let client = create_test_client().await;
        let user = Jid::pn("12025550126");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                timestamp: 1,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        let valid = signed_key_index_bytes(vec![1], 1);
        let mut tampered = valid.clone();
        tampered[0] ^= 1;
        for signature in [None, Some(vec![0xff]), Some(tampered)] {
            let response = DeviceListResponse {
                device_lists: vec![UserDeviceList {
                    user: user.clone(),
                    devices: vec![UsyncDevice::new(0, None), UsyncDevice::new(8, Some(100))],
                    phash: None,
                    key_index_bytes: signature,
                }],
                lid_mappings: Vec::new(),
            };
            assert!(
                client
                    .process_device_list_response(&response, Freshness::Refresh)
                    .await
                    .is_err()
            );
            let record = client.load_device_record_for_jid(&user).await.unwrap();
            assert_eq!(
                record
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>(),
                vec![0, 7]
            );
        }
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![
                    UsyncDevice::new(0, None),
                    UsyncDevice::new(7, Some(1)),
                    UsyncDevice::new(8, Some(100)),
                ],
                phash: None,
                key_index_bytes: Some(valid),
            }],
            lid_mappings: Vec::new(),
        };
        let devices = client
            .process_device_list_response(&response, Freshness::Refresh)
            .await
            .unwrap();
        assert_eq!(devices, vec![user.clone(), user.with_device(7)]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn group_refresh_partial_success_rebuilds_cached_unresolved_users() {
        use wacore::iq::spec::IqSpec;
        use wacore_binary::builder::NodeBuilder;

        let client = create_test_client().await;
        let users = vec![
            Jid::pn("12025550121"),
            Jid::pn("12025550122"),
            Jid::pn("12025550127"),
        ];
        for user in &users {
            client
                .update_device_list(DeviceListRecord {
                    user: user.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(3))].into(),
                    timestamp: 1,
                    phash: None,
                    raw_id: Some(2),
                })
                .await
                .unwrap();
        }
        let wire = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list")
                    .children([
                        NodeBuilder::new("user")
                            .attr("jid", users[0].to_string())
                            .children([NodeBuilder::new("devices")
                                .children([NodeBuilder::new("device-list")
                                    .children([NodeBuilder::new("device").attr("id", "0").build()])
                                    .build()])
                                .build()])
                            .build(),
                        NodeBuilder::new("user")
                            .attr("jid", users[1].to_string())
                            .children([NodeBuilder::new("devices")
                                .children([NodeBuilder::new("error").attr("code", "500").build()])
                                .build()])
                            .build(),
                    ])
                    .build()])
                .build()])
            .build();
        let response = DeviceListSpec::new(users.clone(), "group-partial")
            .parse_response(&wire.as_node_ref())
            .unwrap();
        assert!(
            DeviceListSpec::new(users.clone(), "dm-strict")
                .require_complete_response()
                .parse_response(&wire.as_node_ref())
                .is_err()
        );
        let devices = client
            .try_process_group_device_list_response(
                &response,
                &users,
                client.device_topology.current(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(devices.len(), 5);
        assert!(!devices.contains(&users[0].with_device(7)));
        assert!(devices.contains(&users[1].with_device(7)));
        assert!(devices.contains(&users[2].with_device(7)));
    }

    #[tokio::test]
    async fn group_refresh_preserves_malformed_and_filtered_identity_records() {
        use wacore::usync::{UserDeviceList, UsyncDevice};

        for (bytes, devices) in [
            (Some(vec![0xff]), vec![UsyncDevice::new(7, Some(3))]),
            (
                Some(signed_key_index_bytes(Vec::new(), 10)),
                vec![UsyncDevice::new(7, Some(3))],
            ),
            (None, Vec::new()),
        ] {
            let client = create_test_client().await;
            let user = Jid::pn("12025550123");
            client
                .update_device_list(DeviceListRecord {
                    user: user.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(3))].into(),
                    timestamp: 1,
                    phash: Some("old".into()),
                    raw_id: Some(2),
                })
                .await
                .unwrap();
            let session = seed_fresh_session(&client, &user.with_device(7)).await;
            let response = DeviceListResponse {
                device_lists: vec![UserDeviceList {
                    user: user.clone(),
                    devices,
                    phash: None,
                    key_index_bytes: bytes,
                }],
                lid_mappings: Vec::new(),
            };
            let response = authenticated_response_fixture(&client, response).await;
            let devices = client
                .try_process_group_device_list_response(
                    &response,
                    std::slice::from_ref(&user),
                    client.device_topology.current(),
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(devices.len(), 2);
            let record = client.load_device_record_for_jid(&user).await.unwrap();
            assert_eq!(record.raw_id, Some(2));
            assert_eq!(record.phash.as_deref(), Some("old"));
            assert!(has_session(&client, &session).await);
        }
    }

    #[tokio::test]
    async fn group_refresh_rejects_response_after_concurrent_notification() {
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let user = Jid::pn("12025550124");
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: 1,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
        let generation = client.device_topology.current();
        crate::test_utils::signed_device_add(
            &client,
            &user.user,
            &wacore::stanza::devices::DeviceElement {
                jid: user.with_device(7),
                key_index: None,
                lid: None,
            },
        )
        .await;
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(0, None)],
                phash: None,
                key_index_bytes: None,
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;
        assert!(
            client
                .try_process_group_device_list_response(
                    &response,
                    std::slice::from_ref(&user),
                    generation,
                )
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            client
                .get_devices_from_registry(&user)
                .await
                .unwrap()
                .contains(&user.with_device(7))
        );
        let omitted = DeviceListResponse {
            device_lists: Vec::new(),
            lid_mappings: Vec::new(),
        };
        let devices = client
            .try_process_group_device_list_response(
                &omitted,
                std::slice::from_ref(&user),
                generation,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(devices.contains(&user.with_device(7)));
    }

    #[tokio::test]
    async fn group_refresh_removed_then_reused_device_id_is_cold() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let user = Jid::pn("12025550125");
        let group = "120363000000000125@g.us";
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(3))].into(),
                timestamp: 1,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
        let rows = vec![
            (user.to_string(), true),
            (user.with_device(7).to_string(), true),
        ];
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[(rows[0].0.as_str(), true), (rows[1].0.as_str(), true)],
            )
            .await
            .unwrap();
        client
            .sender_key_device_cache
            .get_or_init(group, async {
                std::sync::Arc::new(SenderKeyDeviceMap::from_db_rows(&rows))
            })
            .await;
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(0, None)],
                phash: None,
                key_index_bytes: None,
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;
        client
            .try_process_group_device_list_response(
                &response,
                std::slice::from_ref(&user),
                client.device_topology.current(),
            )
            .await
            .unwrap()
            .unwrap();
        crate::test_utils::signed_device_add(
            &client,
            &user.user,
            &wacore::stanza::devices::DeviceElement {
                jid: user.with_device(7),
                key_index: Some(4),
                lid: None,
            },
        )
        .await;
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert_eq!(rows, vec![(user.to_string(), true)]);
        let map = client
            .sender_key_device_cache
            .get_or_init(group, async {
                std::sync::Arc::new(SenderKeyDeviceMap::from_db_rows(&rows))
            })
            .await;
        assert_eq!(map.device_has_key(&user.user, 7), None);
        assert_eq!(map.device_has_key(&user.user, 0), Some(true));
        assert_eq!(
            client
                .load_device_record_for_jid(&user)
                .await
                .unwrap()
                .devices
                .iter()
                .find(|device| device.device_id() == 7)
                .unwrap()
                .key_index(),
            Some(4)
        );
    }

    #[tokio::test]
    async fn group_refresh_same_response_reused_id_checks_previous_key_index() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;
        use wacore::usync::{UserDeviceList, UsyncDevice};

        for previous_index_valid in [false, true] {
            let client = create_test_client().await;
            let user = Jid::pn("12025550128");
            let group = "120363000000000128@g.us";
            client
                .update_device_list(DeviceListRecord {
                    user: user.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(3))].into(),
                    timestamp: 1,
                    phash: None,
                    raw_id: Some(1),
                })
                .await
                .unwrap();
            let rows = vec![
                (user.to_string(), true),
                (user.with_device(7).to_string(), true),
            ];
            client
                .persistence_manager
                .set_sender_key_status(
                    group,
                    &[(rows[0].0.as_str(), true), (rows[1].0.as_str(), true)],
                )
                .await
                .unwrap();
            let warm = client
                .sender_key_device_cache
                .get_or_init(group, async {
                    std::sync::Arc::new(SenderKeyDeviceMap::from_db_rows(&rows))
                })
                .await;
            assert!(warm.device_and_primary_warm(&user.user, 7));

            let valid_indexes = if previous_index_valid {
                vec![3, 4]
            } else {
                vec![4]
            };
            let response = DeviceListResponse {
                device_lists: vec![UserDeviceList {
                    user: user.clone(),
                    devices: vec![UsyncDevice::new(0, None), UsyncDevice::new(7, Some(4))],
                    phash: None,
                    key_index_bytes: Some(signed_key_index_bytes(valid_indexes, 4)),
                }],
                lid_mappings: Vec::new(),
            };
            let response = authenticated_response_fixture(&client, response).await;
            let devices = client
                .try_process_group_device_list_response(
                    &response,
                    std::slice::from_ref(&user),
                    client.device_topology.current(),
                )
                .await
                .unwrap()
                .unwrap();
            assert!(devices.contains(&user.with_device(7)));
            let record = client.load_device_record_for_jid(&user).await.unwrap();
            assert_eq!(record.raw_id, Some(1));
            assert_eq!(
                record
                    .devices
                    .iter()
                    .find(|device| device.device_id() == 7)
                    .unwrap()
                    .key_index(),
                Some(4)
            );

            let rows = client
                .persistence_manager
                .get_sender_key_devices(group)
                .await
                .unwrap();
            assert_eq!(
                rows.iter()
                    .any(|(jid, has_key)| jid == &user.with_device(7).to_string() && *has_key),
                previous_index_valid
            );
            let map = client
                .sender_key_device_cache
                .get_or_init(group, async {
                    std::sync::Arc::new(SenderKeyDeviceMap::from_db_rows(&rows))
                })
                .await;
            assert_eq!(
                map.device_has_key(&user.user, 7),
                previous_index_valid.then_some(true)
            );
            assert_eq!(map.device_has_key(&user.user, 0), Some(true));
        }
    }

    /// A failed registry write must not leave sender-key rows and sessions
    /// deleted for a device list that never landed: the cleanup runs after
    /// the write, so a write that never happened leaves everything intact.
    #[tokio::test]
    async fn group_refresh_write_failure_keeps_tracking_and_sessions() {
        use std::sync::atomic::Ordering;
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let user = Jid::pn("12025550129");
        let group = "120363000000000129@g.us";
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(3))].into(),
                timestamp: 1,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
        let rows = [
            (user.to_string(), true),
            (user.with_device(7).to_string(), true),
        ];
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[(rows[0].0.as_str(), true), (rows[1].0.as_str(), true)],
            )
            .await
            .unwrap();
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        // The replacement drops device 7, so the old order would delete its
        // sender-key rows and session before attempting the write.
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(0, None)],
                phash: None,
                key_index_bytes: None,
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;
        client
            .fail_next_device_list_write
            .store(true, Ordering::SeqCst);
        client
            .try_process_group_device_list_response(
                &response,
                std::slice::from_ref(&user),
                client.device_topology.current(),
            )
            .await
            .expect_err("the injected write failure must surface");
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(
            rows.iter()
                .any(|(jid, has_key)| jid == &user.with_device(7).to_string() && *has_key),
            "a write that never happened must not delete sender-key tracking: {rows:?}"
        );
        assert!(
            has_session(&client, &session).await,
            "a write that never happened must not delete sessions"
        );
        assert!(
            client
                .load_device_record_for_jid(&user)
                .await
                .unwrap()
                .devices
                .iter()
                .any(|device| device.device_id() == 7),
            "the previous device list must survive a failed write"
        );
    }

    #[tokio::test]
    async fn test_device_registry_hit_resolves_devices() {
        let client = create_test_client().await;

        let user_jid: Jid = "1234567890@s.whatsapp.net".parse().unwrap();

        // Insert a device record into the registry (simulates prior usync/notification)
        let record = DeviceListRecord {
            user: "1234567890".into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, Some(10))].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client.update_device_list(record).await.unwrap();

        // get_user_devices should resolve from registry without network
        let devices = client.get_user_devices(&[user_jid]).await.unwrap();
        assert_eq!(devices.len(), 2);
        assert!(devices.iter().any(|d| d.device == 0));
        assert!(devices.iter().any(|d| d.device == 3));
        assert!(devices.iter().all(|d| d.is_pn()));
    }

    #[tokio::test]
    async fn refresh_bypasses_a_warm_registry_without_clearing_it_first() {
        let client = create_test_client().await;
        let user: Jid = "12025550102@s.whatsapp.net".parse().unwrap();
        client
            .update_device_list(DeviceListRecord {
                user: "12025550102".into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(8, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        let cached = client
            .get_user_devices(std::slice::from_ref(&user))
            .await
            .unwrap();
        assert_eq!(
            cached.len(),
            2,
            "cache-preferred must use the warm snapshot"
        );

        let refresh = client.refresh_user_devices(vec![user.clone()]).await;
        assert!(
            refresh.is_err(),
            "the offline fixture proves refresh consulted the source"
        );

        let preserved = client
            .get_devices_from_registry(&user)
            .await
            .expect("a failed refresh must leave the previous snapshot readable");
        assert_eq!(preserved.len(), 2);
        assert!(preserved.iter().any(|device| device.device == 8));
    }

    #[tokio::test]
    async fn test_device_registry_hit_for_lid_jid() {
        let client = create_test_client().await;

        let lid_jid: Jid = "100000012345678@lid".parse().unwrap();

        let record = DeviceListRecord {
            user: "100000012345678".into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(39, Some(25))].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client.update_device_list(record).await.unwrap();

        let devices = client.get_user_devices(&[lid_jid]).await.unwrap();
        assert_eq!(devices.len(), 2);
        assert!(devices.iter().any(|d| d.device == 0));
        assert!(devices.iter().any(|d| d.device == 39));
        assert!(devices.iter().all(|d| d.is_lid()));
    }

    #[tokio::test]
    async fn test_device_registry_db_fallback() {
        let client = create_test_client().await;

        let user_jid: Jid = "9876543210@s.whatsapp.net".parse().unwrap();

        // Insert into backend DB via update_device_list
        let record = DeviceListRecord {
            user: "9876543210".into(),
            devices: [DeviceInfo::new(5, None)].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client.update_device_list(record).await.unwrap();

        // Evict from registry cache to force DB path
        client
            .device_registry_cache
            .raw_invalidate_for_tests("9876543210")
            .await;
        client.device_registry_cache.run_pending_tasks().await;

        // Should still resolve from DB
        let devices = client.get_user_devices(&[user_jid]).await.unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device, 5);
    }

    // A present-but-empty device record is local corruption and must not be
    // treated as authoritative: get_user_devices falls through to the network so
    // the list can self-heal. Offline, that surfaces as an error, which proves the
    // fetch was attempted (the old behavior returned Ok([]) with no fetch).
    #[tokio::test]
    async fn test_empty_device_record_falls_through_to_network() {
        let client = create_test_client().await;

        let user_jid: Jid = "5551230000@s.whatsapp.net".parse().unwrap();

        let record = DeviceListRecord {
            user: "5551230000".into(),
            devices: Box::default(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client.update_device_list(record).await.unwrap();

        let result = client.get_user_devices(&[user_jid]).await;
        assert!(
            result.is_err(),
            "empty record must fall through to the network, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_cache_size_eviction() {
        use crate::cache::Cache;

        let cache: Cache<i32, String> = Cache::builder().max_capacity(2).build();

        cache.insert(1, "one".to_string()).await;
        cache.insert(2, "two".to_string()).await;
        cache.insert(3, "three".to_string()).await;

        cache.run_pending_tasks().await;

        let count = cache.entry_count();
        assert!(
            count <= 2,
            "Cache should have at most 2 items, has {}",
            count
        );
    }

    /// #3 merge-safety: when the server omits an unchanged user (the `device_hash`
    /// skip), `process_device_list_response` must update only the returned users
    /// and leave the omitted user's cached devices untouched.
    #[tokio::test]
    async fn process_response_preserves_omitted_users() {
        use wacore::iq::usync::DeviceListResponse;
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;

        // Seed user B in the registry (will be the "unchanged/omitted" one).
        client
            .update_device_list(DeviceListRecord {
                user: "2222222222".into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: Some("2:oldB".into()),
                raw_id: None,
            })
            .await
            .unwrap();

        // Response only contains user A — B is omitted (unchanged).
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: "1111111111@s.whatsapp.net".parse().unwrap(),
                devices: vec![UsyncDevice::new(0, None)],
                phash: Some("2:a".into()),
                key_index_bytes: None,
            }],
            lid_mappings: vec![],
        };
        let response = authenticated_response_fixture(&client, response).await;

        let fetched = client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await
            .unwrap();
        assert!(
            fetched.iter().any(|j| j.user == "1111111111"),
            "returned user A must be resolved"
        );

        // B's cache is preserved (still 2 devices) — not wiped by the omission.
        let b_jid: Jid = "2222222222@s.whatsapp.net".parse().unwrap();
        let b_devices = client
            .get_devices_from_registry(&b_jid)
            .await
            .expect("omitted user B must keep its cached record");
        assert_eq!(
            b_devices.len(),
            2,
            "omitted user's devices must be preserved"
        );
    }

    #[tokio::test]
    async fn process_response_preserves_hosted_device_addressing() {
        use wacore::iq::usync::DeviceListResponse;
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let user = Jid::pn("1111111111");
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![
                    UsyncDevice::new(0, None),
                    UsyncDevice::new(7, Some(3)).with_hosting(true),
                ],
                phash: Some("2:hosted".into()),
                key_index_bytes: None,
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;

        let fetched = client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await
            .unwrap();
        assert!(
            fetched
                .iter()
                .any(|jid| jid.device == 7 && jid.server == wacore_binary::Server::Hosted)
        );

        let cached = client
            .get_devices_from_registry(&user)
            .await
            .expect("processed devices should be cached");
        assert!(
            cached
                .iter()
                .any(|jid| jid.device == 7 && jid.server == wacore_binary::Server::Hosted)
        );
    }

    #[tokio::test]
    async fn stale_refresh_does_not_overwrite_a_newer_device_notification() {
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let user = Jid::pn("12025550102");
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: Some("1:before".into()),
                raw_id: None,
            })
            .await
            .unwrap();

        let refresh_started_at = client.device_topology.current();
        let stale_response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(0, None)],
                phash: Some("1:stale".into()),
                key_index_bytes: None,
            }],
            lid_mappings: Vec::new(),
        };

        crate::test_utils::signed_device_add(
            &client,
            &user.user,
            &wacore::stanza::devices::DeviceElement {
                jid: user.with_device(7),
                key_index: None,
                lid: None,
            },
        )
        .await;

        let published = client
            .try_process_refreshed_device_list_response(
                &stale_response,
                Freshness::Refresh,
                refresh_started_at,
            )
            .await
            .unwrap();
        assert!(published.is_none(), "the stale response must be retried");

        let retained = client
            .get_devices_from_registry(&user)
            .await
            .expect("notification snapshot must remain available");
        assert!(retained.iter().any(|device| device.device == 7));
    }

    #[tokio::test]
    async fn stale_refresh_does_not_overwrite_a_newer_lid_mapping() {
        use wacore::usync::UsyncLidMapping;

        let client = create_test_client().await;
        let phone = "12025550110";
        let current_lid = "100000000000110";
        let stale_lid = "100000000000111";
        let refresh_started_at = client.device_topology.current();

        client
            .add_lid_pn_mapping(
                current_lid,
                phone,
                crate::lid_pn_cache::LearningSource::PeerPnMessage,
            )
            .await
            .unwrap();

        let stale_response = DeviceListResponse {
            device_lists: Vec::new(),
            lid_mappings: vec![UsyncLidMapping {
                phone_number: phone.into(),
                lid: stale_lid.into(),
            }],
        };
        let published = client
            .try_process_refreshed_device_list_response(
                &stale_response,
                Freshness::Refresh,
                refresh_started_at,
            )
            .await
            .unwrap();

        assert!(published.is_none(), "the stale response must be retried");
        assert_eq!(
            client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
            Some(current_lid),
            "the mapping learned after the refresh started must survive"
        );
    }

    #[tokio::test]
    async fn refresh_commits_its_own_lid_mapping_after_the_cas() {
        use wacore::usync::UsyncLidMapping;

        let client = create_test_client().await;
        let phone = "12025550112";
        let lid = "100000000000112";
        let refresh_started_at = client.device_topology.current();
        let response = DeviceListResponse {
            device_lists: Vec::new(),
            lid_mappings: vec![UsyncLidMapping {
                phone_number: phone.into(),
                lid: lid.into(),
            }],
        };
        let response = authenticated_response_fixture(&client, response).await;

        let published = client
            .try_process_refreshed_device_list_response(
                &response,
                Freshness::Refresh,
                refresh_started_at,
            )
            .await
            .unwrap();

        assert!(
            published.is_some(),
            "the response must not conflict with itself"
        );
        assert_eq!(
            client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
            Some(lid)
        );
    }

    #[tokio::test]
    async fn unrelated_registry_change_does_not_restart_a_refresh() {
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let refreshed = Jid::pn("12025550104");
        let refresh_started_at = client.device_topology.current();
        client
            .update_device_list(DeviceListRecord {
                user: "12025550105".into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: refreshed,
                devices: vec![UsyncDevice::new(0, None)],
                phash: None,
                key_index_bytes: None,
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;
        let published = client
            .try_process_refreshed_device_list_response(
                &response,
                Freshness::Refresh,
                refresh_started_at,
            )
            .await
            .unwrap();
        assert!(published.is_some());
    }

    #[tokio::test]
    async fn unrelated_mapping_change_does_not_restart_a_refresh() {
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let refreshed = Jid::pn("12025550113");
        let refresh_started_at = client.device_topology.current();
        client
            .add_lid_pn_mapping(
                "100000000000114",
                "12025550114",
                crate::lid_pn_cache::LearningSource::PeerPnMessage,
            )
            .await
            .unwrap();

        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: refreshed,
                devices: vec![UsyncDevice::new(0, None)],
                phash: None,
                key_index_bytes: None,
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;
        let published = client
            .try_process_refreshed_device_list_response(
                &response,
                Freshness::Refresh,
                refresh_started_at,
            )
            .await
            .unwrap();

        assert!(published.is_some());
    }

    /// A usync that returns an empty device list for a user is transient or
    /// corrupt (WA Web always keeps device 0). `process_device_list_response`
    /// must not persist it: a good cached record stays intact instead of being
    /// clobbered with an empty list that `get_user_devices` then re-fetches on
    /// every send.
    #[tokio::test]
    async fn process_response_skips_empty_device_list() {
        use wacore::usync::UserDeviceList;

        let client = create_test_client().await;

        client
            .update_device_list(DeviceListRecord {
                user: "3333333333".into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(4, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: Some("3:old".into()),
                raw_id: None,
            })
            .await
            .unwrap();

        // The same user comes back from usync with no devices.
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: "3333333333@s.whatsapp.net".parse().unwrap(),
                devices: vec![],
                phash: Some("3:empty".into()),
                key_index_bytes: None,
            }],
            lid_mappings: vec![],
        };
        let response = authenticated_response_fixture(&client, response).await;

        let fetched = client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await
            .unwrap();
        assert!(
            !fetched.iter().any(|j| j.user == "3333333333"),
            "an empty returned list contributes no devices"
        );

        // The good cached record survives — not clobbered with an empty list.
        let jid: Jid = "3333333333@s.whatsapp.net".parse().unwrap();
        let devices = client
            .get_devices_from_registry(&jid)
            .await
            .expect("the good record must survive an empty usync response");
        assert_eq!(
            devices.len(),
            2,
            "empty response must not clobber the record"
        );
    }

    #[tokio::test]
    async fn refresh_rejects_a_device_list_emptied_by_key_index_filtering() {
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let user = Jid::pn("4444444444");
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(3))].into(),
                timestamp: wacore::time::now_secs(),
                phash: Some("2:previous".into()),
                raw_id: Some(1),
            })
            .await
            .unwrap();

        // The wire response is non-empty, but its only companion is outside the
        // signed key-index set. This exercises the post-projection completeness
        // check rather than the raw USync response check.
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(7, Some(3))],
                phash: Some("2:incomplete".into()),
                key_index_bytes: Some(signed_key_index_bytes(Vec::new(), 10)),
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;

        let error = client
            .process_device_list_response(&response, Freshness::Refresh)
            .await
            .expect_err("an authoritative refresh must not return an empty projection");
        assert!(error.to_string().contains("no valid devices"));

        let preserved = client
            .get_devices_from_registry(&user)
            .await
            .expect("a rejected refresh must preserve the previous snapshot");
        assert_eq!(preserved.len(), 2);
        assert!(preserved.iter().any(|device| device.device == 7));
    }

    #[tokio::test]
    async fn rejected_refresh_defers_identity_cleanup_for_every_user() {
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let identity_changed = Jid::pn("4444444451");
        let invalid = Jid::pn("4444444452");

        for (user, raw_id) in [(&identity_changed, 2), (&invalid, 1)] {
            client
                .update_device_list(DeviceListRecord {
                    user: user.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(3))].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: Some("2:previous".into()),
                    raw_id: Some(raw_id),
                })
                .await
                .unwrap();
        }

        let previous_session = seed_fresh_session(&client, &identity_changed.with_device(7)).await;
        let response = DeviceListResponse {
            device_lists: vec![
                UserDeviceList {
                    user: identity_changed.clone(),
                    // A primary device survives key-index filtering, so this
                    // first user schedules a valid identity replacement.
                    devices: vec![UsyncDevice::new(0, None)],
                    phash: Some("1:changed".into()),
                    key_index_bytes: Some(signed_key_index_bytes(Vec::new(), 10)),
                },
                UserDeviceList {
                    user: invalid,
                    // The second user makes the authoritative response invalid
                    // only after key-index projection.
                    devices: vec![UsyncDevice::new(7, Some(3))],
                    phash: Some("1:invalid".into()),
                    key_index_bytes: Some(signed_key_index_bytes(Vec::new(), 10)),
                },
            ],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;

        client
            .process_device_list_response(&response, Freshness::Refresh)
            .await
            .expect_err("the second user must reject the whole authoritative refresh");

        assert!(
            has_session(&client, &previous_session).await,
            "validation failure must not partially clear an earlier user's sessions"
        );
        let preserved = client
            .get_devices_from_registry(&identity_changed)
            .await
            .expect("validation failure must preserve the earlier registry snapshot");
        assert!(preserved.iter().any(|device| device.device == 7));
    }

    #[tokio::test]
    async fn filtered_identity_change_invalidates_the_stale_registry() {
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let user = Jid::pn("4444444453");
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(3))].into(),
                timestamp: wacore::time::now_secs(),
                phash: Some("2:previous".into()),
                raw_id: Some(2),
            })
            .await
            .unwrap();
        let previous_session = seed_fresh_session(&client, &user.with_device(7)).await;

        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(7, Some(3))],
                phash: Some("1:changed".into()),
                key_index_bytes: Some(signed_key_index_bytes(Vec::new(), 10)),
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;

        let fetched = client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await
            .unwrap();
        assert!(fetched.is_empty());
        assert!(
            !has_session(&client, &previous_session).await,
            "an accepted identity change must clear sessions from the old identity"
        );
        assert!(
            client.get_devices_from_registry(&user).await.is_none(),
            "without a replacement snapshot, the stale registry must be invalidated"
        );
    }

    /// The batched LID-PN learn path warms the in-memory cache SYNCHRONOUSLY
    /// (the persist runs detached), so a mapping from the usync response is
    /// resolvable the moment `process_device_list_response` returns. Locks the
    /// contract that the new path doesn't defer the cache update.
    #[tokio::test]
    async fn process_response_warms_lid_pn_cache_synchronously() {
        use wacore::usync::UsyncLidMapping;

        let client = create_test_client().await;

        // Pin that we exercise the BATCHED branch, not the per-mapping fallback:
        // the branch is `if let Some(client) = self.self_weak...upgrade()`, so a
        // live self_weak upgrade means learn_lid_pn_mappings_batch is the path
        // taken. (Both paths warm the cache, so without this the test could pass
        // via the fallback.)
        assert!(
            client.self_weak.get().and_then(|w| w.upgrade()).is_some(),
            "fixture must populate self_weak so the batched learner is exercised"
        );

        let response = DeviceListResponse {
            device_lists: vec![],
            lid_mappings: vec![UsyncLidMapping {
                phone_number: "559980000123".into(),
                lid: "100000000000123".into(),
            }],
        };
        let response = authenticated_response_fixture(&client, response).await;

        assert!(
            client
                .lid_pn_cache
                .get_current_lid("559980000123")
                .await
                .is_none()
        );

        client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await
            .unwrap();

        assert_eq!(
            client
                .lid_pn_cache
                .get_current_lid("559980000123")
                .await
                .as_deref(),
            Some("100000000000123"),
            "usync LID mapping must be in the cache synchronously after the call"
        );
    }

    // Offline queue regression tests. Synthetic users only. Frames are
    // captured on the mock transport and answered through the real IQ
    // waiters, so counts are outbound effects rather than helper bookkeeping.
    use crate::store::commands::DeviceCommand;
    use crate::test_utils::{
        answer_iq, create_iq_test_client, decode_sent_iq, install_iq_test_socket, poll_until,
    };

    async fn pds_seed_record(client: &Client, user: &Jid, devices: &[u16]) {
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: devices.iter().map(|&d| DeviceInfo::new(d, None)).collect(),
                timestamp: 1,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
    }

    async fn pds_seed_record_full(
        client: &Client,
        user: &Jid,
        devices: &[(u16, Option<u32>)],
        raw_id: Option<u32>,
    ) {
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: devices
                    .iter()
                    .map(|&(d, key_index)| DeviceInfo::new(d, key_index))
                    .collect(),
                timestamp: 1,
                phash: None,
                raw_id,
            })
            .await
            .unwrap();
    }

    async fn pds_seed_sender_row(client: &Client, group: &str, device_jid: &Jid) {
        let jid = device_jid.to_string();
        client
            .persistence_manager
            .set_sender_key_status(group, &[(jid.as_str(), true)])
            .await
            .unwrap();
    }

    async fn pds_has_sender_row(client: &Client, group: &str, device_jid: &Jid) -> bool {
        let wanted = device_jid.to_string();
        client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap()
            .iter()
            .any(|(jid, has_key)| jid == &wanted && *has_key)
    }

    async fn pds_failing_store_client(
        store: std::sync::Arc<crate::test_utils::FailingCacheStore>,
    ) -> (
        std::sync::Arc<Client>,
        std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store as std::sync::Arc<dyn crate::cache_store::CacheStore>,
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let (client, transport) = crate::test_utils::create_iq_test_client_with_http(
            crate::test_utils::create_test_backend().await,
            std::sync::Arc::new(crate::runtime_impl::TokioRuntime),
            config,
            std::sync::Arc::new(crate::test_utils::MockHttpClient),
        )
        .await;
        crate::test_utils::authenticate_iq_test_client(&client);
        (client, transport)
    }

    async fn pds_record_devices(client: &Client, user: &Jid) -> Vec<u16> {
        client
            .load_device_record_for_jid(user)
            .await
            .map(|r| r.devices.iter().map(|d| d.device_id()).collect())
            .unwrap_or_default()
    }

    fn pds_error_iq() -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;
        NodeBuilder::new("iq")
            .attr("type", "error")
            .children([NodeBuilder::new("error").attr("code", "500").build()])
            .build()
    }

    async fn pds_wait_frame_or_done(
        transport: &crate::transport::mock::CapturingMockTransport,
        idx: usize,
        done: &dyn Fn() -> bool,
    ) -> bool {
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if transport.sent_count() > idx || done() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(arrived.is_ok(), "timed out waiting for a frame or task end");
        transport.sent_count() > idx
    }

    async fn pds_answer_frame(
        client: &std::sync::Arc<Client>,
        transport: &std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
        idx: usize,
        answer: &wacore_binary::Node,
    ) {
        let frame = decode_sent_iq(transport, idx).await;
        let id = frame
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        answer_iq(client, &id, answer).await;
    }

    async fn pds_flush_answering(
        client: &std::sync::Arc<Client>,
        transport: &std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
        user: &Jid,
        succeed: bool,
    ) {
        let answer = if succeed {
            adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
        } else {
            pds_error_iq()
        };
        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        let mut idx = transport.sent_count();
        let mut answered = 0usize;
        while pds_wait_frame_or_done(transport, idx, &|| flush.is_finished()).await {
            pds_answer_frame(client, transport, idx, &answer).await;
            idx += 1;
            answered += 1;
            assert!(answered <= 8, "flush kept sending frames");
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush finishes")
            .unwrap();
    }

    async fn pds_drain_online_with_errors(
        client: &std::sync::Arc<Client>,
        transport: &std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
        start_idx: usize,
        settled_len: usize,
    ) -> usize {
        let answer = pds_error_iq();
        let mut idx = start_idx;
        let mut answered = 0usize;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if client.pending_device_sync.len() == settled_len {
                    break;
                }
                if transport.sent_count() > idx {
                    pds_answer_frame(client, transport, idx, &answer).await;
                    idx += 1;
                    answered += 1;
                    assert!(answered <= 8, "online refresh kept sending frames");
                } else {
                    tokio::task::yield_now().await;
                }
            }
        })
        .await
        .expect("online refresh settles");
        answered
    }

    // A fresh connection on the same client: socket reinstall over a new
    // capture transport (a new socket restarts its frame counter, and the
    // decoder keys on it), shutdown signal reset, and the authentication
    // stamp a login would set.
    async fn pds_iq_client() -> (
        std::sync::Arc<Client>,
        std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let (client, transport) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        (client, transport)
    }

    async fn pds_reconnect(
        client: &std::sync::Arc<Client>,
    ) -> std::sync::Arc<crate::transport::mock::CapturingMockTransport> {
        let transport = std::sync::Arc::new(crate::transport::mock::CapturingMockTransport::new());
        install_iq_test_socket(client, transport.clone());
        client.reset_connection_shutdown();
        crate::test_utils::authenticate_iq_test_client(client);
        transport
    }

    async fn pds_set_account(client: &Client, account: &Jid) {
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(account.clone())))
            .await;
    }

    #[tokio::test]
    async fn pending_device_sync_offline_entry_survives_cleanup_and_flushes_on_next_connection() {
        let (client, _initial_transport) = pds_iq_client().await;
        let user = Jid::pn("12025550211");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        assert_eq!(client.pending_device_sync.len(), 1);

        client.cleanup_connection_state().await;
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "ordinary disconnect must keep same-account offline work"
        );
        assert_eq!(pds_record_devices(&client, &user).await, vec![0]);

        // The next connection reinstalls its socket and re-authenticates,
        // then its offline completion runs the same flush production runs.
        let transport = pds_reconnect(&client).await;
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_offline_flush_after_lid_learned_under_same_pn() {
        let (client, transport) = pds_iq_client().await;
        let own = Jid::pn("12025550301");
        pds_set_account(&client, &own).await;
        let user = Jid::pn("12025550311");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        assert_eq!(client.pending_device_sync.len(), 1);

        // Login learns the LID pairing after the offline queue bound
        // to the PN-only account. The effective identity (PN) is
        // unchanged, so the queued entry must still drain.
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000301"))))
            .await;
        let before = transport.sent_count();
        pds_flush_answering(&client, &transport, &user, true).await;
        assert!(
            transport.sent_count() > before,
            "flush sent the device-list IQ after the LID was learned"
        );
        assert_eq!(client.pending_device_sync.len(), 0, "queue drained");
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_online_claim_remains_current_when_lid_learned_under_same_pn() {
        let (client, _transport) = pds_iq_client().await;
        let own = Jid::pn("12025550302");
        pds_set_account(&client, &own).await;
        let user = Jid::pn("12025550312");
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        let (account, revision) = client.device_sync_account_and_revision();
        assert_eq!(account, Some(own.to_non_ad()));
        let (epoch, bound_account, bound_revision) = client
            .pending_device_sync
            .add_online(&user, generation, account.as_ref(), revision, || {
                (account.clone(), revision, generation)
            })
            .expect("online claim taken under the PN-only account");
        assert_eq!(bound_account, account);
        assert_eq!(bound_revision, revision);

        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000000302"))))
            .await;
        assert!(
            client.device_sync_binding_current(&bound_account, epoch, bound_revision),
            "claim remains current after the LID was learned under the same PN"
        );
        assert!(
            client
                .pending_device_sync
                .add_online(
                    &user,
                    generation,
                    bound_account.as_ref(),
                    bound_revision,
                    || { (bound_account.clone(), bound_revision, generation) }
                )
                .is_none(),
            "duplicate claim is coalesced under the same owner"
        );

        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(Jid::pn("12025550303"))))
            .await;
        assert!(
            !client.device_sync_binding_current(&bound_account, epoch, bound_revision),
            "a different PN retires the claimed binding"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_failed_flush_keeps_entry_without_suppressing_later_triggers() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025550212");
        let other = Jid::pn("12025550214");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        crate::test_utils::seed_adv_primary(&client, &other).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        pds_flush_answering(&client, &transport, &user, false).await;
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "failed flush keeps the user queued for the next trigger"
        );
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0],
            "failed flush retains the previous roster"
        );

        // A direct send-side lookup is not gated by the queue either.
        // The retained record satisfies it from cache with no new
        // frame, and it leaves the queued entry in place.
        let before_resolve = transport.sent_count();
        let devices = client
            .get_user_devices(std::slice::from_ref(&user))
            .await
            .expect("direct resolve succeeds despite the queued entry");
        assert_eq!(devices, vec![user.with_device(0)], "{devices:?}");
        assert_eq!(
            transport.sent_count(),
            before_resolve,
            "warm cache answers without a query"
        );
        assert_eq!(client.pending_device_sync.len(), 1);

        // A different user's online refresh proceeds as well.
        let before_other = transport.sent_count();
        client
            .schedule_unknown_device_sync(other.clone(), false)
            .await;
        assert!(
            pds_wait_frame_or_done(&transport, before_other, &|| false).await,
            "online refresh for a different user proceeds"
        );
        pds_drain_online_with_errors(&client, &transport, before_other, 1).await;
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "only the queued user remains"
        );

        let before = transport.sent_count();
        client
            .schedule_unknown_device_sync(user.clone(), false)
            .await;
        assert!(
            pds_wait_frame_or_done(&transport, before, &|| false).await,
            "online refresh for the same user must not be suppressed by the queued entry"
        );
        pds_drain_online_with_errors(&client, &transport, before, 1).await;
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "offline entry remains queued after the online attempt"
        );

        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_cancelled_flush_requeues_entries() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025550216");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush frame", || transport.sent_count() >= 1).await;
        flush.abort();
        let joined = tokio::time::timeout(std::time::Duration::from_secs(5), flush).await;
        assert!(joined.unwrap().is_err(), "flush task was cancelled");
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "cancelled flush must put its taken entries back"
        );

        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_online_duplicates_share_one_refresh() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025550217");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let before = transport.sent_count();
        client
            .schedule_unknown_device_sync(user.clone(), false)
            .await;
        client
            .schedule_unknown_device_sync(user.clone(), false)
            .await;
        assert!(
            pds_wait_frame_or_done(&transport, before, &|| false).await,
            "queued offline entry must not suppress the online refresh"
        );
        let first = pds_drain_online_with_errors(&client, &transport, before, 1).await;
        assert!(first >= 1, "the shared refresh sent at least one frame");

        let before_second = transport.sent_count();
        client
            .schedule_unknown_device_sync(user.clone(), false)
            .await;
        assert!(pds_wait_frame_or_done(&transport, before_second, &|| false).await);
        let second = pds_drain_online_with_errors(&client, &transport, before_second, 1).await;
        assert_eq!(
            first, second,
            "two calls while in flight cost the same frames as one call after release"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_newer_offline_entry_survives_running_flush() {
        let (client, transport) = pds_iq_client().await;
        let user_a = Jid::pn("12025550218");
        let user_b = Jid::pn("12025550219");
        pds_seed_record(&client, &user_a, &[0]).await;
        pds_seed_record(&client, &user_b, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user_a).await;
        crate::test_utils::seed_adv_primary(&client, &user_b).await;
        client
            .schedule_unknown_device_sync(user_a.clone(), true)
            .await;

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("first flush frame", || transport.sent_count() >= 1).await;
        client
            .schedule_unknown_device_sync(user_b.clone(), true)
            .await;

        let answer = adv_wire_response(&user_a, signed_key_index_bytes(vec![1], 1));
        let mut idx = 0usize;
        let mut answered = 0usize;
        while pds_wait_frame_or_done(&transport, idx, &|| flush.is_finished()).await {
            pds_answer_frame(&client, &transport, idx, &answer).await;
            idx += 1;
            answered += 1;
            assert!(answered <= 8, "flush kept sending frames");
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush finishes")
            .unwrap();
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "the newer entry stays queued for the next flush"
        );

        pds_flush_answering(&client, &transport, &user_b, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user_a).await, vec![0, 2]);
        assert_eq!(pds_record_devices(&client, &user_b).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_account_change_drops_queued_work() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025550229");
        pds_set_account(&client, &Jid::pn("12025550221")).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        assert_eq!(client.pending_device_sync.len(), 1);

        pds_set_account(&client, &Jid::pn("12025550222")).await;
        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        let sent_frame = pds_wait_frame_or_done(&transport, 0, &|| flush.is_finished()).await;
        assert!(
            flush.is_finished(),
            "flush for a changed account ends without querying"
        );
        assert!(!sent_frame, "queued work must never cross accounts");
        assert_eq!(client.pending_device_sync.len(), 0);
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();

        // The same digits under the LID server are a different account.
        pds_set_account(&client, &Jid::pn("12025550221")).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        assert_eq!(client.pending_device_sync.len(), 1);
        pds_set_account(&client, &Jid::lid("12025550221")).await;
        let before = transport.sent_count();
        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        let sent_frame = pds_wait_frame_or_done(&transport, before, &|| flush.is_finished()).await;
        assert!(flush.is_finished(), "flush ends without querying");
        assert!(
            !sent_frame,
            "a PN account's work must not run under a LID account"
        );
        assert_eq!(client.pending_device_sync.len(), 0);
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_logout_drops_queued_work() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025550231");
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        assert_eq!(client.pending_device_sync.len(), 1);

        client.set_connected_for_test(false);
        let _report = tokio::time::timeout(std::time::Duration::from_secs(5), client.logout())
            .await
            .expect("offline logout finishes");
        assert_eq!(
            client.pending_device_sync.len(),
            0,
            "logout drops queued offline work"
        );
        assert_eq!(transport.sent_count(), 0, "offline path sends nothing");
        client.flush_pending_device_sync().await;
        assert_eq!(transport.sent_count(), 0);
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        client
            .schedule_unknown_device_sync(user.clone(), false)
            .await;
        assert_eq!(
            client.pending_device_sync.len(),
            0,
            "sealed queue rejects late offline and online work"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_rebind_rejects_flush_from_previous_account() {
        let (client, transport) = pds_iq_client().await;
        let user_a = Jid::pn("12025550311");
        let user_b = Jid::pn("12025550312");
        let account_a = Jid::pn("12025550301");
        let account_b = Jid::pn("12025550302");
        pds_set_account(&client, &account_a).await;
        pds_seed_record(&client, &user_a, &[0]).await;
        pds_seed_record(&client, &user_b, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user_a).await;
        crate::test_utils::seed_adv_primary(&client, &user_b).await;
        client
            .schedule_unknown_device_sync(user_a.clone(), true)
            .await;
        assert_eq!(client.pending_device_sync.len(), 1);

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("first flush frame", || transport.sent_count() >= 1).await;

        // The account changes and new work queues under it while the old
        // flush is still waiting for its answer.
        pds_set_account(&client, &account_b).await;
        client
            .schedule_unknown_device_sync(user_b.clone(), true)
            .await;

        let error = pds_error_iq();
        let mut idx = 0usize;
        let mut answered = 0usize;
        while pds_wait_frame_or_done(&transport, idx, &|| flush.is_finished()).await {
            pds_answer_frame(&client, &transport, idx, &error).await;
            idx += 1;
            answered += 1;
            assert!(answered <= 8, "flush kept sending frames");
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "the old flush must not requeue its users under the new account"
        );
        assert_eq!(
            pds_record_devices(&client, &user_a).await,
            vec![0],
            "previous record under the old account is retained, not published over"
        );

        pds_flush_answering(&client, &transport, &user_b, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user_b).await, vec![0, 2]);

        pds_set_account(&client, &account_a).await;
        assert_eq!(
            client.pending_device_sync.len(),
            0,
            "returning to the first account must not resurrect its work"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_shutdown_rejects_late_flush_requeue() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025550321");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush frame", || transport.sent_count() >= 1).await;

        let _report = tokio::time::timeout(std::time::Duration::from_secs(15), client.shutdown())
            .await
            .expect("shutdown finishes");
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins after shutdown")
            .unwrap();
        assert_eq!(
            client.pending_device_sync.len(),
            0,
            "terminal shutdown must not let a late flush requeue its entries"
        );
    }

    #[tokio::test]
    async fn pending_device_sync_repeated_failed_flushes_do_not_duplicate_entries() {
        let (client, transport) = pds_iq_client().await;
        let mut transport = transport;
        let user = Jid::pn("12025550331");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        for _cycle in 0..3 {
            pds_flush_answering(&client, &transport, &user, false).await;
            assert_eq!(
                client.pending_device_sync.len(),
                1,
                "a failed flush keeps one entry, never a copy per attempt"
            );
            client.cleanup_connection_state().await;
            assert_eq!(
                client.pending_device_sync.len(),
                1,
                "ordinary disconnect keeps the entry for the next connection"
            );
            transport = pds_reconnect(&client).await;
            client
                .schedule_unknown_device_sync(user.clone(), true)
                .await;
            assert_eq!(
                client.pending_device_sync.len(),
                1,
                "requeueing the same user dedups"
            );
        }

        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_empty_flush_allocates_no_state() {
        let (client, _transport) = pds_iq_client().await;
        assert!(!client.pending_device_sync.has_allocated_state());
        assert_eq!(client.pending_device_sync.len(), 0);
        assert!(
            !client.pending_device_sync.has_allocated_state(),
            "reading the count must not allocate state"
        );
        client.flush_pending_device_sync().await;
        assert!(
            !client.pending_device_sync.has_allocated_state(),
            "the normal empty offline flush must not allocate state"
        );
        client.signal_shutdown_sync();
    }

    fn pds_wire_response(users: &[Jid]) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;
        let signature = signed_key_index_bytes(vec![1], 1);
        let lists: Vec<wacore_binary::Node> = users
            .iter()
            .map(|user| {
                NodeBuilder::new("user")
                    .attr("jid", user.to_string())
                    .children([NodeBuilder::new("devices")
                        .children([
                            NodeBuilder::new("device-list")
                                .children([
                                    NodeBuilder::new("device").attr("id", "0").build(),
                                    NodeBuilder::new("device")
                                        .attr("id", "2")
                                        .attr("key-index", "1")
                                        .build(),
                                ])
                                .build(),
                            NodeBuilder::new("key-index-list")
                                .attr("ts", "1700000000")
                                .bytes(signature.clone())
                                .build(),
                        ])
                        .build()])
                    .build()
            })
            .collect();
        NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list").children(lists).build()])
                .build()])
            .build()
    }

    #[tokio::test]
    async fn pending_device_sync_failed_drains_grow_only_by_distinct_users() {
        let (client, transport) = pds_iq_client().await;
        let mut transport = transport;
        let users: Vec<Jid> = (0..3).map(|i| Jid::pn(format!("1202555040{i}"))).collect();
        for user in &users {
            pds_seed_record(&client, user, &[0]).await;
            crate::test_utils::seed_adv_primary(&client, user).await;
        }

        for (cycle, user) in users.iter().enumerate() {
            client
                .schedule_unknown_device_sync(user.clone(), true)
                .await;
            assert_eq!(
                client.pending_device_sync.len(),
                cycle + 1,
                "one entry per distinct user"
            );
            pds_flush_answering(&client, &transport, user, false).await;
            assert_eq!(client.pending_device_sync.len(), cycle + 1);
            client.cleanup_connection_state().await;
            assert_eq!(
                client.pending_device_sync.len(),
                cycle + 1,
                "ordinary disconnect keeps distinct queued users"
            );
            transport = pds_reconnect(&client).await;
        }

        let answer = pds_wire_response(&users);
        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        let mut idx = transport.sent_count();
        let mut answered = 0usize;
        while pds_wait_frame_or_done(&transport, idx, &|| flush.is_finished()).await {
            pds_answer_frame(&client, &transport, idx, &answer).await;
            idx += 1;
            answered += 1;
            assert!(answered <= 8, "flush kept sending frames");
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
        assert_eq!(client.pending_device_sync.len(), 0);
        for user in &users {
            assert_eq!(pds_record_devices(&client, user).await, vec![0, 2]);
        }
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_online_keeps_warm_record_while_parked_and_after_failure() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025551011");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;

        client
            .schedule_unknown_device_sync(user.clone(), false)
            .await;
        poll_until("online query frame despite warm cache", || {
            transport.sent_count() >= 1
        })
        .await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0],
            "previous roster survives while the refresh is parked"
        );

        let answer = pds_error_iq();
        pds_answer_frame(&client, &transport, 0, &answer).await;
        poll_until("online claim released after failure", || {
            client.pending_device_sync.len() == 0
        })
        .await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0],
            "failed reply keeps the previous roster"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_flush_keeps_warm_record_while_parked_and_after_failure() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025551021");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame despite warm cache", || {
            transport.sent_count() >= 1
        })
        .await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0],
            "previous roster survives while the flush is parked"
        );

        let answer = pds_error_iq();
        pds_answer_frame(&client, &transport, 0, &answer).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0],
            "failed reply keeps the previous roster"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "failed flush stays queued"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_flush_changed_raw_id_retires_old_device_state() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025551031");
        client
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(99, Some(1))].into(),
                timestamp: 1,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let session = seed_fresh_session(&client, &user.with_device(99)).await;
        let group = "120363000000000160@g.us";
        let device_jid = user.with_device(99).to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[
                    (user.to_string().as_str(), true),
                    (device_jid.as_str(), true),
                ],
            )
            .await
            .unwrap();
        assert!(has_session(&client, &session).await);
        assert_eq!(
            client
                .skdm_device_map(group)
                .await
                .device_has_key(&user.user, 99),
            Some(true)
        );
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        // Same signer, new raw_id: the reply rotates the roster.
        let signed_now =
            waproto::codec::adv_signed_key_index_list_decode(&signed_key_index_bytes(vec![1], 1))
                .unwrap();
        let mut details =
            waproto::codec::adv_key_index_list_decode(signed_now.details.as_ref().unwrap())
                .unwrap();
        details.raw_id = Some(2);
        let resigned = crate::test_utils::sign_adv_key_index(
            waproto::codec::adv_key_index_list_to_vec(&details),
        );
        let answer = adv_wire_response(&user, resigned);
        pds_flush_answering_node(&client, &transport, &answer).await;

        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        assert!(
            !has_session(&client, &session).await,
            "old device session is retired"
        );
        assert_ne!(
            client
                .skdm_device_map(group)
                .await
                .device_has_key(&user.user, 99),
            Some(true),
            "old sender-key mark is retired"
        );
        assert_eq!(client.pending_device_sync.len(), 0);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_flush_parked_in_identity_prepare_sends_no_prekey_after_retire() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025550911");
        pds_set_account(&client, &Jid::pn("12025550901")).await;
        pds_seed_record(&client, &user, &[0]).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        // Hold the account session lock so identity preparation parks
        // after the positive usync reply, before any cold identity IQ.
        let session_lock = client
            .session_lock_for(user.to_protocol_address().as_str())
            .await;
        let _session_guard = session_lock.lock().await;
        let lock_refs = std::sync::Arc::strong_count(&session_lock);

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame", || transport.sent_count() >= 1).await;
        let answer = adv_wire_response(&user, signed_key_index_bytes(vec![1], 1));
        pds_answer_frame(&client, &transport, 0, &answer).await;
        // Witness the worker itself queued on the session lock, not a
        // yield count: the first pending point after the reply can be
        // the identity preparation lock acquisition.
        crate::test_utils::wait_for_lock_waiter(&session_lock, lock_refs).await;
        assert!(!flush.is_finished(), "flush parks in identity preparation");

        client.advance_generation_for_test(1, std::sync::atomic::Ordering::SeqCst);
        client.notify_connection_shutdown();
        let replacement = pds_reconnect(&client).await;
        // Keep the requeue follow-up parked: the asserts below pin the
        // retired flush's aftermath, and the tail drives the next live
        // flush explicitly.
        client
            .offline_sync_completed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        drop(_session_guard);

        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins after the identity lock releases")
            .unwrap();
        let sent_on_replacement = replacement.sent_count();
        let first_on_replacement = if sent_on_replacement > 0 {
            let frame = decode_sent_iq(&replacement, 0).await;
            format!(
                "tag={:?} id={:?} xmlns={:?} to={:?}",
                frame.get().tag,
                frame.get().attrs().optional_string("id"),
                frame.get().attrs().optional_string("xmlns"),
                frame.get().attrs().optional_string("to")
            )
        } else {
            String::new()
        };
        assert_eq!(
            sent_on_replacement, 0,
            "no cold identity IQ lands on the replacement socket (first frame: {first_on_replacement})"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "batch stays queued for the next live flush"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_flush_parked_at_registry_lock_publishes_nothing_after_retire() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025550921");
        pds_set_account(&client, &Jid::pn("12025550901")).await;
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame", || transport.sent_count() >= 1).await;
        let registry_guard = client.device_topology.lock_registry().await;
        let lock_refs = client.device_topology.registry_lock_refs_for_test();
        let answer = adv_wire_response(&user, signed_key_index_bytes(vec![1], 1));
        pds_answer_frame(&client, &transport, 0, &answer).await;
        // Witness the worker queued on the registry lease itself. The
        // first pending point after the reply may be an earlier read;
        // only the lease ref count proves it reached publication.
        poll_until("flush worker queued on the registry lock", || {
            client.device_topology.registry_lock_refs_for_test() > lock_refs
        })
        .await;
        assert!(
            !flush.is_finished(),
            "publication parks on the registry lock"
        );

        client.advance_generation_for_test(1, std::sync::atomic::Ordering::SeqCst);
        client.notify_connection_shutdown();
        let replacement = pds_reconnect(&client).await;
        // Keep the requeue follow-up parked: the asserts below pin the
        // retired flush's aftermath, and the tail drives the next live
        // flush explicitly.
        client
            .offline_sync_completed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        drop(registry_guard);

        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins after the registry lock releases")
            .unwrap();
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0],
            "stale publication must not overwrite the previous record"
        );
        assert_eq!(replacement.sent_count(), 0);
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "batch stays queued for the next live flush"
        );

        pds_flush_answering(&client, &replacement, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_flush_older_reply_does_not_overwrite_newer_online_commit() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025551061");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame", || transport.sent_count() >= 1).await;

        // A newer online refresh commits device 3 while the older
        // offline query is still in flight.
        client
            .schedule_unknown_device_sync(user.clone(), false)
            .await;
        poll_until("online query frame", || transport.sent_count() >= 2).await;
        let newer = adv_wire_response_with_device(&user, signed_key_index_bytes(vec![1], 1), 3);
        pds_answer_frame(&client, &transport, 1, &newer).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if pds_record_devices(&client, &user).await == vec![0, 3] {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("online commit lands");
        let session = seed_fresh_session(&client, &user.with_device(3)).await;

        // The older offline reply arrives last and must not replace
        // the newer roster or retire its session.
        let older = adv_wire_response_with_device(&user, signed_key_index_bytes(vec![1], 1), 2);
        pds_answer_frame(&client, &transport, 0, &older).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();

        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 3],
            "older reply must not overwrite the newer roster"
        );
        assert!(
            has_session(&client, &session).await,
            "newer companion session survives the older reply"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "superseded flush work stays queued instead of being consumed"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_flush_topology_change_at_publication_rejects_stale_reply() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025551063");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame", || transport.sent_count() >= 1).await;
        let registry_guard = client.device_topology.lock_registry().await;
        let lock_refs = client.device_topology.registry_lock_refs_for_test();
        let answer = adv_wire_response_with_device(&user, signed_key_index_bytes(vec![1], 1), 2);
        pds_answer_frame(&client, &transport, 0, &answer).await;
        poll_until("flush worker queued on the registry lock", || {
            client.device_topology.registry_lock_refs_for_test() > lock_refs
        })
        .await;
        assert!(
            !flush.is_finished(),
            "publication waits on the registry lock"
        );

        // The topology changes for this user while publication waits.
        client.device_topology.record([user.user.as_str()]);
        drop(registry_guard);

        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0],
            "stale reply publishes nothing"
        );
        assert_eq!(client.pending_device_sync.len(), 1, "entry stays queued");
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_flush_unrelated_topology_change_still_publishes() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025551067");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame", || transport.sent_count() >= 1).await;
        let registry_guard = client.device_topology.lock_registry().await;
        let lock_refs = client.device_topology.registry_lock_refs_for_test();
        let answer = adv_wire_response_with_device(&user, signed_key_index_bytes(vec![1], 1), 2);
        pds_answer_frame(&client, &transport, 0, &answer).await;
        poll_until("flush worker queued on the registry lock", || {
            client.device_topology.registry_lock_refs_for_test() > lock_refs
        })
        .await;

        client.device_topology.record(["12025559999"]);
        drop(registry_guard);

        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2],
            "an unrelated change must not reject this reply"
        );
        assert_eq!(client.pending_device_sync.len(), 0);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_failed_cache_write_does_not_shadow_durable_row() {
        let store = std::sync::Arc::new(crate::test_utils::FailingCacheStore::default());
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store.clone() as std::sync::Arc<dyn crate::cache_store::CacheStore>
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let (client, transport) = crate::test_utils::create_iq_test_client_with_http(
            crate::test_utils::create_test_backend().await,
            std::sync::Arc::new(crate::runtime_impl::TokioRuntime),
            config,
            std::sync::Arc::new(crate::test_utils::MockHttpClient),
        )
        .await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user = Jid::pn("12025550931");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let topology_before = client.device_topology.current();
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(
            client.device_topology.current(),
            topology_before + 1,
            "topology advances once for the publish attempt"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "cache write failure keeps the batch queued for retry"
        );
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2],
            "durable row is visible with no stale shadow in front of it"
        );

        store
            .fail_set
            .store(false, std::sync::atomic::Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    /// A cache write that fails after the durable commit must not skip
    /// the removed-device cleanup queued behind the publish. The error
    /// still surfaces and the batch stays queued, but the old session
    /// and sender-key row are gone before any retry.
    #[tokio::test]
    async fn pending_device_sync_cache_failure_still_cleans_removed_device() {
        let store = std::sync::Arc::new(crate::test_utils::FailingCacheStore::default());
        let (client, transport) = pds_failing_store_client(store.clone()).await;
        let user = Jid::pn("12025551041");
        let group = "120363000000000141@g.us";
        pds_seed_record_full(
            &client,
            &user,
            &[(0, None), (2, Some(1)), (7, Some(7))],
            Some(1),
        )
        .await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user.with_device(7)).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2],
            "durable roster landed"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "cache failure keeps the batch queued for retry"
        );
        assert!(
            !has_session(&client, &session).await,
            "removed device session is gone before the retry"
        );
        assert!(
            !pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "removed device sender-key row is gone before the retry"
        );

        store
            .fail_set
            .store(false, std::sync::atomic::Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    /// A sender-key deletion that fails after the replacement roster
    /// commits is retained as itself: the next flush replans from
    /// the committed roster ([0, 2], device 7 already gone), so only
    /// the retained cleanup can finish the deletion, and the user
    /// retires only after it succeeds.
    #[tokio::test]
    async fn pending_device_sync_retained_cleanup_finishes_on_next_flush() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let fail_delete = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_before_method = Some(("delete_sender_key_device_rows", fail_delete.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user = Jid::pn("12025551043");
        let group = "120363000000000143@g.us";
        pds_seed_record_full(
            &client,
            &user,
            &[(0, None), (2, Some(1)), (7, Some(7))],
            Some(1),
        )
        .await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        pds_seed_sender_row(&client, group, &user.with_device(7)).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2],
            "replacement roster committed before the cleanup failed"
        );
        assert!(
            pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "failed deletion leaves the sender-key row in place"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            2,
            "user stays queued and the unfinished cleanup is retained"
        );

        // Second flush with the deletion still failing: the retained
        // cleanup runs first and fails, so no query is issued and
        // nothing retires.
        let frames = transport.sent_count();
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(
            transport.sent_count(),
            frames,
            "retained cleanup failure stops the refresh before its query"
        );
        assert_eq!(client.pending_device_sync.len(), 2);

        fail_delete.store(false, Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user, true).await;
        assert!(
            !pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "successful retry finishes the retained deletion"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            0,
            "user retires only after the cleanup succeeds"
        );
        client.signal_shutdown_sync();
    }

    /// A flush held behind the registry lock while its connection is
    /// replaced: the replacement flush drains past the empty queue,
    /// then the old flush requeues. The requeue wakes one follow-up
    /// drain on the live connection instead of waiting for another
    /// offline trigger.
    #[tokio::test]
    async fn pending_device_sync_requeued_work_wakes_replacement_flush() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025551044");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        assert_eq!(client.pending_device_sync.len(), 1);

        let registry_guard = client.device_topology.lock_registry().await;
        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        let answer = adv_wire_response(&user, signed_key_index_bytes(vec![1], 1));
        assert!(
            pds_wait_frame_or_done(&transport, 0, &|| flush.is_finished()).await,
            "old flush issued its query"
        );
        pds_answer_frame(&client, &transport, 0, &answer).await;
        // Let the old flush reach the held registry lock.
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert!(!flush.is_finished(), "old flush parks behind the registry");

        // Replacement connection: new generation and socket. Its
        // offline flush sees the queue the old flush already took
        // and returns without querying.
        client
            .connection_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let transport2 = pds_reconnect(&client).await;
        client.flush_pending_device_sync().await;
        assert_eq!(
            transport2.sent_count(),
            0,
            "replacement flush found no queued work"
        );

        // The replacement connection's offline drain completes, so
        // the follow-up drain the requeue wakes may issue its query.
        client
            .offline_sync_completed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        client.offline_sync_notifier.notify(usize::MAX);
        drop(registry_guard);
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("old flush finishes after the registry frees")
            .unwrap();

        // The requeue woke a follow-up drain on the live connection.
        assert!(
            pds_wait_frame_or_done(&transport2, 0, &|| false).await,
            "follow-up flush issued its query on the replacement connection"
        );
        pds_answer_frame(&client, &transport2, 0, &answer).await;
        // Answering delivers the reply; publication is joined by
        // waiting for the replacement roster itself, not just the
        // queue length (taking the batch already emptied it).
        let deadline = wacore::time::Instant::now() + std::time::Duration::from_secs(5);
        while pds_record_devices(&client, &user).await != vec![0, 2] {
            assert!(
                wacore::time::Instant::now() < deadline,
                "follow-up flush publishes the replacement roster"
            );
            tokio::task::yield_now().await;
        }
        poll_until("follow-up flush drains the queue", || {
            client.pending_device_sync.len() == 0
        })
        .await;
        assert_eq!(
            transport2.sent_count(),
            1,
            "the replacement sent exactly one query"
        );
        client.signal_shutdown_sync();
    }

    /// The refresh scope's account binding rides into send admission:
    /// after the managed account changes under the same socket, the
    /// bound connection no longer validates and its retirement
    /// future completes, so a query waiting for queue capacity is
    /// kept out of the queue.
    #[tokio::test]
    async fn device_refresh_binding_retires_bound_connection_on_account_change() {
        let (client, _transport) = pds_iq_client().await;
        let own = Jid::pn("12025551045");
        pds_set_account(&client, &own).await;
        let user = Jid::pn("12025551046");
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        let (account, revision) = client.device_sync_account_and_revision();
        let (epoch, bound_account, bound_revision) = client
            .pending_device_sync
            .add_online(&user, generation, account.as_ref(), revision, || {
                (account.clone(), revision, generation)
            })
            .expect("online claim taken");
        let scope = client
            .capture_device_refresh_scope(&bound_account, epoch, bound_revision, generation)
            .expect("scope captured on the live connection");
        let bound = scope.connection_for(&client);
        assert!(bound.ensure_current().is_ok());
        assert!(bound.account_binding_current());

        pds_set_account(&client, &Jid::pn("12025551047")).await;
        assert!(
            bound.ensure_current().is_err(),
            "account change under the same socket retires the bound connection"
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            bound.wait_account_binding_retired(),
        )
        .await
        .expect("binding retirement completes after the account change");
        client.signal_shutdown_sync();
    }

    /// The raw_id rotation reset queued behind the same publish must
    /// also run when the cache write fails after the durable commit.
    #[tokio::test]
    async fn pending_device_sync_cache_failure_still_resets_raw_id_change() {
        let store = std::sync::Arc::new(crate::test_utils::FailingCacheStore::default());
        let (client, transport) = pds_failing_store_client(store.clone()).await;
        let user = Jid::pn("12025551042");
        let group = "120363000000000142@g.us";
        pds_seed_record_full(
            &client,
            &user,
            &[(0, None), (2, Some(1)), (7, Some(7))],
            Some(9),
        )
        .await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let session2 = seed_fresh_session(&client, &user.with_device(2)).await;
        let session7 = seed_fresh_session(&client, &user.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user.with_device(2)).await;
        pds_seed_sender_row(&client, group, &user.with_device(7)).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2],
            "durable roster landed under the new raw identity"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "cache failure keeps the batch queued for retry"
        );
        assert!(
            !has_session(&client, &session2).await && !has_session(&client, &session7).await,
            "rotated device sessions are gone before the retry"
        );
        assert!(
            !pds_has_sender_row(&client, group, &user.with_device(2)).await
                && !pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "rotated sender-key rows are gone before the retry"
        );

        store
            .fail_set
            .store(false, std::sync::atomic::Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        client.signal_shutdown_sync();
    }

    /// In a mixed batch the cleanup owed by one user runs even when a
    /// different row is the one whose cache write failed.
    #[tokio::test]
    async fn pending_device_sync_mixed_batch_cache_failure_cleans_other_user() {
        let store = std::sync::Arc::new(crate::test_utils::FailingCacheStore::default());
        let (client, transport) = pds_failing_store_client(store.clone()).await;
        let user_a = Jid::pn("12025551043");
        let user_b = Jid::pn("12025551044");
        let group = "120363000000000143@g.us";
        pds_seed_record_full(&client, &user_a, &[(0, None)], Some(1)).await;
        pds_seed_record_full(
            &client,
            &user_b,
            &[(0, None), (2, Some(1)), (7, Some(7))],
            Some(1),
        )
        .await;
        crate::test_utils::seed_adv_primary(&client, &user_a).await;
        crate::test_utils::seed_adv_primary(&client, &user_b).await;
        let session_b7 = seed_fresh_session(&client, &user_b.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user_b.with_device(7)).await;
        for user in [&user_a, &user_b] {
            client
                .schedule_unknown_device_sync(user.clone(), true)
                .await;
        }

        // Every publish insert fails after the durable commit. User A
        // owes no cleanup; user B does.
        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let answer = pds_wire_response(&[user_a.clone(), user_b.clone()]);
        pds_flush_answering_node(&client, &transport, &answer).await;
        assert_eq!(pds_record_devices(&client, &user_a).await, vec![0, 2]);
        assert_eq!(pds_record_devices(&client, &user_b).await, vec![0, 2]);
        assert_eq!(
            client.pending_device_sync.len(),
            2,
            "the failed batch stays queued for retry"
        );
        assert!(
            !has_session(&client, &session_b7).await,
            "the other user's removed device session is gone before the retry"
        );
        assert!(
            !pds_has_sender_row(&client, group, &user_b.with_device(7)).await,
            "the other user's sender-key row is gone before the retry"
        );

        store
            .fail_set
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let answer = pds_wire_response(&[user_a.clone(), user_b.clone()]);
        pds_flush_answering_node(&client, &transport, &answer).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        client.signal_shutdown_sync();
    }

    /// One user's retained-cleanup failure must not block the chunk:
    /// the other user refreshes while the failed user stays queued
    /// with its cleanup retained for the next flush.
    #[tokio::test]
    async fn pending_device_sync_failed_cleanup_does_not_block_chunk_mate() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let fail_delete = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_before_method = Some(("delete_sender_key_device_rows", fail_delete.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user_a = Jid::pn("12025551071");
        let user_b = Jid::pn("12025551072");
        let group = "120363000000000171@g.us";
        // A's durable roster no longer lists device 7 (its removal
        // landed earlier), but the sender-key cleanup is still owed
        // and retained under the current binding.
        pds_seed_record_full(&client, &user_a, &[(0, None), (2, Some(1))], Some(1)).await;
        crate::test_utils::seed_adv_primary(&client, &user_a).await;
        pds_seed_sender_row(&client, group, &user_a.with_device(7)).await;
        pds_seed_record(&client, &user_b, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user_b).await;
        let (account, revision) = client.device_sync_account_and_revision();
        assert!(client.pending_device_sync.retain_cleanup(
            vec![crate::pending_device_sync::RetainedDeviceCleanup {
                user: user_a.clone(),
                removals: vec![(7, Some(7))],
                reset: None,
                pending_registry_invalidation: None,
                in_flight: false,
            }],
            account.as_ref(),
            revision,
            || client.device_sync_account_and_revision(),
        ));
        client
            .schedule_unknown_device_sync(user_a.clone(), true)
            .await;
        client
            .schedule_unknown_device_sync(user_b.clone(), true)
            .await;

        pds_flush_answering(&client, &transport, &user_b, true).await;

        assert_eq!(
            pds_record_devices(&client, &user_b).await,
            vec![0, 2],
            "chunk mate refreshes despite A's failed cleanup"
        );
        assert_eq!(
            pds_record_devices(&client, &user_a).await,
            vec![0, 2],
            "A's roster is untouched"
        );
        assert!(
            pds_has_sender_row(&client, group, &user_a.with_device(7)).await,
            "A's sender-key row survives the failed cleanup"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            2,
            "A stays queued with its cleanup retained"
        );

        fail_delete.store(false, Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user_a, true).await;
        assert!(
            !pds_has_sender_row(&client, group, &user_a.with_device(7)).await,
            "successful retry finishes the retained deletion"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            0,
            "A retires only after its cleanup succeeds"
        );
        client.signal_shutdown_sync();
    }

    /// Two retained cleanups drain in one round: the first always
    /// fails, the second must still be attempted, finish, and let its
    /// user refresh in that same round. Only the failed user stays.
    #[tokio::test]
    async fn pending_device_sync_second_retained_cleanup_runs_despite_first_failure() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let fail_for_a = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        let user_a = Jid::pn("12025551101");
        let user_b = Jid::pn("12025551102");
        probe.fail_sender_key_delete_for = Some((user_a.user.to_string(), fail_for_a.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let group = "120363000000000191@g.us";
        pds_seed_record_full(&client, &user_a, &[(0, None), (2, Some(1))], Some(1)).await;
        pds_seed_record_full(&client, &user_b, &[(0, None)], Some(1)).await;
        crate::test_utils::seed_adv_primary(&client, &user_a).await;
        crate::test_utils::seed_adv_primary(&client, &user_b).await;
        pds_seed_sender_row(&client, group, &user_a.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user_b.with_device(7)).await;
        let (account, revision) = client.device_sync_account_and_revision();
        let retained = |user: &Jid| crate::pending_device_sync::RetainedDeviceCleanup {
            user: user.clone(),
            removals: vec![(7, Some(7))],
            reset: None,
            pending_registry_invalidation: None,
            in_flight: false,
        };
        assert!(client.pending_device_sync.retain_cleanup(
            vec![retained(&user_a), retained(&user_b)],
            account.as_ref(),
            revision,
            || client.device_sync_account_and_revision(),
        ));
        client
            .schedule_unknown_device_sync(user_a.clone(), true)
            .await;
        client
            .schedule_unknown_device_sync(user_b.clone(), true)
            .await;

        let frames_before = transport.sent_count();
        pds_flush_answering(&client, &transport, &user_b, true).await;

        assert!(
            !pds_has_sender_row(&client, group, &user_b.with_device(7)).await,
            "B's cleanup was attempted and finished in the same round"
        );
        assert!(
            pds_has_sender_row(&client, group, &user_a.with_device(7)).await,
            "A's failed cleanup leaves its row in place"
        );
        assert_eq!(
            transport.sent_count(),
            frames_before + 1,
            "exactly one query went out, for B alone"
        );
        assert_eq!(
            pds_record_devices(&client, &user_b).await,
            vec![0, 2],
            "B refreshed in the same round"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            2,
            "only A stays queued with its cleanup retained"
        );

        fail_for_a.store(false, Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user_a, true).await;
        assert!(
            !pds_has_sender_row(&client, group, &user_a.with_device(7)).await,
            "A converges once its deletion succeeds"
        );
        assert_eq!(client.pending_device_sync.len(), 0);
        client.signal_shutdown_sync();
    }

    fn pds_reset_only_entry(user: &Jid) -> crate::pending_device_sync::RetainedDeviceCleanup {
        crate::pending_device_sync::RetainedDeviceCleanup {
            user: user.clone(),
            removals: Vec::new(),
            reset: Some(crate::pending_device_sync::RetainedIdentityReset {
                previous: DeviceListRecord {
                    user: user.user.as_str().into(),
                    devices: vec![DeviceInfo::new(0, None), DeviceInfo::new(2, Some(1))]
                        .into_boxed_slice(),
                    timestamp: 1,
                    phash: None,
                    raw_id: Some(1),
                },
                replacement: None,
                invalidate_registry: true,
            }),
            pending_registry_invalidation: None,
            in_flight: false,
        }
    }

    /// A reset-only cleanup whose registry delete fails in the
    /// backend is retained as a pending invalidation. A successor
    /// roster that lands before the retry supersedes it: the retry
    /// must neither repeat the reset nor delete the successor row.
    #[tokio::test]
    async fn pending_device_sync_registry_invalidation_retry_keeps_successor_roster() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let fail_delete = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        let user = Jid::pn("12025551111");
        probe.fail_delete_devices_for = Some((user.user.to_string(), fail_delete.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let group = "120363000000000192@g.us";
        pds_seed_record_full(&client, &user, &[(0, None), (2, Some(1))], Some(1)).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let session = seed_fresh_session(&client, &user.with_device(2)).await;
        pds_seed_sender_row(&client, group, &user.with_device(2)).await;
        let (account, revision) = client.device_sync_account_and_revision();
        assert!(client.pending_device_sync.retain_cleanup(
            vec![pds_reset_only_entry(&user)],
            account.as_ref(),
            revision,
            || client.device_sync_account_and_revision(),
        ));
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2],
            "failed registry delete leaves the doomed row in place"
        );
        assert!(
            !has_session(&client, &session).await,
            "the reset ran on the first attempt"
        );
        assert!(
            !pds_has_sender_row(&client, group, &user.with_device(2)).await,
            "the reset cleared the sender-key row on the first attempt"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            2,
            "user stays queued with the pending invalidation retained"
        );

        // State recreated after the reset, plus a successor roster
        // from a later update, before the retry runs.
        pds_seed_sender_row(&client, group, &user.with_device(2)).await;
        let reseeded_session = seed_fresh_session(&client, &user.with_device(2)).await;
        pds_seed_record_full(&client, &user, &[(0, None), (3, Some(3))], Some(2)).await;
        fail_delete.store(false, Ordering::SeqCst);

        // The query fails, so nothing can republish the roster: what
        // remains afterwards is exactly what the retry preserved.
        pds_flush_answering(&client, &transport, &user, false).await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 3],
            "the retry did not delete the successor roster"
        );
        assert!(
            pds_has_sender_row(&client, group, &user.with_device(2)).await,
            "the retry did not repeat the reset"
        );
        assert!(
            has_session(&client, &reseeded_session).await,
            "the retry did not repeat the session clear from the reset"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "only the offline queue entry remains after the failed query"
        );
        client.signal_shutdown_sync();
    }

    /// The same pending invalidation with no successor lands on
    /// retry: the registry row is deleted and the refresh proceeds,
    /// still without repeating the reset.
    #[tokio::test]
    async fn pending_device_sync_registry_invalidation_retry_finishes_without_repeating_reset() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let fail_delete = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        let user = Jid::pn("12025551112");
        probe.fail_delete_devices_for = Some((user.user.to_string(), fail_delete.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let group = "120363000000000193@g.us";
        pds_seed_record_full(&client, &user, &[(0, None), (2, Some(1))], Some(1)).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        pds_seed_sender_row(&client, group, &user.with_device(2)).await;
        let (account, revision) = client.device_sync_account_and_revision();
        assert!(client.pending_device_sync.retain_cleanup(
            vec![pds_reset_only_entry(&user)],
            account.as_ref(),
            revision,
            || client.device_sync_account_and_revision(),
        ));
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 2);
        pds_seed_sender_row(&client, group, &user.with_device(2)).await;
        let reseeded_session = seed_fresh_session(&client, &user.with_device(2)).await;
        fail_delete.store(false, Ordering::SeqCst);

        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2],
            "the refresh republishes after the invalidation lands"
        );
        assert!(
            pds_has_sender_row(&client, group, &user.with_device(2)).await,
            "the retry did not repeat the reset"
        );
        assert!(
            has_session(&client, &reseeded_session).await,
            "the retry did not repeat the session clear from the reset"
        );
        assert_eq!(client.pending_device_sync.len(), 0);
        client.signal_shutdown_sync();
    }

    /// Retained-cleanup replay judges removals against the durable
    /// roster, not the cache: a cache row without device 7 must not
    /// authorize deleting state the durable row still lists. A
    /// failed durable read retains the cleanup and deletes nothing.
    #[tokio::test]
    async fn pending_device_sync_replay_trusts_durable_row_over_stale_cache() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let fail_read = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_before_method = Some(("get_devices", fail_read.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let group = "120363000000000194@g.us";
        let (account, revision) = client.device_sync_account_and_revision();
        let retained = |user: &Jid| crate::pending_device_sync::RetainedDeviceCleanup {
            user: user.clone(),
            removals: vec![(7, Some(7))],
            reset: None,
            pending_registry_invalidation: None,
            in_flight: false,
        };
        let seed_divergent = |user: &Jid| {
            let user = user.clone();
            let group = group.to_string();
            let client = Arc::clone(&client);
            async move {
                pds_seed_record_full(&client, &user, &[(0, None), (2, Some(1))], Some(1)).await;
                crate::test_utils::seed_adv_primary(&client, &user).await;
                client
                    .persistence_manager
                    .backend()
                    .update_device_list(DeviceListRecord {
                        user: user.user.as_str().into(),
                        devices: vec![
                            DeviceInfo::new(0, None),
                            DeviceInfo::new(2, Some(1)),
                            DeviceInfo::new(7, Some(7)),
                        ]
                        .into_boxed_slice(),
                        timestamp: 1,
                        phash: None,
                        raw_id: Some(1),
                    })
                    .await
                    .unwrap();
                pds_seed_sender_row(&client, &group, &user.with_device(7)).await;
            }
        };

        // The cache row omits device 7; the durable row lists it.
        // The replay drops the removal and preserves the row.
        let user_a = Jid::pn("12025551121");
        seed_divergent(&user_a).await;
        assert!(client.pending_device_sync.retain_cleanup(
            vec![retained(&user_a)],
            account.as_ref(),
            revision,
            || client.device_sync_account_and_revision(),
        ));
        client
            .schedule_unknown_device_sync(user_a.clone(), true)
            .await;
        pds_flush_answering(&client, &transport, &user_a, true).await;
        assert!(
            pds_has_sender_row(&client, group, &user_a.with_device(7)).await,
            "the durable roster still lists device 7, so its row survives"
        );
        assert_eq!(client.pending_device_sync.len(), 0);

        // With the durable read failing, the cleanup stays retained
        // and nothing is deleted unchecked.
        let user_b = Jid::pn("12025551122");
        seed_divergent(&user_b).await;
        assert!(client.pending_device_sync.retain_cleanup(
            vec![retained(&user_b)],
            account.as_ref(),
            revision,
            || client.device_sync_account_and_revision(),
        ));
        client
            .schedule_unknown_device_sync(user_b.clone(), true)
            .await;
        fail_read.store(true, Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user_b, true).await;
        assert!(
            pds_has_sender_row(&client, group, &user_b.with_device(7)).await,
            "a failed durable read deletes nothing"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            2,
            "the cleanup stays retained when its replay read fails"
        );

        fail_read.store(false, Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user_b, true).await;
        assert!(
            pds_has_sender_row(&client, group, &user_b.with_device(7)).await,
            "the retry replays against the durable row and still preserves device 7"
        );
        assert_eq!(client.pending_device_sync.len(), 0);
        client.signal_shutdown_sync();
    }

    /// A genuine write failure before anything lands keeps the previous
    /// roster state intact: sessions and sender-key rows survive.
    #[tokio::test]
    async fn pending_device_sync_backend_failure_keeps_removed_device_state() {
        let store = std::sync::Arc::new(crate::test_utils::FailingCacheStore::default());
        let (client, transport) = pds_failing_store_client(store).await;
        let user = Jid::pn("12025551045");
        let group = "120363000000000145@g.us";
        pds_seed_record_full(
            &client,
            &user,
            &[(0, None), (2, Some(1)), (7, Some(7))],
            Some(1),
        )
        .await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user.with_device(7)).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        client
            .fail_next_device_list_write
            .store(true, std::sync::atomic::Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2, 7],
            "a write that never happened keeps the previous roster"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            2,
            "the user stays queued with its uncommitted cleanup retained for the drain recheck"
        );
        assert!(
            has_session(&client, &session).await,
            "backend failure keeps the previous session"
        );
        assert!(
            pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "backend failure keeps the sender-key row"
        );

        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        assert!(
            !has_session(&client, &session).await,
            "the successful retry runs the removal cleanup"
        );
        client.signal_shutdown_sync();
    }

    /// A backend batch that commits one user and fails the next must
    /// still run the committed user's removal cleanup, must not run
    /// the uncommitted user's cleanup, and must leave the uncommitted
    /// user replannable: its optimistic cache publish is reconciled
    /// away, so the retry derives the removal from the old roster and
    /// cleans the removed device up then.
    #[tokio::test]
    async fn pending_device_sync_partial_backend_commit_cleans_only_committed_user() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let fail_limit = Arc::new(AtomicUsize::new(1));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_device_lists_after_limit = Some(fail_limit.clone());
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user_a = Jid::pn("12025551046");
        let user_b = Jid::pn("12025551047");
        let group = "120363000000000146@g.us";
        for user in [&user_a, &user_b] {
            pds_seed_record_full(
                &client,
                user,
                &[(0, None), (2, Some(1)), (7, Some(7))],
                Some(1),
            )
            .await;
            crate::test_utils::seed_adv_primary(&client, user).await;
            client
                .schedule_unknown_device_sync(user.clone(), true)
                .await;
        }
        let session_a = seed_fresh_session(&client, &user_a.with_device(7)).await;
        let session_b = seed_fresh_session(&client, &user_b.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user_a.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user_b.with_device(7)).await;

        let answer = pds_wire_response(&[user_a.clone(), user_b.clone()]);
        pds_flush_answering_node(&client, &transport, &answer).await;
        assert_eq!(
            pds_record_devices(&client, &user_a).await,
            vec![0, 2],
            "the committed prefix landed durably"
        );
        assert_eq!(
            pds_record_devices(&client, &user_b).await,
            vec![0, 2, 7],
            "the uncommitted user stays on the old roster"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            3,
            "both users stay queued and the uncommitted user's cleanup is retained"
        );
        assert!(
            !has_session(&client, &session_a).await,
            "committed user cleanup ran despite the batch error"
        );
        assert!(
            !pds_has_sender_row(&client, group, &user_a.with_device(7)).await,
            "committed user sender-key row is gone before the retry"
        );
        assert!(
            has_session(&client, &session_b).await,
            "uncommitted user cleanup must wait for the retry"
        );
        assert!(
            pds_has_sender_row(&client, group, &user_b.with_device(7)).await,
            "uncommitted user sender-key row survives for the retry"
        );

        fail_limit.store(usize::MAX, Ordering::SeqCst);
        let answer = pds_wire_response(&[user_a.clone(), user_b.clone()]);
        pds_flush_answering_node(&client, &transport, &answer).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user_b).await, vec![0, 2]);
        assert!(
            !has_session(&client, &session_b).await,
            "the retry still cleans up the uncommitted user's removed device"
        );
        assert!(
            !pds_has_sender_row(&client, group, &user_b.with_device(7)).await,
            "the retry still cleans up the uncommitted user's sender-key row"
        );
        client.signal_shutdown_sync();
    }

    /// A mapped PN/LID pair can carry two different signed rows in
    /// one batch. They collapse to the final canonical roster
    /// before storage, so only that roster is written and cleanup
    /// retires exactly what it dropped.
    #[tokio::test]
    async fn pending_device_sync_alias_pair_collapses_to_final_roster() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        use wacore_binary::builder::NodeBuilder;

        fn alias_pair_wire_response(lid: &Jid, pn: &Jid) -> wacore_binary::Node {
            let device = |id: &str| {
                NodeBuilder::new("device")
                    .attr("id", id)
                    .attr("key-index", "1")
                    .build()
            };
            let user_node = |user: &Jid, devices: Vec<wacore_binary::Node>| {
                NodeBuilder::new("user")
                    .attr("jid", user.to_string())
                    .children([NodeBuilder::new("devices")
                        .children([
                            NodeBuilder::new("device-list").children(devices).build(),
                            NodeBuilder::new("key-index-list")
                                .attr("ts", "1700000000")
                                .bytes(signed_key_index_bytes(vec![1], 1))
                                .build(),
                        ])
                        .build()])
                    .build()
            };
            NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("usync")
                    .children([NodeBuilder::new("list")
                        .children([
                            user_node(
                                lid,
                                vec![
                                    NodeBuilder::new("device").attr("id", "0").build(),
                                    device("7"),
                                ],
                            ),
                            user_node(
                                pn,
                                vec![
                                    NodeBuilder::new("device").attr("id", "0").build(),
                                    device("8"),
                                ],
                            ),
                        ])
                        .build()])
                    .build()])
                .build()
        }

        let fail_limit = Arc::new(AtomicUsize::new(1));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_device_lists_after_limit = Some(fail_limit.clone());
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let pn = Jid::pn("12025551057");
        let lid = Jid::lid("100000000000957");
        let group = "120363000000000157@g.us";
        client
            .add_lid_pn_mapping(
                &lid.user,
                &pn.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        pds_seed_record_full(
            &client,
            &pn,
            &[(0, None), (7, Some(1)), (8, Some(1))],
            Some(1),
        )
        .await;
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        crate::test_utils::seed_adv_primary(&client, &lid).await;
        let session7 = seed_fresh_session(&client, &pn.with_device(7)).await;
        let session8 = seed_fresh_session(&client, &pn.with_device(8)).await;
        pds_seed_sender_row(&client, group, &pn.with_device(7)).await;
        pds_seed_sender_row(&client, group, &pn.with_device(8)).await;
        client.schedule_unknown_device_sync(pn.clone(), true).await;

        // Alias rows collapse to the final canonical roster before
        // storage: only the PN row [0, 8] is written, so the
        // one-row failure budget never trips and cleanup follows
        // that roster alone. Partial writes across distinct users
        // are covered by the partial-commit test above.
        let answer = alias_pair_wire_response(&lid, &pn);
        pds_flush_answering_node(&client, &transport, &answer).await;
        let durable = client
            .persistence_manager
            .backend()
            .get_devices(&lid.user)
            .await
            .unwrap()
            .expect("the collapsed roster landed durably");
        assert_eq!(
            durable
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>(),
            vec![0, 8],
            "only the final canonical roster is written"
        );
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &pn).await, vec![0, 8]);
        assert!(
            !has_session(&client, &session7).await,
            "device 7 is dropped by the final roster and retired"
        );
        assert!(
            !pds_has_sender_row(&client, group, &pn.with_device(7)).await,
            "device 7 sender-key row is retired by the final roster"
        );
        assert!(
            has_session(&client, &session8).await,
            "device 8 is still listed by the final roster and keeps its session"
        );
        assert!(
            pds_has_sender_row(&client, group, &pn.with_device(8)).await,
            "device 8 sender-key row survives"
        );
        client.signal_shutdown_sync();
    }

    /// A backend failure before any row commits must not leave the
    /// optimistic cache publish behind: reads fall through to the old
    /// durable roster, the removed-device cleanup waits, and the
    /// retry derives the removal from that old roster again.
    #[tokio::test]
    async fn pending_device_sync_backend_failure_before_commit_replans_on_retry() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let failing = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_before_method = Some(("update_device_lists", failing.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user = Jid::pn("12025551049");
        let group = "120363000000000149@g.us";
        pds_seed_record_full(
            &client,
            &user,
            &[(0, None), (2, Some(1)), (7, Some(7))],
            Some(1),
        )
        .await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user.with_device(7)).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let answer = pds_wire_response(std::slice::from_ref(&user));
        pds_flush_answering_node(&client, &transport, &answer).await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2, 7],
            "no commit landed and no optimistic cache publish survives"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            2,
            "user stays queued and the uncommitted cleanup plan is retained"
        );
        assert!(
            has_session(&client, &session).await,
            "uncommitted removal cleanup waits for the retry"
        );
        assert!(
            pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "uncommitted sender-key row survives for the retry"
        );

        failing.store(false, Ordering::SeqCst);
        let answer = pds_wire_response(std::slice::from_ref(&user));
        pds_flush_answering_node(&client, &transport, &answer).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        assert!(
            !has_session(&client, &session).await,
            "the retry still schedules and runs the removal cleanup"
        );
        assert!(
            !pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "the retry still cleans up the sender-key row"
        );
        client.signal_shutdown_sync();
    }

    /// Matching device ids alone do not prove a backend-rejected
    /// batch landed: when the reply only rotates the raw identity
    /// (same devices, new raw_id) and the backend rejects the write,
    /// the old durable row still matches on ids, yet no cleanup may
    /// run. The next flush replays the retained reset before its
    /// query, and a failed second query must still leave the
    /// previous sessions and sender-key rows valid. Only the retry
    /// that lands the replacement cleans up.
    #[tokio::test]
    async fn pending_device_sync_rejected_raw_id_change_keeps_sessions_until_retry() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore_binary::builder::NodeBuilder;

        fn same_ids_wire_response(user: &Jid) -> wacore_binary::Node {
            let device = |id: &str, key_index: Option<&str>| {
                let node = NodeBuilder::new("device").attr("id", id);
                let node = match key_index {
                    Some(index) => node.attr("key-index", index),
                    None => node,
                };
                node.build()
            };
            let user_node = NodeBuilder::new("user")
                .attr("jid", user.to_string())
                .children([NodeBuilder::new("devices")
                    .children([
                        NodeBuilder::new("device-list")
                            .children([
                                device("0", None),
                                device("2", Some("1")),
                                device("7", Some("1")),
                            ])
                            .build(),
                        NodeBuilder::new("key-index-list")
                            .attr("ts", "1700000000")
                            .bytes(signed_key_index_bytes(vec![1], 1))
                            .build(),
                    ])
                    .build()])
                .build();
            NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("usync")
                    .children([NodeBuilder::new("list").children([user_node]).build()])
                    .build()])
                .build()
        }

        let failing = Arc::new(AtomicBool::new(true));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_before_method = Some(("update_device_lists", failing.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user = Jid::pn("12025551050");
        let group = "120363000000000150@g.us";
        pds_seed_record_full(
            &client,
            &user,
            &[(0, None), (2, Some(1)), (7, Some(7))],
            Some(9),
        )
        .await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let session2 = seed_fresh_session(&client, &user.with_device(2)).await;
        let session7 = seed_fresh_session(&client, &user.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user.with_device(2)).await;
        pds_seed_sender_row(&client, group, &user.with_device(7)).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let answer = same_ids_wire_response(&user);
        pds_flush_answering_node(&client, &transport, &answer).await;
        let stored = client
            .load_device_record_for_jid(&user)
            .await
            .expect("old record survives the rejected batch");
        assert_eq!(
            stored.raw_id,
            Some(9),
            "the rejected replacement never landed"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            2,
            "the rejected batch stays queued with its reset cleanup retained"
        );
        assert!(
            has_session(&client, &session2).await && has_session(&client, &session7).await,
            "matching device ids alone must not retire working sessions"
        );
        assert!(
            pds_has_sender_row(&client, group, &user.with_device(2)).await
                && pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "matching device ids alone must not retire sender-key rows"
        );

        // Second query after the rejected write: this flush replays
        // the retained reset before querying, and the query itself
        // fails. The replay must not run the reset while the saved
        // row still matches the previous roster, because nothing has
        // landed to replace the sessions and sender-key rows it
        // would delete. The dropped reset is replanned by the retry
        // query below, so only the requeued user remains.
        let error = pds_error_iq();
        pds_flush_answering_node(&client, &transport, &error).await;
        let stored = client
            .load_device_record_for_jid(&user)
            .await
            .expect("old record survives the failed second query");
        assert_eq!(
            stored.raw_id,
            Some(9),
            "a failed second query lands nothing"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "the failed query requeues the user for the retry"
        );
        assert!(
            has_session(&client, &session2).await && has_session(&client, &session7).await,
            "the replay must not retire working sessions before a landed replacement"
        );
        assert!(
            pds_has_sender_row(&client, group, &user.with_device(2)).await
                && pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "the replay must not retire sender-key rows before a landed replacement"
        );

        failing.store(false, Ordering::SeqCst);
        let answer = same_ids_wire_response(&user);
        pds_flush_answering_node(&client, &transport, &answer).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        let stored = client
            .load_device_record_for_jid(&user)
            .await
            .expect("replacement record lands on the retry");
        assert_eq!(stored.raw_id, Some(1), "the retry lands the new raw_id");
        assert!(
            !has_session(&client, &session2).await && !has_session(&client, &session7).await,
            "the retry runs the raw-id reset cleanup"
        );
        assert!(
            !pds_has_sender_row(&client, group, &user.with_device(2)).await
                && !pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "the retry cleans up the sender-key rows"
        );
        client.signal_shutdown_sync();
    }

    /// An unscoped caller must not fail a live send on a cache-only
    /// publish failure: the durable roster and the removal cleanup
    /// land, the fetched devices come back Ok, and the user is
    /// requeued offline so the next flush repopulates the cache.
    #[tokio::test]
    async fn unscoped_cache_failure_returns_devices_and_requeues_offline() {
        use std::sync::Arc;
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let (client, transport) = pds_failing_store_client(store.clone()).await;
        let user = Jid::pn("12025551048");
        let group = "120363000000000148@g.us";
        pds_seed_record_full(
            &client,
            &user,
            &[(0, None), (2, Some(1)), (7, Some(7))],
            Some(1),
        )
        .await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user.with_device(7)).await;
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(0, None), UsyncDevice::new(2, Some(1))],
                phash: None,
                key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;

        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let devices = client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await
            .expect("an unscoped cache-only failure must not fail the send");
        assert!(
            devices.contains(&user.with_device(0)) && devices.contains(&user.with_device(2)),
            "fetched devices come back: {devices:?}"
        );
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2],
            "durable roster landed"
        );
        assert!(
            !has_session(&client, &session).await,
            "removed device cleanup ran before the cache failure was reported"
        );
        assert!(
            !pds_has_sender_row(&client, group, &user.with_device(7)).await,
            "removed device sender-key row is gone"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "user is requeued for offline cache repopulation"
        );

        store
            .fail_set
            .store(false, std::sync::atomic::Ordering::SeqCst);
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    /// The unscoped cache-failure fast path may only succeed when
    /// every stale alias eviction was confirmed. With cache deletes
    /// failing too, the durable commit lands and cleanup runs, but
    /// the stale cache entry survives, so the error must propagate
    /// instead of letting a reread return the old device list.
    #[tokio::test]
    async fn unscoped_cache_failure_with_failed_alias_eviction_propagates_error() {
        use std::sync::Arc;
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let (client, _transport) = pds_failing_store_client(store.clone()).await;
        let user = Jid::pn("12025551051");
        let group = "120363000000000151@g.us";
        pds_seed_record_full(
            &client,
            &user,
            &[(0, None), (2, Some(1)), (7, Some(7))],
            Some(1),
        )
        .await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        pds_seed_sender_row(&client, group, &user.with_device(7)).await;
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: user.clone(),
                devices: vec![UsyncDevice::new(0, None), UsyncDevice::new(2, Some(1))],
                phash: None,
                key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;

        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        store
            .fail_delete
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let result = client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await;
        assert!(
            result.is_err(),
            "unconfirmed alias eviction must not take the unscoped Ok path"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "cache repair is queued even though the error propagates"
        );
        assert!(
            !has_session(&client, &session).await,
            "cleanup owed by the durable commit still ran"
        );
        let durable = client
            .persistence_manager
            .backend()
            .get_devices(&user.user)
            .await
            .unwrap()
            .expect("durable roster landed");
        assert_eq!(
            durable
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>(),
            vec![0, 2],
            "durable roster landed behind the surviving stale shadow"
        );
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0, 2, 7],
            "the stale cache entry is exactly why the error propagated"
        );

        store
            .fail_delete
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let devices = client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await
            .expect("confirmed eviction restores the unscoped Ok path");
        assert!(
            devices.contains(&user.with_device(0)) && devices.contains(&user.with_device(2)),
            "fetched devices come back once eviction is confirmed: {devices:?}"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "confirmed eviction requeues for cache repopulation"
        );
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    /// A batch flip whose PN cache row survives a failing custom
    /// store must not report eviction complete: the flip cleanup's
    /// invalidate discards the delete error, so reconciliation
    /// retries the PN key itself. While the delete keeps failing the
    /// unscoped refresh retains its error; once deletes work, the
    /// same refresh succeeds and the stale PN row is gone.
    #[tokio::test]
    async fn unscoped_batch_flip_with_failed_pn_eviction_propagates_error() {
        use std::sync::Arc;
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let (client, _transport) = pds_failing_store_client(store.clone()).await;
        let pn = Jid::pn("12025551058");
        let lid = Jid::lid("100000000000958");
        let group = "120363000000000158@g.us";
        client
            .add_lid_pn_mapping(
                &lid.user,
                &pn.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let stale = |user: &Jid| DeviceListRecord {
            user: Arc::from(user.user.as_str()),
            devices: vec![DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
            timestamp: 1,
            phash: None,
            raw_id: Some(1),
        };
        client
            .device_registry_cache
            .raw_insert_for_tests(Arc::from(pn.user.as_str()), Arc::new(stale(&pn)))
            .await;
        client
            .persistence_manager
            .backend()
            .update_device_list(stale(&pn))
            .await
            .unwrap();
        let session = seed_fresh_session(&client, &pn.with_device(7)).await;
        pds_seed_sender_row(&client, group, &pn.with_device(7)).await;
        let response = DeviceListResponse {
            device_lists: vec![UserDeviceList {
                user: pn.clone(),
                devices: vec![UsyncDevice::new(0, None)],
                phash: None,
                key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
            }],
            lid_mappings: Vec::new(),
        };
        let response = authenticated_response_fixture(&client, response).await;

        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        store
            .fail_delete
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let result = client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await;
        assert!(
            result.is_err(),
            "a surviving PN flip row must not take the unscoped Ok path"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "unconfirmed eviction queues the cache repair before propagating"
        );
        assert!(
            !has_session(&client, &session).await,
            "cleanup owed by the durable commit still ran"
        );
        let durable = client
            .persistence_manager
            .backend()
            .get_devices(&lid.user)
            .await
            .unwrap()
            .expect("durable LID row landed");
        assert_eq!(
            durable
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>(),
            vec![0],
            "the flipped roster landed durably"
        );
        let shadow = client
            .device_registry_cache
            .get(pn.user.as_str())
            .await
            .expect("the stale PN cache row survives while deletes fail");
        assert_eq!(
            shadow
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>(),
            vec![0, 7],
            "the surviving PN row still lists the removed device"
        );

        store
            .fail_delete
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let devices = client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await
            .expect("confirmed PN eviction restores the unscoped Ok path");
        assert!(
            devices.contains(&pn.with_device(0)) && !devices.contains(&pn.with_device(7)),
            "only the durable roster is returned: {devices:?}"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "confirmed eviction requeues for cache repopulation"
        );
        assert!(
            client
                .device_registry_cache
                .get(pn.user.as_str())
                .await
                .is_none(),
            "the stale PN row is evicted once deletes work"
        );
        assert_eq!(pds_record_devices(&client, &pn).await, vec![0]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn publish_duplicate_key_with_insert_failure_evicts_shadow() {
        use std::sync::Arc;

        for fail_on_call in [1usize, 2] {
            let store = Arc::new(crate::test_utils::FailingCacheStore {
                fail_set_on_call: Some(fail_on_call),
                ..Default::default()
            });
            let config = crate::cache_config::CacheConfig {
                cache_stores: crate::cache_config::CacheStores {
                    device_registry_cache: Some(
                        store.clone() as Arc<dyn crate::cache_store::CacheStore>
                    ),
                    ..Default::default()
                },
                ..Default::default()
            };
            let client = crate::test_utils::create_test_client_with_config(
                "publish_duplicate_key",
                Arc::new(crate::test_utils::MockHttpClient),
                config,
            )
            .await;
            let user = "12025551061";
            let record = |devices: &[u16]| DeviceListRecord {
                user: Arc::from(user),
                devices: devices
                    .iter()
                    .map(|&device| DeviceInfo::new(device, None))
                    .collect::<Vec<_>>()
                    .into(),
                timestamp: 1,
                phash: None,
                raw_id: Some(1),
            };
            // Two rows for the same canonical key. Whichever insert
            // fails, the key is ambiguous after the durable commit and
            // must be evicted, leaving the durable second row visible.
            let result = client
                .update_device_lists(vec![record(&[0]), record(&[0, 2])])
                .await;
            assert!(
                result.is_err(),
                "cache write failure surfaces (call {fail_on_call})"
            );
            assert!(
                client.device_registry_cache.get(user).await.is_none(),
                "failed canonical key is absent before readback (call {fail_on_call})"
            );
            assert_eq!(
                pds_record_devices(&client, &Jid::pn(user)).await,
                vec![0, 2],
                "durable second row is visible, no stale shadow (call {fail_on_call})"
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn pending_device_sync_flush_retired_while_awaiting_reply_keeps_two_users_queued() {
        let (client, transport) = pds_iq_client().await;
        let users = [Jid::pn("12025550511"), Jid::pn("12025550512")];
        for user in &users {
            pds_seed_record(&client, user, &[0]).await;
            crate::test_utils::seed_adv_primary(&client, user).await;
            client
                .schedule_unknown_device_sync(user.clone(), true)
                .await;
        }
        assert_eq!(client.pending_device_sync.len(), 2);

        // The flush issues its query and waits for the reply. Retire
        // the connection during that wait: the scoped query ends on
        // shutdown and the guard requeues both entries.
        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame", || transport.sent_count() >= 1).await;
        assert!(!flush.is_finished(), "flush waits for its reply");

        client.advance_generation_for_test(1, std::sync::atomic::Ordering::SeqCst);
        client.notify_connection_shutdown();

        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins after retirement")
            .unwrap();
        for user in &users {
            assert_eq!(
                pds_record_devices(&client, user).await,
                vec![0],
                "retired flush must not erase fresh records"
            );
        }
        assert_eq!(
            client.pending_device_sync.len(),
            2,
            "batch stays queued under the original binding"
        );

        let transport = pds_reconnect(&client).await;
        let answer = pds_wire_response(&users);
        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        let mut idx = transport.sent_count();
        let mut answered = 0usize;
        while pds_wait_frame_or_done(&transport, idx, &|| flush.is_finished()).await {
            pds_answer_frame(&client, &transport, idx, &answer).await;
            idx += 1;
            answered += 1;
            assert!(answered <= 8, "flush kept sending frames");
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
        assert_eq!(client.pending_device_sync.len(), 0);
        for user in &users {
            assert_eq!(pds_record_devices(&client, user).await, vec![0, 2]);
        }
        client.signal_shutdown_sync();
    }

    /// Deliver a late IQ reply through the real incoming-node path
    /// instead of `answer_iq`, which requires a registered waiter.
    /// `process_node` resolves the waiter when one remains and drops
    /// the reply harmlessly when cancellation already won.
    async fn pds_deliver_frame_via_process_node(
        client: &std::sync::Arc<Client>,
        transport: &std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
        idx: usize,
        answer: &wacore_binary::Node,
    ) {
        let frame = decode_sent_iq(transport, idx).await;
        let id = frame
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let mut node = answer.clone();
        node.attrs.insert("id", id.as_str());
        client
            .process_node(crate::test_utils::node_to_owned_ref(&node))
            .await;
    }

    #[tokio::test]
    async fn pending_device_sync_flush_retired_before_reply_sends_nothing_on_replacement() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025551051");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame", || transport.sent_count() >= 1).await;

        client.advance_generation_for_test(1, std::sync::atomic::Ordering::SeqCst);
        client.notify_connection_shutdown();
        let replacement = pds_reconnect(&client).await;
        // Keep the requeue follow-up parked: the asserts below pin the
        // retired flush's aftermath, and the tail drives the next live
        // flush explicitly.
        client
            .offline_sync_completed
            .store(false, std::sync::atomic::Ordering::SeqCst);

        // Late success on the original socket must not publish or
        // retire the batch after retirement. It arrives through the
        // real incoming-node path, as a network reply would.
        let answer = adv_wire_response(&user, signed_key_index_bytes(vec![1], 1));
        pds_deliver_frame_via_process_node(&client, &transport, 0, &answer).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
        assert_eq!(
            replacement.sent_count(),
            0,
            "retired flush sends nothing on the replacement socket"
        );
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0],
            "late success does not publish over the previous roster"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "batch stays queued for the next live flush"
        );

        pds_flush_answering(&client, &replacement, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    /// Cancellation already won before the reply arrives: the flush
    /// future is aborted while its query is in flight, so no waiter
    /// remains for the late changed roster. The incoming-node path
    /// drops it instead of publishing or retiring the batch.
    #[tokio::test]
    async fn pending_device_sync_cancelled_flush_late_reply_publishes_nothing() {
        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025551053");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame", || transport.sent_count() >= 1).await;
        assert_eq!(
            transport.sent_count(),
            1,
            "exactly the original flush query was sent"
        );

        flush.abort();
        let _ = flush.await;
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "the cancelled flush requeues its batch on drop"
        );

        client.advance_generation_for_test(1, std::sync::atomic::Ordering::SeqCst);
        client.notify_connection_shutdown();
        let replacement = pds_reconnect(&client).await;

        let answer = adv_wire_response_with_device(&user, signed_key_index_bytes(vec![1], 1), 7);
        pds_deliver_frame_via_process_node(&client, &transport, 0, &answer).await;
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0],
            "late changed roster publishes nothing after cancellation"
        );
        assert_eq!(client.pending_device_sync.len(), 1, "batch stays queued");
        assert_eq!(
            replacement.sent_count(),
            0,
            "nothing lands on the replacement socket"
        );

        pds_flush_answering(&client, &replacement, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    /// Retirement during the roster planning read, after registry
    /// admission already passed, must stop the publish before the
    /// first mutation instead of landing the stale roster.
    #[tokio::test]
    async fn pending_device_sync_retired_during_planning_read_publishes_nothing() {
        let (client, transport, entered, gate_tx, enabled) =
            pds_gated_probe_client("get_devices_batch").await;
        let user = Jid::pn("12025551055");
        // Backend-only previous record, so planning reads the roster
        // through the gated backend batch read.
        client
            .persistence_manager
            .backend()
            .update_device_list(DeviceListRecord {
                user: user.user.as_str().into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: 1,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        enabled.store(true, std::sync::atomic::Ordering::SeqCst);
        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame", || transport.sent_count() >= 1).await;
        let answer = adv_wire_response(&user, signed_key_index_bytes(vec![1], 1));
        pds_answer_frame(&client, &transport, 0, &answer).await;
        pds_wait_parked(&entered).await;

        client.advance_generation_for_test(1, std::sync::atomic::Ordering::SeqCst);
        client.notify_connection_shutdown();
        let replacement = pds_reconnect(&client).await;
        // Keep the requeue follow-up parked: the asserts below pin the
        // retired flush's aftermath, and the tail drives the next live
        // flush explicitly.
        client
            .offline_sync_completed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        gate_tx.send(()).await.expect("gate receiver lives");

        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
        assert_eq!(
            pds_record_devices(&client, &user).await,
            vec![0],
            "retired during planning publishes nothing"
        );
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "batch stays queued for the next live flush"
        );
        assert_eq!(replacement.sent_count(), 0);

        pds_flush_answering(&client, &replacement, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    async fn pds_gated_probe_client(
        gate_method: &'static str,
    ) -> (
        std::sync::Arc<Client>,
        std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        let enabled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (entered_tx, entered_rx) = async_channel::unbounded();
        let (gate_tx, gate_rx) = async_channel::unbounded();
        probe.gate_method = gate_method;
        probe.gate = Some(gate_rx);
        probe.entered = Some(entered_tx);
        probe.gate_enabled = Some(enabled.clone());
        probe.gate_once = true;
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(std::sync::Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        (client, transport, entered_rx, gate_tx, enabled)
    }

    async fn pds_wait_parked(entered: &async_channel::Receiver<()>) {
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.recv())
            .await
            .expect("backend call parks at the gate")
            .expect("entered channel stays open");
    }

    #[tokio::test]
    async fn pending_device_sync_flush_late_success_after_retire_requeues_instead_of_committing() {
        let (client, transport, entered, gate_tx, enabled) =
            pds_gated_probe_client("after:update_device_lists").await;
        let user = Jid::pn("12025550621");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        enabled.store(true, std::sync::atomic::Ordering::SeqCst);
        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        poll_until("flush query frame", || transport.sent_count() >= 1).await;
        let answer = adv_wire_response(&user, signed_key_index_bytes(vec![1], 1));
        pds_answer_frame(&client, &transport, 0, &answer).await;
        pds_wait_parked(&entered).await;

        // The success is already being published when the connection
        // retires. Releasing the gate lets the flush finish successfully,
        // but it must not commit over the retirement.
        client.advance_generation_for_test(1, std::sync::atomic::Ordering::SeqCst);
        client.notify_connection_shutdown();
        let replacement = pds_reconnect(&client).await;
        // Keep the requeue follow-up parked: the asserts below pin the
        // retired flush's aftermath, and the tail drives the next live
        // flush explicitly.
        client
            .offline_sync_completed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        gate_tx.send(()).await.expect("gate receiver lives");

        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "late success after retire must not disarm the batch"
        );

        pds_flush_answering(&client, &replacement, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    /// A managed A to B to A round trip with no queue call at B must
    /// retire a scope claimed under the first A. The account identity
    /// reads A again on return, so only the manager revision tells
    /// the two A bindings apart.
    #[tokio::test]
    async fn managed_account_aba_round_trip_retires_claimed_scope() {
        let (client, transport) = pds_iq_client().await;
        let account_a = Jid::pn("12025550721");
        let account_b = Jid::pn("12025550722");
        let user = Jid::pn("12025550731");
        pds_set_account(&client, &account_a).await;
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        let epoch = client.pending_device_sync.current_epoch_for_test();
        let (bound_account, bound_revision) = client.device_sync_account_and_revision();
        assert_eq!(bound_account.as_ref(), Some(&account_a));
        let scope = client
            .capture_device_refresh_scope(
                &bound_account,
                epoch,
                bound_revision,
                client
                    .connection_generation
                    .load(std::sync::atomic::Ordering::SeqCst),
            )
            .expect("live scope captured");
        assert!(scope.is_live(&client), "claimed scope is live under A");

        client
            .persistence_manager
            .process_command(DeviceCommand::SetPushName("spinner".into()))
            .await;
        assert!(
            scope.is_live(&client),
            "ordinary state change keeps the scope live"
        );

        pds_set_account(&client, &account_b).await;
        assert!(!scope.is_live(&client), "account B retires the scope");
        pds_set_account(&client, &account_a).await;
        assert!(
            !scope.is_live(&client),
            "returning to A keeps the first scope retired"
        );

        client.flush_pending_device_sync().await;
        assert_eq!(
            client.pending_device_sync.len(),
            0,
            "work queued under the first A binding is discarded, not taken"
        );
        assert_eq!(transport.sent_count(), 0, "discarded flush sends nothing");

        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    /// ADV recovery captures a snapshot under locks after its entry
    /// scope check, then fetches the primary identity over the network.
    /// Retiring during the snapshot wait must stop the recovery before
    /// the identity query, and no identity IQ may land on the
    /// replacement socket.
    #[tokio::test]
    async fn adv_recovery_parked_in_snapshot_sends_no_identity_query_after_retire() {
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let (client, _transport) = pds_iq_client().await;
        let account = Jid::pn("12025550701");
        let user = Jid::pn("12025550711");
        pds_set_account(&client, &account).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
        let epoch = client.pending_device_sync.current_epoch_for_test();
        let (bound_account, bound_revision) = client.device_sync_account_and_revision();
        let scope = client
            .capture_device_refresh_scope(
                &bound_account,
                epoch,
                bound_revision,
                client
                    .connection_generation
                    .load(std::sync::atomic::Ordering::SeqCst),
            )
            .expect("live scope captured");

        let failure = DeviceListAdvError {
            user: user.clone(),
            hosted: false,
            response: DeviceListResponse {
                device_lists: vec![UserDeviceList {
                    user: user.clone(),
                    devices: vec![UsyncDevice::new(0, None)],
                    phash: None,
                    key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
                }],
                lid_mappings: vec![],
            },
            topology_generation: client.device_topology.current(),
            authentication_epoch: client.signal_cache.identity_continuity.primary_snapshot(),
        };

        let lid_guard = client.lid_pn_cache.lock_mutation().await;
        let recover_client = client.clone();
        let mut recovery = Box::pin(async move {
            recover_client
                .recover_ordinary_adv_identity(failure.into(), Some(&scope))
                .await
        });
        assert!(
            futures::poll!(&mut recovery).is_pending(),
            "recovery parks acquiring the snapshot locks"
        );

        client.advance_generation_for_test(1, std::sync::atomic::Ordering::SeqCst);
        client.notify_connection_shutdown();
        let replacement = pds_reconnect(&client).await;
        drop(lid_guard);

        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let std::task::Poll::Ready(result) = futures::poll!(&mut recovery) {
                    break result;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("recovery stands down after the snapshot lock");
        let error = result.expect_err("retired recovery fails stale");
        assert!(
            matches!(error.kind(), DeviceSyncErrorKind::StaleDeviceResponse),
            "retired recovery reports stale, got {error:?}"
        );
        assert_eq!(
            replacement.sent_count(),
            0,
            "no identity query lands on the replacement socket"
        );
        client.signal_shutdown_sync();
    }

    #[test]
    fn retire_chunk_windows_advance_without_requerying_resolved() {
        let users: Vec<Jid> = (0..5).map(|i| Jid::pn(format!("1202555099{i}"))).collect();
        for limit in 1..=users.len() {
            for mask in 0u32..(1 << users.len()) {
                let omitted: std::collections::HashSet<Jid> = users
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask >> i & 1 == 1)
                    .map(|(_, user)| user.clone())
                    .collect();
                let mut work = users.clone();
                let mut deferred = 0usize;
                let mut attempts: Vec<Jid> = Vec::new();
                let mut resolved_so_far: std::collections::HashSet<Jid> =
                    std::collections::HashSet::new();
                while deferred < work.len() {
                    let end = (deferred + limit).min(work.len());
                    let window: Vec<Jid> = work[deferred..end].to_vec();
                    attempts.extend(window.iter().cloned());
                    let resolved: std::collections::HashSet<Jid> = window
                        .iter()
                        .filter(|user| !omitted.contains(*user))
                        .cloned()
                        .collect();
                    deferred += retire_chunk(&mut work, deferred, end, &resolved);
                    resolved_so_far.extend(resolved);
                    // Cancellation after this chunk requeues exactly the
                    // unresolved prefix plus untouched suffix: the
                    // remaining set with no duplicates.
                    let remaining: std::collections::HashSet<Jid> = work.iter().cloned().collect();
                    assert_eq!(work.len(), remaining.len(), "limit={limit} mask={mask}");
                    let expected: std::collections::HashSet<Jid> = users
                        .iter()
                        .filter(|user| !resolved_so_far.contains(*user))
                        .cloned()
                        .collect();
                    assert_eq!(remaining, expected, "limit={limit} mask={mask}");
                }
                let mut sorted_attempts = attempts;
                sorted_attempts.sort_by_key(|user| {
                    users
                        .iter()
                        .position(|candidate| candidate == user)
                        .unwrap()
                });
                assert_eq!(
                    sorted_attempts, users,
                    "every user attempted exactly once, limit={limit} mask={mask}"
                );
                let expected: std::collections::HashSet<Jid> = users
                    .iter()
                    .filter(|user| omitted.contains(*user))
                    .cloned()
                    .collect();
                assert_eq!(
                    work.iter()
                        .cloned()
                        .collect::<std::collections::HashSet<Jid>>(),
                    expected,
                    "limit={limit} mask={mask}"
                );
            }
        }
    }

    async fn pds_flush_answering_node(
        client: &std::sync::Arc<Client>,
        transport: &std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
        answer: &wacore_binary::Node,
    ) {
        let flush = {
            let c = client.clone();
            tokio::spawn(async move { c.flush_pending_device_sync().await })
        };
        let mut idx = transport.sent_count();
        let mut answered = 0usize;
        while pds_wait_frame_or_done(transport, idx, &|| flush.is_finished()).await {
            pds_answer_frame(client, transport, idx, answer).await;
            idx += 1;
            answered += 1;
            assert!(answered <= 8, "flush kept sending frames");
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), flush)
            .await
            .expect("flush joins")
            .unwrap();
    }

    #[tokio::test]
    async fn publish_batch_cache_failure_evicts_alias_shadow_and_still_flips() {
        use std::sync::Arc;

        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        let enabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (entered_tx, entered) = async_channel::unbounded();
        let (gate_tx, gate_rx) = async_channel::unbounded();
        probe.gate_method = "after:update_device_lists";
        probe.gate = Some(gate_rx);
        probe.entered = Some(entered_tx);
        probe.gate_enabled = Some(enabled.clone());
        probe.gate_once = true;
        // Seeding raw PN cache rows spends set calls 1 and 2. The batch
        // publish then fails only the first row's canonical insert.
        let store = Arc::new(crate::test_utils::FailingCacheStore {
            fail_set_on_call: Some(3),
            ..Default::default()
        });
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                device_registry_cache: Some(
                    store.clone() as Arc<dyn crate::cache_store::CacheStore>
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let (client, _transport) = crate::test_utils::create_iq_test_client_with_http(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
            Arc::new(crate::test_utils::MockHttpClient),
        )
        .await;
        let pn_a = Jid::pn("12025551081");
        let lid_a = Jid::lid("100000000000981");
        let pn_b = Jid::pn("12025551082");
        let lid_b = Jid::lid("100000000000982");
        for (lid, pn) in [(&lid_a, &pn_a), (&lid_b, &pn_b)] {
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
        }
        let stale = |user: &Jid| DeviceListRecord {
            user: Arc::from(user.user.as_str()),
            devices: vec![DeviceInfo::new(0, None)].into(),
            timestamp: 1,
            phash: None,
            raw_id: Some(1),
        };
        for pn in [&pn_a, &pn_b] {
            client
                .device_registry_cache
                .raw_insert_for_tests(Arc::from(pn.user.as_str()), Arc::new(stale(pn)))
                .await;
            client
                .persistence_manager
                .backend()
                .update_device_list(stale(pn))
                .await
                .unwrap();
        }
        let record = |user: &Jid| DeviceListRecord {
            user: Arc::from(user.user.as_str()),
            devices: vec![DeviceInfo::new(0, None), DeviceInfo::new(7, None)].into(),
            timestamp: 2,
            phash: None,
            raw_id: Some(1),
        };
        let member_index = |user: &Jid| {
            let mut builder = crate::client::member_index::MemberIndex::builder(1);
            builder.insert(user.user.as_str());
            builder.build()
        };
        let before = client.device_topology.current();

        enabled.store(true, std::sync::atomic::Ordering::SeqCst);
        let publish_client = client.clone();
        let records = vec![record(&pn_a), record(&pn_b)];
        let publish =
            tokio::spawn(async move { publish_client.update_device_lists(records).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.recv())
            .await
            .expect("backend write parks at the gate")
            .expect("entered channel stays open");
        // Parked inside the backend write: the successful row's aliases
        // are already recorded, the failed row's are not yet.
        assert!(
            !client
                .device_topology
                .unchanged_for(before, &member_index(&lid_b)),
            "successful row topology lands before the backend ACK"
        );
        assert!(
            client
                .device_topology
                .unchanged_for(before, &member_index(&lid_a)),
            "failed row topology waits until after eviction"
        );
        gate_tx.send(()).await.expect("gate receiver lives");

        let result = tokio::time::timeout(std::time::Duration::from_secs(5), publish)
            .await
            .expect("publish joins")
            .unwrap();
        assert!(result.is_err(), "cache write failures surface");
        assert!(
            !client
                .device_topology
                .unchanged_for(before, &member_index(&lid_a)),
            "failed row aliases are recorded after eviction"
        );

        let devices = client
            .get_user_devices(std::slice::from_ref(&pn_a))
            .await
            .unwrap();
        assert!(
            devices.contains(&pn_a.with_device(7)) || devices.contains(&lid_a.with_device(7)),
            "durable LID roster is visible past the evicted PN shadow: {devices:?}"
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .get_devices(&pn_b.user)
                .await
                .unwrap()
                .is_none(),
            "successful flip cleanup still deletes the stale PN row"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_flush_retires_only_resolved_users_when_some_omitted() {
        let (client, transport) = pds_iq_client().await;
        let user_a = Jid::pn("12025550961");
        let user_b = Jid::pn("12025550962");
        for user in [&user_a, &user_b] {
            pds_seed_record(&client, user, &[0]).await;
            crate::test_utils::seed_adv_primary(&client, user).await;
            client
                .schedule_unknown_device_sync(user.clone(), true)
                .await;
        }
        assert_eq!(client.pending_device_sync.len(), 2);

        // The server resolves only A and omits B from the reply.
        let answer = pds_wire_response(std::slice::from_ref(&user_a));
        pds_flush_answering_node(&client, &transport, &answer).await;
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "omitted user stays queued"
        );
        assert_eq!(pds_record_devices(&client, &user_a).await, vec![0, 2]);
        assert_eq!(
            pds_record_devices(&client, &user_b).await,
            vec![0],
            "omitted user keeps its previous roster"
        );

        pds_flush_answering(&client, &transport, &user_b, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user_b).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_flush_keeps_all_users_when_reply_omits_everyone() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = pds_iq_client().await;
        let user = Jid::pn("12025550971");
        pds_seed_record(&client, &user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let empty = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list").build()])
                .build()])
            .build();
        pds_flush_answering_node(&client, &transport, &empty).await;
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "an all-omitted reply retires nobody"
        );

        pds_flush_answering(&client, &transport, &user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_flush_same_digits_other_namespace_stays_queued() {
        let (client, transport) = pds_iq_client().await;
        let pn_user = Jid::pn("12025550985");
        let lid_user = Jid::lid("12025550985");
        for user in [&pn_user, &lid_user] {
            pds_seed_record(&client, user, &[0]).await;
            client
                .schedule_unknown_device_sync(user.clone(), true)
                .await;
        }
        crate::test_utils::seed_adv_primary(&client, &pn_user).await;
        crate::test_utils::seed_adv_primary(&client, &lid_user).await;
        assert_eq!(client.pending_device_sync.len(), 2);

        // The reply resolves only the PN account. The unrelated LID
        // account with identical digits has no verified mapping to it
        // and must stay queued.
        let answer = pds_wire_response(std::slice::from_ref(&pn_user));
        pds_flush_answering_node(&client, &transport, &answer).await;
        assert_eq!(
            client.pending_device_sync.len(),
            1,
            "same digits in another namespace do not retire"
        );
        assert_eq!(pds_record_devices(&client, &pn_user).await, vec![0, 2]);

        pds_flush_answering(&client, &transport, &lid_user, true).await;
        assert_eq!(client.pending_device_sync.len(), 0);
        assert_eq!(pds_record_devices(&client, &lid_user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn chunk_resolved_users_matches_hosted_family_directly() {
        let (client, _transport) = pds_iq_client().await;
        let user = Jid::pn("12025550987");
        let hosted_only = vec![user.with_device_hosting(2, true)];
        let resolved = client
            .chunk_resolved_users(std::slice::from_ref(&user), &hosted_only)
            .await;
        assert!(
            resolved.contains(&user),
            "hosted-form device resolves its bare PN user by family"
        );
    }

    #[tokio::test]
    async fn pending_device_sync_flush_retires_pn_user_resolved_via_lid_alias() {
        let (client, transport) = pds_iq_client().await;
        let pn_user = Jid::pn("12025550953");
        let lid_user = Jid::lid("100000000000953");
        pds_seed_record(&client, &pn_user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, &lid_user).await;
        client
            .add_lid_pn_mapping(
                &lid_user.user,
                &pn_user.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        client
            .schedule_unknown_device_sync(pn_user.clone(), true)
            .await;

        // The reply carries only the LID list. The PN-queued user is
        // resolved through the learned mapping and retires.
        let answer = pds_wire_response(std::slice::from_ref(&lid_user));
        pds_flush_answering_node(&client, &transport, &answer).await;
        assert_eq!(
            client.pending_device_sync.len(),
            0,
            "alias-resolved user retires"
        );
        assert_eq!(pds_record_devices(&client, &lid_user).await, vec![0, 2]);
        client.signal_shutdown_sync();
    }
}
