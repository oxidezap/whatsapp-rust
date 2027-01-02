use super::error::StoreError;
use super::release::{BackendLease, StoreRelease};
use crate::store::Device;
use crate::store::traits::Backend;
use async_lock::{Mutex, MutexGuard, RwLock, RwLockWriteGuard};
use event_listener::Event;
use futures::FutureExt;
use log::{debug, error};
use portable_atomic::AtomicU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::time::Duration;
use wacore::appstate_sync::AppStateMutationPersistence;
use wacore::runtime::{AbortHandle, Runtime, ShutdownSignal, wait_for_shutdown};
use wacore::types::events::{Event as ClientEvent, StatusPrivacyChanged};
use waproto::whatsapp::sync_action_value::StatusPrivacyAction;

#[cfg(not(target_arch = "wasm32"))]
type RetainedWrite<T> = wacore::runtime::BoxFuture<'static, Result<T, StoreError>>;
#[cfg(target_arch = "wasm32")]
type RetainedWrite<T> =
    send_wrapper::SendWrapper<wacore::runtime::BoxFuture<'static, Result<T, StoreError>>>;

fn retained_write<T>(
    future: wacore::runtime::BoxFuture<'static, Result<T, StoreError>>,
) -> RetainedWrite<T> {
    #[cfg(target_arch = "wasm32")]
    {
        // Browser stores return local futures; access stays on their origin
        // thread even though the store adapters require Send + Sync handles.
        send_wrapper::SendWrapper::new(future)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        future
    }
}

type PendingSettingsSave = RetainedWrite<()>;

#[cfg(not(target_arch = "wasm32"))]
type StatusPrivacyRecipient = std::sync::Weak<crate::Client>;
#[cfg(target_arch = "wasm32")]
type StatusPrivacyRecipient = send_wrapper::SendWrapper<std::sync::Weak<crate::Client>>;

enum PendingDeviceSave {
    Snapshot(RetainedWrite<()>),
    StatusPrivacy(StatusPrivacyWrite),
}

struct StatusPrivacyCommit {
    action: Arc<StatusPrivacyAction>,
    recipient: StatusPrivacyRecipient,
    change: Option<StatusPrivacyChanged>,
}

enum StatusPrivacyWrite {
    Writing(RetainedWrite<StatusPrivacyCommit>),
    Committed(StatusPrivacyCommit),
}

/// The stored account-sync socket identity. Only the weak handle is
/// kept, never the socket, so allocation identity is exact. On wasm
/// the socket is not Send, so the handle travels in the same
/// SendWrapper as the pending save; every access happens under the
/// slot lock on the runtime thread that stored it.
#[cfg(not(target_arch = "wasm32"))]
type PrefSocketHandle = std::sync::Weak<crate::socket::NoiseSocket>;
#[cfg(target_arch = "wasm32")]
type PrefSocketHandle = send_wrapper::SendWrapper<std::sync::Weak<crate::socket::NoiseSocket>>;

fn pref_socket_handle(socket: std::sync::Weak<crate::socket::NoiseSocket>) -> PrefSocketHandle {
    #[cfg(target_arch = "wasm32")]
    let socket = send_wrapper::SendWrapper::new(socket);
    socket
}

fn pref_socket_weak(handle: &PrefSocketHandle) -> &std::sync::Weak<crate::socket::NoiseSocket> {
    handle
}

/// Lazy per-client slots grouped behind one allocation header: idle
/// clients pay a single empty `OnceLock` inline instead of one per
/// subsystem. Each inner slot initializes independently, so using or
/// clearing one subsystem never allocates or disturbs another.
#[derive(Default)]
struct LazySlots {
    business_directory: std::sync::OnceLock<Box<Mutex<crate::features::assignments::LiveSlot>>>,
    /// Accepted unschedule results, lazily allocated on the first one.
    /// Uninitialized on an idle client. See `Scheduled::unschedule`.
    scheduled_cancels: std::sync::OnceLock<
        Box<std::sync::Mutex<crate::features::scheduled::ScheduledCancelRecords>>,
    >,
}

/// Writer-side state for link-preview settings: a retained save that a
/// cancelled caller left unfinished, plus whether the snapshot may lag
/// storage and must reload before the next merge. Grouped behind the
/// one async mutex that serializes writers, so idle managers carry a
/// single inline lock instead of a lock per concern.
struct LinkPreviewSettingsWriteState {
    pending: Option<(
        PendingSettingsSave,
        Arc<wacore::store::StoredLinkPreviewSettings>,
    )>,
    uncertain: bool,
}

/// Managed device mutations publish a cached snapshot and schedule persistence.
/// Reading a snapshot does not give access to the manager's writable lock:
///
/// ```compile_fail,E0599
/// async fn raw_device(pm: &whatsapp_rust::store::persistence_manager::PersistenceManager) {
///     let _ = pm.get_device_arc().await;
/// }
/// ```
pub struct PersistenceManager {
    lazy_slots: std::sync::OnceLock<Box<LazySlots>>,
    #[cfg(feature = "mobile-core")]
    mobile_primary_operation: Mutex<()>,
    device: Arc<RwLock<Device>>,
    /// Read-mostly snapshot, rebuilt under the device write guard in
    /// `modify_device` so it can never lag a committed mutation. Turns every
    /// `get_device_snapshot` into an Arc refcount bump instead of a full
    /// Device clone (the snapshot is read on every inbound message).
    device_snapshot: std::sync::RwLock<Arc<Device>>,
    /// Link-preview settings snapshot, loaded from the backend at
    /// startup and replaced only after a durable save succeeds. `None`
    /// is the never-stored state: no preference and no synced flag list
    /// yet, kept allocation-free until either is first written.
    link_preview_settings: std::sync::Mutex<Option<Arc<wacore::store::StoredLinkPreviewSettings>>>,
    /// Serializes settings writers across the whole
    /// read-guard-save-publish sequence and owns the retained save
    /// between them, like `pending_save` for device saves. Without it,
    /// two concurrent writers merge into the same stale snapshot and
    /// the later whole record save silently drops the earlier field.
    link_preview_settings_write: Mutex<LinkPreviewSettingsWriteState>,
    /// Paired-account revision: advances only when a publication changes
    /// the paired PN/LID or replaces the signed account material, so a
    /// scope captured before a round trip away and back stays retired
    /// even though the identity fields match again. Bumped only while
    /// the snapshot write lock is held and read only under its read
    /// lock, which keeps (snapshot, revision) pairs coherent without
    /// widening the snapshot allocation. Wraps after 2^32 paired
    /// changes; a scope lives for one lookup, never that long.
    account_revision: AtomicU32,
    /// Exact sender binding used by group rosters. Covers both addresses,
    /// their device IDs, and the signed account material.
    group_sender_revision: AtomicU64,
    cleanup_pair_revision: AtomicU64,
    save_state: AtomicU8,
    /// Readreceipts publication scopes, boxed only while tickets are
    /// alive. One lock serializes admission, settlement, release, and
    /// publication checks. The token counter lives in the slot struct
    /// because an emptied scope list must not restart tokens while
    /// replaced scopes still have live tickets.
    read_receipts_pref: std::sync::Mutex<Option<Box<ReadReceiptsPrefSlot>>>,
    /// Save-drive state for readreceipts publications. Every claim,
    /// queue, and release transition serializes on this one mutex, so
    /// a request can never fall between check and release.
    read_receipts_save_drive: std::sync::Mutex<SaveDriveState>,
    /// The manager, not a flush caller, owns an initiated save. Cancellation
    /// releases the driver lock but retains the future, including a backend's
    /// spawned I/O, so the next caller resumes it before writing a newer snapshot.
    pending_save: Mutex<Option<PendingDeviceSave>>,
    status_privacy_in_flight: AtomicBool,
    // Inline: listeners own the shared inner state through their own
    // Arc, so no outer allocation is retained for the manager alone.
    save_notify: Event,
    /// Set to true when the background saver halts due to repeated flush failures.
    /// Inline: every access goes through the manager, and the saver task
    /// reaches it through its own weak upgrade, so no shared allocation
    /// is retained for this flag alone.
    saver_halted: AtomicBool,
    #[cfg(test)]
    fail_sender_key_device_clears: AtomicBool,
    #[cfg(test)]
    fail_sender_key_device_status_writes: AtomicBool,
    #[cfg(test)]
    read_receipts_publish_waiters: AtomicU64,
    // Last: mutable/cached Devices and cancellation-retained saves must release
    // their raw backend references before the manager releases its lease.
    backend: BackendLease,
}

/// Account-sync refresh lead state inside a scope.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SyncState {
    #[default]
    Idle,
    Running,
    Trailing,
}

/// Ordering state for one publication scope, boxed in the slot only
/// while tickets reference it.
struct ReadReceiptsPrefState {
    token: u64,
    /// Issuing client's generation counter allocation. Compared by
    /// Arc identity, never by address value.
    owner: Arc<AtomicU64>,
    generation: u64,
    pn: Option<wacore_binary::Jid>,
    lid: Option<wacore_binary::Jid>,
    next_ticket: u64,
    last_applied_set_ticket: u64,
    last_applied_fetch_ticket: u64,
    pending_sets: u64,
    live_tickets: u64,
    sync: SyncState,
    socket: Option<PrefSocketHandle>,
    shutdown: Option<ShutdownSignal>,
    /// Serializes readreceipts setters from rank assignment until
    /// their IQ is submitted, so ticket order is wire order.
    send_gate: Arc<Mutex<()>>,
    settle_event: Arc<Event>,
    retry_watch_scheduled: bool,
    retry_episode: u64,
    superseded: bool,
}

/// Coalesced save-drive state. `Requested` means a publication
/// arrived while a drive was running and earns one more attempt.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveDriveState {
    Idle,
    Running,
    Requested,
}

/// All live publication scopes plus shared counters. The token counter
/// and shared applied-set sequence live here so they survive scope
/// retirement while any ticket is alive. The whole slot is idle-freed
/// by the manager when the last scope prunes away.
#[derive(Default)]
struct ReadReceiptsPrefSlot {
    scopes: Vec<ReadReceiptsPrefState>,
    next_token: u64,
    shared_applied_sets: u64,
}

impl ReadReceiptsPrefSlot {
    fn fresh_token(&mut self) -> u64 {
        self.next_token = self.next_token.wrapping_add(1);
        if self.next_token == 0 {
            self.next_token = 1;
        }
        self.next_token
    }

    fn prune(&mut self) {
        self.scopes.retain(|state| {
            state.live_tickets > 0
                || state.pending_sets > 0
                || state.retry_watch_scheduled
                || state.sync != SyncState::Idle
        });
        if self.scopes.is_empty() {
            self.scopes.shrink_to_fit();
        }
    }
}

fn prune_pref_slot(slot: &mut Option<Box<ReadReceiptsPrefSlot>>) {
    if let Some(inner) = slot.as_mut() {
        inner.prune();
        if inner.scopes.is_empty() {
            *slot = None;
        }
    }
}

/// Whether a scope identity and a device identity can be the same
/// account. An identifier the scope does not know yet does not conflict
/// with a known one, so learning a LID mid-flight keeps the scope. A
/// known identifier becoming unknown or different conflicts.
pub(crate) fn pref_identity_compatible(
    scope_pn: Option<&wacore_binary::Jid>,
    scope_lid: Option<&wacore_binary::Jid>,
    device_pn: Option<&wacore_binary::Jid>,
    device_lid: Option<&wacore_binary::Jid>,
) -> bool {
    (scope_pn.is_none() || (device_pn.is_some() && scope_pn == device_pn))
        && (scope_lid.is_none() || (device_lid.is_some() && scope_lid == device_lid))
}

enum PrefAdmission {
    Joined(usize),
    Stale,
    Fresh,
}

fn pref_socket_matches(
    scope_socket: &Option<PrefSocketHandle>,
    bound_socket: Option<&std::sync::Weak<crate::socket::NoiseSocket>>,
) -> bool {
    match (scope_socket, bound_socket) {
        (None, _) => true,
        (Some(_), None) => true,
        (Some(scope), Some(bound)) => pref_socket_weak(scope).ptr_eq(bound),
    }
}

fn pref_admission(
    slot: &ReadReceiptsPrefSlot,
    generation: u64,
    owner: &Arc<AtomicU64>,
    snapshot: &Device,
    socket: Option<&std::sync::Weak<crate::socket::NoiseSocket>>,
) -> PrefAdmission {
    if let Some(index) = slot.scopes.iter().position(|state| {
        !state.superseded
            && Arc::ptr_eq(&state.owner, owner)
            && state.generation == generation
            && pref_identity_compatible(
                state.pn.as_ref(),
                state.lid.as_ref(),
                snapshot.pn.as_ref(),
                snapshot.lid.as_ref(),
            )
            && pref_socket_matches(&state.socket, socket)
            && state
                .shutdown
                .as_ref()
                .is_none_or(|signal| !signal.is_fired())
    }) {
        return PrefAdmission::Joined(index);
    }
    if slot
        .scopes
        .iter()
        .any(|state| Arc::ptr_eq(&state.owner, owner) && state.generation > generation)
    {
        return PrefAdmission::Stale;
    }
    PrefAdmission::Fresh
}

fn pref_create_scope<'a>(
    slot: &'a mut ReadReceiptsPrefSlot,
    generation: u64,
    owner: &Arc<AtomicU64>,
    snapshot: &Device,
    socket: Option<std::sync::Weak<crate::socket::NoiseSocket>>,
    shutdown: Option<ShutdownSignal>,
) -> &'a mut ReadReceiptsPrefState {
    for state in slot.scopes.iter_mut() {
        if Arc::ptr_eq(&state.owner, owner) && state.generation <= generation && !state.superseded {
            state.superseded = true;
            state.settle_event.notify(usize::MAX);
        }
    }
    let token = slot.fresh_token();
    slot.scopes.push(ReadReceiptsPrefState {
        token,
        owner: Arc::clone(owner),
        generation,
        pn: snapshot.pn.clone(),
        lid: snapshot.lid.clone(),
        next_ticket: 0,
        last_applied_set_ticket: 0,
        last_applied_fetch_ticket: 0,
        pending_sets: 0,
        live_tickets: 1,
        send_gate: Arc::new(Mutex::new(())),
        settle_event: Arc::new(Event::new()),
        retry_watch_scheduled: false,
        retry_episode: 0,
        sync: SyncState::Idle,
        socket: socket.map(pref_socket_handle),
        shutdown,
        superseded: false,
    });
    slot.scopes.last_mut().expect("scope just pushed")
}

/// Counts this manager's publications awaiting the device write
/// lock. Test-only witness so a test can prove a publication on this
/// exact client is parked on the lock before changing the conditions
/// it revalidates under the lock. The guard decrements on drop, so
/// cancelling the awaiting future cannot leak the count.
#[cfg(test)]
struct ReadReceiptsPublishWaiter<'a> {
    counter: &'a AtomicU64,
}

#[cfg(test)]
impl Drop for ReadReceiptsPublishWaiter<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a publication attempt decided.
pub(crate) enum ReadReceiptsPublishOutcome {
    Applied,
    Suppressed,
    /// An account-sync fetch answered against a gate its own scope's
    /// confirmed set had since moved. The server may have produced
    /// the answer before or after that set relative to a newer change
    /// from another device, so the answer proves nothing either way.
    /// One trailing re-fetch was queued under the same lock; the
    /// leader's next claim issues it against the moved stamp.
    DiscardedAmbiguous,
    /// A fetch that would have opened the gate was suppressed by a
    /// pending set. Carries the scope token, the shared applied stamp
    /// at suppression time, and the scope generation, for the watcher.
    SuppressedPendingOpen {
        token: u64,
        stamp: u64,
        generation: u64,
        episode: u64,
        pn: Option<wacore_binary::Jid>,
        lid: Option<wacore_binary::Jid>,
    },
}

/// Whether a suppressed fetch owes a fresh retry.
pub(crate) enum ReadReceiptsRetryDecision {
    /// Pending sets are gone and no set applied since suppression. The
    /// ticket is reserved under the original scope and identity.
    Due(ReadReceiptsPrefTicket),
    Gone,
    /// Registered under the slot lock before returning, so the settle
    /// notification that follows cannot be lost.
    Wait(event_listener::EventListener<()>),
}

/// One publication attempt. Sets carry a ticket number once ranked,
/// fetches carry zero plus the shared applied stamp from their start.
/// The ticket also carries the generation and identity captured at
/// admission for rank revalidation. Dropping settles the set and
/// releases the scope at the last live ticket.
pub(crate) struct ReadReceiptsPrefTicket {
    manager: Arc<PersistenceManager>,
    token: u64,
    ticket: u64,
    is_set: bool,
    /// Account-sync refresh tickets carry the scope's sync lead, so an
    /// ambiguous answer can queue its trailing re-fetch. Startup and
    /// retry tickets do not: a stale startup answer is simply dropped.
    account_sync: bool,
    generation: u64,
    pn: Option<wacore_binary::Jid>,
    lid: Option<wacore_binary::Jid>,
    applied_at_start: u64,
}

impl ReadReceiptsPrefTicket {
    fn is_set(&self) -> bool {
        self.is_set
    }

    pub(crate) fn identity_compatible(&self, snapshot: &Device) -> bool {
        pref_identity_compatible(
            self.pn.as_ref(),
            self.lid.as_ref(),
            snapshot.pn.as_ref(),
            snapshot.lid.as_ref(),
        )
    }
}

impl Drop for ReadReceiptsPrefTicket {
    fn drop(&mut self) {
        let mut slot = self
            .manager
            .read_receipts_pref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(inner) = slot.as_mut()
            && let Some(state) = inner
                .scopes
                .iter_mut()
                .find(|state| state.token == self.token)
        {
            if self.is_set {
                state.pending_sets = state.pending_sets.saturating_sub(1);
            }
            state.live_tickets = state.live_tickets.saturating_sub(1);
        }
        if self.is_set
            && let Some(inner) = slot.as_mut()
        {
            // A settle in any scope can release a watcher parked on
            // another owner's scope, so wake every listener to recheck.
            for state in inner.scopes.iter() {
                state.settle_event.notify(usize::MAX);
            }
        }
        prune_pref_slot(&mut slot);
    }
}

/// Prevent managed paired-account mutations through a trust publication ACK.
/// No writable Device reference escapes the manager.
pub(crate) struct DeviceOwnershipGuard<'a> {
    _save: MutexGuard<'a, Option<PendingDeviceSave>>,
}

/// Device save lifecycle. `SaveInFlight` distinguishes an initiated
/// backend save (a flush must wait for it) from device ownership held
/// by unrelated admitted work such as a mapping repair (a flush with
/// nothing to save must not wait for that work's storage I/O).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum DeviceSaveState {
    Clean = 0,
    Dirty = 1,
    SaveInFlight = 2,
}

impl DeviceSaveState {
    fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Clean,
            2 => Self::SaveInFlight,
            // Unknown bytes fail closed: treat as Dirty so a stray
            // write can never silently skip a needed save.
            _ => Self::Dirty,
        }
    }
}

/// Read guard over the published snapshot. Holding it blocks the next
/// publication, so a scope check made against it and a synchronous
/// mutation made under it cannot straddle a paired-identity change.
pub(crate) struct PublishedSnapshot<'a> {
    device: std::sync::RwLockReadGuard<'a, Arc<Device>>,
    account_revision: u64,
}

impl PublishedSnapshot<'_> {
    pub(crate) fn device(&self) -> &Device {
        &self.device
    }

    pub(crate) fn account_revision(&self) -> u64 {
        self.account_revision
    }
}

/// Effective paired identity: PN when known, else LID. Learning the
/// non-effective pairing (the LID under a known PN, or a PN-side
/// detail change under a known PN) names the same bound account, so
/// it must not advance the revision and retire queued or claimed
/// work. Borrowed, so callers compare without cloning.
pub(crate) fn effective_paired_identity<'a>(
    pn: Option<&'a wacore_binary::Jid>,
    lid: Option<&'a wacore_binary::Jid>,
) -> Option<&'a wacore_binary::Jid> {
    pn.or(lid)
}

/// Effective-identity equality for the account-revision bump. Unlike
/// [`paired_identity_matches`], which also requires the non-effective
/// pairing to stay put, this ignores learning the non-effective
/// PN/LID pairing, so work bound to the effective account keeps its
/// revision across that learning.
fn same_paired_address(
    before: Option<&wacore_binary::Jid>,
    after: Option<&wacore_binary::Jid>,
) -> bool {
    match (before, after) {
        (Some(before), Some(after)) => before.is_same_chat_as(after),
        (None, None) => true,
        _ => false,
    }
}

fn effective_identity_matches(
    a_pn: Option<&wacore_binary::Jid>,
    a_lid: Option<&wacore_binary::Jid>,
    b_pn: Option<&wacore_binary::Jid>,
    b_lid: Option<&wacore_binary::Jid>,
) -> bool {
    match (
        effective_paired_identity(a_pn, a_lid),
        effective_paired_identity(b_pn, b_lid),
    ) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.user == b.user && a.server == b.server && a.integrator == b.integrator
        }
        _ => false,
    }
}

/// Paired identity equality on non-addressing fields only (user, server,
/// integrator, Some or None), matching `to_non_ad` semantics with no
/// clones. Shared by publication and scope validation.
pub(crate) fn paired_identity_matches(
    a_pn: Option<&wacore_binary::Jid>,
    a_lid: Option<&wacore_binary::Jid>,
    b_pn: Option<&wacore_binary::Jid>,
    b_lid: Option<&wacore_binary::Jid>,
) -> bool {
    fn same(a: Option<&wacore_binary::Jid>, b: Option<&wacore_binary::Jid>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.user == b.user && a.server == b.server && a.integrator == b.integrator
            }
            _ => false,
        }
    }
    same(a_pn, b_pn) && same(a_lid, b_lid)
}

/// Publish even when an advanced modifier unwinds or its future is cancelled.
/// The guard never escapes the manager, so no live mutation can bypass this path.
struct DeviceMutation<'a> {
    manager: &'a PersistenceManager,
    device: RwLockWriteGuard<'a, Device>,
}

impl Drop for DeviceMutation<'_> {
    fn drop(&mut self) {
        // Dirty before rebuilding, under the device write guard: a racing flush
        // waits for publication before consuming the dirty flag.
        self.manager
            .store_save_state(DeviceSaveState::Dirty, Ordering::Relaxed);
        self.manager.publish_device_snapshot(&self.device);
    }
}

impl PersistenceManager {
    fn publish_device_snapshot(&self, device: &Device) {
        let snapshot = Arc::new(device.clone());
        // Allocation and destruction stay outside this lock. Its only mutation
        // swaps prepared Arcs, so a modifier panic cannot poison publication.
        let previous = {
            let mut published = self
                .device_snapshot
                .write()
                .expect("snapshot publication only swaps prepared Arcs");
            // Replacing the signed account material retires scopes even
            // when PN and LID stay put: fanout reads `account` from the
            // captured snapshot, so equal JIDs do not prove the same
            // account. The snapshot clone shares the Arc, so a new
            // allocation is exactly a replacement event.
            let account_changed = match (&published.account, &snapshot.account) {
                (None, None) => false,
                (Some(previous), Some(next)) => !Arc::ptr_eq(previous, next),
                _ => true,
            };
            if account_changed
                || !effective_identity_matches(
                    published.pn.as_ref(),
                    published.lid.as_ref(),
                    snapshot.pn.as_ref(),
                    snapshot.lid.as_ref(),
                )
            {
                self.account_revision.fetch_add(1, Ordering::Relaxed);
            }
            if account_changed || published.pn != snapshot.pn || published.lid != snapshot.lid {
                self.group_sender_revision.fetch_add(1, Ordering::Release);
            }
            // Retained companion cleanup is addressed by account and
            // survives corrections to the local device suffix.
            if account_changed
                || !same_paired_address(published.pn.as_ref(), snapshot.pn.as_ref())
                || !same_paired_address(published.lid.as_ref(), snapshot.lid.as_ref())
            {
                self.cleanup_pair_revision.fetch_add(1, Ordering::Release);
            }
            std::mem::replace(&mut *published, snapshot)
        };
        drop(previous);
        // Broadcast, not a single permit: the background saver and any
        // registered identity watchers all wake on a publication, and the
        // saver's loop rechecks the dirty flag after every wake.
        self.save_notify.notify(usize::MAX);
    }
}

struct DeviceSave {
    // Fields drop in order, even if its driving future was never polled or is
    // cancelled: the raw backend in the snapshot goes before the ownership lease.
    snapshot: Arc<Device>,
    backend: BackendLease,
}

impl DeviceSave {
    async fn run(&self) -> Result<(), StoreError> {
        self.backend.save(&self.snapshot.core).await
    }
}

impl PersistenceManager {
    /// Create a PersistenceManager with a backend implementation.
    ///
    /// Note: The backend should already be configured with the correct device_id
    /// (via SqliteDatabase::store for multi-account scenarios).
    pub async fn new(backend: Arc<dyn Backend>) -> Result<Self, StoreError> {
        if let Some(manager) = Self::restore(backend.clone()).await? {
            return Ok(manager);
        }

        // A backend can reserve an empty row. Re-read after the existence
        // check too, since another opener may have provisioned it meanwhile.
        if !backend.exists().await? {
            debug!("PersistenceManager: No device row found. Creating new device row.");
            let id = backend.create().await?;
            debug!("PersistenceManager: Created device row with id={id}.");
        }

        match Self::restore(backend.clone()).await? {
            Some(manager) => Ok(manager),
            None => {
                let mut manager = Self::with_device(backend.clone(), Device::new(backend));
                manager.load_link_preview_settings().await?;
                Ok(manager)
            }
        }
    }

    pub(crate) async fn restore(backend: Arc<dyn Backend>) -> Result<Option<Self>, StoreError> {
        let Some(core) = backend.load().await? else {
            return Ok(None);
        };
        let device = Device {
            core,
            backend: backend.clone(),
        };
        let mut manager = Self::with_device(backend, device);
        manager.load_link_preview_settings().await?;
        Ok(Some(manager))
    }

    fn with_device(backend: Arc<dyn Backend>, device: Device) -> Self {
        let snapshot = Arc::new(device.clone());
        Self {
            #[cfg(feature = "mobile-core")]
            mobile_primary_operation: Mutex::new(()),
            device: Arc::new(RwLock::new(device)),
            lazy_slots: std::sync::OnceLock::new(),
            device_snapshot: std::sync::RwLock::new(snapshot),
            link_preview_settings: std::sync::Mutex::new(None),
            link_preview_settings_write: Mutex::new(LinkPreviewSettingsWriteState {
                pending: None,
                uncertain: false,
            }),
            account_revision: AtomicU32::new(0),
            group_sender_revision: AtomicU64::new(0),
            cleanup_pair_revision: AtomicU64::new(0),
            backend: BackendLease::new(backend),
            save_state: AtomicU8::new(DeviceSaveState::Clean as u8),
            read_receipts_pref: std::sync::Mutex::new(None),
            read_receipts_save_drive: std::sync::Mutex::new(SaveDriveState::Idle),
            pending_save: Mutex::new(None),
            status_privacy_in_flight: AtomicBool::new(false),
            save_notify: Event::new(),
            saver_halted: AtomicBool::new(false),
            #[cfg(test)]
            fail_sender_key_device_clears: AtomicBool::new(false),
            #[cfg(test)]
            fail_sender_key_device_status_writes: AtomicBool::new(false),
            #[cfg(test)]
            read_receipts_publish_waiters: AtomicU64::new(0),
        }
    }

    fn lazy_slots(&self) -> &LazySlots {
        self.lazy_slots
            .get_or_init(|| Box::new(LazySlots::default()))
    }

    fn lazy_slots_existing(&self) -> Option<&LazySlots> {
        self.lazy_slots.get().map(|slots| &**slots)
    }

    pub(crate) fn business_directory_slot(&self) -> &Mutex<crate::features::assignments::LiveSlot> {
        self.lazy_slots()
            .business_directory
            .get_or_init(|| Box::new(Mutex::new(crate::features::assignments::LiveSlot::default())))
    }

    pub(crate) fn business_directory_existing(
        &self,
    ) -> Option<&Mutex<crate::features::assignments::LiveSlot>> {
        self.lazy_slots_existing()?
            .business_directory
            .get()
            .map(|slot| &**slot)
    }

    pub(crate) fn scheduled_cancels_slot(
        &self,
    ) -> &std::sync::Mutex<crate::features::scheduled::ScheduledCancelRecords> {
        self.lazy_slots().scheduled_cancels.get_or_init(|| {
            Box::new(std::sync::Mutex::new(
                crate::features::scheduled::ScheduledCancelRecords::default(),
            ))
        })
    }

    pub(crate) fn scheduled_cancels_existing(
        &self,
    ) -> Option<&std::sync::Mutex<crate::features::scheduled::ScheduledCancelRecords>> {
        self.lazy_slots_existing()?
            .scheduled_cancels
            .get()
            .map(|records| &**records)
    }

    /// Durably initialize a dedicated mobile namespace without generating replacement keys.
    /// Cancellation may leave the initialized namespace durable; resume it with `new`
    /// rather than attempting to initialize the namespace again.
    pub async fn initialize_mobile(
        backend: Arc<dyn Backend>,
        device: wacore::store::Device,
    ) -> Result<Self, StoreError> {
        device.validate_mobile_session()?;
        backend.initialize_mobile_device(&device).await?;
        let device = Device {
            core: device,
            backend: backend.clone(),
        };
        let mut manager = Self::with_device(backend, device);
        manager.load_link_preview_settings().await?;
        Ok(manager)
    }

    /// Atomically import already registered primary credentials into a fresh namespace.
    /// No temporary identity or intermediate pending row is persisted.
    pub async fn initialize_registered_mobile(
        backend: Arc<dyn Backend>,
        keys: wacore::store::MobileDeviceKeys,
        binding: wacore::store::MobileSessionBinding,
        pn: wacore_binary::Jid,
        lid: Option<wacore_binary::Jid>,
    ) -> Result<Self, StoreError> {
        wacore::store::validate_mobile_primary_pn(&pn)?;
        let mut device = keys.into_device(binding.clone())?;
        wacore::store::commands::apply_command_to_device(
            &mut device,
            DeviceCommand::CompleteMobileRegistration { binding, pn, lid },
        );
        Self::initialize_mobile(backend, device).await
    }

    /// Compare-and-update registration state under this manager's device lock, then persist it.
    /// Like ordinary device persistence, this requires one manager/writer per namespace;
    /// it is not a cross-process compare-and-swap.
    /// A failed flush leaves the new checkpoint owned by this manager for retry.
    pub async fn update_mobile_registration(
        &self,
        expected: wacore::store::MobileSessionBinding,
        next: wacore::store::MobileSessionBinding,
        identity: Option<(wacore_binary::Jid, Option<wacore_binary::Jid>)>,
    ) -> Result<(), StoreError> {
        expected.validate()?;
        next.validate()?;
        if expected.role != wacore::store::StoredMobileRole::Primary
            || next.role != wacore::store::StoredMobileRole::Primary
        {
            return Err(StoreError::Validation(
                "mobile registration requires a primary binding".into(),
            ));
        }
        if expected.environment_hash != next.environment_hash
            || expected.identity_hash != next.identity_hash
            || expected.platform != next.platform
            || expected.role != next.role
        {
            return Err(StoreError::Validation(
                "mobile registration binding changed".into(),
            ));
        }
        self.modify_device_async(move |device| {
            Box::pin(async move {
                device.core.validate_mobile_session()?;
                if device.mobile_session.as_deref() != Some(&expected) || device.pn.is_some() {
                    return Err(StoreError::InvalidConfig(
                        "stale mobile registration checkpoint or registered identity".into(),
                    ));
                }
                let command = if let Some((pn, lid)) = identity {
                    wacore::store::validate_mobile_primary_pn(&pn)?;
                    if lid.as_ref().is_some_and(|v| {
                        v.server != wacore_binary::Server::Lid
                            || v.agent != 0
                            || v.integrator != 0
                            || v.device != 0
                            || v.user.is_empty()
                            || !v.user.bytes().all(|c| c.is_ascii_digit())
                    }) {
                        return Err(StoreError::Validation("invalid mobile LID identity".into()));
                    }
                    DeviceCommand::CompleteMobileRegistration {
                        binding: next,
                        pn,
                        lid,
                    }
                } else {
                    DeviceCommand::SetMobileSessionBinding(next)
                };
                wacore::store::commands::apply_command_to_device(&mut device.core, command);
                Ok(())
            })
        })
        .await?;
        self.flush().await
    }

    /// Durably replace the bounded primary-operation journal using this manager's CAS lock.
    /// One manager/writer must own the namespace, as for registration checkpoints.
    pub async fn update_mobile_primary_state(
        &self,
        expected: wacore::store::MobileSessionBinding,
        primary_state: wacore::types::byte_roles::MobilePrimaryState,
    ) -> Result<(), StoreError> {
        self.update_mobile_primary_state_if(expected, primary_state, || true)
            .await
    }

    pub(crate) async fn update_mobile_primary_state_if<F>(
        &self,
        expected: wacore::store::MobileSessionBinding,
        primary_state: wacore::types::byte_roles::MobilePrimaryState,
        should_commit: F,
    ) -> Result<(), StoreError>
    where
        F: FnOnce() -> bool + wacore::sync_marker::MaybeSend,
    {
        let mut next = expected.clone();
        next.primary_state = Some(primary_state);
        self.update_mobile_binding_if(expected, next, |_| should_commit())
            .await?
            .then_some(())
            .ok_or_else(|| StoreError::InvalidConfig("stale mobile primary publication".into()))
    }

    #[cfg(feature = "mobile-core")]
    pub(crate) async fn complete_mobile_companion_bootstrap_if<F>(
        &self,
        expected: Arc<Device>,
        should_commit: F,
    ) -> Result<bool, StoreError>
    where
        F: FnOnce() -> bool + wacore::sync_marker::MaybeSend,
    {
        let binding = expected
            .mobile_session
            .as_deref()
            .ok_or_else(|| StoreError::InvalidConfig("missing companion binding".into()))?;
        if binding.role != wacore::store::StoredMobileRole::Companion {
            return Err(StoreError::InvalidConfig(
                "bootstrap checkpoint requires a companion".into(),
            ));
        }
        if binding.companion_bootstrap_complete
            || expected.account.is_none()
            || expected.pn.is_none()
        {
            return Ok(false);
        }
        let mut next = binding.clone();
        next.companion_bootstrap_complete = true;
        self.update_mobile_binding_if(binding.clone(), next, move |device| {
            device.pn == expected.pn
                && device
                    .account
                    .as_ref()
                    .zip(expected.account.as_ref())
                    .is_some_and(|(current, old)| Arc::ptr_eq(current, old))
                && should_commit()
        })
        .await
    }

    async fn update_mobile_binding_if<F>(
        &self,
        expected: wacore::store::MobileSessionBinding,
        next: wacore::store::MobileSessionBinding,
        should_commit: F,
    ) -> Result<bool, StoreError>
    where
        F: FnOnce(&Device) -> bool + wacore::sync_marker::MaybeSend,
    {
        next.validate()?;
        {
            let _ownership = self.pending_save.lock().await;
            let device = self.device.write().await;
            device.core.validate_mobile_session()?;
            if device.mobile_session.as_deref() != Some(&expected)
                || device.pn.is_none()
                || !should_commit(&device)
            {
                return Ok(false);
            }
            let mut mutation = DeviceMutation {
                manager: self,
                device,
            };
            wacore::store::commands::apply_command_to_device(
                &mut mutation.device.core,
                DeviceCommand::SetMobileSessionBinding(next),
            );
        }
        self.flush().await?;
        Ok(true)
    }

    /// Serialize primary app-state initialization under this namespace's manager lock.
    /// The device itself is read only; app-state storage owns key durability.
    pub async fn initialize_mobile_app_state_key(
        &self,
        key_id: crate::AppStateKeyId,
        key: wacore::store::traits::AppStateSyncKey,
    ) -> Result<crate::AppStateKeyId, StoreError> {
        let device = self.device.write().await;
        device.core.validate_mobile_session()?;
        if device.pn.is_none()
            || device
                .mobile_session
                .as_ref()
                .is_none_or(|binding| binding.role != wacore::store::StoredMobileRole::Primary)
        {
            return Err(StoreError::InvalidConfig(
                "primary app-state initialization requires registered identity".into(),
            ));
        }
        let valid_key = |key: &wacore::store::traits::AppStateSyncKey| {
            key.key_data.len() == 32
                && waproto::codec::app_state_sync_key_fingerprint_decode(key.fingerprint.as_slice())
                    .is_ok()
        };
        if let Some(existing_id) = device.backend.get_latest_sync_key_id().await? {
            let existing = device
                .backend
                .get_sync_key(&existing_id)
                .await?
                .ok_or_else(|| {
                    StoreError::Validation("missing latest primary app-state key".into())
                })?;
            if existing_id.is_empty() || !valid_key(&existing) {
                return Err(StoreError::Validation(
                    "invalid persisted primary app-state key".into(),
                ));
            }
            return Ok(existing_id);
        }
        if key_id.is_empty() || !valid_key(&key) {
            return Err(StoreError::Validation(
                "invalid initial primary app-state key".into(),
            ));
        }
        device.backend.set_sync_key(&key_id, key).await?;
        Ok(key_id)
    }

    /// Serialize primary wire operations across handles sharing this manager.
    /// Durable journal state separately protects cancellation and restart.
    #[cfg(feature = "mobile-core")]
    pub async fn mobile_primary_operation_guard(&self) -> MutexGuard<'_, ()> {
        self.mobile_primary_operation.lock().await
    }

    /// Cheap point-in-time view of the device state: an Arc refcount bump,
    /// no locking against writers and no Device clone. Always reflects the
    /// last committed `modify_device`/`process_command` mutation.
    pub fn get_device_snapshot(&self) -> Arc<Device> {
        self.device_snapshot
            .read()
            .expect("snapshot publication only swaps prepared Arcs")
            .clone()
    }

    /// Snapshot device and account revision read coherently under one lock.
    pub(crate) fn get_device_snapshot_and_account_revision(&self) -> (Arc<Device>, u64) {
        let snapshot = self.lock_published_snapshot();
        (Arc::clone(&snapshot.device), snapshot.account_revision)
    }

    pub(crate) fn get_device_snapshot_and_sender_revisions(&self) -> (Arc<Device>, u64, u64) {
        let snapshot = self.lock_published_snapshot();
        (
            Arc::clone(&snapshot.device),
            snapshot.account_revision(),
            self.group_sender_revision(),
        )
    }

    /// Hold the published snapshot against the next publication. The
    /// revision is read under the same lock the publisher bumps it
    /// under, so the pair is coherent for as long as the guard lives.
    pub(crate) fn lock_published_snapshot(&self) -> PublishedSnapshot<'_> {
        let device = self
            .device_snapshot
            .read()
            .expect("snapshot publication only swaps prepared Arcs");
        PublishedSnapshot {
            account_revision: u64::from(self.account_revision.load(Ordering::Relaxed)),
            device,
        }
    }

    pub(crate) fn group_sender_revision(&self) -> u64 {
        self.group_sender_revision.load(Ordering::Acquire)
    }

    pub(crate) fn cleanup_pair_revision(&self) -> u64 {
        self.cleanup_pair_revision.load(Ordering::Acquire)
    }

    pub(crate) fn get_device_snapshot_and_cleanup_pair_revision(&self) -> (Arc<Device>, u64) {
        let snapshot = self.lock_published_snapshot();
        (Arc::clone(&snapshot.device), self.cleanup_pair_revision())
    }

    fn device_save_state(&self) -> DeviceSaveState {
        DeviceSaveState::from_u8(self.save_state.load(Ordering::Acquire))
    }

    fn store_save_state(&self, state: DeviceSaveState, ordering: Ordering) {
        self.save_state.store(state as u8, ordering);
    }

    /// Unsaved device work exists: dirty, or a save still in flight.
    fn is_dirty(&self) -> bool {
        self.device_save_state() != DeviceSaveState::Clean
    }
    /// Fires on every device snapshot publication beside the saver's own
    /// wakeup. Register a listener before reading the snapshot so a
    /// publication between the read and the park cannot be missed.
    pub(crate) fn save_notification(&self) -> &Event {
        &self.save_notify
    }

    pub(crate) async fn lock_device_ownership(&self) -> DeviceOwnershipGuard<'_> {
        DeviceOwnershipGuard {
            _save: self.pending_save.lock().await,
        }
    }

    pub(crate) fn try_lock_device_ownership(&self) -> Option<DeviceOwnershipGuard<'_>> {
        self.pending_save
            .try_lock()
            .map(|_save| DeviceOwnershipGuard { _save })
    }

    pub(crate) fn backend_ref(&self) -> &dyn Backend {
        &*self.backend
    }

    /// A host-owned handle to the original backend allocation. Such raw handles
    /// are outside [`StoreRelease`]'s crate-ownership boundary.
    pub fn backend(&self) -> Arc<dyn Backend> {
        self.backend.raw()
    }

    /// Observe release without owning this manager or its backend. Sharing this
    /// manager between clients shares the release boundary; drop all manager and
    /// client handles before waiting. Raw backend/Device handles may outlive it.
    pub fn store_release(&self) -> StoreRelease {
        self.backend.observer()
    }

    pub(crate) fn backend_lease(&self) -> BackendLease {
        self.backend.clone()
    }

    /// Returns true if the background saver halted due to repeated flush failures.
    pub fn is_saver_halted(&self) -> bool {
        self.saver_halted.load(Ordering::Acquire)
    }

    /// Mutate managed device state and publish its snapshot, dirty flag and save
    /// notification before returning. Prefer [`Self::process_command`] for named
    /// operations. Unwinding publishes any partial mutation; this is not rollback.
    /// Arbitrary modifiers serialize with device saves and paired-trust publication;
    /// typed commands for unrelated fields can proceed during that publication.
    pub async fn modify_device<F, R>(&self, modifier: F) -> R
    where
        F: FnOnce(&mut Device) -> R,
    {
        // Arbitrary modifiers can replace paired identity. Reuse save ordering
        // before taking Device, while typed unrelated commands bypass this fence.
        let _ownership = self.lock_device_for_field_mutation().await;
        self.modify_device_unfenced(modifier).await
    }

    async fn modify_device_unfenced<F, R>(&self, modifier: F) -> R
    where
        F: FnOnce(&mut Device) -> R,
    {
        let mut mutation = DeviceMutation {
            manager: self,
            device: self.device.write().await,
        };
        modifier(&mut mutation.device)
    }

    /// Advanced adapter access to `&mut Device` across an async trait call,
    /// without exposing the writable lock. The boxed callback keeps the device
    /// borrow inside this operation and preserves native/wasm future conventions.
    ///
    /// On completion, error, panic or cancellation after lock acquisition, any
    /// partial mutation is published and scheduled for saving, not rolled back.
    /// This does not make detached backend I/O transactional or flush it.
    ///
    /// The device write lock is held during the callback. Do not re-enter this
    /// manager (including `flush`) from it. Ordinary Signal operations should use
    /// [`super::signal_adapter::SignalProtocolStoreAdapter`] instead, which reads
    /// snapshots per call without holding the device lock over backend I/O.
    /// The save/paired-identity fence is acquired before the device write lock.
    pub async fn modify_device_async<F, R>(&self, modifier: F) -> R
    where
        F: for<'a> FnOnce(&'a mut Device) -> wacore::runtime::BoxFuture<'a, R>,
    {
        let _ownership = self.lock_device_for_field_mutation().await;
        let mut mutation = DeviceMutation {
            manager: self,
            device: self.device.write().await,
        };
        modifier(&mut mutation.device).await
    }

    /// Flush any dirty device state to the backend immediately.
    ///
    /// Cancelling the caller retains an initiated save in the manager. The next
    /// flush or background-saver tick resumes it before persisting newer state.
    pub async fn flush(&self) -> Result<(), StoreError> {
        self.save_to_disk().await
    }

    async fn save_to_disk(&self) -> Result<(), StoreError> {
        // Device ownership also serializes admitted mapping repairs,
        // whose storage I/O can stall independently of the device. A
        // flush with nothing to save must not wait behind that work:
        // only dirty state or an initiated save earns the wait. An
        // async modifier may still hold the device write guard with a
        // clean state, so decide only after its publication lands;
        // the host must finish/cancel the modifier, as device
        // persistence, unlike the client's task drains, is not timed
        // out.
        let mut pending = match self.pending_save.try_lock() {
            Some(pending) => pending,
            None => {
                // Decide under the device read guard, then release it
                // before waiting for ownership: a modifier holding
                // ownership waits for the device write guard, so
                // holding the read guard across this wait deadlocks.
                // A publication landing after the decision only moves
                // the state toward dirty, which the locked path below
                // re-reads before saving.
                let device_guard = self.device.read().await;
                if self.device_save_state() == DeviceSaveState::Clean
                    && !self.status_privacy_in_flight.load(Ordering::Acquire)
                {
                    return Ok(());
                }
                drop(device_guard);
                self.pending_save.lock().await
            }
        };
        self.finish_device_save(&mut pending).await?;
        let device_guard = self.device.read().await;
        if self.device_save_state() == DeviceSaveState::Clean {
            return Ok(());
        }
        // Mark in flight only after publication, under the device
        // read guard: a racing flush then waits for this save instead
        // of deciding there is nothing to persist.
        self.store_save_state(DeviceSaveState::SaveInFlight, Ordering::Release);
        let snapshot = self.get_device_snapshot();
        drop(device_guard);
        let save = DeviceSave {
            snapshot,
            backend: self.backend_lease(),
        };
        *pending = Some(PendingDeviceSave::Snapshot(retained_write(Box::pin(
            async move { save.run().await },
        ))));
        self.finish_device_save(&mut pending).await
    }

    async fn finish_device_save(
        &self,
        pending: &mut Option<PendingDeviceSave>,
    ) -> Result<(), StoreError> {
        let save = match pending.as_mut() {
            Some(PendingDeviceSave::Snapshot(save)) => save,
            Some(PendingDeviceSave::StatusPrivacy(_)) => {
                return self.finish_status_privacy_save(pending).await;
            }
            None => return Ok(()),
        };
        let result = save.await;
        *pending = None;
        match &result {
            Ok(_) => {
                // A mutation during the save re-marked dirty; only a
                // still-in-flight state settles back to clean.
                let _ = self.save_state.compare_exchange(
                    DeviceSaveState::SaveInFlight as u8,
                    DeviceSaveState::Clean as u8,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
            Err(_) => self.store_save_state(DeviceSaveState::Dirty, Ordering::Release),
        }
        result
    }

    async fn finish_status_privacy_save(
        &self,
        pending: &mut Option<PendingDeviceSave>,
    ) -> Result<(), StoreError> {
        let Some(PendingDeviceSave::StatusPrivacy(write)) = pending.as_mut() else {
            return Ok(());
        };
        if let StatusPrivacyWrite::Writing(future) = write {
            match future.await {
                Ok(commit) => *write = StatusPrivacyWrite::Committed(commit),
                Err(error) => {
                    *pending = None;
                    self.status_privacy_in_flight
                        .store(false, Ordering::Release);
                    return Err(error);
                }
            }
        }
        // Keep the acknowledged write in the slot across the last await.
        // A field write publishes only its committed value and never dirties a snapshot.
        let mut device = self.device.write().await;
        let Some(PendingDeviceSave::StatusPrivacy(StatusPrivacyWrite::Committed(commit))) =
            pending.take()
        else {
            unreachable!("the status privacy backend write completed");
        };
        if device.status_privacy.as_deref() != Some(commit.action.as_ref()) {
            apply_command_to_device(&mut device, DeviceCommand::SetStatusPrivacy(commit.action));
            self.publish_device_snapshot(&device);
        }
        self.status_privacy_in_flight
            .store(false, Ordering::Release);
        drop(device);
        if let Some(change) = commit.change
            && let Some(client) = commit.recipient.upgrade()
        {
            client
                .core
                .event_bus
                .dispatch(ClientEvent::StatusPrivacyChanged(change));
        }
        Ok(())
    }

    async fn lock_device_for_field_mutation(&self) -> MutexGuard<'_, Option<PendingDeviceSave>> {
        let mut pending = self.pending_save.lock().await;
        if let Err(error) = self.finish_status_privacy_save(&mut pending).await {
            error!("Retained status privacy write failed: {error}");
        }
        pending
    }

    /// Triggers a snapshot of the underlying storage backend.
    /// Useful for debugging critical errors like crypto state corruption.
    pub async fn create_snapshot(
        &self,
        name: &str,
        extra_content: Option<&[u8]>,
    ) -> Result<(), StoreError> {
        #[cfg(feature = "debug-snapshots")]
        {
            // Ensure pending changes are saved first
            self.save_to_disk().await?;
            self.backend.snapshot_db(name, extra_content).await
        }
        #[cfg(not(feature = "debug-snapshots"))]
        {
            let _ = name;
            let _ = extra_content;
            log::warn!("Snapshot requested but 'debug-snapshots' feature is disabled");
            Ok(())
        }
    }

    /// Spawn the background saver. The task wakes on `save_notify`, the
    /// interval tick, or the `shutdown` signal; runs `save_to_disk` after
    /// each wake (no-op when the dirty flag is clear); and performs a final
    /// flush before exiting on shutdown.
    ///
    /// Caller must keep the returned [`AbortHandle`] — dropping it aborts
    /// the task. [`ShutdownSignal`] is sticky (see [`ShutdownNotifier`](wacore::runtime::ShutdownNotifier)):
    /// a notify that races the task's first [`listen()`](event_listener::Event::listen)
    /// is observed via the flag on the first iteration, so no data is stranded.
    pub fn run_background_saver(
        self: Arc<Self>,
        runtime: Arc<dyn Runtime>,
        interval: Duration,
        shutdown: ShutdownSignal,
    ) -> AbortHandle {
        const MAX_CONSECUTIVE_FAILURES: u32 = 10;

        let rt = runtime.clone();
        let weak = Arc::downgrade(&self);
        drop(self);
        debug!("Background saver started (interval {interval:?})");
        runtime.spawn(Box::pin(async move {
            let mut consecutive_failures: u32 = 0;

            // Flush any state dirtied during construction. save_notify is
            // edge-triggered and fires from SetDeviceProps etc. before Bot::build
            // spawns this task, so the dirty flag is our sticky catch for
            // pre-spawn writes.
            if let Some(this) = weak.upgrade()
                && let Err(e) = this.save_to_disk().await
            {
                error!("Background saver: initial flush failed: {e}");
                consecutive_failures = 1;
            }

            loop {
                let Some(this) = weak.upgrade() else {
                    debug!("PersistenceManager dropped, exiting background saver.");
                    return;
                };
                let save_listener = this.save_notify.listen();
                drop(this);

                let should_exit = futures::select! {
                    _ = save_listener.fuse() => false,
                    _ = rt.sleep(interval).fuse() => false,
                    _ = wait_for_shutdown(&shutdown).fuse() => true,
                };

                let Some(this) = weak.upgrade() else {
                    debug!("PersistenceManager dropped, exiting background saver.");
                    return;
                };
                let flush_result = this.save_to_disk().await;

                // On the shutdown path the task is terminating either way; a failed
                // final flush should not permanently flag the store as halted.
                if should_exit {
                    match &flush_result {
                        Err(e) => {
                            error!("Background saver: final flush on shutdown failed: {e}");
                        }
                        Ok(()) => {
                            debug!("Background saver received shutdown; final flush complete.");
                        }
                    }
                    return;
                }

                if let Err(e) = flush_result {
                    consecutive_failures += 1;
                    if consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                        this.saver_halted.store(true, Ordering::Release);
                        error!(
                            "Background saver: {consecutive_failures} consecutive flush failures, \
                             halting to prevent silent data loss. Last error: {e}"
                        );
                        return;
                    }
                    error!(
                        "Background saver flush failed ({consecutive_failures}/{MAX_CONSECUTIVE_FAILURES}): {e}"
                    );
                } else {
                    consecutive_failures = 0;
                }
            }
        }))
    }
}

use super::commands::{DeviceCommand, apply_command_to_device, apply_command_to_device_at};

// Commands that must serialize with device saves hold the same ownership
// fence as specialized field writes.
fn command_needs_save_fence(command: &DeviceCommand) -> bool {
    match command {
        DeviceCommand::SetId(_)
        | DeviceCommand::SetLid(_)
        | DeviceCommand::SetAccount(_)
        | DeviceCommand::SetStatusPrivacy(_)
        | DeviceCommand::SetMobileSessionBinding(_)
        | DeviceCommand::CompleteMobileRegistration { .. } => true,
        DeviceCommand::SetPushName(_)
        | DeviceCommand::SetAppVersion(_)
        | DeviceCommand::SetDeviceProps(_)
        | DeviceCommand::SetClientProfile(_)
        | DeviceCommand::SetPropsHash(_)
        | DeviceCommand::SetPreKeyWatermarks { .. }
        | DeviceCommand::SetAdvSecretKey(_)
        | DeviceCommand::SetNctSalt(_)
        | DeviceCommand::SetNctSaltFromHistorySync(_)
        | DeviceCommand::SetServerCertChain(_)
        | DeviceCommand::ClearServerCertChain
        | DeviceCommand::IncrementLoginCounter
        | DeviceCommand::SetLidMigrated(_)
        | DeviceCommand::SetServerClientExpiration(_)
        | DeviceCommand::SetSignedPreKey { .. }
        | DeviceCommand::SetSignedPreKeyRotationBaseline(_)
        | DeviceCommand::SetReadReceiptsDisabled(_) => false,
    }
}

/// One guarded link-preview settings write. A concrete enum instead of
/// a closure per call site keeps the async persist state machine to a
/// single instantiation in the always-linked manager code.
enum LinkPreviewSettingsWrite {
    Disabled {
        disabled: bool,
        at_ms: i64,
    },
    Flags {
        link_preview: bool,
        hq_thumbnail: bool,
        at_ms: i64,
    },
    MarkBootstrapped,
    MarkSnapshotPending,
}

impl LinkPreviewSettingsWrite {
    fn apply(self, settings: &mut wacore::store::StoredLinkPreviewSettings) -> bool {
        match self {
            Self::Disabled { disabled, at_ms } => {
                settings.record_link_previews_disabled(disabled, at_ms)
            }
            Self::Flags {
                link_preview,
                hq_thumbnail,
                at_ms,
            } => settings.record_primary_link_preview_flags(link_preview, hq_thumbnail, at_ms),
            Self::MarkBootstrapped => settings.mark_link_preview_bootstrapped(),
            Self::MarkSnapshotPending => settings.mark_link_preview_snapshot_pending(),
        }
    }
}

impl PersistenceManager {
    /// Take a fetch ticket in the scope for `generation`, `owner`, and
    /// the current account identity, creating that scope if needed.
    pub(crate) fn begin_read_receipts_fetch(
        self: &Arc<Self>,
        generation: u64,
        owner: &Arc<AtomicU64>,
    ) -> ReadReceiptsPrefTicket {
        self.begin_read_receipts_ticket(generation, owner, false).0
    }

    /// Reserve pending protection for a set and return its scope send
    /// gate. The caller holds the gate, then assigns the send rank.
    pub(crate) fn begin_read_receipts_set(
        self: &Arc<Self>,
        generation: u64,
        owner: &Arc<AtomicU64>,
    ) -> (ReadReceiptsPrefTicket, Option<Arc<Mutex<()>>>) {
        self.begin_read_receipts_ticket(generation, owner, true)
    }

    fn begin_read_receipts_ticket(
        self: &Arc<Self>,
        generation: u64,
        owner: &Arc<AtomicU64>,
        is_set: bool,
    ) -> (ReadReceiptsPrefTicket, Option<Arc<Mutex<()>>>) {
        let mut slot = self
            .read_receipts_pref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snapshot = self.get_device_snapshot();
        prune_pref_slot(&mut slot);
        let slot = slot.get_or_insert_with(|| Box::new(ReadReceiptsPrefSlot::default()));
        let shared_now = slot.shared_applied_sets;

        let (token, ticket_no, applied_at_start, gate) =
            match pref_admission(slot, generation, owner, &snapshot, None) {
                PrefAdmission::Joined(index) => {
                    let state = &mut slot.scopes[index];
                    state.live_tickets += 1;
                    if is_set {
                        state.pending_sets += 1;
                        (state.token, 0, 0, Some(Arc::clone(&state.send_gate)))
                    } else {
                        state.next_ticket += 1;
                        (state.token, state.next_ticket, shared_now, None)
                    }
                }
                PrefAdmission::Stale => (0, 0, 0, None),
                PrefAdmission::Fresh => {
                    let state = pref_create_scope(slot, generation, owner, &snapshot, None, None);
                    let gate = if is_set {
                        state.pending_sets = 1;
                        Some(Arc::clone(&state.send_gate))
                    } else {
                        state.next_ticket = 1;
                        None
                    };
                    let ticket_no = state.next_ticket;
                    let token = state.token;
                    (token, ticket_no, shared_now, gate)
                }
            };

        (
            ReadReceiptsPrefTicket {
                manager: Arc::clone(self),
                token,
                ticket: ticket_no,
                is_set,
                account_sync: false,
                generation,
                pn: snapshot.pn.clone(),
                lid: snapshot.lid.clone(),
                applied_at_start,
            },
            gate,
        )
    }

    /// Claim the account-sync refresh lead for this scope. A second
    /// claim while in flight records one trailing refresh instead of
    /// starting a parallel fetch.
    pub(crate) fn claim_account_sync_refresh(
        self: &Arc<Self>,
        generation: u64,
        owner: &Arc<AtomicU64>,
        bound: &crate::client::OwnedBoundConnection,
        expected_pn: &Option<wacore_binary::Jid>,
        expected_lid: &Option<wacore_binary::Jid>,
        validate: impl FnOnce() -> bool,
    ) -> Option<(ReadReceiptsPrefTicket, u64)> {
        if bound.shutdown.is_fired() {
            return None;
        }
        let socket = &bound.socket;
        let shutdown = &bound.shutdown;
        let mut slot = self
            .read_receipts_pref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snapshot = self.get_device_snapshot();
        // Validate the caller's captured connection and identity
        // against the live device before pruning, joining, or
        // superseding anything. A stale handler that resumes late
        // cannot displace a live leader on a successor connection.
        if !validate()
            || !pref_identity_compatible(
                expected_pn.as_ref(),
                expected_lid.as_ref(),
                snapshot.pn.as_ref(),
                snapshot.lid.as_ref(),
            )
        {
            return None;
        }
        prune_pref_slot(&mut slot);
        let slot = slot.get_or_insert_with(|| Box::new(ReadReceiptsPrefSlot::default()));
        let shared_now = slot.shared_applied_sets;

        let (ticket, token) = match pref_admission(slot, generation, owner, &snapshot, Some(socket))
        {
            PrefAdmission::Joined(index) => {
                let state = &mut slot.scopes[index];
                if state.socket.is_none() {
                    state.socket = Some(pref_socket_handle(socket.clone()));
                }
                if state.shutdown.is_none() {
                    state.shutdown = Some(shutdown.clone());
                }
                match state.sync {
                    SyncState::Idle => {
                        state.sync = SyncState::Running;
                        state.live_tickets += 1;
                        state.next_ticket += 1;
                        (
                            self.pref_fetch_ticket(state, &snapshot, shared_now),
                            state.token,
                        )
                    }
                    SyncState::Running => {
                        state.sync = SyncState::Trailing;
                        return None;
                    }
                    SyncState::Trailing => return None,
                }
            }
            PrefAdmission::Stale => return None,
            PrefAdmission::Fresh => {
                let state = pref_create_scope(
                    slot,
                    generation,
                    owner,
                    &snapshot,
                    Some(socket.clone()),
                    Some(shutdown.clone()),
                );
                state.sync = SyncState::Running;
                state.next_ticket = 1;
                let ticket = self.pref_fetch_ticket(state, &snapshot, shared_now);
                let token = state.token;
                (ticket, token)
            }
        };
        Some((ticket, token))
    }

    /// Claim the trailing refresh queued during the previous fetch, or
    /// release the lead when nothing is queued. Every terminal path
    /// clears this scope's lead state, superseded or not, so pruning
    /// can release it once its tickets drain.
    pub(crate) fn next_account_sync_refresh(
        self: &Arc<Self>,
        token: u64,
        generation: &AtomicU64,
        socket: &std::sync::Weak<crate::socket::NoiseSocket>,
        shutdown: &ShutdownSignal,
    ) -> Option<ReadReceiptsPrefTicket> {
        let mut slot = self
            .read_receipts_pref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snapshot = self.get_device_snapshot();
        let shared_now = slot.as_ref().map_or(0, |inner| inner.shared_applied_sets);
        let ticket = match slot
            .as_mut()
            .and_then(|inner| inner.scopes.iter_mut().find(|state| state.token == token))
        {
            Some(state) => {
                let retired = state.superseded
                    || shutdown.is_fired()
                    || state
                        .shutdown
                        .as_ref()
                        .is_some_and(|signal| signal.is_fired())
                    || generation.load(Ordering::Acquire) != state.generation
                    || !pref_identity_compatible(
                        state.pn.as_ref(),
                        state.lid.as_ref(),
                        snapshot.pn.as_ref(),
                        snapshot.lid.as_ref(),
                    )
                    || !pref_socket_matches(&state.socket, Some(socket));
                if retired {
                    state.sync = SyncState::Idle;
                    None
                } else if state.sync == SyncState::Trailing {
                    state.sync = SyncState::Running;
                    state.live_tickets += 1;
                    state.next_ticket += 1;
                    Some(self.pref_fetch_ticket(state, &snapshot, shared_now))
                } else {
                    state.sync = SyncState::Idle;
                    None
                }
            }
            None => None,
        };
        prune_pref_slot(&mut slot);
        ticket
    }

    /// Abandon a refresh lead whose task is gone. Clears the claim so
    /// the next notification can lead again.
    pub(crate) fn abandon_account_sync_refresh(&self, token: u64) {
        let mut slot = self
            .read_receipts_pref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = slot
            .as_mut()
            .and_then(|inner| inner.scopes.iter_mut().find(|state| state.token == token))
        {
            state.sync = SyncState::Idle;
        }
        prune_pref_slot(&mut slot);
    }

    fn pref_fetch_ticket(
        self: &Arc<Self>,
        state: &ReadReceiptsPrefState,
        snapshot: &Device,
        shared_now: u64,
    ) -> ReadReceiptsPrefTicket {
        ReadReceiptsPrefTicket {
            manager: Arc::clone(self),
            token: state.token,
            ticket: state.next_ticket,
            is_set: false,
            account_sync: true,
            generation: state.generation,
            pn: snapshot.pn.clone(),
            lid: snapshot.lid.clone(),
            applied_at_start: shared_now,
        }
    }

    /// Assign the send rank after the gate is held. Revalidates the
    /// ticket's generation and identity against the live device, so a
    /// waiter parked across a retirement sends nothing.
    pub(crate) fn assign_read_receipts_set_rank(
        &self,
        ticket: &mut ReadReceiptsPrefTicket,
        generation: &AtomicU64,
    ) -> bool {
        let mut slot = self
            .read_receipts_pref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snapshot = self.get_device_snapshot();
        let Some(state) = slot.as_mut().and_then(|inner| {
            inner
                .scopes
                .iter_mut()
                .find(|state| state.token == ticket.token)
        }) else {
            return false;
        };
        if state.superseded
            || generation.load(Ordering::Acquire) != ticket.generation
            || !pref_identity_compatible(
                ticket.pn.as_ref(),
                ticket.lid.as_ref(),
                snapshot.pn.as_ref(),
                snapshot.lid.as_ref(),
            )
        {
            return false;
        }
        state.next_ticket = state.next_ticket.saturating_add(1);
        ticket.ticket = state.next_ticket;
        true
    }

    /// Decide a suppressed-opening retry. Pending scopes are checked
    /// against the current device snapshot, the same predicate
    /// publication uses. Every terminal path clears the episode.
    pub(crate) fn read_receipts_retry_decision(
        self: &Arc<Self>,
        token: u64,
        stamp: u64,
        generation: &AtomicU64,
        identity: &(Option<&wacore_binary::Jid>, Option<&wacore_binary::Jid>),
    ) -> ReadReceiptsRetryDecision {
        let mut slot = self
            .read_receipts_pref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snapshot = self.get_device_snapshot();
        let shared_before = slot.as_ref().map_or(0, |inner| inner.shared_applied_sets);
        let any_pending = slot.as_ref().is_some_and(|inner| {
            inner.scopes.iter().any(|other| {
                !other.superseded
                    && other.pending_sets > 0
                    && pref_identity_compatible(
                        other.pn.as_ref(),
                        other.lid.as_ref(),
                        snapshot.pn.as_ref(),
                        snapshot.lid.as_ref(),
                    )
            })
        });
        let identity_ok = pref_identity_compatible(
            identity.0,
            identity.1,
            snapshot.pn.as_ref(),
            snapshot.lid.as_ref(),
        );
        let decision = match slot
            .as_mut()
            .and_then(|inner| inner.scopes.iter_mut().find(|state| state.token == token))
        {
            Some(state) if !state.superseded => {
                if generation.load(Ordering::Acquire) != state.generation || !identity_ok {
                    state.retry_watch_scheduled = false;
                    ReadReceiptsRetryDecision::Gone
                } else if any_pending {
                    ReadReceiptsRetryDecision::Wait(state.settle_event.listen())
                } else {
                    state.retry_watch_scheduled = false;
                    if shared_before != stamp {
                        ReadReceiptsRetryDecision::Gone
                    } else {
                        let ticket = self.reserve_read_receipts_retry_ticket(
                            state,
                            &snapshot,
                            shared_before,
                        );
                        ReadReceiptsRetryDecision::Due(ticket)
                    }
                }
            }
            Some(state) => {
                state.retry_watch_scheduled = false;
                ReadReceiptsRetryDecision::Gone
            }
            None => ReadReceiptsRetryDecision::Gone,
        };
        prune_pref_slot(&mut slot);
        decision
    }

    /// Reserve the retry fetch ticket inside its still-active scope.
    /// The ticket carries the snapshot identity verified by the
    /// decision, so the retry cannot be recaptured by a replacement
    /// account between decision and fetch.
    fn reserve_read_receipts_retry_ticket(
        self: &Arc<Self>,
        state: &mut ReadReceiptsPrefState,
        snapshot: &Device,
        shared_before: u64,
    ) -> ReadReceiptsPrefTicket {
        state.live_tickets += 1;
        state.next_ticket = state.next_ticket.saturating_add(1);
        ReadReceiptsPrefTicket {
            manager: Arc::clone(self),
            token: state.token,
            ticket: state.next_ticket,
            is_set: false,
            account_sync: false,
            generation: state.generation,
            pn: snapshot.pn.clone(),
            lid: snapshot.lid.clone(),
            applied_at_start: shared_before,
        }
    }

    /// Clear a retry episode whose watcher is going away, releasing
    /// the scope if nothing else references it. A stale episode id
    /// cannot clear a newer episode on the same scope.
    pub(crate) fn clear_read_receipts_retry(&self, token: u64, episode: u64) {
        let mut slot = self
            .read_receipts_pref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = slot
            .as_mut()
            .and_then(|inner| inner.scopes.iter_mut().find(|state| state.token == token))
            && state.retry_episode == episode
        {
            state.retry_watch_scheduled = false;
        }
        prune_pref_slot(&mut slot);
    }

    #[cfg(test)]
    pub(crate) fn read_receipts_live_scope_count(&self) -> usize {
        let slot = self
            .read_receipts_pref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.as_ref().map_or(0, |inner| inner.scopes.len())
    }

    #[cfg(test)]
    pub(crate) fn read_receipts_publish_waiters(&self) -> u64 {
        self.read_receipts_publish_waiters.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn read_receipts_save_in_flight(&self) -> bool {
        let state = self
            .read_receipts_save_drive
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state != SaveDriveState::Idle
    }

    /// Claim the save drive, or queue behind the running one. One
    /// serialized transition: no window between checking and asking.
    pub(crate) fn claim_or_request_read_receipts_save_drive(&self) -> bool {
        let mut state = self
            .read_receipts_save_drive
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match *state {
            SaveDriveState::Idle => {
                *state = SaveDriveState::Running;
                true
            }
            SaveDriveState::Running => {
                *state = SaveDriveState::Requested;
                false
            }
            SaveDriveState::Requested => false,
        }
    }

    /// Whether confirmed work may still need a persistence drive even
    /// when the dirty flag is clear: a drive is running, or a device
    /// save is already initiated (the pending lock held by the saving
    /// task, or its retained future present). The pending check never
    /// waits: a held lock counts as in-flight work, a free lock answers
    /// from the retained slot.
    pub(crate) fn read_receipts_save_work_pending(&self) -> bool {
        if self.is_dirty() {
            return true;
        }
        let drive_idle = *self
            .read_receipts_save_drive
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            == SaveDriveState::Idle;
        if !drive_idle {
            return true;
        }
        self.read_receipts_pending_save_work()
    }

    /// Slow path of [`Self::read_receipts_save_work_pending`] after the
    /// dirty and drive fast reads miss. Never waits: a held pending
    /// lock counts as in-flight work. Under the acquired guard, a
    /// failed save that emptied the slot and restored dirty while
    /// holding that lock is still visible, so recheck dirty before
    /// answering from the slot alone.
    fn read_receipts_pending_save_work(&self) -> bool {
        match self.pending_save.try_lock() {
            Some(pending) => pending.is_some() || self.is_dirty(),
            None => true,
        }
    }

    /// End one drive attempt. A queued request earns another attempt
    /// after success or failure alike. A successful attempt with dirty
    /// work left also keeps driving. Anything else releases to idle.
    pub(crate) fn finish_read_receipts_save_drive(&self, failed: bool) -> bool {
        let mut state = self
            .read_receipts_save_drive
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match *state {
            SaveDriveState::Requested => {
                *state = SaveDriveState::Running;
                true
            }
            SaveDriveState::Running if !failed && self.is_dirty() => true,
            _ => {
                *state = SaveDriveState::Idle;
                false
            }
        }
    }

    pub(crate) fn release_read_receipts_save_drive(&self) {
        let mut state = self
            .read_receipts_save_drive
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state = SaveDriveState::Idle;
    }

    /// Publish at the device mutation point, consuming the ticket.
    /// Scope token, live generation, and the ticket's own identity are
    /// re-checked on the locked device, in the section that stamps and
    /// mutates. The ticket drops before any save work. The returned
    /// drive flag tells the caller to run the coalesced save drive:
    /// set for changed publications and confirmed no-op set retries
    /// over dirty or in-flight save work, clear for clean no-ops and
    /// fetches.
    pub(crate) async fn publish_read_receipts(
        &self,
        ticket: ReadReceiptsPrefTicket,
        generation: &AtomicU64,
        value: bool,
        bound: Option<&crate::client::BoundConnection<'_>>,
    ) -> (ReadReceiptsPublishOutcome, bool) {
        let was_set = ticket.is_set();
        let (changed, outcome) = {
            #[cfg(test)]
            let publish_waiter = {
                self.read_receipts_publish_waiters
                    .fetch_add(1, Ordering::SeqCst);
                ReadReceiptsPublishWaiter {
                    counter: &self.read_receipts_publish_waiters,
                }
            };
            let device = self.device.write().await;
            #[cfg(test)]
            drop(publish_waiter);

            let mut slot = self
                .read_receipts_pref
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let gate = device.core.read_receipts_disabled;
            let shared_before = slot.as_ref().map_or(0, |inner| inner.shared_applied_sets);
            let any_pending = slot.as_ref().is_some_and(|inner| {
                inner.scopes.iter().any(|state| {
                    !state.superseded
                        && state.pending_sets > 0
                        && pref_identity_compatible(
                            state.pn.as_ref(),
                            state.lid.as_ref(),
                            device.pn.as_ref(),
                            device.lid.as_ref(),
                        )
                })
            });
            let mut outcome = ReadReceiptsPublishOutcome::Suppressed;
            let decision = match slot.as_mut() {
                Some(inner) => match inner
                    .scopes
                    .iter_mut()
                    .find(|state| state.token == ticket.token)
                {
                    Some(state)
                        if !state.superseded
                            && bound.is_none_or(|bound| bound.ensure_current().is_ok())
                            && generation.load(Ordering::Acquire) == state.generation
                            && pref_identity_compatible(
                                ticket.pn.as_ref(),
                                ticket.lid.as_ref(),
                                device.pn.as_ref(),
                                device.lid.as_ref(),
                            ) =>
                    {
                        let decision = if ticket.is_set() {
                            ticket.ticket != 0 && ticket.ticket > state.last_applied_set_ticket
                        } else if ticket.ticket <= state.last_applied_fetch_ticket {
                            false
                        } else if shared_before != ticket.applied_at_start && value != gate {
                            if ticket.account_sync {
                                outcome = ReadReceiptsPublishOutcome::DiscardedAmbiguous;
                                if state.sync == SyncState::Running {
                                    state.sync = SyncState::Trailing;
                                }
                            }
                            false
                        } else if any_pending && !value && gate {
                            if !state.retry_watch_scheduled {
                                state.retry_watch_scheduled = true;
                                state.retry_episode = state.retry_episode.wrapping_add(1);
                                outcome = ReadReceiptsPublishOutcome::SuppressedPendingOpen {
                                    token: ticket.token,
                                    stamp: shared_before,
                                    generation: state.generation,
                                    episode: state.retry_episode,
                                    pn: ticket.pn.clone(),
                                    lid: ticket.lid.clone(),
                                };
                            }
                            false
                        } else {
                            true
                        };
                        if decision {
                            outcome = ReadReceiptsPublishOutcome::Applied;
                            if ticket.is_set() {
                                state.last_applied_set_ticket = ticket.ticket;
                                inner.shared_applied_sets =
                                    inner.shared_applied_sets.wrapping_add(1);
                            } else {
                                state.last_applied_fetch_ticket = ticket.ticket;
                            }
                        }
                        decision
                    }
                    _ => false,
                },
                None => false,
            };

            if decision && value != gate {
                let mut mutation = DeviceMutation {
                    manager: self,
                    device,
                };
                wacore::store::commands::apply_command_to_device(
                    &mut mutation.device.core,
                    DeviceCommand::SetReadReceiptsDisabled(value),
                );
                (true, outcome)
            } else {
                (false, outcome)
            }
        };

        drop(ticket);
        // A same-value set confirmation earns a drive over dirty state
        // and over save work already in flight: a save that consumed
        // the dirty flag and then fails restores it, and only a queued
        // drive request makes the running (or pending) save retry the
        // latest snapshot instead of stranding the confirmation.
        let drive_save = changed
            || (was_set
                && matches!(outcome, ReadReceiptsPublishOutcome::Applied)
                && self.read_receipts_save_work_pending());
        (outcome, drive_save)
    }

    /// Apply a command, rejecting invalid mobile updates without publishing them.
    /// Use [`Self::try_process_command`] when the caller needs the validation error.
    pub async fn process_command(&self, command: DeviceCommand) {
        if let Err(error) = self.try_process_command(command).await {
            error!("Rejected invalid device command: {error}");
        }
    }

    /// Apply a command with checked mobile binding/identity publication.
    pub async fn try_process_command(&self, command: DeviceCommand) -> Result<(), StoreError> {
        if matches!(
            &command,
            DeviceCommand::SetMobileSessionBinding(_)
                | DeviceCommand::CompleteMobileRegistration { .. }
        ) {
            return Box::pin(self.process_mobile_command(command)).await;
        }
        let _ownership = if command_needs_save_fence(&command) {
            Some(self.lock_device_for_field_mutation().await)
        } else {
            None
        };
        self.modify_device_unfenced(|device| apply_command_to_device(device, command))
            .await;
        Ok(())
    }

    pub async fn process_command_at(&self, command: DeviceCommand, now_millis: i64) {
        if let Err(error) = self.try_process_command_at(command, now_millis).await {
            error!("Rejected invalid device command: {error}");
        }
    }

    /// Apply a clocked command with the same checked mobile publication boundary.
    pub async fn try_process_command_at(
        &self,
        command: DeviceCommand,
        now_millis: i64,
    ) -> Result<(), StoreError> {
        if matches!(
            &command,
            DeviceCommand::SetMobileSessionBinding(_)
                | DeviceCommand::CompleteMobileRegistration { .. }
        ) {
            return Box::pin(self.process_mobile_command(command)).await;
        }
        let _ownership = if command_needs_save_fence(&command) {
            Some(self.lock_device_for_field_mutation().await)
        } else {
            None
        };
        self.modify_device_unfenced(|device| {
            apply_command_to_device_at(device, command, now_millis)
        })
        .await;
        Ok(())
    }

    async fn process_mobile_command(&self, command: DeviceCommand) -> Result<(), StoreError> {
        let _ownership = self.pending_save.lock().await;
        let device = self.device.write().await;
        let (binding, pn, lid) = match &command {
            DeviceCommand::SetMobileSessionBinding(binding) => {
                (binding, device.pn.as_ref(), device.lid.as_ref())
            }
            DeviceCommand::CompleteMobileRegistration { binding, pn, lid } => {
                (binding, Some(pn), lid.as_ref())
            }
            _ => {
                return Err(StoreError::InvalidConfig(
                    "expected mobile session command".into(),
                ));
            }
        };
        if let Some(current) = device.mobile_session.as_deref()
            && (current.environment_hash != binding.environment_hash
                || current.identity_hash != binding.identity_hash
                || current.platform != binding.platform
                || current.role != binding.role
                || current.companion_installation != binding.companion_installation)
        {
            return Err(StoreError::Validation(
                "mobile session binding changed".into(),
            ));
        }
        device
            .core
            .validate_mobile_session_update(binding, pn, lid)?;
        // Validation and publication share the lock. Rejection never creates the
        // publishing guard, so the snapshot, dirty bit and saver remain untouched.
        let mut mutation = DeviceMutation {
            manager: self,
            device,
        };
        apply_command_to_device(&mut mutation.device, command);
        Ok(())
    }

    pub(crate) async fn process_command_on(
        &self,
        command: DeviceCommand,
        runtime: &Arc<dyn Runtime>,
    ) {
        self.process_command_at(command, runtime.wall_time_millis())
            .await;
    }

    pub(crate) async fn persist_status_privacy(
        &self,
        action: &StatusPrivacyAction,
        recipient: std::sync::Weak<crate::Client>,
    ) -> Result<(), StoreError> {
        wacore::store::device::status_privacy_serde::validate_write(action)?;
        let mut pending = self.pending_save.lock().await;
        self.finish_device_save(&mut pending).await?;
        let action = self
            .lock_published_snapshot()
            .device()
            .status_privacy
            .as_ref()
            .filter(|saved| saved.as_ref() == action)
            .map_or_else(|| Arc::new(action.clone()), Arc::clone);
        #[cfg(target_arch = "wasm32")]
        let recipient = send_wrapper::SendWrapper::new(recipient);
        let backend = self.backend_lease();
        self.status_privacy_in_flight.store(true, Ordering::Release);
        *pending = Some(PendingDeviceSave::StatusPrivacy(
            StatusPrivacyWrite::Writing(retained_write(Box::pin(async move {
                let change = backend.put_status_privacy(Arc::clone(&action)).await?;
                Ok(StatusPrivacyCommit {
                    action,
                    recipient,
                    change,
                })
            }))),
        ));
        self.finish_status_privacy_save(&mut pending).await
    }

    async fn load_link_preview_settings(&mut self) -> Result<(), StoreError> {
        let loaded = self.backend.load_link_preview_settings().await?;
        *self
            .link_preview_settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = loaded.map(Arc::new);
        Ok(())
    }

    pub(crate) fn link_preview_settings_snapshot(
        &self,
    ) -> Option<Arc<wacore::store::StoredLinkPreviewSettings>> {
        self.link_preview_settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Apply one guarded settings write durably, then publish it. A
    /// stale write the guard rejects saves nothing. A backend save
    /// failure propagates and publishes nothing, so readers never see
    /// state that a restart would lose.
    #[inline(never)]
    async fn persist_link_preview_settings(
        &self,
        write: LinkPreviewSettingsWrite,
    ) -> Result<(), StoreError> {
        let mut state = self.link_preview_settings_write.lock().await;
        // A previous caller cancelled mid-save may have left its save
        // retained in the write state. Finish it first so this write
        // merges onto published state, never onto its starting snapshot.
        self.finish_link_preview_settings_save_locked(&mut state)
            .await?;
        let mut next = if state.uncertain {
            // That save failed or its outcome is otherwise ambiguous.
            // Reload storage truth before merging, and publish it even
            // if this write then turns out stale, so getters heal
            // without a restart instead of the next whole-record save
            // overwriting a committed value it never saw. The mark
            // stays set until that publication lands, so cancelling
            // this reload leaves the next writer to retry it instead
            // of merging onto the stale snapshot.
            let loaded = self.backend.load_link_preview_settings().await?;
            let published = loaded.clone().map(Arc::new);
            *self
                .link_preview_settings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = published;
            state.uncertain = false;
            loaded.unwrap_or_default()
        } else {
            self.link_preview_settings_snapshot()
                .map(|snapshot| (*snapshot).clone())
                .unwrap_or_default()
        };
        if !write.apply(&mut next) {
            return Ok(());
        }
        let backend = self.backend_lease();
        let record = Arc::new(next);
        state.uncertain = true;
        let future_record = Arc::clone(&record);
        state.pending = Some((
            retained_write(Box::pin(async move {
                backend.save_link_preview_settings(&future_record).await
            })),
            record,
        ));
        self.finish_link_preview_settings_save_locked(&mut state)
            .await
    }

    /// Drive a retained settings save to completion, mirroring
    /// `finish_device_save`: the future stays in its slot until it
    /// settles, so cancelling this caller cannot split the save from
    /// its publication. Only a successful finish clears the uncertain
    /// flag the save was started under.
    async fn finish_link_preview_settings_save_locked(
        &self,
        state: &mut LinkPreviewSettingsWriteState,
    ) -> Result<(), StoreError> {
        let Some((save, record)) = state.pending.as_mut() else {
            return Ok(());
        };
        let record = Arc::clone(record);
        let result = save.await;
        state.pending = None;
        if result.is_ok() {
            state.uncertain = false;
            *self
                .link_preview_settings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(record);
        }
        result
    }

    pub(crate) async fn persist_link_previews_disabled(
        &self,
        disabled: bool,
        at_ms: i64,
    ) -> Result<(), StoreError> {
        self.persist_link_preview_settings(LinkPreviewSettingsWrite::Disabled { disabled, at_ms })
            .await
    }

    pub(crate) async fn persist_primary_link_preview_flags(
        &self,
        link_preview: bool,
        hq_thumbnail: bool,
        at_ms: i64,
    ) -> Result<(), StoreError> {
        self.persist_link_preview_settings(LinkPreviewSettingsWrite::Flags {
            link_preview,
            hq_thumbnail,
            at_ms,
        })
        .await
    }

    pub(crate) async fn mark_link_preview_settings_bootstrapped(&self) -> Result<(), StoreError> {
        self.persist_link_preview_settings(LinkPreviewSettingsWrite::MarkBootstrapped)
            .await
    }

    pub(crate) async fn mark_link_preview_snapshot_pending(&self) -> Result<(), StoreError> {
        self.persist_link_preview_settings(LinkPreviewSettingsWrite::MarkSnapshotPending)
            .await
    }

    pub async fn read_chat_labels(
        &self,
    ) -> Result<wacore::types::labels::ChatLabelsView, StoreError> {
        self.backend.read_chat_labels().await
    }

    pub async fn read_all_chat_labels(
        &self,
    ) -> Result<wacore::types::labels::ChatLabelsView, StoreError> {
        self.backend.read_all_chat_labels().await
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl AppStateMutationPersistence for PersistenceManager {
    async fn persist_status_privacy(&self, action: &StatusPrivacyAction) -> Result<(), StoreError> {
        self.persist_status_privacy(action, std::sync::Weak::new())
            .await
    }

    async fn persist_link_previews_disabled(
        &self,
        disabled: bool,
        at_ms: i64,
    ) -> Result<(), StoreError> {
        self.persist_link_previews_disabled(disabled, at_ms).await
    }

    async fn persist_primary_link_preview_flags(
        &self,
        link_preview: bool,
        hq_thumbnail: bool,
        at_ms: i64,
    ) -> Result<(), StoreError> {
        self.persist_primary_link_preview_flags(link_preview, hq_thumbnail, at_ms)
            .await
    }
}

impl PersistenceManager {
    pub async fn get_sender_key_devices(
        &self,
        group_jid: &str,
    ) -> Result<Vec<(String, bool)>, StoreError> {
        self.backend.get_sender_key_devices(group_jid).await
    }

    pub async fn set_sender_key_status(
        &self,
        group_jid: &str,
        entries: &[(&str, bool)],
    ) -> Result<(), StoreError> {
        #[cfg(test)]
        if self
            .fail_sender_key_device_status_writes
            .load(Ordering::Acquire)
        {
            return Err(StoreError::Io(std::io::Error::other(
                "injected sender-key tracker status-write failure",
            )));
        }
        self.backend.set_sender_key_status(group_jid, entries).await
    }

    pub async fn clear_sender_key_devices(&self, group_jid: &str) -> Result<(), StoreError> {
        #[cfg(test)]
        if self.fail_sender_key_device_clears.load(Ordering::Acquire) {
            return Err(StoreError::Io(std::io::Error::other(
                "injected sender-key tracker clear failure",
            )));
        }
        self.backend.clear_sender_key_devices(group_jid).await
    }

    #[cfg(test)]
    pub(crate) fn fail_sender_key_device_clears_for_tests(&self, fail: bool) {
        self.fail_sender_key_device_clears
            .store(fail, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn fail_sender_key_device_status_writes_for_tests(&self, fail: bool) {
        self.fail_sender_key_device_status_writes
            .store(fail, Ordering::Release);
    }

    pub async fn delete_sender_key_device_rows(
        &self,
        device_jids: &[&str],
    ) -> Result<(), StoreError> {
        self.backend
            .delete_sender_key_device_rows(device_jids)
            .await
    }
}

#[cfg(test)]
mod restore_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_impl::TokioRuntime;
    use wacore::store::traits::DeviceStore;
    use wacore::time::Instant;

    fn pending_snapshot_save(
        future: wacore::runtime::BoxFuture<'static, Result<(), StoreError>>,
    ) -> PendingDeviceSave {
        PendingDeviceSave::Snapshot(retained_write(future))
    }

    #[test]
    fn only_the_clean_state_can_skip_a_device_save() {
        use DeviceSaveState::{Clean, Dirty, SaveInFlight};
        for state in [Clean, Dirty, SaveInFlight] {
            assert!(DeviceSaveState::from_u8(state as u8) == state);
        }
        for byte in 3..=u8::MAX {
            assert!(DeviceSaveState::from_u8(byte) == Dirty);
        }
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn companion_installation_cannot_be_rebound_by_a_device_command() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let (session, keys) = crate::MobileCompanionSession::synthetic_fixture();
        session.provision(backend.clone(), keys).await.unwrap();
        let manager = PersistenceManager::new(backend.clone()).await.unwrap();
        let before = manager.get_device_snapshot();
        let mut changed = before.mobile_session.as_deref().unwrap().clone();
        changed.companion_installation = Some(crate::CompanionInstallationId::from_bytes([9; 32]));
        assert!(
            manager
                .try_process_command(DeviceCommand::SetMobileSessionBinding(changed))
                .await
                .is_err()
        );
        assert!(Arc::ptr_eq(&before, &manager.get_device_snapshot()));
        manager.flush().await.unwrap();
        assert_eq!(
            backend.load().await.unwrap().unwrap().mobile_session,
            before.mobile_session
        );
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn pairing_publication_already_blocks_same_generation_bootstrap_completion() {
        use crate::Client;
        use std::sync::Weak;
        use std::task::{Context, Wake, Waker};

        struct PublicationProbe {
            client: Weak<Client>,
            generation: u64,
            observed: AtomicBool,
            completion_admitted: AtomicBool,
        }
        impl Wake for PublicationProbe {
            fn wake(self: Arc<Self>) {
                self.wake_by_ref();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                let client = self.client.upgrade().unwrap();
                assert!(
                    client
                        .persistence_manager
                        .get_device_snapshot()
                        .account
                        .is_some()
                );
                self.completion_admitted.store(
                    client
                        .needs_initial_full_sync
                        .settle(self.generation, false),
                    Ordering::SeqCst,
                );
                self.observed.store(true, Ordering::SeqCst);
            }
        }

        let client = crate::pair::native_pair_test_client().await;
        let probe = Arc::new(PublicationProbe {
            client: Arc::downgrade(&client),
            generation: client.connection_generation.load(Ordering::SeqCst),
            observed: AtomicBool::new(false),
            completion_admitted: AtomicBool::new(true),
        });
        let waker = Waker::from(probe.clone());
        let mut listener = std::pin::pin!(client.persistence_manager.save_notify.listen());
        assert!(
            listener
                .as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
        let iq = crate::pair::signed_pair_success(&client);
        assert!(crate::pair::handle_iq(&client, &iq.as_node_ref()).await);
        assert!(probe.observed.load(Ordering::SeqCst));
        assert!(!probe.completion_admitted.load(Ordering::SeqCst));
        assert!(client.needs_initial_full_sync.is_armed());
        assert!(
            !client
                .persistence_manager
                .get_device_snapshot()
                .mobile_session
                .as_ref()
                .unwrap()
                .companion_bootstrap_complete
        );
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn conditional_primary_publication_rechecks_after_waiting_for_the_device_lock() {
        use std::sync::atomic::AtomicUsize;
        let (client, _) = crate::test_utils::create_primary_iq_test_client_with_backend(
            crate::test_utils::primary_test_backend(),
        )
        .await;
        let manager = &client.persistence_manager;
        manager.flush().await.unwrap();
        let binding = manager
            .get_device_snapshot()
            .mobile_session
            .as_deref()
            .unwrap()
            .clone();
        let current = Arc::new(AtomicBool::new(true));
        let checks = Arc::new(AtomicUsize::new(0));
        let mut held =
            Box::pin(manager.modify_device_async(|_| Box::pin(std::future::pending::<()>())));
        assert!(futures::poll!(held.as_mut()).is_pending());
        let mut update = Box::pin(manager.update_mobile_primary_state_if(
            binding,
            crate::MobilePrimaryState::from_vec(vec![1]),
            {
                let current = current.clone();
                let checks = checks.clone();
                move || {
                    checks.fetch_add(1, Ordering::SeqCst);
                    current.load(Ordering::SeqCst)
                }
            },
        ));
        assert!(futures::poll!(update.as_mut()).is_pending());
        assert_eq!(checks.load(Ordering::SeqCst), 0);
        current.store(false, Ordering::SeqCst);
        drop(held);
        let before = manager.get_device_snapshot();
        assert!(update.await.is_err());
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert!(Arc::ptr_eq(&before, &manager.get_device_snapshot()));
        assert!(
            before
                .mobile_session
                .as_ref()
                .unwrap()
                .primary_state
                .is_none()
        );
    }

    #[tokio::test]
    async fn concurrent_settings_writes_keep_both_fields_and_newer_preference() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let manager = Arc::new(PersistenceManager::new(backend.clone()).await.unwrap());

        // The preference writer parks inside its backend save while the
        // flags writer attempts its own write. Serialization must make
        // the flags writer merge into the published preference record
        // instead of overwriting it with a stale whole record.
        let gate = Arc::new(wacore::store::in_memory::LinkPreviewSettingsSaveGate {
            entered: Event::new(),
            release: Event::new(),
        });
        backend.park_link_preview_settings_save(Arc::clone(&gate));
        let entered = gate.entered.listen();
        let preference_writer = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.persist_link_previews_disabled(true, 200).await })
        };
        let flags_writer = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                manager
                    .persist_primary_link_preview_flags(true, false, 100)
                    .await
            })
        };
        entered.await;
        gate.release.notify(1);
        preference_writer.await.unwrap().unwrap();
        flags_writer.await.unwrap().unwrap();
        let snapshot = manager
            .link_preview_settings_snapshot()
            .expect("settings stored");
        assert_eq!(snapshot.disabled, Some(true));
        assert_eq!(snapshot.disabled_at_ms, 200);
        assert_eq!(snapshot.primary_link_preview_support(), Some((true, false)));
        let reloaded = backend
            .load_link_preview_settings()
            .await
            .unwrap()
            .expect("settings stored");
        assert_eq!(reloaded, *snapshot);

        // Two preference writes racing at different timestamps: the
        // newer one wins after reload, whichever acquires the writer
        // lock first, and the flags from the first round survive.
        let gate = Arc::new(wacore::store::in_memory::LinkPreviewSettingsSaveGate {
            entered: Event::new(),
            release: Event::new(),
        });
        backend.park_link_preview_settings_save(Arc::clone(&gate));
        let entered = gate.entered.listen();
        let older_writer = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.persist_link_previews_disabled(false, 100).await })
        };
        let newer_writer = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.persist_link_previews_disabled(true, 300).await })
        };
        entered.await;
        gate.release.notify(1);
        older_writer.await.unwrap().unwrap();
        newer_writer.await.unwrap().unwrap();
        let reloaded = backend
            .load_link_preview_settings()
            .await
            .unwrap()
            .expect("settings stored");
        assert_eq!(reloaded.disabled, Some(true));
        assert_eq!(reloaded.disabled_at_ms, 300);
        assert_eq!(reloaded.primary_link_preview_support(), Some((true, false)));
    }

    #[tokio::test]
    async fn cancelled_settings_save_keeps_stored_preference_for_the_next_writer() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let manager = Arc::new(PersistenceManager::new(backend.clone()).await.unwrap());
        let gate = Arc::new(wacore::store::in_memory::LinkPreviewSettingsSaveGate {
            entered: Event::new(),
            release: Event::new(),
        });
        backend.park_link_preview_settings_save(Arc::clone(&gate));
        let entered = gate.entered.listen();
        let preference_writer = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.persist_link_previews_disabled(true, 200).await })
        };
        entered.await;
        preference_writer.abort();
        assert!(
            preference_writer.await.unwrap_err().is_cancelled(),
            "the preference writer was cancelled inside its save, after the storage write"
        );
        assert_eq!(
            manager
                .link_preview_settings_snapshot()
                .and_then(|settings| settings.disabled),
            None,
            "publication never ran, so the getter still reports the old state"
        );
        gate.release.notify(1);
        manager
            .persist_primary_link_preview_flags(true, false, 100)
            .await
            .unwrap();
        let snapshot = manager
            .link_preview_settings_snapshot()
            .expect("settings stored");
        assert_eq!(snapshot.disabled, Some(true));
        assert_eq!(snapshot.disabled_at_ms, 200);
        assert_eq!(snapshot.primary_link_preview_support(), Some((true, false)));
        let reloaded = backend
            .load_link_preview_settings()
            .await
            .unwrap()
            .expect("settings stored");
        assert_eq!(reloaded, *snapshot);
    }

    #[tokio::test]
    async fn cancelled_reload_keeps_the_uncertain_mark_for_the_next_writer() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let manager = Arc::new(PersistenceManager::new(backend.clone()).await.unwrap());
        manager
            .persist_link_previews_disabled(true, 200)
            .await
            .unwrap();

        // Simulate the state a cancelled save leaves behind: storage
        // holds the preference, the snapshot does not, and the mark is
        // set. The next writer must reload before merging, and
        // cancelling that reload must not clear the mark.
        *manager
            .link_preview_settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        manager.link_preview_settings_write.lock().await.uncertain = true;
        let gate = Arc::new(wacore::store::in_memory::LinkPreviewSettingsSaveGate {
            entered: Event::new(),
            release: Event::new(),
        });
        backend.park_link_preview_settings_load(Arc::clone(&gate));
        let entered = gate.entered.listen();
        let reload_writer = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                manager
                    .persist_primary_link_preview_flags(true, false, 100)
                    .await
            })
        };
        entered.await;
        reload_writer.abort();
        assert!(
            reload_writer.await.unwrap_err().is_cancelled(),
            "the reload was cancelled while parked in storage"
        );
        assert!(
            manager.link_preview_settings_write.lock().await.uncertain,
            "a cancelled reload keeps the mark set for the next writer"
        );
        gate.release.notify(1);
        manager
            .persist_primary_link_preview_flags(true, false, 100)
            .await
            .unwrap();
        let snapshot = manager
            .link_preview_settings_snapshot()
            .expect("settings stored");
        assert_eq!(snapshot.disabled, Some(true));
        assert_eq!(snapshot.disabled_at_ms, 200);
        assert_eq!(snapshot.primary_link_preview_support(), Some((true, false)));
    }

    /// Publication parks on the device lock. Retiring the generation
    /// during that wait must stop the publish when the lock frees,
    /// because the predicate runs on the locked device, not before it.
    #[tokio::test]
    async fn publication_rechecks_generation_after_waiting_for_the_device_lock() {
        let manager = Arc::new(
            PersistenceManager::new(Arc::new(wacore::store::InMemoryBackend::new()))
                .await
                .unwrap(),
        );
        let generation = Arc::new(AtomicU64::new(0));
        let ticket = manager.begin_read_receipts_fetch(0, &generation);

        let device_guard = manager.device.write().await;
        let mut publish = Box::pin(manager.publish_read_receipts(ticket, &generation, true, None));
        assert!(futures::poll!(publish.as_mut()).is_pending());

        generation.store(1, Ordering::SeqCst);
        drop(device_guard);
        let before = manager.get_device_snapshot();

        publish.await;

        assert!(!manager.get_device_snapshot().read_receipts_disabled);
        assert!(Arc::ptr_eq(&before, &manager.get_device_snapshot()));
    }

    #[tokio::test]
    async fn shared_default_props_detach_before_snapshot_publication() {
        let first = PersistenceManager::new(Arc::new(wacore::store::InMemoryBackend::new()))
            .await
            .unwrap();
        let second = PersistenceManager::new(Arc::new(wacore::store::InMemoryBackend::new()))
            .await
            .unwrap();
        let before = first.get_device_snapshot();
        let other = second.get_device_snapshot();
        assert!(Arc::ptr_eq(&before.device_props, &other.device_props));
        first
            .process_command(DeviceCommand::SetDeviceProps(
                wacore::store::DevicePropsOverride::new().with_os("synthetic override"),
            ))
            .await;
        let after = first.get_device_snapshot();
        assert!(!Arc::ptr_eq(&before, &after));
        assert!(!Arc::ptr_eq(&before.device_props, &after.device_props));
        assert_eq!(after.device_props.os.as_deref(), Some("synthetic override"));
        assert_eq!(before.device_props.os.as_deref(), Some("rust"));
        assert_eq!(
            second.get_device_snapshot().device_props.os.as_deref(),
            Some("rust")
        );
    }

    #[tokio::test]
    async fn account_revision_advances_only_on_identity_change() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let device = Device::new(backend.clone());
        let pm = PersistenceManager::with_device(backend, device);
        let revision = |pm: &PersistenceManager| pm.get_device_snapshot_and_account_revision().1;
        assert_eq!(revision(&pm), 0);

        let account_a = wacore_binary::Jid::pn("12025550121");
        let account_b = wacore_binary::Jid::pn("12025550122");
        pm.process_command(DeviceCommand::SetId(Some(account_a.clone())))
            .await;
        assert_eq!(revision(&pm), 1, "first identity binds");

        pm.process_command(DeviceCommand::SetPushName("synthetic".into()))
            .await;
        assert_eq!(revision(&pm), 1, "ordinary state change keeps revision");

        pm.process_command(DeviceCommand::SetId(Some(account_a.clone())))
            .await;
        assert_eq!(revision(&pm), 1, "same-account rewrite keeps revision");

        pm.process_command(DeviceCommand::SetId(Some(account_b.clone())))
            .await;
        assert_eq!(revision(&pm), 2, "account change advances");

        pm.process_command(DeviceCommand::SetId(Some(account_a.clone())))
            .await;
        assert_eq!(
            revision(&pm),
            3,
            "returning to A advances again instead of reusing the first A revision"
        );
    }

    #[tokio::test]
    async fn account_revision_ignores_device_only_identity_change() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let device = Device::new(backend.clone());
        let pm = PersistenceManager::with_device(backend, device);
        let revision = |pm: &PersistenceManager| pm.get_device_snapshot_and_account_revision().1;

        let pn = wacore_binary::Jid::pn("12025550131");
        pm.process_command(DeviceCommand::SetId(Some(pn.clone())))
            .await;
        assert_eq!(revision(&pm), 1);

        // Same bare account, different device id. The bound account
        // identity is the non-AD form, so this is not an account change
        // and must not retire work claimed under it.
        pm.process_command(DeviceCommand::SetId(Some(pn.with_device(5))))
            .await;
        assert_eq!(revision(&pm), 1, "device-only PN change keeps the revision");

        let lid = wacore_binary::Jid::lid("100000000000131");
        pm.process_command(DeviceCommand::SetLid(Some(lid.clone())))
            .await;
        assert_eq!(
            revision(&pm),
            1,
            "learning the LID under a known PN keeps the effective identity"
        );

        pm.process_command(DeviceCommand::SetLid(Some(lid.with_device(3))))
            .await;
        assert_eq!(
            revision(&pm),
            1,
            "device-only LID change keeps the revision"
        );

        let other_pn = wacore_binary::Jid::pn("12025550132");
        pm.process_command(DeviceCommand::SetId(Some(other_pn)))
            .await;
        assert_eq!(revision(&pm), 2, "a different bare PN advances");
    }

    /// The anchor-reuse stamp for DM lock expansion: it must advance when
    /// either bare paired address changes, including learning the own LID
    /// under a known PN, where the account revision deliberately stays put.
    #[tokio::test]
    async fn cleanup_pair_revision_advances_on_either_paired_address_change() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let device = Device::new(backend.clone());
        let pm = PersistenceManager::with_device(backend, device);
        let cleanup = |pm: &PersistenceManager| pm.cleanup_pair_revision();

        let pn = wacore_binary::Jid::pn("12025550151");
        pm.process_command(DeviceCommand::SetId(Some(pn.clone())))
            .await;
        let after_pn = cleanup(&pm);
        assert!(after_pn > 0, "binding the PN advances the pair revision");

        pm.process_command(DeviceCommand::SetPushName("synthetic".into()))
            .await;
        assert_eq!(cleanup(&pm), after_pn, "ordinary state keeps the revision");

        let lid = wacore_binary::Jid::lid("100000000000151");
        pm.process_command(DeviceCommand::SetLid(Some(lid.clone())))
            .await;
        let after_lid = cleanup(&pm);
        assert!(
            after_lid > after_pn,
            "learning the LID under a known PN advances the pair revision"
        );

        pm.process_command(DeviceCommand::SetLid(Some(lid.with_device(3))))
            .await;
        assert_eq!(
            cleanup(&pm),
            after_lid,
            "device-only LID change keeps the pair revision"
        );

        pm.process_command(DeviceCommand::SetLid(Some(wacore_binary::Jid::lid(
            "100000000000152",
        ))))
        .await;
        assert!(
            cleanup(&pm) > after_lid,
            "a different bare LID advances the pair revision"
        );
    }

    #[tokio::test]
    async fn account_revision_tracks_effective_identity_switches() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let device = Device::new(backend.clone());
        let pm = PersistenceManager::with_device(backend, device);
        let revision = |pm: &PersistenceManager| pm.get_device_snapshot_and_account_revision().1;

        let lid_a = wacore_binary::Jid::lid("100000000000141");
        let lid_b = wacore_binary::Jid::lid("100000000000142");
        pm.process_command(DeviceCommand::SetLid(Some(lid_a.clone())))
            .await;
        assert_eq!(revision(&pm), 1, "first LID-only identity binds");

        pm.process_command(DeviceCommand::SetLid(Some(lid_a.with_device(4))))
            .await;
        assert_eq!(
            revision(&pm),
            1,
            "device-only LID change under a LID-only account keeps the revision"
        );

        pm.process_command(DeviceCommand::SetLid(Some(lid_b.clone())))
            .await;
        assert_eq!(revision(&pm), 2, "LID-only switch advances");

        let pn = wacore_binary::Jid::pn("12025550141");
        pm.process_command(DeviceCommand::SetId(Some(pn.clone())))
            .await;
        assert_eq!(
            revision(&pm),
            3,
            "PN arrival switches the effective identity"
        );

        pm.process_command(DeviceCommand::SetLid(Some(lid_a.clone())))
            .await;
        assert_eq!(
            revision(&pm),
            3,
            "learning a different LID under a known PN keeps the effective identity"
        );

        pm.process_command(DeviceCommand::SetId(None)).await;
        assert_eq!(
            revision(&pm),
            4,
            "clearing the PN falls back to the LID as the effective identity"
        );
    }

    #[tokio::test]
    async fn adv_review_round4_ownership_fence_keeps_pending_save_and_allows_unrelated_commands() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let device = Device::new(backend.clone());
        let pm = PersistenceManager::with_device(backend, device);
        let mut certificate = waproto::whatsapp::ADVSignedDeviceIdentity::default();
        certificate.account_signature_key = Some(vec![7; 32]);
        pm.process_command(DeviceCommand::SetAccount(Some(certificate)))
            .await;
        let resumed = Arc::new(AtomicBool::new(false));
        let flag = resumed.clone();
        *pm.pending_save.lock().await = Some(pending_snapshot_save(Box::pin(async move {
            flag.store(true, Ordering::Release);
            Ok(())
        })));
        let owner = pm.lock_device_ownership().await;
        let phone = wacore_binary::Jid::pn("12025550107");
        let mut paired = Box::pin(pm.process_command(DeviceCommand::SetId(Some(phone.clone()))));
        assert!(futures::poll!(paired.as_mut()).is_pending());
        let mut account = Box::pin(pm.process_command(DeviceCommand::SetAccount(None)));
        assert!(futures::poll!(account.as_mut()).is_pending());
        pm.try_process_command_at(
            DeviceCommand::SetPreKeyWatermarks {
                next_pre_key_id: 17,
                first_unupload_pre_key_id: 11,
            },
            42,
        )
        .await
        .unwrap();
        pm.process_command(DeviceCommand::SetPushName("synthetic".into()))
            .await;
        assert_eq!(pm.get_device_snapshot().next_pre_key_id, 17);
        assert!(pm.get_device_snapshot().pn.is_none());
        assert_eq!(
            pm.get_device_snapshot()
                .account
                .as_ref()
                .unwrap()
                .account_signature_key
                .as_deref(),
            Some([7; 32].as_slice())
        );
        assert!(!resumed.load(Ordering::Acquire));
        drop(owner);
        paired.await;
        account.await;
        assert_eq!(pm.get_device_snapshot().pn, Some(phone));
        assert!(pm.get_device_snapshot().account.is_none());
        pm.flush().await.unwrap();
        assert!(resumed.load(Ordering::Acquire));
        assert!(pm.pending_save.lock().await.is_none());
    }

    #[tokio::test]
    async fn account_revision_advances_on_account_replacement_not_unrelated_updates() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let pm = PersistenceManager::with_device(backend.clone(), Device::new(backend));
        pm.process_command(DeviceCommand::SetId(Some(wacore_binary::Jid::pn(
            "12025550107",
        ))))
        .await;
        pm.process_command(DeviceCommand::SetLid(Some(wacore_binary::Jid::lid(
            "100000000000107",
        ))))
        .await;
        let certificate = |key: u8| {
            let mut certificate = waproto::whatsapp::ADVSignedDeviceIdentity::default();
            certificate.account_signature_key = Some(vec![key; 32]);
            certificate
        };
        pm.process_command(DeviceCommand::SetAccount(Some(certificate(7))))
            .await;
        let revision = pm.get_device_snapshot_and_account_revision().1;

        pm.process_command(DeviceCommand::SetPushName("synthetic".into()))
            .await;
        assert_eq!(
            pm.get_device_snapshot_and_account_revision().1,
            revision,
            "unrelated snapshot updates stay outside the revision boundary"
        );

        // Same PN/LID, replaced signed account material: scopes captured
        // against the old account must retire.
        pm.process_command(DeviceCommand::SetAccount(Some(certificate(9))))
            .await;
        assert_eq!(
            pm.get_device_snapshot_and_account_revision().1,
            revision + 1
        );

        // A re-set is a replacement event even with identical bytes:
        // scopes captured against the previous allocation retire.
        pm.process_command(DeviceCommand::SetAccount(Some(certificate(9))))
            .await;
        assert_eq!(
            pm.get_device_snapshot_and_account_revision().1,
            revision + 2
        );

        pm.process_command(DeviceCommand::SetAccount(None)).await;
        assert_eq!(
            pm.get_device_snapshot_and_account_revision().1,
            revision + 3
        );
    }

    #[tokio::test]
    async fn clean_flush_does_not_wait_for_device_ownership_but_dirty_flush_does() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::with_device(
            backend.clone(),
            Device::new(backend),
        ));
        pm.process_command(DeviceCommand::SetId(Some(wacore_binary::Jid::pn(
            "12025550107",
        ))))
        .await;
        pm.flush().await.unwrap();
        assert!(!pm.is_dirty());

        // Admitted repair work holds ownership across its storage I/O.
        // A clean terminal flush must not wait behind it.
        let owner = pm.lock_device_ownership().await;
        tokio::time::timeout(Duration::from_secs(5), pm.flush())
            .await
            .expect("clean flush must not wait for device ownership")
            .unwrap();

        // Dirty state still earns the wait, and the flush saves once
        // ownership is released.
        pm.process_command(DeviceCommand::SetPushName("synthetic".into()))
            .await;
        assert!(pm.is_dirty());
        let flushing = {
            let pm = Arc::clone(&pm);
            tokio::spawn(async move { pm.flush().await })
        };
        tokio::task::yield_now().await;
        assert!(
            !flushing.is_finished(),
            "dirty flush must wait for device ownership"
        );
        drop(owner);
        flushing.await.unwrap().unwrap();
        assert!(!pm.is_dirty());

        // Second cycle: clean again under a fresh ownership hold.
        let owner = pm.lock_device_ownership().await;
        tokio::time::timeout(Duration::from_secs(5), pm.flush())
            .await
            .expect("clean flush must not wait for device ownership")
            .unwrap();
        drop(owner);
    }

    // Multi-thread: the publisher blocks an OS thread on the std
    // snapshot write lock while the test holds the read guard, so a
    // current-thread runtime would deadlock the test itself.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn published_snapshot_guard_blocks_paired_publication_until_dropped() {
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::with_device(
            backend.clone(),
            Device::new(backend),
        ));
        let guard = pm.lock_published_snapshot();
        assert!(guard.device().pn.is_none());
        let revision = guard.account_revision();
        // The guard retains the snapshot read lock: a writer cannot
        // acquire it until the guard drops. This is the boundary the
        // publisher below must cross.
        assert!(
            pm.device_snapshot.try_write().is_err(),
            "snapshot guard must retain the read lock"
        );
        let publishing = {
            let pm = Arc::clone(&pm);
            tokio::spawn(async move {
                pm.process_command(DeviceCommand::SetId(Some(wacore_binary::Jid::pn(
                    "12025550107",
                ))))
                .await
            })
        };
        // Give the publisher every chance to reach the write lock;
        // it cannot finish while the guard holds the read lock.
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert!(
            !publishing.is_finished(),
            "paired publication must wait for the snapshot guard"
        );
        assert!(
            pm.device_snapshot.try_write().is_err(),
            "snapshot guard must still retain the read lock"
        );
        drop(guard);
        publishing.await.unwrap();
        let (snapshot, next_revision) = pm.get_device_snapshot_and_account_revision();
        assert_eq!(snapshot.pn, Some(wacore_binary::Jid::pn("12025550107")));
        assert_eq!(next_revision, revision + 1);
    }

    #[tokio::test]
    async fn mobile_commands_reject_invalid_updates_before_publication() {
        use wacore::store::{MobileSessionBinding, StoredMobilePlatform};

        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let mut device = wacore::store::Device::new();
        let binding = MobileSessionBinding::new(
            wacore::types::byte_roles::EnvironmentHash::from_bytes([1; 32]),
            device.mobile_identity_hash(),
            StoredMobilePlatform::Android,
            wacore::types::byte_roles::MobileRegistrationContext::from_vec(vec![3]),
            None,
        )
        .unwrap();
        wacore::store::commands::apply_command_to_device(
            &mut device,
            DeviceCommand::SetMobileSessionBinding(binding.clone()),
        );
        let pm = PersistenceManager::initialize_mobile(backend.clone(), device)
            .await
            .unwrap();
        let before = pm.get_device_snapshot();
        let mut mismatch = binding.clone();
        mismatch.identity_hash.as_mut_bytes()[0] ^= 1;
        assert!(
            pm.try_process_command(DeviceCommand::SetMobileSessionBinding(mismatch.clone()))
                .await
                .is_err()
        );
        let mut foreign_environment = binding.clone();
        foreign_environment.environment_hash.as_mut_bytes()[0] ^= 1;
        assert!(
            pm.try_process_command(DeviceCommand::SetMobileSessionBinding(foreign_environment))
                .await
                .is_err()
        );
        assert!(
            pm.try_process_command_at(
                DeviceCommand::CompleteMobileRegistration {
                    binding: binding.clone(),
                    pn: "15551234567:1@s.whatsapp.net".parse().unwrap(),
                    lid: None,
                },
                42,
            )
            .await
            .is_err()
        );
        assert!(
            pm.try_process_command(DeviceCommand::CompleteMobileRegistration {
                binding: binding.clone(),
                pn: "15551234567@s.whatsapp.net".parse().unwrap(),
                lid: Some("100000000000001:1@lid".parse().unwrap()),
            })
            .await
            .is_err()
        );
        pm.process_command(DeviceCommand::SetMobileSessionBinding(mismatch))
            .await;
        assert!(Arc::ptr_eq(&before, &pm.get_device_snapshot()));
        assert!(!pm.is_dirty());
        pm.flush().await.unwrap();
        assert_eq!(
            backend.load().await.unwrap().unwrap().mobile_session,
            before.mobile_session
        );

        let mut next = binding;
        next.registration_checkpoint = Some(crate::MobileRegistrationCheckpoint::from_vec(vec![4]));
        pm.try_process_command_at(DeviceCommand::SetMobileSessionBinding(next.clone()), 42)
            .await
            .unwrap();
        let pn: wacore_binary::Jid = "15551234567@s.whatsapp.net".parse().unwrap();
        pm.try_process_command(DeviceCommand::CompleteMobileRegistration {
            binding: next.clone(),
            pn: pn.clone(),
            lid: None,
        })
        .await
        .unwrap();
        pm.flush().await.unwrap();
        let stored = backend.load().await.unwrap().unwrap();
        assert_eq!(stored.mobile_session.as_deref(), Some(&next));
        assert_eq!(stored.pn, Some(pn));
    }

    #[tokio::test]
    async fn registered_mobile_import_is_one_durable_fresh_identity() {
        use wacore::store::{MobileDeviceKeys, MobileSessionBinding, StoredMobilePlatform};
        let source = wacore::store::Device::new();
        let keys = MobileDeviceKeys {
            registration_id: source.registration_id,
            noise_key: source.noise_key.clone(),
            identity_key: source.identity_key.clone(),
            signed_pre_key: source.signed_pre_key.clone(),
            signed_pre_key_id: source.signed_pre_key_id,
            signed_pre_key_signature: source.signed_pre_key_signature,
            adv_secret_key: source.adv_secret_key,
        };
        let binding = MobileSessionBinding::new(
            wacore::types::byte_roles::EnvironmentHash::from_bytes([1; 32]),
            source.mobile_identity_hash(),
            StoredMobilePlatform::Android,
            wacore::types::byte_roles::MobileRegistrationContext::from_vec(vec![3]),
            None,
        )
        .unwrap();
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let pn: wacore_binary::Jid = "15551234567@s.whatsapp.net".parse().unwrap();
        let lid: wacore_binary::Jid = "100000000000001@lid".parse().unwrap();
        let pm = PersistenceManager::initialize_registered_mobile(
            backend.clone(),
            keys.clone(),
            binding.clone(),
            pn.clone(),
            Some(lid.clone()),
        )
        .await
        .unwrap();
        assert_eq!(pm.get_device_snapshot().pn, Some(pn.clone()));
        let stored = backend.load().await.unwrap().unwrap();
        assert_eq!(stored.pn, Some(pn.clone()));
        assert_eq!(stored.lid, Some(lid));
        assert_eq!(stored.mobile_session.as_deref(), Some(&binding));
        assert!(
            PersistenceManager::initialize_registered_mobile(
                backend.clone(),
                keys.clone(),
                binding.clone(),
                pn.clone(),
                None
            )
            .await
            .is_err()
        );
        let invalid = Arc::new(wacore::store::InMemoryBackend::new());
        let zero = "0@s.whatsapp.net".parse().unwrap();
        assert!(
            PersistenceManager::initialize_registered_mobile(
                invalid.clone(),
                keys,
                binding,
                zero,
                None
            )
            .await
            .is_err()
        );
        assert!(!invalid.exists().await.unwrap());
    }

    #[tokio::test]
    async fn mobile_initialization_checkpoint_cas_and_final_identity_are_durable() {
        use wacore::store::{MobileSessionBinding, StoredMobilePlatform};
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let mut device = wacore::store::Device::new();
        let binding = MobileSessionBinding::new(
            wacore::types::byte_roles::EnvironmentHash::from_bytes([1; 32]),
            device.mobile_identity_hash(),
            StoredMobilePlatform::Android,
            wacore::types::byte_roles::MobileRegistrationContext::from_vec(vec![9]),
            Some(wacore::types::byte_roles::MobileRegistrationCheckpoint::from_vec(vec![1])),
        )
        .unwrap();
        wacore::store::commands::apply_command_to_device(
            &mut device,
            DeviceCommand::SetMobileSessionBinding(binding.clone()),
        );
        let pm = PersistenceManager::initialize_mobile(backend.clone(), device.clone())
            .await
            .unwrap();
        assert!(
            PersistenceManager::initialize_mobile(backend.clone(), device)
                .await
                .is_err()
        );
        assert!(
            pm.update_mobile_primary_state(
                binding.clone(),
                crate::MobilePrimaryState::from_vec(vec![1])
            )
            .await
            .is_err()
        );
        let mut next = binding.clone();
        next.registration_checkpoint = Some(crate::MobileRegistrationCheckpoint::from_vec(vec![2]));
        pm.update_mobile_registration(binding.clone(), next.clone(), None)
            .await
            .unwrap();
        assert_eq!(
            backend.load().await.unwrap().unwrap().mobile_session,
            Some(Arc::new(next.clone()))
        );
        assert!(
            pm.update_mobile_registration(binding.clone(), next.clone(), None)
                .await
                .is_err()
        );
        let invalid = "120363000000000000@g.us".parse().unwrap();
        assert!(
            pm.update_mobile_registration(next.clone(), next.clone(), Some((invalid, None)))
                .await
                .is_err()
        );
        let pn = "15551234567@s.whatsapp.net".parse().unwrap();
        let mut finished = next.clone();
        finished.registration_checkpoint = None;
        pm.update_mobile_registration(next.clone(), finished.clone(), Some((pn, None)))
            .await
            .unwrap();
        let stored = backend.load().await.unwrap().unwrap();
        assert!(stored.pn.is_some());
        assert_eq!(stored.mobile_session, Some(Arc::new(finished.clone())));
        pm.update_mobile_primary_state(
            finished.clone(),
            crate::MobilePrimaryState::from_vec(vec![7]),
        )
        .await
        .unwrap();
        assert!(
            pm.update_mobile_primary_state(
                finished.clone(),
                crate::MobilePrimaryState::from_vec(vec![8])
            )
            .await
            .is_err()
        );
        let updated = backend
            .load()
            .await
            .unwrap()
            .unwrap()
            .mobile_session
            .unwrap();
        assert_eq!(
            updated.primary_state,
            Some(crate::MobilePrimaryState::from_vec(vec![7]))
        );
        assert_eq!(updated.registration_context, finished.registration_context);
        #[cfg(feature = "mobile-core")]
        {
            let guard = pm.mobile_primary_operation_guard().await;
            let mut concurrent = Box::pin(pm.mobile_primary_operation_guard());
            assert!(futures::poll!(concurrent.as_mut()).is_pending());
            // Device persistence does not depend on the operation guard.
            pm.flush().await.unwrap();
            drop(guard);
            drop(concurrent.await);
        }
        use wacore::store::traits::{AppStateSyncKey, AppSyncStore};
        let mut fingerprint = waproto::whatsapp::message::AppStateSyncKeyFingerprint::default();
        fingerprint.raw_id = Some(1);
        fingerprint.current_index = Some(0);
        fingerprint.device_indexes = vec![0];
        let fingerprint = waproto::codec::app_state_sync_key_fingerprint_to_vec(&fingerprint);
        let first = AppStateSyncKey {
            key_data: crate::AppStateKeyData::from_vec(vec![1; 32]),
            fingerprint: crate::AppStateKeyFingerprint::from_vec(fingerprint.clone()),
            timestamp: 1,
        };
        let second = AppStateSyncKey {
            key_data: crate::AppStateKeyData::from_vec(vec![2; 32]),
            fingerprint: crate::AppStateKeyFingerprint::from_vec(fingerprint),
            timestamp: 2,
        };
        let (left, right) = futures::join!(
            pm.initialize_mobile_app_state_key(crate::AppStateKeyId::from_vec(vec![1; 6]), first),
            pm.initialize_mobile_app_state_key(crate::AppStateKeyId::from_vec(vec![2; 6]), second)
        );
        assert_eq!(left.unwrap(), right.unwrap());
        let present = usize::from(
            backend
                .get_sync_key(&crate::AppStateKeyId::from_vec(vec![1; 6]))
                .await
                .unwrap()
                .is_some(),
        ) + usize::from(
            backend
                .get_sync_key(&crate::AppStateKeyId::from_vec(vec![2; 6]))
                .await
                .unwrap()
                .is_some(),
        );
        assert_eq!(
            present, 1,
            "concurrent initializers must preserve one usable key"
        );

        assert!(
            pm.update_mobile_registration(next.clone(), next, None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn panicking_modifiers_publish_and_persist_partial_changes() {
        for asynchronous in [false, true] {
            let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
            let pm = Arc::new(PersistenceManager::new(backend.clone()).await.unwrap());
            let before = pm.get_device_snapshot();
            let mut notified = std::pin::pin!(pm.save_notify.listen());
            assert!(futures::poll!(notified.as_mut()).is_pending());
            let modifying = pm.clone();
            let task = tokio::spawn(async move {
                if asynchronous {
                    modifying
                        .modify_device_async(|device| {
                            Box::pin(async move {
                                device.push_name = "partial".into();
                                tokio::task::yield_now().await;
                                panic!("injected async modifier panic");
                            })
                        })
                        .await;
                } else {
                    modifying
                        .modify_device(|device| {
                            device.push_name = "partial".into();
                            panic!("injected sync modifier panic");
                        })
                        .await;
                }
            });
            assert!(task.await.unwrap_err().is_panic());
            assert!(futures::poll!(notified.as_mut()).is_ready());
            assert!(!pm.device_snapshot.is_poisoned());
            assert_eq!(before.push_name, "");
            assert_eq!(pm.get_device_snapshot().push_name, "partial");
            assert!(pm.is_dirty());
            pm.flush().await.unwrap();
            assert_eq!(backend.load().await.unwrap().unwrap().push_name, "partial");
            pm.process_command(DeviceCommand::SetPushName("recovered".into()))
                .await;
            pm.flush().await.unwrap();
            assert_eq!(pm.get_device_snapshot().push_name, "recovered");
            assert_eq!(
                backend.load().await.unwrap().unwrap().push_name,
                "recovered"
            );
        }
    }

    #[tokio::test]
    async fn identity_publication_wakes_saver_and_registered_waiters() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::new(backend.clone()).await.unwrap());
        let runtime: Arc<dyn Runtime> = Arc::new(TokioRuntime);
        let shutdown = wacore::runtime::ShutdownNotifier::new();
        let handle = pm.clone().run_background_saver(
            runtime,
            Duration::from_secs(3600),
            shutdown.subscribe(),
        );
        // A waiter registered before the identity change, like the
        // on-demand history waiter. Both listeners must be parked before
        // the change, or the saver's initial flush alone could satisfy
        // the backend assertion below.
        let mut waiter = Box::pin(pm.save_notify.listen());
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        crate::test_utils::wait_for_notifier_listeners(&pm.save_notify, 2).await;

        pm.process_command(DeviceCommand::SetId(Some(
            "15550000002:1@s.whatsapp.net".parse().unwrap(),
        )))
        .await;

        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("the registered waiter wakes on publication");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let saved = backend.load().await.unwrap().unwrap();
                if saved
                    .pn
                    .as_ref()
                    .is_some_and(|pn| pn.user.as_str() == "15550000002")
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the saver flushed the new identity");
        assert_eq!(
            backend
                .load()
                .await
                .unwrap()
                .unwrap()
                .pn
                .unwrap()
                .user
                .as_str(),
            "15550000002"
        );
        shutdown.notify();
        drop(handle);
    }

    #[tokio::test]
    async fn flush_waits_for_cancelled_modifier_publication() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = PersistenceManager::new(backend.clone()).await.unwrap();
        pm.process_command(DeviceCommand::SetPushName("before".into()))
            .await;
        pm.flush().await.unwrap();
        let before = pm.get_device_snapshot();
        let mut notified = std::pin::pin!(pm.save_notify.listen());
        assert!(futures::poll!(notified.as_mut()).is_pending());

        let mut mutation = Box::pin(pm.modify_device_async(|device| {
            Box::pin(async move {
                device.push_name = "cancelled".into();
                std::future::pending::<()>().await;
            })
        }));
        assert!(futures::poll!(mutation.as_mut()).is_pending());
        let mut flush = Box::pin(pm.flush());
        assert!(futures::poll!(flush.as_mut()).is_pending());
        assert_eq!(pm.get_device_snapshot().push_name, "before");
        assert_eq!(backend.load().await.unwrap().unwrap().push_name, "before");
        drop(mutation);

        assert!(futures::poll!(notified.as_mut()).is_ready());
        assert!(!pm.device_snapshot.is_poisoned());
        assert_eq!(before.push_name, "before");
        assert_eq!(pm.get_device_snapshot().push_name, "cancelled");
        flush.await.unwrap();
        assert_eq!(
            backend.load().await.unwrap().unwrap().push_name,
            "cancelled"
        );
        assert!(!pm.is_dirty());
    }

    #[tokio::test]
    async fn scoped_mutations_notify_saving_even_when_cancelled() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = PersistenceManager::new(backend.clone()).await.unwrap();
        let mut notified = std::pin::pin!(pm.save_notify.listen());
        assert!(futures::poll!(notified.as_mut()).is_pending());
        pm.modify_device(|device| device.push_name = "sync".into())
            .await;
        assert!(futures::poll!(notified.as_mut()).is_ready());
        assert!(pm.is_dirty());
        pm.flush().await.unwrap();

        let mut notified = std::pin::pin!(pm.save_notify.listen());
        let mut mutation = Box::pin(pm.modify_device_async(|device| {
            Box::pin(async move {
                device.push_name = "cancelled".into();
                std::future::pending::<()>().await;
            })
        }));
        assert!(futures::poll!(mutation.as_mut()).is_pending());
        assert!(futures::poll!(notified.as_mut()).is_pending());
        drop(mutation);
        assert!(futures::poll!(notified.as_mut()).is_ready());
        assert!(pm.is_dirty());
        pm.flush().await.unwrap();
        assert_eq!(
            backend.load().await.unwrap().unwrap().push_name,
            "cancelled"
        );
    }

    #[tokio::test]
    async fn audit_cancelled_flush_must_preserve_dirty_device() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = PersistenceManager::new(backend.clone()).await.unwrap();
        pm.process_command(DeviceCommand::SetPushName("before".into()))
            .await;
        pm.flush().await.unwrap();
        pm.process_command(DeviceCommand::SetPushName("after".into()))
            .await;

        // Block snapshot acquisition without mutating Device; cancellation
        // must not consume the dirty state while waiting for this guard.
        let guard = pm.device.write().await;
        let mut flush = Box::pin(pm.flush());
        assert!(futures::poll!(flush.as_mut()).is_pending());
        drop(flush);
        drop(guard);

        pm.flush().await.unwrap();
        assert_eq!(backend.load().await.unwrap().unwrap().push_name, "after");
    }

    #[tokio::test]
    async fn audit_overlapping_flush_must_wait_for_durable_device() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = PersistenceManager::new(backend.clone()).await.unwrap();
        pm.process_command(DeviceCommand::SetPushName("before".into()))
            .await;
        pm.flush().await.unwrap();
        pm.process_command(DeviceCommand::SetPushName("after".into()))
            .await;

        let guard = pm.device.write().await;
        let mut first = Box::pin(pm.flush());
        assert!(futures::poll!(first.as_mut()).is_pending());
        assert_eq!(backend.load().await.unwrap().unwrap().push_name, "before");
        let mut second = Box::pin(pm.flush());
        assert!(
            futures::poll!(second.as_mut()).is_pending(),
            "flush returned success while the newer device snapshot was not durable"
        );
        drop(guard);
        first.await.unwrap();
        second.await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_driver_resumes_pending_save_before_newer_snapshot() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = PersistenceManager::new(backend.clone()).await.unwrap();
        pm.process_command(DeviceCommand::SetPushName("before".into()))
            .await;
        pm.flush().await.unwrap();

        let snapshot = pm.get_device_snapshot();
        let saved = backend.clone();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        *pm.pending_save.lock().await = Some(pending_snapshot_save(Box::pin(async move {
            entered_tx.send(()).await.unwrap();
            release_rx.recv().await.unwrap();
            saved.save(&snapshot.core).await
        })));
        pm.process_command(DeviceCommand::SetPushName("after".into()))
            .await;

        let mut first = Box::pin(pm.flush());
        assert!(futures::poll!(first.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        drop(first);
        assert!(
            !release_tx.is_closed(),
            "cancellation dropped the save future"
        );

        let mut next = Box::pin(pm.flush());
        assert!(futures::poll!(next.as_mut()).is_pending());
        release_tx.try_send(()).unwrap();
        next.await.unwrap();
        assert_eq!(backend.load().await.unwrap().unwrap().push_name, "after");
        assert!(pm.pending_save.lock().await.is_none());
        assert!(!pm.is_dirty());
    }

    #[tokio::test]
    async fn failed_pending_save_retries_latest_snapshot() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = PersistenceManager::new(backend.clone()).await.unwrap();
        pm.process_command(DeviceCommand::SetPushName("after".into()))
            .await;
        *pm.pending_save.lock().await = Some(pending_snapshot_save(Box::pin(async {
            Err(StoreError::Io(std::io::Error::other(
                "injected save failure",
            )))
        })));
        assert!(pm.flush().await.is_err());
        assert!(pm.is_dirty());
        assert!(pm.pending_save.lock().await.is_none());
        pm.flush().await.unwrap();
        assert_eq!(backend.load().await.unwrap().unwrap().push_name, "after");
    }

    /// The retry decision waits while another owner's set is pending,
    /// even when that scope does not know the LID the watcher scope
    /// knows. The pending predicate runs against the current snapshot,
    /// the same direction publication uses.
    #[tokio::test]
    async fn retry_decision_waits_on_cross_owner_pending_with_learned_lid() {
        use wacore::store::commands::DeviceCommand;

        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::new(backend).await.unwrap());
        let generation_a = Arc::new(AtomicU64::new(0));
        let generation_b = Arc::new(AtomicU64::new(0));
        pm.process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        pm.process_command(DeviceCommand::SetId(Some(
            "12025550199@s.whatsapp.net".parse().unwrap(),
        )))
        .await;

        let mut ticket_a = pm.begin_read_receipts_set(0, &generation_a).0;
        assert!(pm.assign_read_receipts_set_rank(&mut ticket_a, &generation_a));

        pm.process_command(DeviceCommand::SetLid(Some(
            "100000000000099@lid".parse().unwrap(),
        )))
        .await;

        let ticket_b = pm.begin_read_receipts_fetch(0, &generation_b);
        let (outcome, _drive) = pm
            .publish_read_receipts(ticket_b, &generation_b, false, None)
            .await;
        let ReadReceiptsPublishOutcome::SuppressedPendingOpen {
            token,
            stamp,
            pn,
            lid,
            ..
        } = outcome
        else {
            panic!("B's opening fetch must be suppressed by A's pending set");
        };
        assert_eq!(
            lid.as_ref().map(|jid| jid.user.as_str()),
            Some("100000000000099")
        );

        let decision = pm.read_receipts_retry_decision(
            token,
            stamp,
            &generation_b,
            &(pn.as_ref(), lid.as_ref()),
        );
        assert!(
            matches!(decision, ReadReceiptsRetryDecision::Wait(_)),
            "the decision must wait while A's set is pending"
        );

        drop(ticket_a);
        let expected_pn: wacore_binary::Jid = "12025550199@s.whatsapp.net".parse().unwrap();
        let expected_lid: wacore_binary::Jid = "100000000000099@lid".parse().unwrap();
        let decision = pm.read_receipts_retry_decision(
            token,
            stamp,
            &generation_b,
            &(Some(&expected_pn), Some(&expected_lid)),
        );
        assert!(
            matches!(decision, ReadReceiptsRetryDecision::Due(_)),
            "once A settles, the retry is due"
        );
    }

    /// Clearing a stale retry episode cannot clear a newer one, and
    /// clearing the live episode releases all retained scope state.
    #[tokio::test]
    async fn retry_clear_ignores_stale_episode_and_releases_scope() {
        use wacore::store::commands::DeviceCommand;

        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::new(backend).await.unwrap());
        let generation_a = Arc::new(AtomicU64::new(0));
        let generation_b = Arc::new(AtomicU64::new(0));
        pm.process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        pm.process_command(DeviceCommand::SetId(Some(
            "12025550199@s.whatsapp.net".parse().unwrap(),
        )))
        .await;

        let mut ticket_a = pm.begin_read_receipts_set(0, &generation_a).0;
        assert!(pm.assign_read_receipts_set_rank(&mut ticket_a, &generation_a));

        async fn suppress(
            pm: &Arc<PersistenceManager>,
            generation_b: &Arc<AtomicU64>,
        ) -> (u64, u64, u64) {
            let ticket_b = pm.begin_read_receipts_fetch(0, generation_b);
            let (outcome, _drive) = pm
                .publish_read_receipts(ticket_b, generation_b, false, None)
                .await;
            match outcome {
                ReadReceiptsPublishOutcome::SuppressedPendingOpen {
                    token,
                    stamp,
                    episode,
                    ..
                } => (token, stamp, episode),
                _ => panic!("opening fetch must be suppressed while A is pending"),
            }
        }

        fn retry_watch_scheduled(pm: &PersistenceManager, token: u64) -> bool {
            let slot = pm
                .read_receipts_pref
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slot.as_ref().is_some_and(|inner| {
                inner
                    .scopes
                    .iter()
                    .find(|state| state.token == token)
                    .is_some_and(|state| state.retry_watch_scheduled)
            })
        }

        // A live B ticket held across both suppressions keeps the B
        // scope itself alive, so the second suppression joins the same
        // scope instead of minting a fresh token after the first clear
        // prunes an otherwise unreferenced scope.
        let ticket_b_live = pm.begin_read_receipts_fetch(0, &generation_b);

        let (token, _stamp1, episode1) = suppress(&pm, &generation_b).await;
        assert!(
            retry_watch_scheduled(&pm, token),
            "the first suppression schedules its watcher"
        );
        pm.clear_read_receipts_retry(token, episode1);
        assert!(
            !retry_watch_scheduled(&pm, token),
            "clearing the live episode unschedules it"
        );

        let (token2, _stamp2, episode2) = suppress(&pm, &generation_b).await;
        assert_eq!(token2, token, "both suppressions share the B scope");
        assert_eq!(
            episode2,
            episode1.wrapping_add(1),
            "the second suppression is a distinct, newer episode"
        );
        assert!(
            retry_watch_scheduled(&pm, token2),
            "the second suppression schedules its watcher"
        );

        pm.clear_read_receipts_retry(token, episode1);
        assert!(
            retry_watch_scheduled(&pm, token2),
            "the stale clear must leave the newer episode scheduled"
        );

        pm.clear_read_receipts_retry(token2, episode2);
        assert!(
            !retry_watch_scheduled(&pm, token2),
            "clearing the live episode unschedules it"
        );
        drop(ticket_a);
        drop(ticket_b_live);
        assert_eq!(
            pm.read_receipts_live_scope_count(),
            0,
            "all retained scope state is released"
        );
    }

    /// The save-drive state machine honors a request queued behind a
    /// running drive after failure, and releases cleanly to idle.
    #[tokio::test]
    async fn save_drive_transitions_honor_queued_request() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = PersistenceManager::new(backend).await.unwrap();

        assert!(pm.claim_or_request_read_receipts_save_drive());
        assert!(
            !pm.claim_or_request_read_receipts_save_drive(),
            "a second caller queues behind the running drive"
        );
        assert!(
            pm.finish_read_receipts_save_drive(true),
            "a queued request earns one more attempt after failure"
        );
        assert!(
            !pm.finish_read_receipts_save_drive(true),
            "with nothing queued, failure releases to idle"
        );
        assert!(
            pm.claim_or_request_read_receipts_save_drive(),
            "the drive is not stranded after release"
        );
        pm.release_read_receipts_save_drive();
        assert!(pm.claim_or_request_read_receipts_save_drive());
        assert!(!pm.finish_read_receipts_save_drive(false));
    }

    /// An earlier leader finishing after its scope was superseded
    /// clears only its own claim state. Repeated cycles release every
    /// scope instead of retaining the dead one forever.
    #[tokio::test]
    async fn account_sync_claim_cycles_release_all_scopes() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::new(backend).await.unwrap());
        let generation = Arc::new(AtomicU64::new(0));
        let socket = std::sync::Weak::<crate::socket::NoiseSocket>::new();
        let shutdown = wacore::runtime::ShutdownNotifier::new().subscribe();
        let bound = crate::client::OwnedBoundConnection {
            generation: 0,
            socket: socket.clone(),
            shutdown: shutdown.clone(),
            account_binding: None,
        };

        for cycle in 0..2 {
            let base_gen = cycle * 2;
            generation.store(base_gen, Ordering::SeqCst);
            let (ticket_a, token_a) = pm
                .claim_account_sync_refresh(base_gen, &generation, &bound, &None, &None, || true)
                .expect("first claim leads");
            assert!(
                pm.claim_account_sync_refresh(base_gen, &generation, &bound, &None, &None, || true)
                    .is_none(),
                "second claim queues the trailing refresh"
            );

            generation.store(base_gen + 1, Ordering::SeqCst);
            let (ticket_b, _token_b) = pm
                .claim_account_sync_refresh(base_gen + 1, &generation, &bound, &None, &None, || {
                    true
                })
                .expect("new generation leads its own scope");

            generation.store(base_gen, Ordering::SeqCst);
            assert!(
                pm.next_account_sync_refresh(token_a, &generation, &socket, &shutdown)
                    .is_none(),
                "the superseded leader gets no trailing ticket"
            );

            generation.store(base_gen + 1, Ordering::SeqCst);
            assert!(
                pm.next_account_sync_refresh(_token_b, &generation, &socket, &shutdown)
                    .is_none(),
                "the replacement leader ends its claim"
            );

            drop(ticket_a);
            drop(ticket_b);
            assert_eq!(
                pm.read_receipts_live_scope_count(),
                0,
                "cycle {cycle} releases every scope"
            );
        }
    }

    /// A changed publication applies in memory and leaves the save
    /// write-behind. A same-value retry drives a failed or pending save
    /// without rebuilding the snapshot, and a clean retry writes nothing.
    #[tokio::test]
    async fn unchanged_set_drives_failed_save_without_mutation() {
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        let failing = Arc::new(AtomicBool::new(false));
        probe.fail_before_method = Some(("save", failing.clone()));
        let backend: Arc<dyn Backend> = Arc::new(probe);
        let pm = Arc::new(PersistenceManager::new(backend.clone()).await.unwrap());
        let generation = Arc::new(AtomicU64::new(0));

        let mut ticket = pm.begin_read_receipts_set(0, &generation).0;
        assert!(pm.assign_read_receipts_set_rank(&mut ticket, &generation));
        let (_outcome, drive) = pm
            .publish_read_receipts(ticket, &generation, true, None)
            .await;
        assert!(drive, "a changed publication asks for a save drive");
        assert!(pm.get_device_snapshot().read_receipts_disabled);
        assert!(
            !backend
                .load()
                .await
                .unwrap()
                .unwrap()
                .read_receipts_disabled,
            "publication itself does not save"
        );
        assert!(pm.is_dirty());
        assert!(pm.pending_save.lock().await.is_none());

        failing.store(true, Ordering::SeqCst);
        assert!(pm.flush().await.is_err(), "the driven save really fails");
        assert!(pm.is_dirty());
        assert!(
            !backend
                .load()
                .await
                .unwrap()
                .unwrap()
                .read_receipts_disabled,
            "the failed save leaves the value unpersisted"
        );

        failing.store(false, Ordering::SeqCst);
        let before_retry = pm.get_device_snapshot();
        let mut ticket = pm.begin_read_receipts_set(0, &generation).0;
        assert!(pm.assign_read_receipts_set_rank(&mut ticket, &generation));
        let (_outcome, drive) = pm
            .publish_read_receipts(ticket, &generation, true, None)
            .await;
        assert!(drive, "the same-value retry asks for another drive");
        assert!(Arc::ptr_eq(&before_retry, &pm.get_device_snapshot()));
        pm.flush().await.unwrap();
        assert!(!pm.is_dirty());
        assert!(
            backend
                .load()
                .await
                .unwrap()
                .unwrap()
                .read_receipts_disabled,
            "the retry drive persisted the value"
        );

        let mut ticket = pm.begin_read_receipts_set(0, &generation).0;
        assert!(pm.assign_read_receipts_set_rank(&mut ticket, &generation));
        let (_outcome, drive) = pm
            .publish_read_receipts(ticket, &generation, true, None)
            .await;
        assert!(!drive, "a clean no-op asks for no save work");
        assert!(Arc::ptr_eq(&before_retry, &pm.get_device_snapshot()));

        let reopened = PersistenceManager::new(backend).await.unwrap();
        assert!(reopened.get_device_snapshot().read_receipts_disabled);
    }

    /// An account-sync answer that disagrees with the gate after a
    /// confirmed set moved the shared stamp is ambiguous and queues
    /// exactly one trailing re-fetch, even when a burst already queued
    /// one. The re-fetch is stamped after the set and applies.
    #[tokio::test]
    async fn account_sync_ambiguous_answer_queues_one_trailing_refetch() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::new(backend).await.unwrap());
        let generation = Arc::new(AtomicU64::new(0));
        let socket = std::sync::Weak::<crate::socket::NoiseSocket>::new();
        let shutdown = wacore::runtime::ShutdownNotifier::new().subscribe();
        let bound = crate::client::OwnedBoundConnection {
            generation: 0,
            socket: socket.clone(),
            shutdown: shutdown.clone(),
            account_binding: None,
        };

        let (fetch_ticket, token) = pm
            .claim_account_sync_refresh(0, &generation, &bound, &None, &None, || true)
            .expect("the first claim leads");
        assert!(
            pm.claim_account_sync_refresh(0, &generation, &bound, &None, &None, || true)
                .is_none(),
            "a burst claim queues the trailing refresh"
        );
        assert!(
            pm.claim_account_sync_refresh(0, &generation, &bound, &None, &None, || true)
                .is_none(),
            "a further burst claim keeps the same single trailing refresh"
        );

        let mut set_ticket = pm.begin_read_receipts_set(0, &generation).0;
        assert!(pm.assign_read_receipts_set_rank(&mut set_ticket, &generation));
        let (outcome, _drive) = pm
            .publish_read_receipts(set_ticket, &generation, true, None)
            .await;
        assert!(
            matches!(outcome, ReadReceiptsPublishOutcome::Applied),
            "the intervening set applies"
        );
        assert!(pm.get_device_snapshot().read_receipts_disabled);

        let (outcome, drive) = pm
            .publish_read_receipts(fetch_ticket, &generation, false, None)
            .await;
        assert!(
            matches!(outcome, ReadReceiptsPublishOutcome::DiscardedAmbiguous),
            "the stale disagreeing account-sync answer is discarded as ambiguous"
        );
        assert!(!drive, "a discarded fetch drives no save");

        let refetch = pm
            .next_account_sync_refresh(token, &generation, &socket, &shutdown)
            .expect("exactly one trailing re-fetch is issued");
        let (outcome, _drive) = pm
            .publish_read_receipts(refetch, &generation, true, None)
            .await;
        assert!(
            matches!(outcome, ReadReceiptsPublishOutcome::Applied),
            "the re-fetch stamped after the set is unambiguous"
        );
        assert!(
            pm.next_account_sync_refresh(token, &generation, &socket, &shutdown)
                .is_none(),
            "no second trailing refresh follows"
        );
        assert_eq!(pm.read_receipts_live_scope_count(), 0);
    }

    /// The trailing re-fetch queued by an ambiguous discard dies with
    /// its scope: retiring the generation before the claim issues
    /// nothing.
    #[tokio::test]
    async fn account_sync_ambiguous_trailing_dies_with_scope_retirement() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::new(backend).await.unwrap());
        let generation = Arc::new(AtomicU64::new(0));
        let socket = std::sync::Weak::<crate::socket::NoiseSocket>::new();
        let shutdown = wacore::runtime::ShutdownNotifier::new().subscribe();
        let bound = crate::client::OwnedBoundConnection {
            generation: 0,
            socket: socket.clone(),
            shutdown: shutdown.clone(),
            account_binding: None,
        };

        let (fetch_ticket, token) = pm
            .claim_account_sync_refresh(0, &generation, &bound, &None, &None, || true)
            .expect("the first claim leads");
        let mut set_ticket = pm.begin_read_receipts_set(0, &generation).0;
        assert!(pm.assign_read_receipts_set_rank(&mut set_ticket, &generation));
        pm.publish_read_receipts(set_ticket, &generation, true, None)
            .await;
        let (outcome, _drive) = pm
            .publish_read_receipts(fetch_ticket, &generation, false, None)
            .await;
        assert!(matches!(
            outcome,
            ReadReceiptsPublishOutcome::DiscardedAmbiguous
        ));

        generation.store(1, Ordering::SeqCst);
        assert!(
            pm.next_account_sync_refresh(token, &generation, &socket, &shutdown)
                .is_none(),
            "a retired scope issues no re-fetch"
        );
    }

    /// A startup fetch answer in the same stamp-moved position is
    /// simply dropped: it holds no sync lead, so nothing trails. A
    /// later account-sync claim still leads immediately.
    #[tokio::test]
    async fn startup_fetch_after_set_is_dropped_without_trailing() {
        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::new(backend).await.unwrap());
        let generation = Arc::new(AtomicU64::new(0));

        let fetch_ticket = pm.begin_read_receipts_fetch(0, &generation);
        let mut set_ticket = pm.begin_read_receipts_set(0, &generation).0;
        assert!(pm.assign_read_receipts_set_rank(&mut set_ticket, &generation));
        pm.publish_read_receipts(set_ticket, &generation, true, None)
            .await;

        let (outcome, _drive) = pm
            .publish_read_receipts(fetch_ticket, &generation, false, None)
            .await;
        assert!(
            matches!(outcome, ReadReceiptsPublishOutcome::Suppressed),
            "the stale startup answer is dropped, not treated as ambiguous account-sync work"
        );

        let socket = std::sync::Weak::<crate::socket::NoiseSocket>::new();
        let shutdown = wacore::runtime::ShutdownNotifier::new().subscribe();
        let bound = crate::client::OwnedBoundConnection {
            generation: 0,
            socket: socket.clone(),
            shutdown,
            account_binding: None,
        };
        let (ticket, token) = pm
            .claim_account_sync_refresh(0, &generation, &bound, &None, &None, || true)
            .expect("no trailing refresh was queued behind the startup fetch");
        drop(ticket);
        pm.abandon_account_sync_refresh(token);
        assert_eq!(pm.read_receipts_live_scope_count(), 0);
    }

    /// A same-value set confirmation while the save drive is running
    /// queues behind it, even with the dirty flag clear, so a failed
    /// parked save is retried by the live drive.
    #[tokio::test]
    async fn same_value_publish_requests_drive_while_drive_running() {
        use wacore::store::commands::DeviceCommand;

        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::new(backend).await.unwrap());
        let generation = Arc::new(AtomicU64::new(0));
        pm.process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        pm.flush().await.unwrap();
        assert!(!pm.is_dirty());

        assert!(pm.claim_or_request_read_receipts_save_drive());
        let mut ticket = pm.begin_read_receipts_set(0, &generation).0;
        assert!(pm.assign_read_receipts_set_rank(&mut ticket, &generation));
        let (outcome, drive) = pm
            .publish_read_receipts(ticket, &generation, true, None)
            .await;
        assert!(matches!(outcome, ReadReceiptsPublishOutcome::Applied));
        assert!(
            drive,
            "in-flight drive work counts even though dirty is clear"
        );
        assert!(
            !pm.claim_or_request_read_receipts_save_drive(),
            "the caller queues behind the running drive"
        );
        assert!(
            pm.finish_read_receipts_save_drive(true),
            "the queued request earns a retry after the parked save fails"
        );
        assert!(!pm.finish_read_receipts_save_drive(false));
        assert!(!pm.read_receipts_save_in_flight());
    }

    /// The pending-save half of the same decision: a retained pending
    /// save, and then the same save held by a live flush, both count
    /// as in-flight work for a same-value confirmation. The failed
    /// pending save restores dirty and the next flush persists.
    #[tokio::test]
    async fn same_value_publish_requests_drive_while_save_pending() {
        use wacore::store::commands::DeviceCommand;

        let backend: Arc<dyn Backend> = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::new(backend.clone()).await.unwrap());
        let generation = Arc::new(AtomicU64::new(0));
        pm.process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        pm.flush().await.unwrap();
        assert!(!pm.is_dirty());

        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        *pm.pending_save.lock().await = Some(pending_snapshot_save(Box::pin(async move {
            entered_tx.send(()).await.unwrap();
            release_rx.recv().await.unwrap();
            Err(StoreError::Io(std::io::Error::other(
                "injected pending save failure",
            )))
        })));

        async fn confirm_same_value(
            pm: &Arc<PersistenceManager>,
            generation: &Arc<AtomicU64>,
        ) -> bool {
            let mut ticket = pm.begin_read_receipts_set(0, generation).0;
            assert!(pm.assign_read_receipts_set_rank(&mut ticket, generation));
            let (outcome, drive) = pm
                .publish_read_receipts(ticket, generation, true, None)
                .await;
            assert!(matches!(outcome, ReadReceiptsPublishOutcome::Applied));
            drive
        }

        assert!(
            confirm_same_value(&pm, &generation).await,
            "a retained pending save counts as in-flight work"
        );

        let mut flush = Box::pin(pm.flush());
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        assert!(
            confirm_same_value(&pm, &generation).await,
            "a pending save held by a live flush counts as in-flight work"
        );

        release_tx.try_send(()).unwrap();
        assert!(flush.await.is_err(), "the pending save really fails");
        assert!(pm.is_dirty());

        pm.flush().await.unwrap();
        assert!(!pm.is_dirty());
        assert!(
            backend
                .load()
                .await
                .unwrap()
                .unwrap()
                .read_receipts_disabled,
            "the latest value persisted after the failed pending save"
        );
    }

    /// Slow-path regression for the save-work decision. A failed save
    /// empties the pending slot and restores dirty while still holding
    /// the pending lock; the drive then goes idle. A caller whose
    /// earlier dirty and drive reads already missed must still see the
    /// restored dirty bit once it acquires the pending guard, or a
    /// same-value confirmation arriving in that window is lost. A
    /// clean empty slot still reads false.
    #[tokio::test]
    async fn pending_save_work_sees_dirty_restored_after_failed_save() {
        use wacore::store::commands::DeviceCommand;

        let backend = Arc::new(wacore::store::in_memory::InMemoryBackend::new());
        let pm = Arc::new(PersistenceManager::new(backend).await.unwrap());
        pm.process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        pm.flush().await.unwrap();
        assert!(!pm.is_dirty());
        assert!(
            !pm.read_receipts_pending_save_work(),
            "a clean empty pending slot is no work"
        );

        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        *pm.pending_save.lock().await = Some(pending_snapshot_save(Box::pin(async move {
            entered_tx.send(()).await.unwrap();
            release_rx.recv().await.unwrap();
            Err(StoreError::Io(std::io::Error::other(
                "injected pending save failure",
            )))
        })));

        let mut flush = Box::pin(pm.flush());
        assert!(futures::poll!(flush.as_mut()).is_pending());
        entered_rx.try_recv().unwrap();
        release_tx.try_send(()).unwrap();
        assert!(flush.await.is_err(), "the pending save really fails");
        assert!(
            pm.is_dirty(),
            "the failed save restored dirty under the pending lock"
        );
        assert!(pm.pending_save.lock().await.is_none());
        assert!(
            !pm.read_receipts_save_in_flight(),
            "no drive is running in this window"
        );

        assert!(
            pm.read_receipts_pending_save_work(),
            "dirty restored under the emptied pending slot still counts as work"
        );

        pm.flush().await.unwrap();
        assert!(!pm.is_dirty());
        assert!(
            !pm.read_receipts_pending_save_work(),
            "after the retry persists, the slow path is clean again"
        );
    }

    #[tokio::test]
    async fn last_client_drop_does_not_release_a_parked_saver_flush() {
        assert_saver_retains_backend(true).await;
    }

    #[tokio::test]
    async fn cancelled_saver_releases_only_when_its_future_is_destroyed() {
        assert_saver_retains_backend(false).await;
    }

    async fn assert_saver_retains_backend(complete: bool) {
        use crate::store::release::tests::{ProbeBackend, SaverRuntime};
        let (mut backend, dropped) = ProbeBackend::new();
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        backend.gate = Some(parked);
        backend.entered = Some(entered);
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(backend)).await;
        let weak = Arc::downgrade(&client);
        let pm = client.persistence_manager();
        let release = client.store_release();
        let mut waiter = Box::pin(release.wait());
        let runtime = Arc::new(SaverRuntime::new());
        let notifier = wacore::runtime::ShutdownNotifier::new();
        let handle = pm.clone().run_background_saver(
            runtime.clone(),
            Duration::from_secs(3600),
            notifier.subscribe(),
        );
        assert!(client.saver_handle.set(handle).is_ok());
        let mut saver = runtime.future.lock().unwrap().take().unwrap();
        assert!(futures::poll!(saver.as_mut()).is_pending());

        // A save retained after driver cancellation is real manager state.
        // The clean saver is parked in select; only shutdown wakes it, so this
        // resumes inside the final flush (not the initial or periodic flush).
        let save = DeviceSave {
            snapshot: pm.get_device_snapshot(),
            backend: pm.backend_lease(),
        };
        *pm.pending_save.lock().await =
            Some(pending_snapshot_save(Box::pin(
                async move { save.run().await },
            )));
        notifier.notify();
        assert!(futures::poll!(saver.as_mut()).is_pending());
        entry.try_recv().unwrap();
        drop(pm);
        drop(client);
        crate::test_utils::poll_until("last client reference", || weak.upgrade().is_none()).await;
        assert!(runtime.aborted.load(Ordering::SeqCst));
        assert!(
            !dropped.load(Ordering::SeqCst),
            "saver retains backend after Client Drop"
        );
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        if complete {
            unpark.send(()).await.unwrap();
            saver.await;
        } else {
            drop(saver); // executor acknowledgement, not merely the abort request
        }
        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .unwrap();
        assert!(dropped.load(Ordering::SeqCst));
        release.wait().await;
    }

    // Saver must observe shutdown.notify, run a final flush, and exit so the
    // AbortHandle-backed task doesn't outlive the Bot.
    #[tokio::test]
    async fn saver_flushes_and_exits_on_shutdown() {
        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend.clone())
                .await
                .expect("pm init"),
        );

        let notifier = wacore::runtime::ShutdownNotifier::new();
        let shutdown_signal = notifier.subscribe();

        let runtime: Arc<dyn Runtime> = Arc::new(TokioRuntime);
        // Interval far in the future so only shutdown can wake the saver.
        let handle =
            pm.clone()
                .run_background_saver(runtime, Duration::from_secs(3600), shutdown_signal);

        // Let the task enter its select before mutating.
        tokio::time::sleep(Duration::from_millis(50)).await;

        pm.modify_device(|d| {
            d.push_name = "shutdown-flush".to_string();
        })
        .await;

        notifier.notify();

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(Some(d)) = backend.load().await
                && d.push_name == "shutdown-flush"
            {
                break;
            }
            if Instant::now() > deadline {
                panic!("final flush did not reach backend after shutdown");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Dropping the handle must be a no-op when the task already exited.
        drop(handle);
    }

    // Drop of the AbortHandle must actually terminate the task — not merely
    // "not panic." Use the runtime Arc's strong count as the observable:
    // the spawned task captures one reference via `rt = runtime.clone()`,
    // which is released when the task's state machine is dropped.
    #[tokio::test]
    async fn saver_exits_when_abort_handle_dropped_without_signal() {
        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(PersistenceManager::new(backend).await.expect("pm init"));

        let runtime: Arc<dyn Runtime> = Arc::new(TokioRuntime);
        let baseline = Arc::strong_count(&runtime);

        let handle = pm.clone().run_background_saver(
            Arc::clone(&runtime),
            Duration::from_secs(3600),
            ShutdownSignal::never(),
        );

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            Arc::strong_count(&runtime) > baseline,
            "running saver should hold a captured runtime Arc"
        );

        drop(handle);

        let deadline = Instant::now() + Duration::from_secs(1);
        while Arc::strong_count(&runtime) > baseline {
            if Instant::now() > deadline {
                panic!(
                    "saver task did not release the runtime Arc within 1s of AbortHandle drop \
                     (strong_count={}, baseline={})",
                    Arc::strong_count(&runtime),
                    baseline
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    // Regression guard for the Client-lifetime-tie fix: storing the saver's
    // AbortHandle inside a struct held by Arc means the handle survives Arc
    // clones and only runs abort when the LAST strong ref drops. If the
    // handle were held by Bot alone, extracting Arc<Client> and dropping
    // Bot would leave the Client without periodic persistence.
    //
    // Tested at the primitive level (Arc<T> + OnceLock<AbortHandle>) because
    // Client's internal detached tasks hold their own strong refs and would
    // keep Client alive regardless. Rust's Drop semantics guarantee the
    // chain Arc::drop -> T::drop -> OnceLock::drop -> AbortHandle::drop.
    #[tokio::test]
    async fn abort_handle_in_arc_drops_only_when_last_ref_released() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Owner(std::sync::OnceLock<AbortHandle>);

        let owner = Arc::new(Owner(std::sync::OnceLock::new()));

        let aborted = Arc::new(AtomicBool::new(false));
        let aborted_clone = Arc::clone(&aborted);
        owner
            .0
            .set(AbortHandle::new(move || {
                aborted_clone.store(true, Ordering::SeqCst);
            }))
            .ok()
            .expect("first set");

        let owner_clone = Arc::clone(&owner);
        drop(owner);
        assert!(
            !aborted.load(Ordering::SeqCst),
            "handle must survive while another Arc ref is held"
        );

        drop(owner_clone);
        assert!(
            aborted.load(Ordering::SeqCst),
            "last Arc drop must release the handle and fire abort"
        );
    }
}
