//! User device list synchronization.
//!
//! Device list IQ specification is defined in `wacore::iq::usync`.
use wacore::types::byte_roles::IdentityKeyBytes;

use crate::client::{Client, SignalMaintenance, UserLookupKeys};
use crate::request::IqError;
use log::{debug, warn};
use wacore::iq::spec::{IqSpec, IqStreamSpec};
use wacore::iq::usync::{CompleteDeviceListSpec, DeviceListResponse, DeviceListSpec};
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

enum RefreshCleanup {
    Complete,
    Blocked(DeviceSyncError),
}

// Both roster policies share one streaming executor and keep their own
// response validation. The policy changes neither the wire IQ nor its scope.
enum DeviceListQuery {
    Partial(DeviceListSpec),
    Complete(CompleteDeviceListSpec),
}

impl DeviceListQuery {
    fn spec(
        &self,
    ) -> &dyn IqStreamSpec<Response = DeviceListResponse, Error = <DeviceListSpec as IqSpec>::Error>
    {
        match self {
            Self::Partial(spec) => spec,
            Self::Complete(spec) => spec,
        }
    }
}

impl IqSpec for DeviceListQuery {
    type Response = DeviceListResponse;
    type Error = <DeviceListSpec as IqSpec>::Error;

    fn build_iq(&self) -> wacore::request::InfoQuery<'static> {
        self.spec().build_iq()
    }

    fn additional_iq_attributes(&self) -> &'static [(&'static str, &'static str)] {
        self.spec().additional_iq_attributes()
    }

    fn encode_iq_direct(
        &self,
        request_id: &str,
        out: &mut Vec<u8>,
    ) -> Result<bool, wacore_binary::error::BinaryError> {
        self.spec().encode_iq_direct(request_id, out)
    }

    fn parse_response(
        &self,
        response: &wacore_binary::NodeRef<'_>,
    ) -> Result<Self::Response, Self::Error> {
        self.spec().parse_response(response)
    }
}

impl IqStreamSpec for DeviceListQuery {
    fn consume_response(
        &self,
        stream: &mut wacore_binary::NodeStream<'_>,
    ) -> Result<Self::Response, Self::Error> {
        self.spec().consume_response(stream)
    }
}

mod account_identity;
mod staged_accounts;
use staged_accounts::{
    DeviceListEvidence, StagedAccount, StagedAccounts, staged_identity, staged_mapping,
    staged_rejected,
};
#[cfg(test)]
#[path = "usync/hosted_recovery_tests.rs"]
mod hosted_recovery_tests;

#[cfg(test)]
mod device_list_flights_tests;
#[cfg(test)]
mod group_cache_progress_tests;
#[cfg(test)]
#[path = "usync/historical_contradiction_tests.rs"]
mod historical_contradiction_tests;
#[cfg(test)]
mod ordinary_recovery_tests;

/// An authoritative refresh retries when a newer registry mutation wins while
/// its IQ is in flight. Bound retries so a continuously changing account never
/// turns one send into an unbounded request loop.
pub(crate) const DEVICE_REFRESH_MAX_ATTEMPTS: usize = 3;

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

/// Cold device-list fetches in flight, one flight per leader batch, keyed by
/// bare user within a connection generation. WA Web keeps the same shape in
/// `WAWebAdvSyncDeviceListApi.syncDeviceList`: an in-flight promise per
/// device-list key, a caller covered entirely by in-flight keys awaits those
/// promises, and a partially covered caller fetches only the rest. Joiners
/// here do not take the leader's result. They wait for the flight to end and
/// re-probe the registry the leader published into, so a leader that was
/// cancelled, or got an answer omitting a user, leaves that user for the
/// joiner to fetch itself under its own policy. A leader whose fetch the
/// server refused records the refusal on the flight instead, and joiners
/// return it rather than each re-sending the refused request. Only the
/// CachePreferred cold path claims or joins (see
/// `get_user_devices_cached_first`); strict Refresh callers never touch this
/// registry, which lives inside `AdvBootstrapRegistry` so the existing lazy
/// cold discovery attachment carries both and ACK-only clients allocate
/// nothing for it.
/// Entries exist only while a leader runs and are removed when its lease
/// drops, win or lose, returning the per-generation table to the burst
/// release the retry tables use.
pub(crate) struct DeviceListFlights {
    // One or two connection generations are live at once, so the
    // outer level is a Vec scanned linearly; only the per-user
    // inner table needs hashing.
    flights: std::sync::Mutex<Vec<(u64, FlightGeneration)>>,
}

/// Flights of one connection generation, keyed by bare user.
type FlightGeneration = std::collections::HashMap<Jid, std::sync::Arc<DeviceListFlight>>;

struct DeviceListFlight {
    released: async_channel::Receiver<std::convert::Infallible>,
    /// Server refusal the leader ended with, set once before its lease
    /// drops. Empty on success and on cancellation, which is how joiners
    /// tell a shared refusal apart from a leader that never finished.
    refusal: std::sync::Mutex<Option<std::sync::Arc<ServerRefusal>>>,
    #[cfg(test)]
    joins: std::sync::atomic::AtomicUsize,
}

/// A leader's server refusal, minus its error value. `users` is the
/// subset that actually went to the wire, which may be smaller than the
/// flight's registered users after trimming.
struct ServerRefusal {
    code: u16,
    text: String,
    error_type: Option<String>,
    backoff: Option<u32>,
    response: crate::request::RejectionStanza,
    users: Vec<Jid>,
    targeted_recovery: bool,
}

/// Shared lease ownership. The leader holds one share through its fetch;
/// the admitted publication worker receives another, so the flight's
/// entries (and its joiner release) survive exactly until that worker
/// settles, with no global counter or settler task.
struct FlightLeaseInner {
    registry: std::sync::Arc<crate::prekeys::AdvBootstrapRegistry>,
    generation: u64,
    users: std::sync::Arc<[Jid]>,
    flight: std::sync::Arc<DeviceListFlight>,
    /// Joiners wake when the last share drops: the sender lives here so
    /// a worker-held share defers the wake until publication settles.
    _release: async_channel::Sender<std::convert::Infallible>,
}

/// The leader's lease ownership. Cloning the inner Arc hands a share to
/// the admitted publication worker; entries retire when the last share
/// drops.
type DeviceListFlightLease = std::sync::Arc<FlightLeaseInner>;

/// A share of the leader lease handed to an admitted publication worker.
type FlightLeaseShare = std::sync::Arc<FlightLeaseInner>;

/// Cold subjects are already bare. WAWebDeviceListPk groups hosted
/// devices with their account, but keeps phones and LIDs separate.
fn flight_key(user: &Jid) -> std::borrow::Cow<'_, Jid> {
    if user.server == user.server.user_server() {
        std::borrow::Cow::Borrowed(user)
    } else {
        std::borrow::Cow::Owned(user.to_user_jid())
    }
}

impl Drop for FlightLeaseInner {
    /// Remove only this lease's entries so a replacement flight for the same
    /// user is never erased, and release the generation table when its
    /// last flight ends. When the outer Vec empties, its storage is given
    /// back entirely rather than held at burst capacity until the next
    /// shrink threshold. Runs when the last share drops: the leader's,
    /// or the publication worker's if the leader already returned.
    fn drop(&mut self) {
        let mut flights = self
            .registry
            .device_list_flights
            .flights
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let position = flights
            .iter()
            .position(|(generation, _)| *generation == self.generation);
        let drained = match position {
            Some(index) => {
                let by_generation = &mut flights[index].1;
                for user in self.users.iter() {
                    let key = flight_key(user);
                    if by_generation
                        .get(key.as_ref())
                        .is_some_and(|flight| std::sync::Arc::ptr_eq(flight, &self.flight))
                    {
                        by_generation.remove(key.as_ref());
                    }
                }
                if !by_generation.is_empty() {
                    crate::client::release_after_burst_map(by_generation);
                }
                by_generation.is_empty()
            }
            None => false,
        };
        if drained {
            flights.swap_remove(position.expect("drained generation present"));
        }
        if flights.is_empty() {
            flights.shrink_to_fit();
        } else if flights.capacity() > 32 && flights.len() * 4 < flights.capacity() {
            // Same burst-release threshold as the retry tables.
            let target = flights.len() * 2;
            flights.shrink_to(target);
        }
    }
}

struct DeviceListClaim {
    /// Held while the caller leads `uncovered`; dropping it (including on
    /// cancellation) ends the flight and wakes joiners.
    lease: Option<DeviceListFlightLease>,
    /// Users no flight covers. The caller fetches exactly these, in one batch.
    /// Shared with the lease, which needs the same list to unregister them.
    uncovered: std::sync::Arc<[Jid]>,
    /// Users an existing flight covers.
    covered: Vec<Jid>,
    /// Distinct flights covering `covered`, to wait on.
    wait: Vec<std::sync::Arc<DeviceListFlight>>,
    /// Topology moved during the probe gap. The uncovered partition may
    /// already be published, so recheck it under the lease before sending.
    stale_gap: bool,
}

impl DeviceListFlights {
    pub(crate) fn new() -> Self {
        Self {
            flights: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl crate::prekeys::AdvBootstrapRegistry {
    /// Split `users` into covered and uncovered by moving them, registering
    /// one new flight for the uncovered users when there are any. The
    /// registry lock is held only for the map operations, never across a
    /// fetch or a wait.
    #[inline(never)]
    fn claim_device_list_flights(
        self: &std::sync::Arc<Self>,
        generation: u64,
        users: Vec<Jid>,
        probe_topology: u64,
        topology: &crate::client::device_topology::DeviceTopology,
    ) -> DeviceListClaim {
        let mut flights = self
            .device_list_flights
            .flights
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Read under the flights lock: a publisher that finished before
        // this claim has already bumped the topology generation inside
        // its registry write, and a publisher still in flight keeps its
        // users registered here, so the caller joins instead of leading.
        // Either way the partition below is consistent with the reading.
        let stale_gap = topology.current() != probe_topology;
        let index = match flights
            .iter()
            .position(|(existing, _)| *existing == generation)
        {
            Some(index) => index,
            None => {
                flights.push((generation, FlightGeneration::default()));
                flights.len() - 1
            }
        };
        let by_generation = &mut flights[index].1;
        let mut uncovered = Vec::new();
        let mut covered = Vec::new();
        let mut wait: Vec<std::sync::Arc<DeviceListFlight>> = Vec::new();
        // Distinct flights already in `wait`, by identity. One leader flight
        // can cover many of these users, and rescanning `wait` for each user
        // would make a large group claim quadratic under the lock.
        let mut seen = std::collections::HashSet::new();
        for user in users {
            match by_generation.get(flight_key(&user).as_ref()) {
                Some(existing) => {
                    if seen.insert(std::sync::Arc::as_ptr(existing)) {
                        #[cfg(test)]
                        existing
                            .joins
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        wait.push(existing.clone());
                    }
                    covered.push(user);
                }
                None => uncovered.push(user),
            }
        }
        let (lease, uncovered) = if uncovered.is_empty() {
            (None, std::sync::Arc::from(uncovered))
        } else {
            let (release, released) = async_channel::bounded(1);
            let flight = std::sync::Arc::new(DeviceListFlight {
                released,
                refusal: std::sync::Mutex::new(None),
                #[cfg(test)]
                joins: std::sync::atomic::AtomicUsize::new(0),
            });
            for user in &uncovered {
                by_generation.insert(user.to_user_jid(), flight.clone());
            }
            let shared: std::sync::Arc<[Jid]> = std::sync::Arc::from(uncovered);
            let lease = Some(std::sync::Arc::new(FlightLeaseInner {
                registry: self.clone(),
                generation,
                users: shared.clone(),
                flight,
                _release: release,
            }));
            (lease, shared)
        };
        DeviceListClaim {
            lease,
            uncovered,
            covered,
            wait,
            stale_gap,
        }
    }
}

impl DeviceListFlights {
    /// Dynamic retained heap for the families report, including empty
    /// table capacity the burst release has not yet shrunk. This registry
    /// is inline in `AdvBootstrapRegistry`, whose own retained accounting
    /// already charges `size_of::<Self>()` and the Arc header, so only
    /// dynamic bytes are counted here. One flight is shared by every user
    /// in its batch, so it is counted once per distinct flight, and the
    /// lease user list backing array is counted once per flight. The
    /// allocation behind a stored refusal is deliberately not estimated,
    /// as in `AdvBootstrapRegistry`.
    pub(crate) fn retained_bytes(&self) -> usize {
        use wacore::stats::{HeapSize as _, hash_table_bytes};

        // Keep the first flight inline so reporting one shared batch allocates nothing.
        let mut first = None;
        let mut others = std::collections::HashSet::new();
        let flights = self
            .flights
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Outer level is a Vec: its backing array, no control bytes.
        let mut bytes = flights.capacity() * size_of::<(u64, FlightGeneration)>();
        for (_, by_generation) in flights.iter() {
            bytes += hash_table_bytes(
                by_generation.capacity(),
                size_of::<(Jid, std::sync::Arc<DeviceListFlight>)>(),
            );
            for (user, flight) in by_generation {
                // Buckets already include each map key. Only the lease's Jid
                // remains to count inline, plus both copies of the user string.
                bytes += size_of::<Jid>() + 2 * user.heap_bytes();
                let id = std::sync::Arc::as_ptr(flight);
                if id != *first.get_or_insert(id) {
                    others.insert(id);
                }
            }
        }
        drop(flights);

        // Arc<DeviceListFlight> and Arc<[Jid]> are separate allocations.
        let header = 2 * size_of::<usize>();
        let count = usize::from(first.is_some()) + others.len();
        bytes + count * (size_of::<DeviceListFlight>() + 2 * header)
    }

    /// Joiners recorded for the flight covering `user` in `generation`.
    /// Tests poll this to know a waiter has parked instead of racing it.
    #[cfg(test)]
    fn joins(&self, generation: u64, user: &Jid) -> usize {
        let flights = self
            .flights
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        flights
            .iter()
            .find(|(existing, _)| *existing == generation)
            .and_then(|(_, by_generation)| by_generation.get(flight_key(user).as_ref()))
            .map_or(0, |flight| {
                flight.joins.load(std::sync::atomic::Ordering::Relaxed)
            })
    }

    /// Live entries and live table capacity, outer generation table
    /// included. Tests use this to prove a drained burst, and the outer
    /// allocation behind it, leave nothing retained.
    #[cfg(test)]
    fn debug_counts(&self) -> (usize, usize) {
        let flights = self
            .flights
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (entries, inner_capacity) = flights
            .iter()
            .fold((0, 0), |(entries, capacity), (_, inner)| {
                (entries + inner.len(), capacity + inner.capacity())
            });
        (entries, inner_capacity + flights.capacity())
    }
}

/// Race a registry probe against the captured shutdown. The biased
/// shutdown branch wins ties, so a probe completing in the same poll as
/// the signal still stops the operation instead of feeding stale rows
/// into the next claim.
pub(crate) async fn race_scope_shutdown<T>(
    scope: &ColdFetchScope,
    future: impl Future<Output = T> + wacore::sync_marker::MaybeSend,
) -> Result<T, DeviceSyncError> {
    let mut future = std::pin::pin!(future);
    race_scope_read(scope, future.as_mut()).await
}

#[inline(never)]
async fn race_scope_read<T>(
    scope: &ColdFetchScope,
    mut future: crate::PinnedFuture<'_, T>,
) -> Result<T, DeviceSyncError> {
    let mut shutdown = std::pin::pin!(wacore::runtime::wait_for_shutdown(&scope.shutdown));
    std::future::poll_fn(|cx| {
        if shutdown.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(Err(not_connected_error()));
        }
        future.as_mut().poll(cx).map(Ok)
    })
    .await
}

/// Wait until every flight ends or the connection ends, whichever comes
/// first. A flight ends when its lease drops, which closes the channel, so
/// completion covers leader success, failure, and cancellation alike.
/// False means the connection signal fired: the caller stops with a typed
/// connection error instead of trusting results from the dead connection.
/// The shutdown branch is biased first so a release racing the signal does
/// not win when both are ready. `notify_connection_shutdown` can fire the
/// signal without a generation bump, so callers must not loop on the same
/// fired signal; stopping is the only move that cannot spin or park.
/// Waiting is cancellable without disturbing the leader.
async fn wait_device_list_flights(
    flights: &[std::sync::Arc<DeviceListFlight>],
    shutdown: &wacore::runtime::ShutdownSignal,
) -> bool {
    use futures::FutureExt as _;
    for flight in flights {
        futures::select_biased! {
            _ = wacore::runtime::wait_for_shutdown(shutdown).fuse() => return false,
            _ = flight.released.recv().fuse() => {}
        }
    }
    true
}

#[derive(Debug)]
pub(crate) struct DeviceListPublication {
    pub(crate) devices: Vec<Jid>,
    pub(crate) certain: bool,
}

type SavedSenderRoster = (Option<Vec<Jid>>, bool);

/// One consistent connection scope for a whole cold operation: the
/// generation and the shutdown signal of the same connection. Captured
/// once at entry and rechecked against the live client after every wait
/// and registry reread, before any return, merge, or new claim. A retired
/// scope (generation moved, or the signal fired with no bump) stops the
/// operation with the connection error instead of mixing results across a
/// reconnect or pairing a retired generation with a fresh signal.
pub(crate) struct ColdFetchScope {
    generation: u64,
    shutdown: wacore::runtime::ShutdownSignal,
}

impl ColdFetchScope {
    pub(crate) fn capture(client: &Client) -> Self {
        loop {
            let generation = client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire);
            let shutdown = client.connection_shutdown_signal();
            if client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire)
                == generation
            {
                return Self {
                    generation,
                    shutdown,
                };
            }
        }
    }

    #[inline(never)]
    pub(crate) fn ensure_current(&self, client: &Client) -> Result<(), DeviceSyncError> {
        if self.is_current(client) {
            Ok(())
        } else {
            Err(not_connected_error())
        }
    }

    fn is_current(&self, client: &Client) -> bool {
        client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire)
            == self.generation
            && !self.shutdown.is_fired()
    }
}

fn not_connected_error() -> DeviceSyncError {
    DeviceSyncErrorKind::Iq(IqError::NotConnected).into()
}

/// Wrap a device-list IQ failure with the subjects that IQ asked for.
/// Only server refusals are wrapped, and the subject list is cloned
/// only on that error path.
#[inline(never)]
fn wrap_server_refusal(
    error: DeviceSyncError,
    asked_users: &[Jid],
    targeted_recovery: bool,
) -> DeviceSyncError {
    if !matches!(
        error.kind(),
        DeviceSyncErrorKind::Iq(IqError::ServerError { .. })
    ) {
        return error;
    }
    match error.into_iq() {
        Ok(iq) => DeviceSyncErrorKind::IqServerRefusal {
            error: iq,
            users: asked_users.to_vec(),
            targeted_recovery,
        }
        .into(),
        Err(error) => error,
    }
}

/// Capture a leader fetch's server refusal, if that is how it ended.
/// Only scoped refusals (raised at a wrapped execute site with proven
/// subjects) are shared. A bare refusal without proven subjects stays
/// with its leader and is never attributed to other callers.
fn server_refusal(error: &DeviceSyncError) -> Option<std::sync::Arc<ServerRefusal>> {
    let (code, text, error_type, backoff, response, users, targeted_recovery) = match error.kind() {
        DeviceSyncErrorKind::IqServerRefusal {
            error:
                IqError::ServerError {
                    code,
                    text,
                    error_type,
                    backoff,
                    response,
                },
            users,
            targeted_recovery,
        } => (
            code,
            text,
            error_type,
            backoff,
            response,
            users.clone(),
            *targeted_recovery,
        ),
        _ => return None,
    };
    Some(std::sync::Arc::new(ServerRefusal {
        code: *code,
        text: text.clone(),
        error_type: error_type.clone(),
        backoff: *backoff,
        response: response.clone(),
        users,
        targeted_recovery,
    }))
}

type ResponseAccount<'a> = (&'a str, wacore_binary::Server);
type ResponseAliasIndex<'a> =
    std::collections::HashMap<ResponseAccount<'a>, Option<ResponseAccount<'a>>>;

#[inline(never)]
fn index_response_aliases(mappings: &[wacore::usync::UsyncLidMapping]) -> ResponseAliasIndex<'_> {
    use wacore_binary::Server;
    let mut pairs = ResponseAliasIndex::new();
    for mapping in mappings {
        let pn = (mapping.phone_number.as_str(), Server::Pn);
        let lid = (mapping.lid.as_str(), Server::Lid);
        for (from, to) in [(pn, lid), (lid, pn)] {
            let target = pairs.entry(from).or_insert(Some(to));
            if *target != Some(to) {
                *target = None;
            }
        }
    }
    pairs
}

fn response_alias<'a>(
    pairs: &ResponseAliasIndex<'a>,
    account: ResponseAccount<'a>,
) -> Option<ResponseAccount<'a>> {
    pairs
        .get(&account)
        .copied()
        .flatten()
        .filter(|other| pairs.get(other) == Some(&Some(account)))
}

/// A retry can name a different form of a requested account. Keep the
/// original subjects so joiners can match the refusal by their flight key.
/// Only an unambiguous mapping from this response can connect a PN and a LID.
#[inline(never)]
fn translate_refusal_subjects(
    mut error: DeviceSyncError,
    originals: &[Jid],
    mappings: &[wacore::usync::UsyncLidMapping],
) -> DeviceSyncError {
    use std::collections::HashMap;

    let DeviceSyncErrorKind::IqServerRefusal { users, .. } = error.0.as_mut() else {
        return error;
    };
    let requested: HashMap<_, _> = originals
        .iter()
        .map(|jid| ((jid.user.as_str(), jid.server), jid))
        .collect();
    let pairs = index_response_aliases(mappings);

    let may_overlap = users.len() > 1;
    let mut translated = Vec::with_capacity(users.len());
    for user in users.drain(..) {
        let account = (user.user.as_str(), user.server.user_server());
        let alias = response_alias(&pairs, account);
        let before = translated.len();
        for (digits, server) in std::iter::once(account).chain(alias) {
            if let Some(&original) = requested.get(&(digits, server)) {
                translated.push(original.clone());
            }
            let hosted = server.with_hosting(true);
            if hosted != server
                && let Some(&original) = requested.get(&(digits, hosted))
            {
                translated.push(original.clone());
            }
        }
        if translated.len() == before {
            translated.push(user);
        }
    }
    if may_overlap {
        wacore::types::jid::sort_dedup_by_user(&mut translated);
    }
    *users = translated;
    error
}

/// First refusal among `flights` intersecting `still_missing`. The
/// borrowed set is built once, lazily, on the first actual refusal.
/// A group waiter skips targeted-recovery refusals, which came from a
/// narrower retry for one failed contact rather than the device-list
/// request itself: the group fetch handles that contact through its
/// per-contact recovery policy instead of failing the whole lookup.
fn shared_refusal_for(
    flights: &[std::sync::Arc<DeviceListFlight>],
    still_missing: &[Jid],
    skip_targeted_recovery: bool,
) -> Option<std::sync::Arc<ServerRefusal>> {
    let mut still_set = None;
    flights.iter().find_map(|flight| {
        let refusal = flight
            .refusal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()?;
        if skip_targeted_recovery && refusal.targeted_recovery {
            return None;
        }
        let still = still_set.get_or_insert_with(|| {
            still_missing
                .iter()
                .map(device_list_account)
                .collect::<std::collections::HashSet<_>>()
        });
        refusal
            .users
            .iter()
            .any(|user| still.contains(&device_list_account(user)))
            .then_some(refusal)
    })
}

fn device_list_account(user: &Jid) -> (&str, wacore_binary::Server, u16) {
    (&user.user, user.server.user_server(), user.integrator)
}

/// Rebuild the leader's typed server refusal for a joiner.
fn refusal_error(refusal: &ServerRefusal) -> DeviceSyncError {
    DeviceSyncErrorKind::IqServerRefusal {
        error: IqError::ServerError {
            code: refusal.code,
            text: refusal.text.clone(),
            error_type: refusal.error_type.clone(),
            backoff: refusal.backoff,
            response: refusal.response.clone(),
        },
        users: refusal.users.clone(),
        targeted_recovery: refusal.targeted_recovery,
    }
    .into()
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
    Trusted(IdentityKeyBytes),
    /// Keep a rejected group contact out of this publication even if trust changes.
    Rejected,
}

type PreparedDeviceListIdentities = Vec<(Jid, PreparedAccountIdentity)>;

struct DeviceListAuthentication {
    prepared: PreparedDeviceListIdentities,
    primary_epoch: Option<u64>,
    /// Leader lease share carried into the owned publication worker.
    lease: Option<FlightLeaseShare>,
    scope: Option<DeviceRefreshScope>,
}

#[derive(Clone)]
struct VerifiedDeviceListEnvelope {
    verified: wacore::adv::VerifiedKeyIndexList,
    key: IdentityKeyBytes,
    /// Staging's stored signed bound when this row was classified stale
    /// for a non-group call. Carried so the planner can discard the row
    /// without the mapping staging filtered out.
    signed_bound: Option<i64>,
}

/// Evidence stays positionally bound to these owned, immutable accepted rows.
struct StagedDeviceLists {
    response: DeviceListResponse,
    evidence: Vec<StagedDeviceListEvidence>,
}

#[derive(Clone, Default)]
struct StagedDeviceListEvidence {
    proof: Option<VerifiedDeviceListEnvelope>,
    /// Staging resolved this prior through a mapping it later filtered
    /// out, so the planner cannot reload it by the row's address.
    stale_prior: Option<(Jid, wacore::store::traits::DeviceListRecord)>,
}

/// Suffix appended to a stored `phash` when the record's `timestamp`
/// holds verified signed evidence rather than a wall-clock stamp.
/// Legacy rows also carry a `raw_id`, so raw_id presence cannot prove
/// provenance; `phash` is the only per-row stored field that is opaque
/// to backends and has a single consumer (the own-device hash hint,
/// which strips the suffix). Server hashes are `2:<hex>`, so the
/// non-hex suffix cannot collide with a real one.
const SIGNED_BOUND_PHASH_MARKER: &str = ":signed-bound-v1";

/// The monotonic signed bound a stored record proves, if its timestamp
/// was written by a signed path. Legacy wall-clock rows are unbounded.
pub(crate) fn signed_timestamp_bound(
    record: &wacore::store::traits::DeviceListRecord,
) -> Option<i64> {
    record
        .phash
        .as_deref()
        .filter(|phash| phash.ends_with(SIGNED_BOUND_PHASH_MARKER))
        .map(|_| record.timestamp)
}

/// Stamp signed provenance onto the phash stored with a signed record.
/// Any marker already present is stripped first: it may be wire
/// input rather than our own stamp, and exactly one marker, added
/// here, is what proves the timestamp beside it was verified.
pub(crate) fn mark_signed_phash(phash: Option<&str>) -> Box<str> {
    match phash.map(unmark_signed_phash) {
        Some(existing) if !existing.is_empty() => {
            format!("{existing}{SIGNED_BOUND_PHASH_MARKER}").into_boxed_str()
        }
        _ => Box::from(SIGNED_BOUND_PHASH_MARKER),
    }
}

/// The server-issued phash inside a stored value, marker removed.
/// Repeated markers strip together so a crafted value cannot hide
/// one behind another.
pub(crate) fn unmark_signed_phash(phash: &str) -> &str {
    let mut unmarked = phash;
    while let Some(stripped) = unmarked.strip_suffix(SIGNED_BOUND_PHASH_MARKER) {
        unmarked = stripped;
    }
    unmarked
}

/// A wire phash safe to store beside an unverified timestamp: the
/// signed-bound marker is internal provenance, so an incoming hash
/// carrying it must not mint a bound the next signed refresh would
/// be rejected against. The server hash hint itself is preserved.
pub(crate) fn sanitize_wire_phash(phash: Option<&str>) -> Option<Box<str>> {
    phash
        .map(unmark_signed_phash)
        .filter(|unmarked| !unmarked.is_empty())
        .map(Box::<str>::from)
}

#[inline(never)]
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
    retained: &[u16],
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
    account_type_changed: bool,
    mode: DeviceListApplyMode,
    retained: &mut Vec<u16>,
) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    let raw_changed = previous
        .raw_id
        .zip(decoded.map(|decoded| decoded.raw_id))
        .is_some_and(|(old, new)| old != new);
    if current.is_empty() {
        return (raw_changed || account_type_changed)
            && mode == DeviceListApplyMode::CachePreferred;
    }
    if raw_changed || account_type_changed {
        return true;
    }
    retained.clear();
    retained.extend(current.iter().map(|device| device.device_id()));
    previous
        .devices
        .iter()
        .any(|device| device_requires_cleanup(device, current, decoded, retained))
}

/// Record one staged projection's maintenance debt. The cached
/// record selection replaced with the durable row still carries
/// cleanup evidence (revoked key indexes) final planning acts on,
/// so it is checked alongside the projection base without becoming
/// one. Type-only debt is tracked separately: a later row can
/// supersede the type change before anything is published.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn note_staged_maintenance(
    row: &mut StagedAccount,
    previous: Option<&wacore::store::traits::DeviceListRecord>,
    cleanup: Option<&wacore::store::traits::DeviceListRecord>,
    devices: &[wacore::store::traits::DeviceInfo],
    decoded: Option<&wacore::adv::DecodedKeyIndex>,
    account_type_changed: bool,
    mode: DeviceListApplyMode,
    retained: &mut Vec<u16>,
) {
    let base = projection_requires_maintenance(previous, devices, decoded, false, mode, retained)
        || cleanup.is_some_and(|cleanup| {
            !previous.is_some_and(|previous| crate::client::same_device_record(previous, cleanup))
                && projection_requires_maintenance(
                    Some(cleanup),
                    devices,
                    decoded,
                    false,
                    mode,
                    retained,
                )
        });
    row.requires_maintenance |= base;
    if account_type_changed && !base {
        row.type_maintenance |=
            projection_requires_maintenance(previous, devices, decoded, true, mode, retained);
    }
}

/// The one unsigned transition: a valid primary-only reply flips a
/// stored (or earlier-in-batch) HOSTED type to E2EE. Staging,
/// replan and final planning share this rule so metadata-only
/// admission cannot pass a row the planner would retire companions
/// for. Empty and companion rows carry no downgrade evidence.
fn unsigned_hosted_flip(
    base_type: Option<waproto::whatsapp::ADVEncryptionType>,
    list: &wacore::usync::UserDeviceList,
) -> bool {
    base_type == Some(waproto::whatsapp::ADVEncryptionType::HOSTED)
        && !list.devices.is_empty()
        && list.devices.iter().all(|device| device.device == 0)
}

/// Group partial success applies only to trust conflicts, never storage faults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DeviceListIdentityConflict {
    #[error("conflicting account alias during ADV verification")]
    Alias,
    #[error("conflicting primary identities during ADV verification")]
    Primary,
    #[error("primary identity changed during ADV bootstrap")]
    Bootstrap,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DeviceListIdentityError {
    #[error("{0}")]
    Cached(#[from] crate::prekeys::CachedAdvIdentityError),
    #[error("{0}")]
    Conflict(#[from] DeviceListIdentityConflict),
}

pub struct DeviceSyncError(Box<DeviceSyncErrorKind>);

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

    fn ownership_busy_generation(&self) -> Option<u64> {
        match self.kind() {
            DeviceSyncErrorKind::OwnershipBusy(busy) => Some(busy.generation),
            _ => None,
        }
    }

    fn is_eviction_alias_changed(&self) -> bool {
        matches!(self.kind(), DeviceSyncErrorKind::EvictionAliasChanged(_))
    }

    fn is_adv_error(&self) -> bool {
        matches!(self.kind(), DeviceSyncErrorKind::AdvVerification(_))
    }

    pub(crate) fn is_stale_device_response(&self) -> bool {
        matches!(self.kind(), DeviceSyncErrorKind::StaleDeviceResponse)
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
            DeviceSyncErrorKind::IqServerRefusal { error, .. } => Ok(error),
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
    /// A server refusal of one device-list IQ, scoped to the subjects
    /// that IQ actually asked for. Narrower retries (targeted recovery,
    /// group pending subsets) refuse only their own subjects.
    #[error("{error}")]
    IqServerRefusal {
        #[source]
        error: IqError,
        users: Vec<Jid>,
        targeted_recovery: bool,
    },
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
    #[error("cannot resolve devices for every member of the group audience")]
    UnresolvedGroupAudience,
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
#[non_exhaustive]
pub enum AdvIdentityPersistenceError {
    #[error("{0}")]
    Account(#[from] DeviceListIdentityError),
    #[error("{0}")]
    Conflict(#[from] DeviceListIdentityConflict),
    #[error("{0}")]
    Persistence(#[from] wacore::store::signal_cache::IdentityPersistenceError),
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AdvBootstrapPersistenceError {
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

/// Per-row evidence aligned with the response rows: verified signed
/// envelopes and the prior rosters stale rows fell back to.
#[derive(Default)]
struct DeviceListPlanEvidence<'a> {
    rows: Option<&'a [StagedDeviceListEvidence]>,
    cleanup_sender: Option<CleanupSenderOrigin>,
}

#[derive(Default)]
struct AdvIdentityReactions(std::sync::Mutex<Vec<DeferredAdvIdentityChange>>);

struct DeferredAdvIdentityChange {
    user: Jid,
    previous: IdentityKeyBytes,
    current: IdentityKeyBytes,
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
                            .previous_identity_key(previous.into_bytes())
                            .current_identity_key(current.into_bytes())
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
    identity: IdentityKeyBytes,
    snapshot: AdvRecoverySnapshot,
}

struct AdvRecoverySnapshot {
    primary_epoch: Option<u64>,
    observed_alias: Option<Jid>,
    publication_alias: Option<Jid>,
    identities: Vec<(Jid, Option<IdentityKeyBytes>)>,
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
pub(crate) struct DeviceListOwnershipBusy {
    generation: u64,
}

#[derive(Debug, thiserror::Error)]
#[error("account alias changed during ADV cache eviction")]
pub(crate) struct DeviceListEvictionAliasChanged;

/// A verified account trust change staged until the complete batch is accepted.
struct AdvIdentityUpdate<'a> {
    authentication_epoch: Option<u64>,
    user: &'a Jid,
    identity: IdentityKeyBytes,
    previous_identity: Option<IdentityKeyBytes>,
    identities: Vec<(
        wacore::libsignal::protocol::ProtocolAddress,
        Option<IdentityKeyBytes>,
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
    retire_before_publish: bool,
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
    account_type: wacore::store::traits::DeviceAccountTypeUpdate,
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
            account_type: wacore::store::traits::DeviceAccountTypeUpdate::Preserve,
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

type RosterPositionKey<'a> = dyn Fn(usize) -> (&'a str, u16) + 'a;

/// One in-place heapsort for roster indices keeps separate standard sort
/// instantiations out of the binary. Batch position breaks ties so the last
/// accepted record wins when rows share a key.
#[inline(never)]
fn sort_roster_positions(order: &mut [usize], key: &RosterPositionKey<'_>) {
    fn before(key: &RosterPositionKey<'_>, a: usize, b: usize) -> bool {
        key(a).cmp(&key(b)).then(a.cmp(&b)).is_lt()
    }
    fn sift_down(order: &mut [usize], key: &RosterPositionKey<'_>, mut root: usize, end: usize) {
        loop {
            let mut child = 2 * root + 1;
            if child >= end {
                return;
            }
            if child + 1 < end && before(key, order[child], order[child + 1]) {
                child += 1;
            }
            if !before(key, order[root], order[child]) {
                return;
            }
            order.swap(root, child);
            root = child;
        }
    }
    let len = order.len();
    if len < 2 {
        return;
    }
    for root in (0..len / 2).rev() {
        sift_down(order, key, root, len);
    }
    for end in (1..len).rev() {
        order.swap(0, end);
        sift_down(order, key, 0, end);
    }
}

/// Per-canonical-account state from rows already planned in this
/// batch. One map of these replaces three parallel maps (accepted
/// users, signed bounds, running types) that each instantiated
/// hash machinery and rehashed the same canonical key.
#[derive(Default)]
struct BatchAccountState {
    /// An earlier row for this account already won the batch.
    accepted: bool,
    /// Signed bound of the accepted row: `(timestamp, raw_id)`.
    signed_bound: Option<(i64, Option<u32>)>,
    /// Effective type of the accepted row, for an unsigned row that
    /// follows a signed one for the same account.
    running_type: Option<waproto::whatsapp::ADVEncryptionType>,
}

/// A type-only reset deferred until the final accepted row for its
/// canonical account is known.
struct DeferredTypeReset<'a> {
    user: &'a Jid,
    previous: wacore::store::traits::DeviceListRecord,
    invalidate_registry: bool,
}

/// The type a canonical account will publish, resolved from its
/// final accepted row update and pre-loop stored type.
enum FinalAccountType {
    Known(Option<waproto::whatsapp::ADVEncryptionType>),
    Unknown,
}

impl FinalAccountType {
    fn resolve(
        update: wacore::store::traits::DeviceAccountTypeUpdate,
        stored: Option<waproto::whatsapp::ADVEncryptionType>,
    ) -> Self {
        match update {
            wacore::store::traits::DeviceAccountTypeUpdate::Store(value) => {
                Self::Known(Some(value))
            }
            wacore::store::traits::DeviceAccountTypeUpdate::Clear => Self::Known(None),
            wacore::store::traits::DeviceAccountTypeUpdate::Preserve => {
                stored.map_or(Self::Unknown, |value| Self::Known(Some(value)))
            }
        }
    }
}

struct CleanupSenderOrigin {
    device: std::sync::Arc<crate::store::Device>,
    revision: u64,
}

impl CleanupSenderOrigin {
    fn capture(client: &Client) -> Self {
        let (device, revision) = client
            .persistence_manager
            .get_device_snapshot_and_cleanup_pair_revision();
        Self { device, revision }
    }

    fn revision_for(&self, user: &Jid) -> Option<u64> {
        self.device
            .pn
            .iter()
            .chain(&self.device.lid)
            .any(|own| {
                own.user == user.user && own.server.user_server() == user.server.user_server()
            })
            .then_some(self.revision)
    }
}

struct DeviceListPlan<'a> {
    cleanup_sender: CleanupSenderOrigin,
    fetched_devices: Vec<Jid>,
    device_records: Vec<wacore::store::traits::DeviceListRecord>,
    record_subjects: Vec<Option<&'a Jid>>,
    account_type_updates: Vec<wacore::store::traits::DeviceAccountTypeUpdate>,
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
    // Roots are dense indices; grouping by sort replaces a
    // root-keyed hash map. Unit order was never an outcome.
    let mut rooted: Vec<(usize, &'a str)> = users
        .iter()
        .enumerate()
        .map(|(index, &user)| (find(&mut parent, index), user))
        .collect();
    rooted.sort_unstable_by_key(|(root, _)| *root);
    rooted
        .chunk_by(|a, b| a.0 == b.0)
        .map(|group| group.iter().map(|(_, user)| *user).collect())
        .collect()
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

pub(crate) struct GroupSenderRoster {
    lid: Jid,
    phone: Jid,
    revision: u64,
}

impl GroupSenderRoster {
    pub(crate) fn matches_device(
        &self,
        device: &crate::store::Device,
        group_sender_revision: u64,
    ) -> bool {
        group_sender_revision == self.revision
            && device.pn.as_ref() == Some(&self.phone)
            && device.lid.as_ref() == Some(&self.lid)
    }

    fn contains_key(&self, user: &str) -> bool {
        user == self.phone.user.as_str() || user == self.lid.user.as_str()
    }

    fn contains_address(&self, jid: &Jid) -> bool {
        jid.is_same_chat_as(&self.phone) || jid.is_same_chat_as(&self.lid)
    }

    pub(crate) fn reserves_peer_key(&self, jid: &Jid, key: &str) -> bool {
        self.contains_key(key) && !self.contains_address(jid)
    }

    fn accepts_mapping(&self, phone: &str, lid: &str) -> bool {
        (phone == self.phone.user.as_str() && lid == self.lid.user.as_str())
            || (!self.contains_key(phone) && !self.contains_key(lid))
    }
}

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
    group_sender: Option<std::sync::Arc<GroupSenderRoster>>,
}

impl DeviceRefreshScope {
    #[inline(never)]
    pub(crate) fn is_live(&self, client: &Client) -> bool {
        std::ptr::eq(self.client.as_ptr(), client)
            && self.connection_for(client).ensure_current().is_ok()
    }

    fn requires_flush_ack(&self) -> bool {
        self.group_sender.is_none()
    }

    pub(crate) fn sender_registry_pair(&self, subject: &Jid) -> Option<(&str, &str)> {
        let sender = self.group_sender.as_ref()?;
        sender
            .contains_address(subject)
            .then_some((sender.lid.user.as_str(), sender.phone.user.as_str()))
    }

    pub(crate) fn reserves_sender_registry_key(&self, user: &str) -> bool {
        self.group_sender
            .as_ref()
            .is_some_and(|sender| sender.contains_key(user))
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
            account_binding: Some(match &self.group_sender {
                Some(sender) => crate::client::AccountBinding::PairedSender {
                    sender: sender.clone(),
                    account_revision: self.account_revision,
                },
                None => crate::client::AccountBinding::PendingSync {
                    account: self.account.clone(),
                    epoch: self.epoch,
                    account_revision: self.account_revision,
                },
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
        self.get_user_devices_cached_first(jids, false, None, None)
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
        let targets = self.cleanup_users_with_aliases(&users, None).await;
        if matches!(
            self.drain_refresh_cleanup(targets, scope).await?,
            RefreshCleanup::Blocked(_)
        ) {
            // An unsuccessful drain settles its unfinished users back on the
            // queue. The flush can still query the rest of the chunk.
            let mut queryable = Vec::with_capacity(users.len());
            for user in &users {
                let expanded = self
                    .cleanup_users_with_aliases(std::slice::from_ref(user), None)
                    .await;
                if !self.pending_device_sync.has_cleanup(
                    &expanded,
                    scope.account.as_ref(),
                    Some(scope.epoch),
                    scope.account_revision,
                ) {
                    queryable.push(user.clone());
                }
            }
            if queryable.is_empty() {
                return Ok(Vec::new());
            }
            return self.fetch_user_devices_scoped(queryable, Some(scope)).await;
        }
        self.fetch_user_devices_scoped(users, Some(scope)).await
    }

    #[inline(never)]
    async fn drain_refresh_cleanup(
        &self,
        targets: std::collections::HashSet<Jid>,
        scope: &DeviceRefreshScope,
    ) -> Result<RefreshCleanup, DeviceSyncError> {
        let claimed_epoch = scope.requires_flush_ack().then_some(scope.epoch);
        if !self.pending_device_sync.has_cleanup(
            &targets,
            scope.account.as_ref(),
            claimed_epoch,
            scope.account_revision,
        ) {
            return Ok(RefreshCleanup::Complete);
        }
        if !scope.is_live(self) {
            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        self.ensure_signal_maintenance_context()?;
        let client = scope.client.upgrade().ok_or_else(not_connected_error)?;
        let owned_scope = scope.clone();
        let (send, receive) = futures::channel::oneshot::channel();
        // An admitted delete and its cache invalidation settle together
        // under maintenance even if the waiting sender retires.
        self.runtime.spawn_detached(Box::pin(async move {
            let result = client
                .drain_refresh_cleanup_owned(targets, &owned_scope, claimed_epoch)
                .await;
            let _ = send.send(result);
        }));
        self.wait_in_refresh_scope(scope, receive)
            .await?
            .map_err(|_| DeviceSyncErrorKind::OwnedOrdinaryWorkerStopped)?
    }

    #[inline(never)]
    async fn drain_refresh_cleanup_owned(
        self: &std::sync::Arc<Self>,
        targets: std::collections::HashSet<Jid>,
        scope: &DeviceRefreshScope,
        claimed_epoch: Option<u64>,
    ) -> Result<RefreshCleanup, DeviceSyncError> {
        let maintenance = self.begin_signal_maintenance_in_scope(Some(scope)).await;
        self.ensure_refresh_scope(Some(scope))?;
        let maintenance = maintenance?;
        let registry = self
            .wait_in_refresh_scope(scope, self.device_topology.lock_registry())
            .await?;
        let epoch = claimed_epoch.unwrap_or_else(|| {
            scope.account.as_ref().map_or(0, |account| {
                self.pending_device_sync
                    .bound_epoch(account, scope.account_revision)
            })
        });
        let mut restore = RetainedCleanupRestore {
            client: std::sync::Arc::clone(self),
            account: scope.account.clone(),
            epoch,
            account_revision: scope.account_revision,
            users: Box::new(targets),
            items: Vec::new(),
        };
        // Claim only after both admissions so cancellation settles every
        // started removal against the revision that owned the roster.
        restore.items = self.pending_device_sync.begin_cleanup(
            &restore.users,
            scope.account.as_ref(),
            epoch,
            scope.account_revision,
        );
        let result = self
            .run_device_list_cleanup(
                &mut restore.items,
                Some(&maintenance),
                &registry,
                Some(scope),
            )
            .await;
        drop(restore);
        Ok(match result {
            Ok(()) => RefreshCleanup::Complete,
            Err(error) => RefreshCleanup::Blocked(error),
        })
    }

    async fn drain_paired_refresh_cleanup(
        &self,
        users: &[Jid],
        scope: &DeviceRefreshScope,
    ) -> Result<(), DeviceSyncError> {
        if !self.pending_device_sync.has_bound_cleanup(
            scope.account.as_ref(),
            None,
            scope.account_revision,
        ) {
            return Ok(());
        }
        let aliases = self
            .wait_in_refresh_scope(
                scope,
                self.cleanup_users_with_aliases(users, scope.group_sender.as_deref()),
            )
            .await?;
        match self.drain_refresh_cleanup(aliases, scope).await? {
            RefreshCleanup::Complete => Ok(()),
            RefreshCleanup::Blocked(error) => Err(error),
        }
    }

    /// Group fanout: a contact whose PN and LID carry conflicting primaries is
    /// rejected alone (keeping its old record) instead of failing the send
    /// for every other participant. The flag is false when a fetched user came
    /// back without devices, so callers must not memoize that partial view.
    pub(crate) async fn get_group_user_devices_owned(
        &self,
        jids: Vec<Jid>,
    ) -> Result<(Vec<Jid>, bool), DeviceSyncError> {
        self.get_user_devices_cached_first(jids, true, None, None)
            .await
    }

    pub(crate) async fn get_group_user_devices_with_routing(
        &self,
        jids: Vec<Jid>,
        routing: &wacore::client::context::GroupRoutingInfo,
    ) -> Result<(Vec<Jid>, bool, Vec<crate::client::RosterAlias>), DeviceSyncError> {
        let mut aliases = Vec::new();
        let (devices, certain) = self
            .get_user_devices_cached_first(jids, true, Some(routing), Some(&mut aliases))
            .await?;
        Ok((devices, certain, aliases))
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
        let mut pending = std::collections::HashSet::with_capacity(requested.len());
        for user in requested {
            let server = user.server.user_server();
            if matches!(server, Server::Pn | Server::Lid) {
                pending.insert((server, &user.user));
            }
        }
        for device in devices {
            pending.remove(&(device.server.user_server(), &device.user));
            if pending.is_empty() {
                return Vec::new();
            }
        }
        requested
            .iter()
            .filter(|user| pending.contains(&(user.server.user_server(), &user.user)))
            .cloned()
            .collect()
    }

    async fn get_user_devices_cached_first(
        &self,
        jids: Vec<Jid>,
        group: bool,
        routing: Option<&wacore::client::context::GroupRoutingInfo>,
        alias_evidence: Option<&mut Vec<crate::client::RosterAlias>>,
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
        let generation_at_entry = self
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        // Topology generation sampled before the probe. Cache
        // promotion during the probe does not bump it, so it moves only
        // when a real publication lands in the gap.
        let probe_seq = self.device_topology.current();
        let jids: Vec<Jid> = jids.into_iter().map(Jid::into_non_ad).collect();
        // Probed by reference so the normalized subjects stay available
        // verbatim for a pre-claim restart re-read. Inferring them back
        // from returned devices would lose hosted forms.
        let includes_paired_roster = {
            let own = self.persistence_manager.get_device_snapshot();
            own.pn
                .as_ref()
                .zip(own.lid.as_ref())
                .is_some_and(|(pn, lid)| {
                    jids.iter()
                        .any(|jid| jid.is_same_chat_as(pn) || jid.is_same_chat_as(lid))
                })
        };
        let external_scope = (!self.device_memos_enabled || includes_paired_roster)
            .then(|| self.cold_scope_for_miss(generation_at_entry))
            .transpose()?;
        let plan = self.plan_device_registry_probe(&jids, routing, None, None);
        let plan = if let Some(scope) = &external_scope {
            race_scope_shutdown(scope, plan).await?
        } else {
            plan.await
        };
        let external_scope = match external_scope {
            Some(scope) => Some(scope),
            None if plan.needs_verdict => Some(self.cold_scope_for_miss(generation_at_entry)?),
            None => None,
        };
        let resolve = self.resolve_device_registry_probe(&jids, plan, None);
        let probe = if let Some(scope) = &external_scope {
            race_scope_shutdown(scope, resolve).await?
        } else {
            resolve.await
        };
        if let Some(scope) = &external_scope {
            scope.ensure_current(self)?;
        }
        if probe.is_complete() {
            let certain = if let Some(evidence) = alias_evidence {
                evidence.extend(probe.aliases);
                probe.certain
            } else {
                probe.certain && probe.aliases.is_empty()
            };
            return Ok((probe.devices, certain));
        }
        // Registry may stay locked through a storage ACK. Subscribe before
        // joining its queue, while keeping cache-only hits subscription-free.
        let scope = match external_scope {
            Some(scope) => scope,
            None => self.cold_scope_for_miss(generation_at_entry)?,
        };

        // Concurrent cold resolves share one fetch per missing user through
        // the cold discovery registry: a caller leads the users no flight
        // covers and waits for the flights covering the rest, then
        // re-probes the registry those flights published into. It never
        // takes a leader's result, so a cancelled leader, a failure
        // without a server refusal, or an omitted covered user leaves that
        // user for this caller to fetch itself; a recorded refusal is
        // returned instead. `pending` moves through each partition without
        // clones. Users this caller led that came back unresolved ride in
        // `unresolved` and never re-enter `pending`. The captured scope is
        // rechecked after every wait and reread, before any claim, merge,
        // or return.
        Box::pin(self.get_user_devices_cold(
            scope,
            jids,
            probe,
            probe_seq,
            group,
            routing,
            alias_evidence,
        ))
        .await
    }

    /// Cold miss loop for `get_user_devices_cached_first`, behind one
    /// boxed future so its state stays out of caller frames (send and
    /// receive futures embed this resolver). Runs only after the warm
    /// registry hit has already returned.
    #[allow(clippy::too_many_arguments)]
    async fn get_user_devices_cold(
        &self,
        mut scope: ColdFetchScope,
        jids: Vec<Jid>,
        probe: crate::client::DeviceRegistryProbe,
        mut probe_seq: u64,
        group: bool,
        routing: Option<&wacore::client::context::GroupRoutingInfo>,
        alias_evidence: Option<&mut Vec<crate::client::RosterAlias>>,
    ) -> Result<(Vec<Jid>, bool), DeviceSyncError> {
        let mut aliases = Vec::new();
        let evidence = alias_evidence.is_some().then_some(&mut aliases);
        let (mut all_devices, mut pending, mut certain) = race_scope_shutdown(
            &scope,
            self.complete_device_registry_probe_with_aliases(probe, None, evidence, None),
        )
        .await?;
        scope.ensure_current(self)?;
        let complete = pending.is_empty();
        if complete && let Some(evidence) = alias_evidence {
            evidence.append(&mut aliases);
        }
        if complete {
            return Ok((all_devices, certain));
        }
        certain &= aliases.is_empty();
        wacore::types::jid::sort_dedup_by_user(&mut pending);
        let mut unresolved: Vec<Jid> = Vec::new();
        let mut claimed_any = false;
        let mut scope_refreshes = 0u32;
        loop {
            // Confirmed absence skips the fetch only for the whole pending
            // batch, before any flight partitioning. On the first pass
            // `pending` is the whole original unresolved batch; on later
            // passes it is the still-missing remainder this caller has not
            // led, so a covered omission reaches the same verdict under
            // this caller's own group policy. Hosted namespaces and mixed
            // batches fail the check inside and fetch whole.
            let confirmed_absent = group
                && !pending.is_empty()
                && self.has_remembered_group_miss()
                && self
                    .group_absent_confirmed(&pending, scope.generation, &scope.shutdown)
                    .await;
            if pending.is_empty() || confirmed_absent {
                scope.ensure_current(self)?;
                if !unresolved.is_empty() {
                    let candidates =
                        Self::group_primary_fallback_candidates(&unresolved, &all_devices);
                    let fallbacks = race_scope_shutdown(
                        &scope,
                        Box::pin(self.group_primary_fallback_devices(candidates)),
                    )
                    .await?;
                    scope.ensure_current(self)?;
                    // A joined member can gain devices while we read a different
                    // member's identity. Recover published rows before retrying
                    // any users whose absence no longer holds.
                    if confirmed_absent
                        && !self
                            .group_absent_confirmed(&pending, scope.generation, &scope.shutdown)
                            .await
                    {
                        scope.ensure_current(self)?;
                        let observed;
                        (pending, probe_seq, observed) = self
                            .absorb_covered_devices(&scope, &mut all_devices, pending)
                            .await?;
                        certain &= observed;
                        scope.ensure_current(self)?;
                        continue;
                    }
                    all_devices.extend(fallbacks);
                }
                // Neither primary fallback can be memoized as a complete list.
                all_devices.extend(pending);
                return Ok((
                    all_devices,
                    certain && !confirmed_absent && unresolved.is_empty(),
                ));
            }
            // A check that lost a generation race falls through to the
            // fetch under the live connection, as long as nothing has been
            // claimed or merged yet. Restarting re-reads the full input
            // first, so warm rows probed under the retired generation
            // never combine with the replacement fetch.
            if let Some(fresh) =
                self.recapture_cold_scope(&scope, claimed_any, scope_refreshes, || {})?
            {
                scope_refreshes += 1;
                scope = fresh;
                (probe_seq, certain) = self
                    .reread_cold_input(
                        &scope,
                        &jids,
                        &mut all_devices,
                        &mut pending,
                        &mut unresolved,
                    )
                    .await?;
                scope.ensure_current(self)?;
                continue;
            }
            debug!(
                "get_user_devices: Cache miss, fetching from network for {} unique users",
                pending.len()
            );
            let DeviceListClaim {
                lease,
                mut uncovered,
                mut covered,
                mut wait,
                stale_gap,
            } = self
                .inbound_queues()
                .adv_bootstrap()
                .claim_device_list_flights(
                    scope.generation,
                    std::mem::take(&mut pending),
                    probe_seq,
                    &self.device_topology,
                );
            claimed_any = true;
            // The joined publisher may need the permit a durability
            // hook holds, so the hook never waits on it. It fetches
            // the covered users itself instead: the metadata-only
            // publication path still refuses maintenance-required
            // replies inside the hook.
            if !wait.is_empty() && self.ensure_signal_maintenance_context().is_err() {
                uncovered = uncovered.iter().cloned().chain(covered.drain(..)).collect();
                wait.clear();
            }
            if uncovered.is_empty() {
                let (still_missing, seq, observed) = self
                    .wait_absorb_and_judge_refusal(&scope, &mut all_devices, covered, group, &wait)
                    .await?;
                certain &= observed;
                pending = still_missing;
                probe_seq = seq;
                continue;
            }
            let (led, fetched, observed) = Box::pin(self.cold_fetch_led(
                &scope,
                group,
                stale_gap,
                &uncovered,
                lease.clone(),
                lease.as_ref().map(|lease| lease.flight.clone()),
                &mut all_devices,
                routing,
            ))
            .await?;
            certain &= observed;
            drop(lease);
            self.merge_fetched_devices(
                &scope,
                &mut all_devices,
                &mut unresolved,
                &led,
                fetched,
                group,
            )
            .await?;
            scope.ensure_current(self)?;
            let (still_missing, seq, observed) = self
                .wait_absorb_and_judge_refusal(&scope, &mut all_devices, covered, group, &wait)
                .await?;
            certain &= observed;
            pending = still_missing;
            probe_seq = seq;
        }
    }

    /// Trim recheck, fetch, and refusal recording for one led batch.
    /// Returns the led subjects and fetched devices. Scope retirement
    /// stops the caller before any fetch error is returned.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    async fn cold_fetch_led<'a>(
        &self,
        scope: &ColdFetchScope,
        group: bool,
        stale_gap: bool,
        uncovered: &'a std::sync::Arc<[Jid]>,
        lease_share: Option<FlightLeaseShare>,
        flight: Option<std::sync::Arc<DeviceListFlight>>,
        all_devices: &mut Vec<Jid>,
        routing: Option<&wacore::client::context::GroupRoutingInfo>,
    ) -> Result<(std::borrow::Cow<'a, [Jid]>, Vec<Jid>, bool), DeviceSyncError> {
        // Recheck uncovered users only when topology moved during
        // the probe gap. Unrelated updates move it too, so this is
        // one bounded recheck, never a loop.
        let mut trimmed: Vec<Jid> = Vec::new();
        let mut certain = true;
        if stale_gap {
            let (devices, still_missing, observed) = race_scope_shutdown(
                scope,
                Box::pin(self.get_devices_from_registry_batch_with_certainty(uncovered, None)),
            )
            .await?;
            certain = observed;
            scope.ensure_current(self)?;
            self.remove_superseded_raced(scope, all_devices, &devices)
                .await?;
            scope.ensure_current(self)?;
            all_devices.extend(devices);
            trimmed = still_missing;
        }
        let led: std::borrow::Cow<[Jid]> = if stale_gap {
            std::borrow::Cow::Owned(trimmed)
        } else {
            std::borrow::Cow::Borrowed(uncovered)
        };
        let fetched = if stale_gap && led.is_empty() {
            Ok(DeviceListPublication {
                devices: Vec::new(),
                certain: true,
            })
        } else {
            let fetch_fut = async {
                if group {
                    // Keep the group-only sync out of the future carried by DM device lookups.
                    Box::pin(self.fetch_group_user_devices(
                        &led,
                        crate::cache::Freshness::CachePreferred,
                        lease_share.clone(),
                        routing,
                    ))
                    .await
                } else {
                    let subjects = match &led {
                        std::borrow::Cow::Borrowed(_) => uncovered.clone(),
                        std::borrow::Cow::Owned(missing) => {
                            std::sync::Arc::from(missing.as_slice())
                        }
                    };
                    self.fetch_user_devices_with_lease(subjects, lease_share)
                        .await
                        .map(|devices| DeviceListPublication {
                            devices,
                            certain: true,
                        })
                }
            };
            futures::pin_mut!(fetch_fut);
            let shutdown_fut = wacore::runtime::wait_for_shutdown(&scope.shutdown);
            futures::pin_mut!(shutdown_fut);
            match futures::future::select(fetch_fut, shutdown_fut).await {
                futures::future::Either::Left((fetched, _shutdown)) => fetched,
                futures::future::Either::Right(((), _remaining_fetch)) => {
                    // Shutdown won. The lookup future drops here. An
                    // admitted publication worker holds a lease share
                    // and settles detached; the flight retires only
                    // when that share drops with it.
                    return Err(not_connected_error());
                }
            }
        };
        // Record a server refusal for joiners before the lease drops, so
        // they return it instead of each re-sending the refused request.
        // The lease drops as soon as our fetch ends, win or lose: joiners
        // on our uncovered users never wait for flights we merely joined.
        if let Err(error) = &fetched
            && let Some(flight) = &flight
            && let Some(refusal) = server_refusal(error)
        {
            *flight
                .refusal
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(refusal);
        }
        // A retired scope stops here, before the fetch error is
        // returned, so a stale refusal from the dead connection never
        // reaches this caller as its outcome.
        scope.ensure_current(self)?;
        let fetched = fetched?;
        Ok((led, fetched.devices, certain && fetched.certain))
    }

    /// Wait for joined flights, absorb, then return a refusal only when
    /// its asked-for users intersect what is still missing.
    #[inline(never)]
    async fn wait_absorb_and_judge_refusal(
        &self,
        scope: &ColdFetchScope,
        all_devices: &mut Vec<Jid>,
        covered: Vec<Jid>,
        group: bool,
        wait: &[std::sync::Arc<DeviceListFlight>],
    ) -> Result<(Vec<Jid>, u64, bool), DeviceSyncError> {
        if !wait_device_list_flights(wait, &scope.shutdown).await || !scope.is_current(self) {
            return Err(not_connected_error());
        }
        let (still_missing, seq, observed) = self
            .absorb_covered_devices(scope, all_devices, covered)
            .await?;
        scope.ensure_current(self)?;
        if !still_missing.is_empty()
            && let Some(refusal) = shared_refusal_for(wait, &still_missing, group)
        {
            return Err(refusal_error(&refusal));
        }
        Ok((still_missing, seq, observed))
    }

    /// Capture the cold scope for an operation whose first registry read
    /// started at `generation_at_entry`. A retired generation stops the
    /// operation before any claim, so records read under the dead
    /// connection are never paired with a fetch on its replacement.
    fn cold_scope_for_miss(
        &self,
        generation_at_entry: u64,
    ) -> Result<ColdFetchScope, DeviceSyncError> {
        let scope = ColdFetchScope::capture(self);
        if scope.generation != generation_at_entry {
            return Err(not_connected_error());
        }
        Ok(scope)
    }

    /// Recapture the scope after a generation-only move, but only before
    /// this operation has claimed any flight and only once. A stale
    /// generation sample loses a skip decision; it must not lose the fetch
    /// itself to the live connection. A fired shutdown signal, with or
    /// without a generation move, never recaptures into a claim: the fresh
    /// signal is checked before it is handed back. Once a claim exists,
    /// retirement stops the operation instead of mixing results across
    /// connections.
    fn recapture_cold_scope(
        &self,
        scope: &ColdFetchScope,
        claimed_any: bool,
        refreshes: u32,
        before_capture: impl FnOnce(),
    ) -> Result<Option<ColdFetchScope>, DeviceSyncError> {
        if scope.is_current(self) {
            return Ok(None);
        }
        // A fired old signal stops the operation even when the generation
        // also moved. Real cleanup fires the old signal and installs a
        // fresh unfired one; recapturing into that fresh signal would
        // silently claim a replacement fetch for a caller whose
        // connection retired underneath it.
        if scope.shutdown.is_fired() {
            return Err(not_connected_error());
        }
        let current = self
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        if claimed_any || refreshes >= 1 || current == scope.generation {
            return Err(not_connected_error());
        }
        before_capture();
        let fresh = ColdFetchScope::capture(self);
        // Recheck the original signal after capture: cleanup can fire
        // it and install the fresh one while capture is subscribing, in
        // which case the fresh pair looks live but this operation's
        // connection already retired underneath it.
        if scope.shutdown.is_fired() || fresh.shutdown.is_fired() {
            return Err(not_connected_error());
        }
        Ok(Some(fresh))
    }

    /// Restart the cold operation's view after a pre-claim scope move:
    /// re-probe the preserved normalized subjects and re-partition from
    /// scratch. Subjects are never inferred back from returned devices,
    /// whose forms can lose the input's hosted namespace. Nothing has
    /// been claimed or hand-merged on this path, so replacing the
    /// running result wholesale cannot duplicate devices.
    #[inline(never)]
    async fn reread_cold_input(
        &self,
        scope: &ColdFetchScope,
        subjects: &[Jid],
        all_devices: &mut Vec<Jid>,
        pending: &mut Vec<Jid>,
        unresolved: &mut Vec<Jid>,
    ) -> Result<(u64, bool), DeviceSyncError> {
        let probe_seq = self.device_topology.current();
        let (devices, mut still_missing, certain) = race_scope_shutdown(
            scope,
            Box::pin(self.get_devices_from_registry_batch_with_certainty(subjects, None)),
        )
        .await?;
        wacore::types::jid::sort_dedup_by_user(&mut still_missing);
        *all_devices = devices;
        *pending = still_missing;
        unresolved.clear();
        Ok((probe_seq, certain))
    }

    /// Race a read-only superseded-device merge against the captured
    /// shutdown. The merge waits for the mapping mutex and then reads
    /// lookup keys, so an unraced wait would park the caller (and, on
    /// the trim path, its flight lease) past a fired signal. Callers
    /// recheck the scope after a successful merge.
    #[inline(never)]
    async fn remove_superseded_raced(
        &self,
        scope: &ColdFetchScope,
        cached: &mut Vec<Jid>,
        fetched: &[Jid],
    ) -> Result<(), DeviceSyncError> {
        race_scope_shutdown(
            scope,
            Box::pin(self.remove_superseded_cached_devices(cached, fetched)),
        )
        .await
    }

    /// Merge this caller's own fetch into the running result, carrying the
    /// led users the fetch did not resolve into `unresolved`. Counting
    /// resolved users by bare user and server is enough: every resolved
    /// user keeps device 0, and an undercount only costs a memo miss.
    #[inline(never)]
    async fn merge_fetched_devices(
        &self,
        scope: &ColdFetchScope,
        all_devices: &mut Vec<Jid>,
        unresolved: &mut Vec<Jid>,
        led_users: &[Jid],
        fetched: Vec<Jid>,
        group: bool,
    ) -> Result<(), DeviceSyncError> {
        // Only the group fallback consumes `unresolved`; ordinary
        // lookups skip the scan entirely.
        if group {
            let fetched_keys: std::collections::HashSet<_> =
                fetched.iter().map(device_list_account).collect();
            for user in led_users {
                if !fetched_keys.contains(&device_list_account(user)) {
                    unresolved.push(user.clone());
                }
            }
            // A user revalidated out of confirmed absence and then
            // resolved by this fetch leaves the unresolved set.
            unresolved.retain(|user| !fetched_keys.contains(&device_list_account(user)));
        }
        self.remove_superseded_raced(scope, all_devices, &fetched)
            .await?;
        all_devices.extend(fetched);
        Ok(())
    }

    /// Collect what joined flights published for `covered` users into the
    /// running result and return the users still missing, for this caller
    /// to fetch itself on the next pass, plus the completion sequence
    /// sampled before this probe for the next claim's stale-gap check.
    #[inline(never)]
    async fn absorb_covered_devices(
        &self,
        scope: &ColdFetchScope,
        all_devices: &mut Vec<Jid>,
        covered: Vec<Jid>,
    ) -> Result<(Vec<Jid>, u64, bool), DeviceSyncError> {
        let probe_seq = self.device_topology.current();
        let (devices, still_missing, certain) = race_scope_shutdown(
            scope,
            Box::pin(self.get_devices_from_registry_batch_with_certainty(&covered, None)),
        )
        .await?;
        self.remove_superseded_raced(scope, all_devices, &devices)
            .await?;
        all_devices.extend(devices);
        Ok((still_missing, probe_seq, certain))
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
        self.fetch_user_devices_with_freshness(
            jids.into(),
            crate::cache::Freshness::Refresh,
            None,
            None,
        )
        .await
    }

    pub(crate) async fn refresh_dm_native_phone_roster(
        &self,
        phone: &Jid,
        own: &Jid,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        let scope = ColdFetchScope::capture(self);
        if own.user != phone.user {
            race_scope_shutdown(&scope, self.refresh_user_devices(vec![own.to_non_ad()])).await??;
            scope.ensure_current(self)?;
        }
        let roster = race_scope_shutdown(&scope, self.read_dm_native_phone_roster(phone)).await?;
        scope.ensure_current(self)?;
        Ok(roster.unwrap_or_default())
    }

    async fn read_dm_native_phone_roster(&self, phone: &Jid) -> Option<Vec<Jid>> {
        use wacore::types::jid::JidExt as _;

        let continuity = &self.signal_cache.identity_continuity;
        let epoch = continuity.primary_snapshot();
        let request = DeviceListSpec::new(vec![phone.to_non_ad()], self.generate_request_id());
        let response = match self.execute_device_list_query(request, false, None).await {
            Ok(response) => response,
            Err(error) => {
                warn!(
                    "native phone roster lookup for {} failed: {error}",
                    phone.observe()
                );
                return None;
            }
        };
        if response
            .lid_mappings
            .iter()
            .any(|pair| pair.phone_number == phone.user)
        {
            return None;
        }
        let [list] = response.device_lists.as_slice() else {
            return None;
        };
        if !list.user.server.is_pn_family()
            || list.user.user != phone.user
            || list.devices.iter().any(|device| device.is_hosted)
        {
            return None;
        }

        // A native roster may authorize existing sessions. It must never
        // publish an alias or treat the signed envelope as authority on its own.
        let backend = self.persistence_manager.backend();
        let prior = backend.get_devices(&phone.user).await.ok()?;
        let bytes = list.key_index_bytes.as_ref()?.as_slice();
        let anchor = wacore::types::jid::adv_account_jid(phone).to_protocol_address();
        let key = self
            .signal_cache
            .get_identity(&anchor, backend.as_ref())
            .await
            .ok()
            .flatten()?;
        let key = IdentityKeyBytes::try_from(key.as_ref()).ok()?;
        let verified = wacore::adv::verify_key_index_list_typed(bytes, &key)?;
        if wacore::adv::effective_adv_account_type(verified.account_type())
            != waproto::whatsapp::ADVEncryptionType::E2EE
        {
            return None;
        }
        let decoded = verified.decoded();
        let timestamp = i64::try_from(decoded.timestamp).ok()?;
        if let Some(prior) = &prior
            && (signed_timestamp_bound(prior).is_some_and(|bound| timestamp < bound)
                || prior.raw_id.is_some_and(|raw_id| raw_id != decoded.raw_id))
        {
            return None;
        }
        if !continuity.unchanged_primary_for(epoch, [phone.user.as_str()]) {
            return None;
        }
        Some(
            project_adv_devices(list, Some(decoded), prior.as_ref())
                .into_iter()
                .filter(|device| {
                    device.device_id() == 0
                        || device
                            .key_index()
                            .is_some_and(|index| decoded.valid_indexes.contains(&index))
                })
                .map(|device| phone.with_device(device.device_id()))
                .collect(),
        )
    }

    /// Publish successful group sync results, then read the complete local fanout.
    /// An omitted or invalid user keeps its previous registry record.
    #[cfg(test)]
    pub(crate) async fn refresh_group_user_devices(
        &self,
        jids: Vec<Jid>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        self.refresh_group_user_devices_checked(jids, None)
            .await
            .map(|result| result.devices)
    }

    pub(crate) async fn refresh_group_user_devices_checked(
        &self,
        jids: Vec<Jid>,
        routing: Option<&wacore::client::context::GroupRoutingInfo>,
    ) -> Result<DeviceListPublication, DeviceSyncError> {
        let scope = routing.map(|_| ColdFetchScope::capture(self));
        let mut users: Vec<_> = jids.iter().map(Jid::to_non_ad).collect();
        wacore::types::jid::sort_dedup_by_user(&mut users);
        let mut result = self
            .fetch_group_user_devices(&users, crate::cache::Freshness::Refresh, None, routing)
            .await?;
        let candidates = Self::group_primary_fallback_candidates(&jids, &result.devices);
        let fallbacks = self.group_primary_fallback_devices(candidates).await;
        result.certain &= fallbacks.is_empty();
        result.devices.extend(fallbacks);
        if let Some(scope) = &scope {
            scope.ensure_current(self)?;
        }
        Ok(result)
    }

    async fn fetch_group_user_devices(
        &self,
        jids: &[Jid],
        freshness: crate::cache::Freshness,
        lease: Option<FlightLeaseShare>,
        routing: Option<&wacore::client::context::GroupRoutingInfo>,
    ) -> Result<DeviceListPublication, DeviceSyncError> {
        if jids.is_empty() {
            return Ok(DeviceListPublication {
                devices: Vec::new(),
                certain: true,
            });
        }
        let (own, account_revision) = self
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        let sender_scope = own
            .lid
            .as_ref()
            .zip(own.pn.as_ref())
            .filter(|(lid, phone)| {
                routing.is_some()
                    || jids
                        .iter()
                        .any(|jid| jid.is_same_chat_as(lid) || jid.is_same_chat_as(phone))
            })
            .map(|(lid, phone)| self.capture_paired_sender_scope(lid, phone, account_revision))
            .transpose()?;
        let sender_scope = sender_scope.as_ref();
        let sender = sender_scope.and_then(|scope| scope.group_sender.as_deref());
        let sender_subject =
            sender.and_then(|sender| jids.iter().find(|user| sender.contains_address(user)));
        let routing_scope = routing.map(|_| ColdFetchScope::capture(self));
        let verified_routing = routing.zip(routing_scope.as_ref());
        let mode = match freshness {
            crate::cache::Freshness::CachePreferred => DeviceListApplyMode::GroupRefresh,
            crate::cache::Freshness::Refresh => DeviceListApplyMode::StrictGroupRefresh,
        };
        let mut recovery_budget = GroupAdvRecoveryBudget {
            remaining: GROUP_ADV_RECOVERY_LIMIT,
            attempted: std::collections::HashSet::new(),
        };
        let mut pending: Option<Vec<Jid>> = None;
        for _ in 0..DEVICE_REFRESH_MAX_ATTEMPTS {
            if sender_scope.is_some_and(|scope| !scope.is_live(self)) {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            let attempt = pending.as_deref().unwrap_or(jids);
            // Alternate subjects only select the wire query. Registry
            // publication and the group's audience still use their original identities.
            let roster_users = match verified_routing {
                Some((routing, scope)) => {
                    self.group_device_wire_users(attempt, routing, scope, sender_scope)
                        .await?
                }
                None => attempt.to_vec(),
            };
            let mut wire_users = roster_users.clone();
            if let Some(sender) = sender
                && !wire_users
                    .iter()
                    .any(|jid| jid.is_same_chat_as(&sender.phone))
                && let Some(user) = wire_users
                    .iter_mut()
                    .find(|jid| jid.is_same_chat_as(&sender.lid))
            {
                *user = sender.phone.to_non_ad();
            }
            let mut cleanup_users = Vec::new();
            if let Some(scope) = sender_scope {
                // Saved rosters can be returned for omitted logical users.
                cleanup_users.extend(jids.iter().chain(&wire_users).cloned());
                self.drain_paired_refresh_cleanup(&cleanup_users, scope)
                    .await?;
            }
            let generation = self.device_topology.current();
            let authentication_epoch = self.signal_cache.identity_continuity.primary_snapshot();
            let mut response = match self
                .execute_device_list_query(
                    DeviceListSpec::new(wire_users, self.generate_request_id()),
                    false,
                    sender_scope,
                )
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    return Err(wrap_server_refusal(error.into(), attempt, false));
                }
            };
            if let Some((routing, scope)) = verified_routing
                && roster_users.as_slice() != attempt
                && self
                    .group_device_wire_users(attempt, routing, scope, sender_scope)
                    .await?
                    != roster_users
            {
                continue;
            }
            if let Some(sender) = sender {
                // The durable roster table is keyed by bare user. An address
                // in the other namespace cannot share a sender's storage key.
                response.device_lists.retain(|list| {
                    !sender.reserves_peer_key(&list.user, &list.user.user)
                        && (sender_subject.is_some() || !sender.contains_address(&list.user))
                });
                response
                    .lid_mappings
                    .retain(|pair| sender.accepts_mapping(&pair.phone_number, &pair.lid));
            }
            if let Some(refresh) = sender_scope
                && let Some(sender) = sender
            {
                let conflicts = self
                    .wait_in_refresh_scope(
                        refresh,
                        self.group_peer_conflicts(sender, &response, &response.lid_mappings),
                    )
                    .await?;
                Self::exclude_group_peer_conflicts(&mut response, &conflicts);
            }
            self.recover_group_adv_identities(
                &response,
                &mut recovery_budget,
                lease.clone(),
                freshness,
                sender_scope,
            )
            .await?;
            if let Some(mut result) = self
                .apply_device_list_response_in_epoch(
                    &response,
                    mode,
                    Some(generation),
                    Some(jids),
                    authentication_epoch,
                    lease.clone(),
                    sender_scope,
                )
                .await?
            {
                self.ensure_refresh_scope(sender_scope)?;
                self.fill_missing_group_device_rosters(
                    jids,
                    verified_routing,
                    sender_scope,
                    &mut result,
                )
                .await?;
                self.ensure_refresh_cleanup_complete(sender_scope, &cleanup_users)
                    .await?;
                return Ok(result);
            }
            if freshness != crate::cache::Freshness::CachePreferred {
                continue;
            }
            // After a topology conflict only a new response can settle the
            // translated sender. Other members can use the current registry.
            let read = self.get_group_registry_rosters(jids, routing, None, sender);
            let (devices, mut missing, certain) = match sender_scope {
                Some(scope) => self.wait_in_refresh_scope(scope, read).await?,
                None => read.await,
            };
            if let Some(subject) = sender_subject
                && !missing.iter().any(|jid| jid.is_same_chat_as(subject))
            {
                missing.push(subject.to_non_ad());
            }
            if missing.is_empty() {
                self.ensure_refresh_cleanup_complete(sender_scope, &cleanup_users)
                    .await?;
                return Ok(DeviceListPublication { devices, certain });
            }
            pending = Some(missing);
        }
        Err(DeviceSyncErrorKind::GroupRegistryRefreshConflict.into())
    }

    #[inline(never)]
    async fn group_peer_conflicts(
        &self,
        sender: &GroupSenderRoster,
        response: &DeviceListResponse,
        proposed: &[wacore::iq::usync::UsyncLidMapping],
    ) -> Vec<Jid> {
        let mut aliases = None;
        let mut conflicts = Vec::new();
        for list in &response.device_lists {
            let user = &list.user;
            if sender.contains_address(user)
                || !self
                    .resolve_lookup_keys_for_jid(user)
                    .await
                    .all_keys()
                    .any(|key| sender.reserves_peer_key(user, key))
            {
                continue;
            }
            // Staging can repair a colliding cached alias only through an
            // unambiguous replacement that owns neither reserved key.
            let aliases = aliases.get_or_insert_with(|| index_response_aliases(proposed));
            let account = (user.user.as_str(), user.server.user_server());
            let replacement = response_alias(aliases, account)
                .filter(|(key, _)| {
                    !sender.reserves_peer_key(user, account.0)
                        && !sender.reserves_peer_key(user, key)
                })
                .map(|(key, _)| {
                    if user.server.is_pn_family() {
                        (account.0, key)
                    } else {
                        (key, account.0)
                    }
                });
            if let Some((phone, lid)) = replacement
                && self
                    .device_list_mapping_owner_matches(phone, lid)
                    .await
                    .unwrap_or(false)
            {
                continue;
            }
            conflicts.push(user.to_non_ad());
        }
        conflicts
    }

    fn exclude_group_peer_conflicts(response: &mut DeviceListResponse, conflicts: &[Jid]) {
        if !conflicts.is_empty() {
            response.device_lists.retain(|list| {
                !conflicts
                    .iter()
                    .any(|user| user.is_same_chat_as(&list.user))
            });
            response.lid_mappings.retain(|pair| {
                !conflicts.iter().any(|user| {
                    (user.server.is_pn_family() && user.user == pair.phone_number)
                        || (user.server.is_lid_family() && user.user == pair.lid)
                })
            });
        }
    }

    #[inline(never)]
    async fn fill_missing_group_device_rosters(
        &self,
        users: &[Jid],
        routing: Option<(&wacore::client::context::GroupRoutingInfo, &ColdFetchScope)>,
        sender_scope: Option<&DeviceRefreshScope>,
        result: &mut DeviceListPublication,
    ) -> Result<(), DeviceSyncError> {
        let Some((routing, scope)) = routing else {
            return Ok(());
        };
        let sender = sender_scope.and_then(|scope| scope.group_sender.as_deref());
        let mut missing = Self::group_primary_fallback_candidates(users, &result.devices);
        missing.retain(|user| {
            user.server.is_lid_family()
                && sender.is_none_or(|sender| !sender.contains_address(user))
                && routing.phone_jid_for_lid_user(&user.user).is_some()
        });
        if !missing.is_empty() {
            let recover = self.get_group_registry_rosters(&missing, Some(routing), None, sender);
            let (devices, _, certain) = match sender_scope {
                Some(sender) => self.wait_in_refresh_scope(sender, recover).await?,
                None => race_scope_shutdown(scope, recover).await?,
            };
            result.devices.extend(devices);
            result.certain &= certain;
        }
        scope.ensure_current(self)
    }

    pub(crate) async fn fetch_status_devices_for_paired_sender(
        &self,
        lid: &Jid,
        phone: &Jid,
        revision: u64,
        users: Vec<Jid>,
        freshness: crate::cache::Freshness,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        let scope = self.capture_paired_sender_scope(lid, phone, revision)?;
        if !scope.is_live(self) {
            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        let mut users: Vec<_> = users.into_iter().map(Jid::into_non_ad).collect();
        wacore::types::jid::sort_dedup_by_user(&mut users);
        self.drain_paired_refresh_cleanup(&users, &scope).await?;
        let users: std::sync::Arc<[Jid]> = users.into();
        let mut devices = self
            .fetch_user_devices_with_freshness(users.clone(), freshness, None, Some(&scope))
            .await?;
        if !scope.is_live(self) {
            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        if !devices
            .iter()
            .any(|device| device.is_same_chat_as(lid) || device.is_same_chat_as(phone))
        {
            let (saved, _) = self.saved_sender_roster_in_scope(&scope, None).await?;
            devices.extend(saved.into_iter().flatten());
        }
        self.ensure_refresh_cleanup_complete(Some(&scope), &users)
            .await?;
        Ok(devices)
    }

    #[inline(never)]
    fn saved_sender_roster_in_scope<'a>(
        &'a self,
        scope: &'a DeviceRefreshScope,
        publication: Option<&'a crate::client::device_topology::DeviceRegistryMutationGuard<'_>>,
    ) -> wacore::runtime::BoxFuture<'a, Result<SavedSenderRoster, DeviceSyncError>> {
        Box::pin(async move {
            let sender = scope
                .group_sender
                .as_deref()
                .ok_or(DeviceSyncErrorKind::StaleDeviceResponse)?;
            self.wait_in_refresh_scope(
                scope,
                self.get_saved_paired_roster(&sender.lid, &sender.phone, publication),
            )
            .await?
        })
    }

    fn ensure_refresh_scope(
        &self,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<(), DeviceSyncError> {
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        Ok(())
    }

    pub(crate) async fn wait_in_refresh_scope<T>(
        &self,
        scope: &DeviceRefreshScope,
        read: impl Future<Output = T> + wacore::sync_marker::MaybeSend,
    ) -> Result<T, DeviceSyncError> {
        let mut read = std::pin::pin!(read);
        self.wait_in_refresh_scope_erased(scope, read.as_mut())
            .await
    }

    #[inline(never)]
    async fn wait_in_refresh_scope_erased<T>(
        &self,
        scope: &DeviceRefreshScope,
        mut read: crate::PinnedFuture<'_, T>,
    ) -> Result<T, DeviceSyncError> {
        use std::task::Poll;

        let mut retired = std::pin::pin!(async {
            loop {
                let changed = self.persistence_manager.save_notification().listen();
                if !scope.is_live(self) {
                    return;
                }
                changed.await;
            }
        });
        let mut shutdown = std::pin::pin!(wacore::runtime::wait_for_shutdown(&scope.shutdown));
        let result = std::future::poll_fn(|cx| {
            if shutdown.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(not_connected_error()));
            }
            if retired.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(DeviceSyncErrorKind::StaleDeviceResponse.into()));
            }
            read.as_mut().poll(cx).map(Ok)
        })
        .await?;
        self.ensure_refresh_scope(Some(scope))?;
        Ok(result)
    }

    pub(crate) fn capture_paired_sender_scope(
        &self,
        lid: &Jid,
        phone: &Jid,
        account_revision: u64,
    ) -> Result<DeviceRefreshScope, DeviceSyncError> {
        let connection = self
            .capture_connection_scope()
            .map_err(|_| not_connected_error())?;
        let client = self
            .self_weak
            .get()
            .ok_or_else(not_connected_error)?
            .clone();
        let revision = {
            let published = self.persistence_manager.lock_published_snapshot();
            if published.account_revision() != account_revision
                || published.device().pn.as_ref() != Some(phone)
                || published.device().lid.as_ref() != Some(lid)
            {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
            self.persistence_manager.group_sender_revision()
        };
        let account = phone.to_non_ad();
        let epoch = self
            .pending_device_sync
            .bound_epoch(&account, account_revision);
        Ok(DeviceRefreshScope {
            client,
            generation: connection.generation,
            shutdown: connection.shutdown,
            socket: connection.socket,
            account: Some(account),
            epoch,
            account_revision,
            group_sender: Some(std::sync::Arc::new(GroupSenderRoster {
                lid: lid.clone(),
                phone: phone.clone(),
                revision,
            })),
        })
    }

    /// Recover rotated contacts individually before the group topology CAS.
    /// A successful recovery invalidates the old batch generation; failures
    /// leave that contact's old record available while valid peers still apply.
    async fn recover_group_adv_identities(
        &self,
        response: &DeviceListResponse,
        budget: &mut GroupAdvRecoveryBudget,
        lease: Option<FlightLeaseShare>,
        freshness: crate::cache::Freshness,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<(), DeviceSyncError> {
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        for list in &response.device_lists {
            if list.devices.iter().any(|device| device.is_hosted) {
                continue;
            }
            let Some(bytes) = list.key_index_bytes.as_ref().map(|bytes| bytes.as_slice()) else {
                continue;
            };
            let (identity, slots_differ) = {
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
                (identity, self.identity_slots_differ(&list.user).await)
            };
            if (slots_differ && freshness == crate::cache::Freshness::CachePreferred)
                || wacore::adv::verify_key_index_list(bytes, &identity).is_some()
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
                std::sync::Arc::from(vec![list.user.clone()]),
                crate::cache::Freshness::Refresh,
                lease.clone(),
                scope,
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
        Ok(())
    }

    /// Keep partial group results and omitted members under one topology CAS.
    #[cfg(test)]
    async fn try_process_group_device_list_response(
        &self,
        response: &DeviceListResponse,
        users: &[Jid],
        topology_generation: u64,
    ) -> Result<Option<Vec<Jid>>, DeviceSyncError> {
        self.apply_device_list_response_in_epoch(
            response,
            DeviceListApplyMode::GroupRefresh,
            Some(topology_generation),
            Some(users),
            self.signal_cache.identity_continuity.primary_snapshot(),
            None,
            None,
        )
        .await
        .map(|result| result.map(|result| result.devices))
    }

    async fn fetch_user_devices_with_lease(
        &self,
        jids: std::sync::Arc<[Jid]>,
        lease: Option<FlightLeaseShare>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        self.fetch_user_devices_with_freshness(
            jids,
            crate::cache::Freshness::CachePreferred,
            lease,
            None,
        )
        .await
    }

    #[cfg(test)]
    async fn fetch_user_devices(&self, jids: Vec<Jid>) -> Result<Vec<Jid>, DeviceSyncError> {
        self.fetch_user_devices_with_lease(jids.into(), None).await
    }

    async fn fetch_user_devices_scoped(
        &self,
        jids: Vec<Jid>,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        self.fetch_user_devices_with_freshness(
            jids.into(),
            crate::cache::Freshness::CachePreferred,
            None,
            scope,
        )
        .await
    }

    /// Retry one failed ADV identity authoritatively, then rebuild its batch.
    #[inline(never)]
    fn fetch_user_devices_with_freshness<'s>(
        &'s self,
        jids: std::sync::Arc<[Jid]>,
        freshness: crate::cache::Freshness,
        lease: Option<FlightLeaseShare>,
        scope: Option<&'s DeviceRefreshScope>,
    ) -> wacore::runtime::BoxFuture<'s, Result<Vec<Jid>, DeviceSyncError>> {
        // Cache misses and explicit refreshes reuse one retry/recovery body.
        Box::pin(async move {
            let originals = jids.clone();
            match self
                .fetch_user_devices_once(jids, freshness, lease.clone(), scope, false)
                .await
            {
                Ok(devices) => Ok(devices),
                Err(error) => {
                    let failure = error.into_adv_error()?;
                    let user = failure.user.into_non_ad();
                    // Strict refresh bypasses the cached list. Keep the previous
                    // record until verification so normal application can compare
                    // devices/raw_id and clean up removed devices and identity resets.
                    let refreshed = self
                        .fetch_user_devices_once(
                            std::sync::Arc::from(vec![user.clone()]),
                            crate::cache::Freshness::Refresh,
                            lease.clone(),
                            scope,
                            true,
                        )
                        .await;
                    let refreshed = match refreshed {
                        Ok(devices) => devices,
                        Err(error) => {
                            match Box::pin(self.recover_ordinary_adv_identity(
                                error,
                                lease.clone(),
                                scope,
                            ))
                            .await
                            {
                                Ok(devices) => devices,
                                Err(error) => {
                                    return Err(translate_refusal_subjects(
                                        error,
                                        &originals,
                                        &failure.response.lid_mappings,
                                    ));
                                }
                            }
                        }
                    };
                    if failure.response.device_lists.len() == 1 {
                        return Ok(refreshed);
                    }
                    let response_users: Vec<Jid> = failure
                        .response
                        .device_lists
                        .into_iter()
                        .map(|list| list.user)
                        .collect();
                    let mut devices = match self
                        .fetch_user_devices_once(
                            response_users.into(),
                            freshness,
                            lease.clone(),
                            scope,
                            false,
                        )
                        .await
                    {
                        Ok(devices) => devices,
                        Err(error) => {
                            return Err(translate_refusal_subjects(
                                error,
                                &originals,
                                &failure.response.lid_mappings,
                            ));
                        }
                    };
                    let complete_paired = freshness == crate::cache::Freshness::Refresh
                        && scope.is_some_and(|scope| scope.group_sender.is_some());
                    if !complete_paired && !self.device_list_contains_user(&devices, &user).await {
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
        lease: Option<FlightLeaseShare>,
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
                .and_then(|list| list.key_index_bytes.as_ref().map(|bytes| bytes.as_slice()))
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
            let devices = client
                .apply_owned_device_list_response(
                    response,
                    DeviceListApplyMode::StrictRefresh,
                    Some(generation),
                    None,
                    DeviceListAuthentication {
                        prepared: Vec::new(),
                        primary_epoch: failure.authentication_epoch,
                        lease,
                        scope: scope.cloned(),
                    },
                    Some(recovered),
                )
                .await?
                .ok_or(DeviceSyncErrorKind::DeviceTopologyChangedDuringRecovery)?
                .devices;
            if let Some(sender) = scope.and_then(|scope| scope.group_sender.as_deref()) {
                Self::validate_paired_refresh_primaries(
                    sender,
                    std::slice::from_ref(user),
                    &devices,
                    &failure.response.lid_mappings,
                )?;
            }
            Ok(devices)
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
            // Recovery replaces both slots with a freshly signed primary, so two
            // stored keys that disagree do not matter for a pair already known.
            // A first response-supplied alias must not carry another key in.
            let valid = basis.observed_alias.is_some() || previous.is_none() || previous == primary;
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
        let spec = if require_complete {
            DeviceListQuery::Complete(spec.require_complete_response())
        } else {
            DeviceListQuery::Partial(spec)
        };
        self.execute_streaming_scoped(spec, connection.as_ref())
            .await
    }

    #[inline(never)]
    fn validate_paired_refresh_primaries(
        sender: &GroupSenderRoster,
        users: &[Jid],
        devices: &[Jid],
        mappings: &[wacore::usync::UsyncLidMapping],
    ) -> Result<(), DeviceSyncError> {
        let primaries: std::collections::HashSet<_> = devices
            .iter()
            .filter(|device| {
                device.device == 0 && !device.is_hosted() && !sender.contains_address(device)
            })
            .map(|device| (device.user.as_str(), device.server.user_server()))
            .collect();
        let mut aliases = None;
        for user in users.iter().filter(|user| !sender.contains_address(user)) {
            let requested = (user.user.as_str(), user.server.user_server());
            if primaries.contains(&requested) {
                continue;
            }
            // The complete reply already allowed its reciprocal wire alias
            // to answer this request. Check that the applied roster kept it.
            let aliases = aliases.get_or_insert_with(|| index_response_aliases(mappings));
            if response_alias(aliases, requested).is_none_or(|alias| !primaries.contains(&alias)) {
                return Err(DeviceSyncErrorKind::EmptyDeviceListForUser(user.clone()).into());
            }
        }
        Ok(())
    }

    /// Fetch and verify a device list without starting ADV recovery recursively.
    #[inline(never)]
    fn fetch_user_devices_once<'s>(
        &'s self,
        mut subjects: std::sync::Arc<[Jid]>,
        freshness: crate::cache::Freshness,
        lease: Option<FlightLeaseShare>,
        scope: Option<&'s DeviceRefreshScope>,
        targeted_recovery: bool,
    ) -> wacore::runtime::BoxFuture<'s, Result<Vec<Jid>, DeviceSyncError>> {
        // Initial lookup, targeted refresh and batch rebuild all poll the same
        // query/application implementation instead of embedding three copies.
        // Subjects ride in an Arc so a refusal can name them without a
        // success-path copy; the spec still takes its own Vec.
        Box::pin(async move {
            if subjects.is_empty() {
                return Ok(Vec::new());
            }
            let original_subjects = subjects.clone();
            let mut retry_mappings: Vec<wacore::usync::UsyncLidMapping> = Vec::new();
            // One bounded loop for both freshness modes. The
            // generation is sampled before the IQ and checked again
            // under the Map and Registry guards inside the apply
            // machinery, so a commit landing at any point while this
            // worker waits cannot be overwritten by the stale reply.
            // A touched response refetches boundedly, unless its
            // primary identity retired in the meantime, which stays
            // terminal through the normal apply path. CachePreferred
            // replies stay partial and keep the original requested
            // set across retries. Strict replies require completeness
            // and retry with the responding identities.
            let complete = freshness == crate::cache::Freshness::Refresh;
            let requested_ids: Vec<(wacore_binary::CompactString, wacore_binary::Server)> =
                if complete {
                    Vec::new()
                } else {
                    subjects
                        .iter()
                        .map(|jid| (jid.user.clone(), jid.server))
                        .collect::<Vec<_>>()
                };
            for attempt in 0..DEVICE_REFRESH_MAX_ATTEMPTS {
                if scope.is_some_and(|scope| !scope.is_live(self)) {
                    return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
                }
                let topology_generation = self.device_topology.current();
                let sid = self.generate_request_id();
                let authentication_epoch = self.signal_cache.identity_continuity.primary_snapshot();
                let response = match self
                    .execute_device_list_query(
                        DeviceListSpec::new(subjects.to_vec(), sid),
                        complete,
                        scope,
                    )
                    .await
                {
                    Ok(response) => response,
                    Err(error) => {
                        let refusal =
                            wrap_server_refusal(error.into(), &subjects, targeted_recovery);
                        // A retry after a lost topology check asks for the
                        // canonical JIDs from the prior response, which can
                        // differ in namespace from this call's subjects.
                        // Carry that response's mappings into refusal
                        // attribution instead of naming only the retry JIDs.
                        return Err(if attempt > 0 {
                            translate_refusal_subjects(refusal, &original_subjects, &retry_mappings)
                        } else {
                            refusal
                        });
                    }
                };
                if scope.is_some_and(|scope| !scope.is_live(self)) {
                    return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
                }
                let processed = self
                    .try_process_refreshed_device_list_response_in_epoch(
                        &response,
                        freshness,
                        topology_generation,
                        authentication_epoch,
                        lease.clone(),
                        scope,
                    )
                    .await;
                if let Some(devices) = processed? {
                    if complete
                        && let Some(sender) = scope.and_then(|scope| scope.group_sender.as_deref())
                    {
                        Self::validate_paired_refresh_primaries(
                            sender,
                            &subjects,
                            &devices,
                            &response.lid_mappings,
                        )?;
                    }
                    return Ok(devices);
                }
                if scope.is_some_and(|scope| scope.requires_flush_ack() || !scope.is_live(self)) {
                    return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
                }
                if !complete && scope.is_none() {
                    let mut epoch_users: Vec<String> = Vec::new();
                    for mapping in &response.lid_mappings {
                        epoch_users.push(mapping.phone_number.to_string());
                        epoch_users.push(mapping.lid.to_string());
                    }
                    for list in &response.device_lists {
                        epoch_users.push(list.user.user.to_string());
                        if let Some(phone) = self
                            .lid_pn_cache
                            .get_phone_number_compact(&list.user.user)
                            .await
                        {
                            epoch_users.push(phone.to_string());
                        }
                        if let Some(lid) = self.lid_pn_cache.get_current_lid(&list.user.user).await
                        {
                            epoch_users.push(lid.to_string());
                        }
                    }
                    if !self.signal_cache.identity_continuity.unchanged_primary_for(
                        authentication_epoch,
                        epoch_users.iter().map(String::as_str),
                    ) {
                        // A topology-conflicted signed reply replays
                        // through the unchecked fallback only when
                        // staging can terminal-protect every row: hosted
                        // rows keep staging's epoch check, and ordinary
                        // signed rows whose own epoch changed re-verify
                        // (or fail into identity recovery) under the
                        // current identity plus the monotonic signed
                        // bound. An ordinary signed row whose epoch is
                        // intact while another account's epoch changed
                        // is exactly the rollback case: a concurrent
                        // writer may have published this roster under
                        // the same key. Those batches fall through to
                        // the bounded refetch below. Unsigned rows have
                        // no signature for staging's epoch check to
                        // protect, so a reply begun before the retirement
                        // would reach the planner and flip a stored HOSTED
                        // type back to E2EE; stay terminal for those
                        // accounts instead, and only replay when every
                        // unsigned row's own epoch is still intact.
                        let mut replay_signed = true;
                        for list in &response.device_lists {
                            if list.key_index_bytes.is_none()
                                || list.devices.iter().any(|device| device.is_hosted)
                            {
                                continue;
                            }
                            let mut users = vec![list.user.user.to_string()];
                            if let Some(phone) = self
                                .lid_pn_cache
                                .get_phone_number_compact(&list.user.user)
                                .await
                            {
                                users.push(phone.to_string());
                            }
                            if let Some(lid) =
                                self.lid_pn_cache.get_current_lid(&list.user.user).await
                            {
                                users.push(lid.to_string());
                            }
                            if self.signal_cache.identity_continuity.unchanged_primary_for(
                                authentication_epoch,
                                users.iter().map(String::as_str),
                            ) {
                                replay_signed = false;
                                break;
                            }
                        }
                        // A mapping no device row in this reply
                        // speaks for has no row staging can
                        // terminal-protect: replaying would learn it
                        // past the topology rejection that already
                        // fired. Those replies refetch instead.
                        let mapping_covered = response.lid_mappings.iter().all(|mapping| {
                            response.device_lists.iter().any(|list| {
                                list.user.user.as_str() == mapping.phone_number.as_str()
                                    || list.user.user.as_str() == mapping.lid.as_str()
                            })
                        });
                        if replay_signed && mapping_covered {
                            for list in &response.device_lists {
                                if list.key_index_bytes.is_some() {
                                    continue;
                                }
                                let mut users = vec![list.user.user.to_string()];
                                if let Some(phone) = self
                                    .lid_pn_cache
                                    .get_phone_number_compact(&list.user.user)
                                    .await
                                {
                                    users.push(phone.to_string());
                                }
                                if let Some(lid) =
                                    self.lid_pn_cache.get_current_lid(&list.user.user).await
                                {
                                    users.push(lid.to_string());
                                }
                                if !self.signal_cache.identity_continuity.unchanged_primary_for(
                                    authentication_epoch,
                                    users.iter().map(String::as_str),
                                ) {
                                    return Err(
                                    DeviceSyncErrorKind::PrimaryIdentityRetiredBeforePublication
                                        .into(),
                                );
                                }
                            }
                            return self
                                .process_device_list_response_in_epoch(
                                    &response,
                                    freshness,
                                    None,
                                    authentication_epoch,
                                    lease.clone(),
                                    scope,
                                )
                                .await;
                        }
                    }
                }
                if attempt + 1 == DEVICE_REFRESH_MAX_ATTEMPTS {
                    return Err(DeviceSyncErrorKind::AuthoritativeRefreshConflict.into());
                }
                if scope.is_some() {
                    // Retry a live sender scope with its original wire subjects.
                    subjects = original_subjects.clone();
                    continue;
                }
                retry_mappings.extend(response.lid_mappings.iter().cloned());
                subjects = if complete {
                    response
                        .device_lists
                        .into_iter()
                        .map(|user| user.user)
                        .collect::<Vec<_>>()
                } else {
                    requested_ids
                        .iter()
                        .map(|(user, server)| Jid {
                            user: user.clone(),
                            server: *server,
                            ..Default::default()
                        })
                        .collect()
                }
                .into();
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
        lease: Option<FlightLeaseShare>,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        self.apply_device_list_response_in_epoch(
            response,
            freshness.into(),
            topology_generation,
            None,
            authentication_epoch,
            lease,
            scope,
        )
        .await
        .and_then(|result| {
            result
                .map(|result| result.devices)
                .ok_or_else(|| DeviceSyncErrorKind::StaleDeviceResponse.into())
        })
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
        lease: Option<FlightLeaseShare>,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<Option<Vec<Jid>>, DeviceSyncError> {
        self.apply_device_list_response_in_epoch(
            response,
            freshness.into(),
            Some(topology_generation),
            None,
            authentication_epoch,
            lease,
            scope,
        )
        .await
        .map(|result| result.map(|result| result.devices))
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
        Box::pin(async move {
            self.apply_device_list_response_in_epoch(
                response,
                mode,
                topology_generation,
                group_users,
                self.signal_cache.identity_continuity.primary_snapshot(),
                None,
                None,
            )
            .await
            .map(|result| result.map(|result| result.devices))
        })
    }

    /// The token belongs to the request, including when continuity was unavailable.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_device_list_response_in_epoch<'a>(
        &'a self,
        response: &'a DeviceListResponse,
        mode: DeviceListApplyMode,
        topology_generation: Option<u64>,
        group_users: Option<&'a [Jid]>,
        authentication_epoch: Option<u64>,
        lease: Option<FlightLeaseShare>,
        scope: Option<&'a DeviceRefreshScope>,
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<DeviceListPublication>, DeviceSyncError>>
    {
        // Share admission and hosted-worker dispatch across strict, cached and
        // group response callers, just as the guarded publication body is shared.
        Box::pin(async move {
            let prepared = DeviceListAuthentication {
                // Boxed: identity preparation is a large cold state
                // machine; embedding it inflates every apply future.
                prepared: Box::pin(self.prepare_device_list_identities(response, mode, scope))
                    .await?,
                primary_epoch: authentication_epoch,
                lease,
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
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<DeviceListPublication>, DeviceSyncError>>
    {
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
    ) -> wacore::runtime::BoxFuture<'static, Result<Option<DeviceListPublication>, DeviceSyncError>>
    {
        Box::pin(async move {
            let (mut send, receive) = futures::channel::oneshot::channel();
            let runtime = self.runtime.clone();
            runtime.spawn_detached(Box::pin(async move {
                // Holding the leader's lease share keeps its flight
                // registered until this worker settles, even if the
                // leader already returned on shutdown.
                let _lease_hold = prepared.lease.clone();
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
    ) -> wacore::runtime::BoxFuture<'static, Result<Option<DeviceListPublication>, DeviceSyncError>>
    {
        Box::pin(async move {
            self.ensure_signal_maintenance_context()?;
            let (send, receive) = futures::channel::oneshot::channel();
            let runtime = self.runtime.clone();
            runtime.spawn_detached(Box::pin(async move {
                // Holding the leader's lease share keeps its flight
                // registered until this worker settles, even if the
                // leader already returned on shutdown.
                let _lease_hold = prepared.lease.clone();
                let reactions = AdvIdentityReactions::default();
                let result = async {
                    let mut topology_generation = topology_generation;
                    for attempt in 0..DEVICE_REFRESH_MAX_ATTEMPTS {
                        let result = self
                            .apply_device_list_response_inner(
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
                            .await;
                        if let Err(error) = &result
                            && error.is_ownership_busy()
                            && attempt + 1 < DEVICE_REFRESH_MAX_ATTEMPTS
                        {
                            // The busy error carries the topology
                            // generation sampled under this attempt's
                            // guards, so its own eviction and learn
                            // records fall at or below it. Resuming
                            // CachePreferred from it keeps the retry
                            // from rejecting itself, while later records
                            // still reject as concurrent. Strict modes
                            // keep the original generation and let their
                            // caller refetch instead.
                            if mode == DeviceListApplyMode::CachePreferred
                                && let Some(generation) = error.ownership_busy_generation()
                            {
                                topology_generation = Some(generation);
                            }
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
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<DeviceListPublication>, DeviceSyncError>>
    {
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
            let cleanup_sender = CleanupSenderOrigin::capture(self);
            let recovered_identity = identities.recovered;
            let group_sender = identities
                .refresh_scope
                .and_then(|scope| scope.group_sender.as_deref());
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
                                        .filter(|user| {
                                            dropped.contains(user.user.as_str())
                                                || group_sender.is_some_and(|sender| {
                                                    user.is_same_chat_as(&sender.lid)
                                                        && dropped
                                                            .contains(sender.phone.user.as_str())
                                                })
                                        })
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
                } else if self.device_topology.current() != generation {
                    let members = device_response_users(response);
                    if self
                        .device_topology
                        .touched_since(generation, std::slice::from_ref(&members))
                        .is_none_or(|touched| touched[0])
                    {
                        return Ok(None);
                    }
                }
            }
            if let Some(refresh) = identities.refresh_scope
                && let Some(sender) = group_sender
            {
                // A mapping can change between the recovery lookup and admission.
                let candidate = filtered_response.as_ref().unwrap_or(response);
                let conflicts = self
                    .wait_in_refresh_scope(
                        refresh,
                        self.group_peer_conflicts(sender, candidate, &candidate.lid_mappings),
                    )
                    .await?;
                if !conflicts.is_empty() {
                    let filtered = filtered_response.get_or_insert_with(|| response.clone());
                    Self::exclude_group_peer_conflicts(filtered, &conflicts);
                    filtered_prepared
                        .get_or_insert_with(|| identities.prepared.to_vec())
                        .retain(|(user, _)| {
                            !conflicts
                                .iter()
                                .any(|conflict| conflict.is_same_chat_as(user))
                        });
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
            let has_proposed_mappings = !response.lid_mappings.is_empty();
            let staged = if !has_proposed_mappings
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
            if let Some(started) = identities.publication_started {
                // Mapping and registry publication can initiate host writes.
                // Retain ordering through every ACK despite cancellation.
                started.store(true, std::sync::atomic::Ordering::Release);
            }
            self.learn_device_list_mappings_guarded(response, &mapping_guard)
                .await?;
            if let Some(recovered) = recovered_identity {
                recovered
                    .snapshot
                    .validate_primary_epoch(&self.signal_cache.identity_continuity)?;
            }
            let peer_conflicts = match identities
                .refresh_scope
                .zip(group_sender)
                .filter(|_| has_proposed_mappings)
            {
                Some((refresh, sender)) => {
                    self.wait_in_refresh_scope(
                        refresh,
                        self.group_peer_conflicts(sender, response, &[]),
                    )
                    .await?
                }
                None => Vec::new(),
            };
            let peer_conflicts_with_sender = |user: &Jid| {
                peer_conflicts
                    .iter()
                    .any(|conflict| conflict.is_same_chat_as(user))
            };
            let mut rejected = Vec::new();
            for (user, identity) in identities.prepared {
                if peer_conflicts_with_sender(user) {
                    continue;
                }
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
            let rejected_user =
                |user: &Jid| rejected.contains(&user) || peer_conflicts_with_sender(user);
            let accepted = if rejected.is_empty() && peer_conflicts.is_empty() {
                std::borrow::Cow::Borrowed(response)
            } else {
                let mut accepted = response.clone();
                accepted
                    .device_lists
                    .retain(|list| !rejected_user(&list.user));
                std::borrow::Cow::Owned(accepted)
            };
            let row_evidence = staged.as_ref().map(|staged| {
                if rejected.is_empty() && peer_conflicts.is_empty() {
                    std::borrow::Cow::Borrowed(staged.evidence.as_slice())
                } else {
                    std::borrow::Cow::Owned(
                        staged
                            .response
                            .device_lists
                            .iter()
                            .zip(&staged.evidence)
                            .filter(|(list, _)| !rejected_user(&list.user))
                            .map(|(_, evidence)| evidence.clone())
                            .collect(),
                    )
                }
            });
            let plan = Box::pin(self.plan_device_list_response_guarded(
                &accepted,
                mode,
                &registry_guard,
                identities,
                maintenance,
                DeviceListPlanEvidence {
                    rows: row_evidence.as_deref(),
                    cleanup_sender: Some(cleanup_sender),
                },
            ))
            .await?;
            let mut eviction_keys = Vec::new();
            for update in plan
                .identity_updates
                .iter()
                .filter(|update| update.changes_trust())
            {
                eviction_keys.extend(self.device_registry_lookup_keys(update.user).await);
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
                let eviction_members = device_response_users(response);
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
                        .unchanged_for(generation, &eviction_members);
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
                            .unchanged_for(generation, &eviction_members);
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
                                == expected.as_ref().map(|key| key.as_bytes() as &[u8]);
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
            let Some(users) = group_users else {
                return Ok(Some(DeviceListPublication {
                    devices,
                    certain: true,
                }));
            };
            // Include omitted group users under the same publication guards.
            let mut sender_subjects = users
                .iter()
                .filter(|user| group_sender.is_some_and(|sender| sender.contains_address(user)));
            let requested = group_sender.map_or_else(
                || std::borrow::Cow::Borrowed(users),
                |sender| {
                    std::borrow::Cow::Owned(
                        users
                            .iter()
                            .filter(|user| !sender.contains_address(user))
                            .cloned()
                            .collect(),
                    )
                },
            );
            let read = self.get_group_registry_rosters(
                &requested,
                None,
                Some(&registry_guard),
                group_sender,
            );
            let (mut roster, mut missing, mut certain) = match identities.refresh_scope {
                Some(refresh) => self.wait_in_refresh_scope(refresh, read).await?,
                None => read.await,
            };
            if let Some(first) = sender_subjects.next() {
                let devices = if let Some(refresh) = identities.refresh_scope
                    && devices.is_empty()
                {
                    let (saved, observed) = self
                        .saved_sender_roster_in_scope(refresh, Some(&registry_guard))
                        .await?;
                    certain &= observed;
                    saved.unwrap_or_default()
                } else {
                    devices
                };
                for subject in std::iter::once(first).chain(sender_subjects) {
                    if devices.is_empty() {
                        certain = false;
                        missing.push(subject.to_non_ad());
                    } else {
                        roster.extend(devices.iter().map(|device| {
                            subject.with_device_hosting(device.device, device.is_hosted())
                        }));
                    }
                }
            }
            // For cache-preferred calls, retry only accounts whose
            // response we dropped and whose cache cannot answer.
            if dropped_group_users.iter().any(|dropped| {
                missing
                    .iter()
                    .any(|absent| absent.user == dropped.user && absent.server == dropped.server)
            }) {
                debug!("group device-list refresh retrying after a dropped member stayed absent");
                return Ok(None);
            }
            Ok(Some(DeviceListPublication {
                devices: roster,
                certain,
            }))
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

    #[inline(never)]
    async fn device_list_mapping_owner_matches(
        &self,
        phone: &str,
        lid: &str,
    ) -> Result<bool, wacore::store::error::StoreError> {
        Ok(self
            .persistence_manager
            .backend_ref()
            .get_lid_mapping(lid)
            .await?
            .is_none_or(|owner| owner.lid == lid && owner.phone_number == phone))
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
            let index = accounts.track(&list.user.with_device(0));
            accounts.rows[index].offered_signed_list |= list.key_index_bytes.is_some();
        }
        let mut proposed = HashMap::new();
        let mut edges = Vec::new();
        for mapping in &response.lid_mappings {
            let pn = Jid::pn(mapping.phone_number.as_str());
            let lid = Jid::lid(mapping.lid.as_str());
            // A cold cache is not proof that this LID is unowned. Historical
            // LIDs for this PN remain allowed; another durable PN owner does not.
            if !self
                .device_list_mapping_owner_matches(&pn.user, &lid.user)
                .await?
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
        // One-way edges neither reciprocal nor hosted sibling,
        // out of `current`; only identity proof clears them.
        let mut contradictory: Vec<(Jid, Jid, Option<Jid>)> = Vec::new();
        let mut proposed_only = Vec::new();
        let initial_users: Vec<_> = accounts.rows.iter().map(|row| row.user.clone()).collect();
        for user in initial_users {
            if let Some(alias) = self.device_list_identity_alias(&user).await {
                // Only a reciprocal alias enters `current`: a hosted
                // sibling resolves to the plain account, whose alias
                // need not point back, and downstream consumers must
                // not treat that one-way edge as ownership.
                let reverse = self.device_list_identity_alias(&alias).await;
                if reverse.as_ref() == Some(&user) {
                    edges.push((user.clone(), alias.clone()));
                    current.insert(alias.clone(), user.clone());
                    current.insert(user.clone(), alias.clone());
                } else {
                    let plain = wacore::types::jid::adv_account_jid(&user);
                    // Hosted sibling exempt only while reverse agrees.
                    let hosted_sibling = plain != user
                        && (reverse.as_ref() == Some(&plain)
                            || (reverse.is_none()
                                && staged_mapping(&proposed, &plain) == Some(&alias)));
                    let proposed_pair =
                        reverse.is_none() && staged_mapping(&proposed, &user) == Some(&alias);
                    // Eviction exempts only unsigned rows.
                    let signed = [&user, &alias].into_iter().any(|address| {
                        accounts
                            .row(address)
                            .is_some_and(|row| row.offered_signed_list)
                    });
                    let evicted_reverse = !signed
                        && reverse.is_none()
                        && staged_mapping(&proposed, &user).is_none()
                        && staged_mapping(&proposed, &alias).is_none()
                        && staged_mapping(&proposed, &plain).is_none();
                    if signed && reverse.is_none() && (hosted_sibling || proposed_pair) {
                        proposed_only.push((user.clone(), plain, alias.clone()));
                    }
                    let contradicts_mapping = !hosted_sibling && !proposed_pair && !evicted_reverse;
                    if contradicts_mapping && let Some(partner) = &reverse {
                        accounts.track(partner);
                    }
                    if contradicts_mapping {
                        contradictory.push((user.clone(), alias.clone(), reverse));
                    }
                }
                accounts.track(&alias);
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
            // Each account contributes its canonical key only (LID slot
            // wins; a stale PN key is fallback, never an independent
            // constraint), including a contradictory old alias.
            let canonical = |user: &Jid, partner: Option<&Jid>| {
                account_identity::lid_slot_first(
                    user,
                    staged_identity(&accounts, user),
                    partner.and_then(|partner| staged_identity(&accounts, partner)),
                )
            };
            let endpoint_keys = [
                canonical(&pn, staged_mapping(&current, &pn)),
                canonical(&lid, staged_mapping(&current, &lid)),
            ];
            let old_keys = contradictory
                .iter()
                .filter(|(user, _, _)| user == &pn || user == &lid)
                .map(|(_, alias, partner)| canonical(alias, partner.as_ref()));
            let mut keys = endpoint_keys.into_iter().chain(old_keys).flatten();
            if keys
                .next()
                .is_some_and(|anchor| keys.any(|key| key != anchor))
            {
                accounts.reject(&pn);
                accounts.reject(&lid);
            }
        }
        // `device_list_account_identity` over the staged rows: the LID key wins
        // for a pair already known. A pair this response is the first to propose
        // must still agree, so it cannot attach another account's key.
        let account_identity = |accounts: &StagedAccounts, user: &Jid| {
            let own = staged_identity(accounts, user);
            let alias = alias_for(user);
            let other = alias.and_then(|alias| staged_identity(accounts, alias));
            let known = alias.is_some_and(|alias| {
                staged_mapping(&current, user) == Some(alias)
                    && staged_mapping(&current, alias) == Some(user)
            });
            let conflict = !known && own.is_some() && other.is_some() && own != other;
            (account_identity::lid_slot_first(user, own, other), conflict)
        };
        for (user, prepared) in identities.prepared {
            let user = user.with_device(0);
            let PreparedAccountIdentity::Trusted(expected) = prepared else {
                accounts.reject(&user);
                continue;
            };
            if alias_for(&user).is_some_and(|alias| alias_for(alias) != Some(&user)) {
                accounts.reject(&user);
            }
            let (live, conflict) = account_identity(&accounts, &user);
            if conflict || live != Some(*expected) {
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
        let mut projection_records_vec = self
            .load_device_records_batch_projected_checked(
                &projection_users,
                &proposed,
                registry_guard,
            )
            .await?;
        // The cached rows durable selection is about to replace:
        // their revoked-index metadata is cleanup evidence the
        // maintenance decision must not lose.
        let cleanup_records_vec = projection_records_vec.clone();
        self.select_durable_records(&mut projection_records_vec)
            .await?;
        let supports_types = self
            .persistence_manager
            .backend()
            .supports_device_account_types();
        let stored_types = self
            .stored_account_types_for_records(&projection_records_vec)
            .await?;
        let mut projection_records = projection_records_vec.into_iter();
        let mut cleanup_records = cleanup_records_vec.into_iter();
        let mut evidence = vec![StagedDeviceListEvidence::default(); response.device_lists.len()];
        // Stored type per account address, for resolving type-only
        // maintenance against the batch's final accepted type. It
        // and the running type/bound live on the staged rows: three
        // parallel Jid-keyed maps would each instantiate hash
        // machinery and rehash addresses the accounts index holds.
        for (position, list) in response.device_lists.iter().enumerate() {
            let user = list.user.with_device(0);
            let index = accounts.track(&user);
            accounts.rows[index].stored_type = Some(stored_types[position]);
            if let Some(alias) = alias_for(&user) {
                let index = accounts.track(alias);
                accounts.rows[index].stored_type = Some(stored_types[position]);
            }
        }
        let mut retained = Vec::new();
        for (position, list) in response.device_lists.iter().enumerate() {
            let previous_record = projection_records.next().flatten();
            let cleanup_record = cleanup_records.next().flatten();
            let Some(bytes) = list.key_index_bytes.as_ref().map(|bytes| bytes.as_slice()) else {
                // An unsigned row carries no signature to verify, so
                // the epoch check the hosted branch performs below is
                // the only thing standing between a reply begun before
                // a primary retirement and a stale type flip. Mirror
                // it: terminal for non-group calls, reject for groups.
                let unsigned_user = list.user.with_device(0);
                if !self.signal_cache.identity_continuity.unchanged_primary_for(
                    identities.authentication_epoch,
                    std::iter::once(unsigned_user.user.as_str())
                        .chain(alias_for(&unsigned_user).map(|alias| alias.user.as_str())),
                ) {
                    if !mode.is_group() {
                        return Err(
                            DeviceSyncErrorKind::PrimaryIdentityRetiredBeforePublication.into()
                        );
                    }
                    accounts.reject(&unsigned_user);
                    continue;
                }
                if metadata_only && previous_record.is_some() {
                    let base_type = accounts
                        .row(&unsigned_user)
                        .and_then(|row| row.running_type)
                        .or_else(|| {
                            alias_for(&unsigned_user)
                                .and_then(|alias| accounts.row(alias))
                                .and_then(|row| row.running_type)
                        })
                        .or(stored_types[position]);
                    let account_type_changed =
                        supports_types && unsigned_hosted_flip(base_type, list);
                    let devices = project_adv_devices(list, None, previous_record.as_ref());
                    let index = accounts.track(&list.user.with_device(0));
                    note_staged_maintenance(
                        &mut accounts.rows[index],
                        previous_record.as_ref(),
                        cleanup_record.as_ref(),
                        &devices,
                        None,
                        account_type_changed,
                        mode,
                        &mut retained,
                    );
                    if account_type_changed {
                        for address in
                            std::iter::once(&unsigned_user).chain(alias_for(&unsigned_user))
                        {
                            let index = accounts.track(address);
                            accounts.rows[index].running_type =
                                Some(waproto::whatsapp::ADVEncryptionType::E2EE);
                        }
                    }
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
            let verified_result = if hosted {
                wacore::adv::verify_hosted_key_index_list_typed(bytes)
            } else {
                let (live, conflict) = account_identity(&accounts, &user);
                if conflict {
                    accounts.reject(&user);
                }
                let key = identities
                    .recovered
                    .filter(|recovered| recovered.user == list.user)
                    .map(|recovered| recovered.identity)
                    .or_else(|| accounts.row(&list.user).and_then(|row| row.prepared))
                    .or(live);
                key.and_then(|key| {
                    wacore::adv::verify_key_index_list_typed(bytes, &key)
                        .map(|verified| (verified, key))
                })
            };
            let Some((verified, key)) = verified_result else {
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
            // Signed times above the i64 storage range cannot be
            // stamped losslessly. Reject here, before planning,
            // eviction, or any retirement work runs. Group refresh
            // rejects only this contact (and, through the edge
            // propagation below, its proposed mapping); peers apply.
            let signed_ts = match i64::try_from(verified.decoded().timestamp) {
                Ok(ts) => ts,
                Err(_) => {
                    if mode.is_group() {
                        accounts.reject(&user);
                        continue;
                    }
                    return Err(wacore::store::error::StoreError::Validation(format!(
                        "signed device-list timestamp {} exceeds the i64 storage range",
                        verified.decoded().timestamp
                    ))
                    .into());
                }
            };
            // Monotonic signed bound: a signed snapshot predating the
            // stored signed timestamp is stale however it verifies.
            // Only a timestamp stamped by a signed write bounds later
            // evidence (see `signed_timestamp_bound`); legacy
            // wall-clock rows carry no marker and never block.
            // Staleness is per row, not per account: the row stays
            // for the planner's prior-roster fallback with the bound
            // on its proof envelope, mapping acceptance is decided
            // per row below, and a fresh duplicate row for the same
            // account still publishes in either order.
            let prior_bound = previous_record.as_ref().and_then(signed_timestamp_bound);
            let batch_bound = accounts
                .row(&user)
                .and_then(|row| row.running_bound)
                .or_else(|| {
                    alias_for(&user)
                        .and_then(|alias| accounts.row(alias))
                        .and_then(|row| row.running_bound)
                });
            let superseded_in_batch = batch_bound.is_some_and(|bound| signed_ts < bound);
            if prior_bound.is_some_and(|bound| signed_ts < bound) {
                // The fallback renders under the address the prior
                // roster is actually known by, never the rejected
                // reply's address for an unlearned mapping.
                evidence[position].stale_prior = previous_record.map(|prior| {
                    let address = match alias_for(&user) {
                        Some(alias) if alias.user.as_str() == prior.user.as_ref() => alias.clone(),
                        _ => user.clone(),
                    };
                    (address, prior)
                });
                evidence[position].proof = Some(VerifiedDeviceListEnvelope {
                    verified,
                    key,
                    signed_bound: prior_bound,
                });
                continue;
            }
            let replacement = hosted
                || identities
                    .recovered
                    .is_some_and(|recovered| recovered.user == list.user);
            let changes_key = replacement
                && std::iter::once(&user)
                    .chain(alias_for(&user))
                    .any(|jid| staged_identity(&accounts, jid).is_some_and(|old| old != key));
            let account_type_changed = supports_types
                && previous_record.is_some()
                && wacore::adv::usync_adv_account_type_changed(
                    stored_types[position],
                    verified.account_type(),
                );
            // Type-only changes keep the previous record here exactly
            // as final planning does. Only a key or raw change drops it.
            let discard_previous = changes_key
                || previous_record
                    .as_ref()
                    .and_then(|record| record.raw_id)
                    .is_some_and(|raw| raw != verified.decoded().raw_id);
            let devices = project_adv_devices(
                list,
                Some(verified.decoded()),
                if discard_previous {
                    None
                } else {
                    previous_record.as_ref()
                },
            );
            if metadata_only && !superseded_in_batch {
                let index = accounts.track(&user);
                note_staged_maintenance(
                    &mut accounts.rows[index],
                    previous_record.as_ref(),
                    cleanup_record.as_ref(),
                    &devices,
                    Some(verified.decoded()),
                    account_type_changed,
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
                    evidence[position].proof = Some(VerifiedDeviceListEnvelope {
                        verified,
                        key,
                        signed_bound: None,
                    });
                } else {
                    accounts.reject(&user);
                }
                continue;
            }
            if metadata_only && supports_types && !superseded_in_batch {
                for address in std::iter::once(&user).chain(alias_for(&user)) {
                    let index = accounts.track(address);
                    accounts.rows[index].running_type = Some(
                        wacore::adv::effective_adv_account_type(verified.account_type()),
                    );
                    accounts.rows[index].running_bound = Some(signed_ts);
                }
            }
            evidence[position].proof = Some(VerifiedDeviceListEnvelope {
                verified,
                key,
                signed_bound: None,
            });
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
        // Clear each contradictory one-way edge only on identity
        // proof of the same account: every key this response would
        // trust for the user (stored, prepared, or desired, on either
        // proposed endpoint) must be the old account's canonical key.
        // No old key, no candidate key, or a different key all fail
        // closed: accepting would let a historical address move the
        // old account's identity anchor or save a remap over it
        // without ever comparing identities. Rejection is scoped to
        // the contradictory user and its proposed counterpart; the
        // old account's own rows are peers, not accomplices, so group
        // staging drops only the contradiction.
        for (user, old_alias, partner) in &contradictory {
            if accounts.proves_historical_account(
                user,
                old_alias,
                partner.as_ref(),
                staged_mapping(&proposed, user),
            ) {
                continue;
            }
            accounts.reject(user);
            if let Some(counterpart) = staged_mapping(&proposed, user) {
                let counterpart = counterpart.clone();
                accounts.reject(&counterpart);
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
        // Mapping acceptance is decided per row, not per account: a
        // stale duplicate must not suppress a mapping a fresh row for
        // the same account authorized. An account is stale-only when
        // every accepted row for it was classified stale (its proof
        // carries a signed bound); a fresh row under either alias
        // clears the account.
        for (list, evidence) in response.device_lists.iter().zip(&evidence) {
            let user = list.user.with_device(0);
            let row = &mut accounts.rows[accounts.index[&user]];
            if row.rejected {
                continue;
            }
            let evidence = if evidence
                .proof
                .as_ref()
                .is_some_and(|proof| proof.signed_bound.is_some())
            {
                DeviceListEvidence::Stale
            } else if row.empty {
                continue;
            } else {
                DeviceListEvidence::Fresh
            };
            row.device_list = row.device_list.max(evidence);
        }
        for index in 0..accounts.rows.len() {
            let row = &accounts.rows[index];
            if row.device_list == DeviceListEvidence::Fresh
                && let Some(alias) = alias_for(&row.user)
                && let Some(&alias_index) = accounts.index.get(alias)
                && accounts.rows[alias_index].device_list == DeviceListEvidence::Stale
            {
                accounts.rows[alias_index].device_list = DeviceListEvidence::None;
            }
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
            .all(|user| accounts.permits_mapping(user))
        });
        if !proposed_only.is_empty() && accepted.lid_mappings.len() != response.lid_mappings.len() {
            let accepted_pairs: std::collections::HashSet<_> = accepted
                .lid_mappings
                .iter()
                .map(|mapping| (mapping.phone_number.as_str(), mapping.lid.as_str()))
                .collect();
            for (user, plain, alias) in proposed_only {
                let (pn, lid) = if plain.server.is_pn_family() {
                    (&plain, &alias)
                } else {
                    (&alias, &plain)
                };
                let accepted_pair = accepted_pairs.contains(&(pn.user.as_str(), lid.user.as_str()));
                if !accepted_pair && !accounts.proves_historical_account(&user, &alias, None, None)
                {
                    if !mode.is_group() {
                        return Err(
                            DeviceSyncErrorKind::ConflictingAccountIdentitiesInResponse.into()
                        );
                    }
                    accounts.reject(&user);
                }
            }
            accepted
                .device_lists
                .retain(|list| !staged_rejected(&accounts, &list.user.with_device(0)));
        }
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
                    [user, alias]
                        .into_iter()
                        .all(|user| accounts.permits_mapping(user))
                });
                for row in &mut accounts.rows {
                    row.requires_maintenance = false;
                    row.type_maintenance = false;
                    row.running_type = None;
                    row.running_bound = None;
                }
                let mut records = self
                    .load_device_records_batch_projected_checked(
                        &projection_users,
                        &proposed,
                        registry_guard,
                    )
                    .await?;
                let cleanup_records = records.clone();
                self.select_durable_records(&mut records).await?;
                let replan_stored_types = self.stored_account_types_for_records(&records).await?;
                for row in &mut accounts.rows {
                    row.stored_type = None;
                }
                for (position, list) in response.device_lists.iter().enumerate() {
                    let user = list.user.with_device(0);
                    let index = accounts.track(&user);
                    accounts.rows[index].stored_type = Some(replan_stored_types[position]);
                    if let Some(alias) =
                        staged_mapping(&proposed, &user).or_else(|| staged_mapping(&current, &user))
                    {
                        let index = accounts.track(alias);
                        accounts.rows[index].stored_type = Some(replan_stored_types[position]);
                    }
                }
                for (position, (((list, evidence), previous), cleanup)) in response
                    .device_lists
                    .iter()
                    .zip(&evidence)
                    .zip(records)
                    .zip(cleanup_records)
                    .enumerate()
                {
                    let proof = &evidence.proof;
                    let user = list.user.with_device(0);
                    if staged_rejected(&accounts, &user)
                        || proof
                            .as_ref()
                            .is_some_and(|proof| proof.signed_bound.is_some())
                    {
                        continue;
                    }
                    let verified_ref = proof.as_ref().map(|proof| &proof.verified);
                    let decoded = verified_ref.map(|verified| verified.decoded());
                    let signed_ts =
                        decoded.and_then(|decoded| i64::try_from(decoded.timestamp).ok());
                    let alias = staged_mapping(&proposed, &user)
                        .or_else(|| staged_mapping(&current, &user));
                    let superseded_in_batch = signed_ts.is_some_and(|signed_ts| {
                        accounts
                            .row(&user)
                            .and_then(|row| row.running_bound)
                            .or_else(|| {
                                alias
                                    .and_then(|alias| accounts.row(alias))
                                    .and_then(|row| row.running_bound)
                            })
                            .is_some_and(|bound| signed_ts < bound)
                    });
                    if superseded_in_batch {
                        continue;
                    }
                    // Inline rather than `alias_for`: the retain above
                    // mutated `proposed`, which the closure borrows.
                    let base_type = accounts
                        .row(&user)
                        .and_then(|row| row.running_type)
                        .or_else(|| {
                            staged_mapping(&proposed, &user)
                                .or_else(|| staged_mapping(&current, &user))
                                .and_then(|alias| accounts.row(alias))
                                .and_then(|row| row.running_type)
                        })
                        .or(replan_stored_types[position]);
                    let account_type_changed = supports_types
                        && previous.is_some()
                        && match verified_ref {
                            Some(verified) => wacore::adv::usync_adv_account_type_changed(
                                replan_stored_types[position],
                                verified.account_type(),
                            ),
                            None => unsigned_hosted_flip(base_type, list),
                        };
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
                    note_staged_maintenance(
                        &mut accounts.rows[index],
                        previous.as_ref(),
                        cleanup.as_ref(),
                        &devices,
                        decoded,
                        account_type_changed,
                        mode,
                        &mut retained,
                    );
                    if supports_types {
                        let effective = match verified_ref {
                            Some(verified) => Some(wacore::adv::effective_adv_account_type(
                                verified.account_type(),
                            )),
                            None if account_type_changed => {
                                Some(waproto::whatsapp::ADVEncryptionType::E2EE)
                            }
                            None => None,
                        };
                        if let Some(effective) = effective
                            && !devices.is_empty()
                        {
                            for address in std::iter::once(&user).chain(
                                staged_mapping(&proposed, &user)
                                    .or_else(|| staged_mapping(&current, &user)),
                            ) {
                                let index = accounts.track(address);
                                accounts.rows[index].running_type = Some(effective);
                                if let Some(signed_ts) = signed_ts {
                                    accounts.rows[index].running_bound = Some(signed_ts);
                                }
                            }
                        }
                    }
                }
            }
            // Type-only debt survives only when the batch's final
            // accepted type actually differs from the stored one: a
            // superseded flip publishes nothing the planner would
            // retire companions for.
            let type_debt_stands = |row: &StagedAccount| {
                if !row.type_maintenance {
                    return false;
                }
                let alias = staged_mapping(&proposed, &row.user)
                    .or_else(|| staged_mapping(&current, &row.user));
                let final_type = row.running_type.or_else(|| {
                    alias
                        .and_then(|alias| accounts.row(alias))
                        .and_then(|row| row.running_type)
                });
                let stored_type = match row.stored_type {
                    Some(stored) => stored,
                    None => alias
                        .and_then(|alias| accounts.row(alias))
                        .and_then(|row| row.stored_type)
                        .flatten(),
                };
                final_type != stored_type
            };
            if accounts
                .rows
                .iter()
                .any(|row| !row.rejected && (row.requires_maintenance || type_debt_stands(row)))
            {
                return Err(DeviceListMaintenanceRequired.into());
            }
        }
        if accounts.rejected != 0 {
            evidence = response
                .device_lists
                .iter()
                .zip(evidence)
                .filter(|(list, _)| !staged_rejected(&accounts, &list.user.with_device(0)))
                .map(|(_, evidence)| evidence)
                .collect();
        }
        Ok(StagedDeviceLists {
            response: accepted,
            evidence,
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

    /// First-contact writes share publication's fence, but never reacquire
    /// session locks: companion fetchers may already hold them. Network fetch
    /// and authentication finish before entering this write scope.
    #[cfg(test)]
    pub(crate) async fn persist_adv_bootstrap_identity(
        &self,
        primary: &Jid,
        key: &IdentityKeyBytes,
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
        key: &IdentityKeyBytes,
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
        key: &IdentityKeyBytes,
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
        key: &IdentityKeyBytes,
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
                    scope.group_sender.clone(),
                )
            });
            let connection_generation = self.connection_generation.clone();
            let authenticated_generation = &self.authenticated_generation;
            let persistence_manager = self.persistence_manager.clone();
            let pending_device_sync = &self.pending_device_sync;
            move || {
                let Some((
                    generation,
                    shutdown,
                    socket_alive,
                    account,
                    epoch,
                    account_revision,
                    sender,
                )) = &scoped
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
                if revision != *account_revision {
                    return false;
                }
                if let Some(sender) = sender {
                    return sender
                        .matches_device(&snapshot, persistence_manager.group_sender_revision());
                }
                crate::store::persistence_manager::effective_paired_identity(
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
                *key,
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
            let keys = self.device_registry_lookup_keys(update.user).await;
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
                update.identity,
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

    /// Stored account types aligned by position with `records`.
    /// Unsupported backends issue no reads and report unknown
    /// everywhere. A backend that returns the wrong count fails
    /// before any caller zips the result into writes.
    #[inline(never)]
    async fn stored_account_types_for_records(
        &self,
        records: &[Option<wacore::store::traits::DeviceListRecord>],
    ) -> Result<Vec<Option<waproto::whatsapp::ADVEncryptionType>>, DeviceSyncError> {
        let mut stored = vec![None; records.len()];
        let backend = self.persistence_manager.backend();
        if !backend.supports_device_account_types() {
            return Ok(stored);
        }
        let keys: Vec<&str> = records
            .iter()
            .flatten()
            .map(|record| record.user.as_ref())
            .collect();
        if keys.is_empty() {
            return Ok(stored);
        }
        let types = backend.get_device_account_types(&keys).await?;
        if types.len() != keys.len() {
            return Err(wacore::store::error::StoreError::Validation(
                "device account type read returned the wrong count".to_string(),
            )
            .into());
        }
        let mut types_iter = types.into_iter();
        for (position, slot) in records.iter().enumerate() {
            if slot.is_some() {
                stored[position] = types_iter.next().unwrap_or(None);
            }
        }
        Ok(stored)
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
        evidence: DeviceListPlanEvidence<'_>,
    ) -> Result<DeviceListPlan<'a>, DeviceSyncError> {
        let DeviceListPlanEvidence {
            rows,
            cleanup_sender,
        } = evidence;
        let cleanup_sender = cleanup_sender.unwrap_or_else(|| CleanupSenderOrigin::capture(self));
        let recovered_identity = context.recovered;
        let mut fetched_devices = Vec::new();
        if !mode.is_group() {
            fetched_devices.reserve(response.device_lists.len());
        }
        let mut device_records: Vec<wacore::store::traits::DeviceListRecord> =
            Vec::with_capacity(response.device_lists.len());
        // Prior rosters a stale signed row fell back to, keyed by
        // canonical account. They are return values, never writes:
        // republishing one could fail the whole batch on a backend
        // error or flip a remaining alias row the reply did not
        // authorize. A current row for the account supersedes it.
        let mut stale_fallbacks: Vec<(
            wacore_binary::CompactString,
            Jid,
            wacore::store::traits::DeviceListRecord,
        )> = Vec::new();
        let paired_sender = context
            .refresh_scope
            .and_then(|scope| scope.group_sender.as_deref());
        let group_sender = paired_sender.filter(|_| mode.is_group());
        let track_subjects = response.device_lists.len() > 1 || paired_sender.is_some();
        let mut accepted_subjects = Vec::new();
        let mut accepted_stored_types: Vec<Option<waproto::whatsapp::ADVEncryptionType>> =
            Vec::with_capacity(response.device_lists.len());
        if track_subjects {
            accepted_subjects.reserve(response.device_lists.len());
        }
        // Identity changes are rare, so this stays allocation-free for the
        // ordinary response. More importantly, deferring the destructive work
        // lets an authoritative refresh validate every user before any prior
        // Signal sessions or registry snapshot are discarded.
        let mut pending_identity_resets = Vec::new();
        let mut account_type_updates: Vec<wacore::store::traits::DeviceAccountTypeUpdate> =
            Vec::with_capacity(response.device_lists.len());
        let mut identity_updates = Vec::new();
        let mut pending_removals = Vec::new();
        let mut planned_users = Vec::new();
        let mut retained_ids = Vec::new();

        // The existing records for the whole response in one alias-aware
        // (LID <-> PN) batch, so a response covering a large group does not
        // pay a serialized backend read per member before it can be applied.
        let users: Vec<&Jid> = response
            .device_lists
            .iter()
            .map(|user_list| &user_list.user)
            .collect();
        let (mut existing_records, batch_canonical_keys): (
            Vec<Option<wacore::store::traits::DeviceListRecord>>,
            Vec<wacore_binary::CompactString>,
        ) = self
            .load_device_records_batch_checked(&users, guard)
            .await?;
        let type_backend = self.persistence_manager.backend();
        let supports_types = type_backend.supports_device_account_types();
        // Divergent rows only: the cleanup union record plus the
        // cached device metadata it replaced. Positions are dense
        // row indices, so the per-position state below lives in
        // index-addressed slots sized lazily on first insert; the
        // ordinary coherent path keeps all three empty.
        let mut cleanup_by_position: Vec<
            Option<(
                wacore::store::traits::DeviceListRecord,
                Vec<wacore::store::traits::DeviceInfo>,
            )>,
        > = Vec::new();
        let mut deferred_type_resets: std::collections::HashMap<
            wacore_binary::CompactString,
            DeferredTypeReset<'_>,
        > = std::collections::HashMap::new();
        // Positions whose durable source was selected under a key the
        // reply does not name, and fallback selections by position.
        let mut backend_selected_positions: Vec<bool> = Vec::new();
        let mut fallback_selected_user: Vec<Option<std::sync::Arc<str>>> = Vec::new();
        if supports_types && existing_records.iter().any(Option::is_some) {
            {
                let record_refs: Vec<Option<&wacore::store::traits::DeviceListRecord>> =
                    existing_records.iter().map(Option::as_ref).collect();
                // Canonical preference: a warm alias projection must
                // not let its older bound or type decide acceptance
                // over the canonical durable row. Divergent alias
                // devices still merge into the cleanup union below.
                let selection = self.select_durable_rows(&record_refs, true).await?;
                let record_count = existing_records.len();
                for (position, slot) in existing_records.iter_mut().enumerate() {
                    let Some(existing) = slot.as_ref() else {
                        continue;
                    };
                    let Some(backend_record) = selection.get(position) else {
                        continue;
                    };
                    // A missing backend row keeps the loaded record
                    // with unknown stored type. Only a present backend
                    // row can replace the cached epoch. The union of
                    // both device sets is kept for cleanup only.
                    if backend_record.user != existing.user {
                        if fallback_selected_user.is_empty() {
                            fallback_selected_user.resize_with(record_count, || None);
                        }
                        fallback_selected_user[position] = Some(backend_record.user.clone());
                    }
                    if backend_record.user.as_ref() != users[position].user.as_str() {
                        if backend_selected_positions.is_empty() {
                            backend_selected_positions.resize(record_count, false);
                        }
                        backend_selected_positions[position] = true;
                    }
                    if !crate::client::same_device_record(existing, backend_record) {
                        let union = crate::client::union_cleanup_record(backend_record, existing);
                        if cleanup_by_position.is_empty() {
                            cleanup_by_position.resize_with(record_count, || None);
                        }
                        cleanup_by_position[position] = Some((union, existing.devices.to_vec()));
                        if self.prefer_durable_registry_record(existing, backend_record) {
                            *slot = Some(backend_record.clone());
                        }
                    }
                }
            }
        }
        let stored_types = self
            .stored_account_types_for_records(&existing_records)
            .await?;
        // Running types matter only when an unsigned row can follow
        // a signed one for the same account in a supported mixed
        // batch. Canonical keys resolve lazily for those rows only.
        let needs_running = supports_types
            && response
                .device_lists
                .iter()
                .any(|list| list.key_index_bytes.is_some())
            && response
                .device_lists
                .iter()
                .any(|list| list.key_index_bytes.is_none());
        // Accepted users, signed bounds and running types from
        // earlier rows of this response, keyed by the canonical
        // account the batch load already resolved for each row.
        // Duplicate rows for one account under either valid alias
        // must order against what this batch already accepted, not
        // only against the pre-response row.
        let track_batch_bounds = response.device_lists.len() > 1;
        let mut batch_accounts: std::collections::HashMap<
            wacore_binary::CompactString,
            BatchAccountState,
        > = Default::default();
        let mut existing_records = existing_records.into_iter();

        for (position, user_list) in response.device_lists.iter().enumerate() {
            // Update device registry (single source of truth for device lists).
            // Preserve key_index values from existing records (set via account_sync)
            let mut existing_record = existing_records.next().flatten();
            let prior_timestamp = existing_record.as_ref().map(|existing| existing.timestamp);
            // Signed-evidence bound: only a timestamp stamped by a
            // signed write bounds later signed snapshots. Legacy rows
            // stored wall time alongside a verified raw_id, so they
            // carry no marker and stay unbounded until a signed write
            // replaces them.
            let prior_signed_bound = existing_record.as_ref().and_then(signed_timestamp_bound);

            let hosted = user_list.devices.iter().any(|device| device.is_hosted);
            let evidence = rows.and_then(|rows| rows.get(position));
            let proof = evidence.and_then(|row| row.proof.as_ref());
            let proof_signed_bound = proof.and_then(|proof| proof.signed_bound);
            let mut verified_identity = None;
            let verified_key_index = if let Some(bytes) = user_list
                .key_index_bytes
                .as_ref()
                .map(|bytes| bytes.as_slice())
            {
                let decoded =
                    if let Some(stale_proof) = proof.filter(|proof| proof.signed_bound.is_some()) {
                        // Staging verified this row and classified it stale;
                        // the planner only discards it below, so no live
                        // identity is resolved through the mapping staging
                        // filtered out.
                        Some(stale_proof.verified.clone())
                    } else if hosted {
                        proof
                            .map(|proof| (proof.verified.clone(), proof.key))
                            .or_else(|| wacore::adv::verify_hosted_key_index_list_typed(bytes))
                            .map(|(verified, identity)| {
                                verified_identity = Some(identity);
                                verified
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
                            (proof.key == identity).then(|| proof.verified.clone())
                        } else {
                            wacore::adv::verify_key_index_list_typed(bytes, &identity)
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

            // Validate the signed timestamp immediately after
            // verification, before identity updates or any empty-row
            // reset is scheduled for this contact. Overflow rejects
            // only this contact in group mode. A signed snapshot
            // predating the stored signed bound is stale: keep the
            // prior roster and its bound instead of regressing either.
            let signed_ts = match &verified_key_index {
                Some(verified) => match i64::try_from(verified.decoded().timestamp) {
                    Ok(ts) => Some(ts),
                    Err(_) => {
                        if mode.is_group() {
                            continue;
                        }
                        return Err(wacore::store::error::StoreError::Validation(format!(
                            "signed device-list timestamp {} exceeds the i64 storage range",
                            verified.decoded().timestamp
                        ))
                        .into());
                    }
                },
                None => None,
            };
            // The effective bound also covers signed rows this batch
            // already accepted for the same user and any bound staging
            // recorded on the proof, so a stale duplicate cannot win
            // the ordered write over an earlier accepted row.
            let batch_key = track_batch_bounds.then(|| &batch_canonical_keys[position]);
            let batch_bound = batch_key
                .and_then(|key| batch_accounts.get(key))
                .and_then(|state| state.signed_bound)
                .map(|(ts, _)| ts);
            let effective_bound = [prior_signed_bound, proof_signed_bound, batch_bound]
                .into_iter()
                .flatten()
                .max();
            if let (Some(signed), Some(bound)) = (signed_ts, effective_bound)
                && signed < bound
            {
                if batch_key
                    .is_some_and(|key| batch_accounts.get(key).is_some_and(|state| state.accepted))
                {
                    // An earlier row for this account already won the
                    // batch. Skip the stale duplicate entirely: no
                    // second write, no fallback devices appended after
                    // the accepted row's.
                    continue;
                }
                // The prior may live under the alias staging resolved
                // through the mapping it filtered out as stale; its
                // staged copy is the only read path left. It stays a
                // return value: the mapping is not learned and the
                // roster is not rewritten.
                let staged_prior = evidence.and_then(|row| row.stale_prior.as_ref());
                let (subject, prior) = match (&existing_record, staged_prior) {
                    (Some(prior), _) => (user_list.user.clone(), Some(prior.clone())),
                    (None, Some((address, prior))) => (address.clone(), Some(prior.clone())),
                    (None, None) => (user_list.user.clone(), None),
                };
                let saved_sender =
                    group_sender.filter(|sender| sender.contains_address(&user_list.user));
                if (!mode.is_group() || saved_sender.is_some())
                    && let Some(prior) = prior
                    && !prior.devices.is_empty()
                    && saved_sender.is_none_or(|sender| sender.contains_key(&prior.user))
                {
                    stale_fallbacks.push((batch_canonical_keys[position].clone(), subject, prior));
                }
                continue;
            }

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
                        previous_identity: account_identity::replaced_identity(
                            &user_list.user,
                            &identities,
                            identity,
                        ),
                        identities,
                        reset_primary_session: !hosted,
                        previous_record: if changed {
                            Some(match existing_record.take() {
                                Some(record) => {
                                    // The diverged cleanup union replaces the
                                    // backend record as the retirement base.
                                    let mut record = cleanup_by_position
                                        .get_mut(position)
                                        .and_then(Option::take)
                                        .map(|(record, _)| record)
                                        .unwrap_or(record);
                                    // A selected registry row is not a complete
                                    // history of sessions under both aliases.
                                    let orphans =
                                        self.recover_device_cleanup_record(&user_list.user).await?;
                                    let mut devices = record.devices.into_vec();
                                    crate::client::merge_cleanup_devices(
                                        &mut devices,
                                        &orphans.devices,
                                    );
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

            // Check raw_id mismatch for identity change detection.
            let mut raw_id = verified_key_index
                .as_ref()
                .map(|verified| verified.decoded().raw_id);
            let raw_changed = matches!(
                (existing_record.as_ref(), verified_key_index.as_ref()),
                (Some(existing), Some(verified))
                    if existing
                        .raw_id
                        .is_some_and(|stored| stored != verified.decoded().raw_id)
            );

            // A verified account-type change against a coherent stored
            // type schedules session retirement before the new type
            // publishes, alone or alongside a raw reset. The filtered
            // device rebuild stays unless the raw reset discards it
            // below. An entirely unsigned reply flips only HOSTED.
            let stored_type = stored_types[position];
            let incoming_wire = verified_key_index
                .as_ref()
                .map(|verified| verified.account_type());
            let canonical_key = if needs_running && incoming_wire.is_none() {
                Some(batch_canonical_keys[position].clone())
            } else {
                None
            };
            let running_type = canonical_key
                .as_ref()
                .and_then(|key| batch_accounts.get(key))
                .and_then(|state| state.running_type);
            let base_type = running_type.or(stored_type);
            let account_type_changed = supports_types
                && existing_record.is_some()
                && match incoming_wire {
                    Some(wire) => wacore::adv::usync_adv_account_type_changed(stored_type, wire),
                    // An empty unsigned row carries no downgrade
                    // evidence. Only a valid primary-only reply
                    // flips HOSTED to E2EE.
                    None => unsigned_hosted_flip(base_type, user_list),
                };
            let mut account_type_update = wacore::store::traits::DeviceAccountTypeUpdate::Preserve;
            if supports_types {
                if let Some(wire) = incoming_wire {
                    account_type_update = wacore::store::traits::DeviceAccountTypeUpdate::Store(
                        wacore::adv::effective_adv_account_type(wire),
                    );
                } else if let Some(base) = base_type {
                    let flipped = if base == waproto::whatsapp::ADVEncryptionType::HOSTED {
                        waproto::whatsapp::ADVEncryptionType::E2EE
                    } else {
                        base
                    };
                    if running_type.is_some()
                        || base == waproto::whatsapp::ADVEncryptionType::HOSTED
                    {
                        account_type_update =
                            wacore::store::traits::DeviceAccountTypeUpdate::Store(flipped);
                    }
                }
                // The planner selected a different durable row than the
                // reply names. Carry that row's resolved type explicitly
                // so the batch writer cannot re-derive it from the alias
                // the reply happens to use.
                if account_type_update == wacore::store::traits::DeviceAccountTypeUpdate::Preserve
                    && incoming_wire.is_none()
                    && existing_record
                        .as_ref()
                        .is_some_and(|record| record.user.as_ref() != user_list.user.user.as_str())
                {
                    if let Some(selected) = stored_type {
                        account_type_update =
                            wacore::store::traits::DeviceAccountTypeUpdate::Store(selected);
                    } else if backend_selected_positions
                        .get(position)
                        .copied()
                        .unwrap_or(false)
                    {
                        // The selected durable row exists but carries
                        // no type. Clear explicitly so the writer
                        // cannot copy a stale alias type over it.
                        account_type_update = wacore::store::traits::DeviceAccountTypeUpdate::Clear;
                    }
                }
            }

            let (mut cleanup_record, cached_devices) =
                match cleanup_by_position.get_mut(position).and_then(Option::take) {
                    Some((record, devices)) => (Some(record), Some(devices)),
                    None => (None, None),
                };
            let pending_identity_reset = if raw_changed {
                if let (Some(existing), Some(verified)) = (&existing_record, &verified_key_index)
                    && let Some(stored_raw_id) = existing.raw_id
                {
                    log::info!(
                        "raw_id mismatch for user {} in usync: stored={stored_raw_id}, received={}. Scheduling record reset.",
                        wacore_binary::jid::ObservedJid::from(user_list.user.user.as_str()),
                        verified.decoded().raw_id
                    );
                }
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
                verified_key_index
                    .as_ref()
                    .map(|verified| verified.decoded()),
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
                let (reset_previous, retire_before_publish, reset_raw_changed) =
                    match (pending_identity_reset, account_type_changed) {
                        (Some(previous), changed) => (
                            Some(cleanup_record.take().unwrap_or(previous)),
                            changed,
                            true,
                        ),
                        (None, true) => (cleanup_record.or(existing_record), true, false),
                        (None, false) => (None, false, false),
                    };
                if let Some(previous) = reset_previous {
                    planned_users.push(user_list.user.to_non_ad());
                    if reset_raw_changed {
                        pending_identity_resets.push(PendingIdentityReset {
                            user: &user_list.user,
                            previous,
                            // No replacement record will be written. Keeping the old
                            // snapshot would pair a new identity with stale devices
                            // and suppress the next authoritative network fetch.
                            replacement: None,
                            invalidate_registry: true,
                            record_position: None,
                            retire_before_publish,
                        });
                    } else {
                        let key = self.canonical_device_record_key(&user_list.user.user).await;
                        deferred_type_resets
                            .entry(key)
                            .or_insert(DeferredTypeReset {
                                user: &user_list.user,
                                previous,
                                invalidate_registry: true,
                            });
                    }
                }
                continue;
            }

            if existing_record.is_some()
                && let Some(previous) = cleanup_record.as_ref().or(existing_record.as_ref())
            {
                retained_ids.clear();
                retained_ids.extend(devices.iter().map(|device| device.device_id()));
                for device in &previous.devices {
                    // Retained companions retire through the type
                    // reset. Dropped companions are ordinary removals
                    // whatever the final type resolution decides.
                    if account_type_changed
                        && device.device_id() != 0
                        && retained_ids.contains(&device.device_id())
                    {
                        continue;
                    }
                    // The same response can reuse an ID whose old key index
                    // was revoked. Its replacement must not inherit a warm mark.
                    let mut requires_cursor = device_requires_cleanup(
                        device,
                        &devices,
                        verified_key_index
                            .as_ref()
                            .map(|verified| verified.decoded()),
                        &retained_ids,
                    );
                    // A shared ID keeps backend metadata, but a cached
                    // index or hosting bit that this reply revokes must
                    // still retire the companion once.
                    if !requires_cursor
                        && let Some(cached_device) = cached_devices.as_ref().and_then(|cached| {
                            // Reverse scan: last cached row for an ID
                            // wins, as the map collect did.
                            cached
                                .iter()
                                .rev()
                                .find(|cached| cached.device_id() == device.device_id())
                        })
                    {
                        requires_cursor = device_requires_cleanup(
                            cached_device,
                            &devices,
                            verified_key_index
                                .as_ref()
                                .map(|verified| verified.decoded()),
                            &retained_ids,
                        );
                    }
                    if requires_cursor {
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
                let previous = cleanup_record.take().unwrap_or(previous);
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
                    retire_before_publish: account_type_changed,
                });
            } else if account_type_changed
                && let Some(previous) = cleanup_record.take().or(existing_record.take())
            {
                let key = self.canonical_device_record_key(&user_list.user.user).await;
                deferred_type_resets
                    .entry(key)
                    .or_insert(DeferredTypeReset {
                        user: &user_list.user,
                        previous,
                        invalidate_registry: false,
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
            // An unsigned row that follows a signed row for this
            // account in the same batch inherits its type from that
            // row (see `batch_accounts` below); it must also carry the
            // signed row's timestamp and raw_id, or the final record
            // silently drops the signed ordering bound.
            let running_signed = batch_key
                .and_then(|key| batch_accounts.get(key))
                .and_then(|state| state.signed_bound);
            let final_raw_id = if signed_ts.is_some() {
                raw_id
            } else {
                running_signed.map_or(raw_id, |(_, raw)| raw)
            };
            let signed_provenance =
                signed_ts.is_some() || running_signed.is_some() || prior_signed_bound.is_some();
            device_records.push(wacore::store::traits::DeviceListRecord {
                user: fallback_selected_user
                    .get_mut(position)
                    .and_then(Option::take)
                    .unwrap_or_else(|| std::sync::Arc::from(user_list.user.user.as_str())),
                devices: devices.into_boxed_slice(),
                // Signed lists stamp the record with their verified
                // signed time so device-add ordering survives restart
                // in the same domain. Unsigned lists keep the prior
                // record timestamp, falling back to wall time only
                // when there is no prior record.
                // signed_ts was range-validated right after verification.
                timestamp: signed_ts
                    .or(running_signed.map(|(ts, _)| ts))
                    .unwrap_or_else(|| {
                        prior_timestamp.unwrap_or_else(|| self.runtime.wall_time_secs())
                    }),
                phash: if signed_provenance {
                    Some(mark_signed_phash(user_list.phash.as_deref()))
                } else {
                    sanitize_wire_phash(user_list.phash.as_deref())
                },
                raw_id: final_raw_id,
            });
            if let Some(key) = batch_key {
                let state = batch_accounts.entry(key.clone()).or_default();
                state.accepted = true;
                if let Some(signed) = signed_ts {
                    state.signed_bound = Some((signed, raw_id));
                }
            }
            account_type_updates.push(account_type_update);
            accepted_stored_types.push(stored_type);
            if needs_running {
                let effective_to_record = match incoming_wire {
                    Some(wire) => Some(wacore::adv::effective_adv_account_type(wire)),
                    None => match account_type_update {
                        wacore::store::traits::DeviceAccountTypeUpdate::Store(value) => Some(value),
                        _ => running_type,
                    },
                };
                if let Some(effective) = effective_to_record {
                    let key = match canonical_key {
                        Some(key) => key,
                        None => batch_canonical_keys[position].clone(),
                    };
                    batch_accounts.entry(key).or_default().running_type = Some(effective);
                }
            }
            if track_subjects {
                accepted_subjects.push(Some(&user_list.user));
            }
        }

        for reset in &mut pending_identity_resets {
            if let Some(position) = reset.record_position {
                reset.replacement = Some(device_records[position].clone());
            }
        }

        let invalidating = pending_identity_resets
            .iter()
            .any(|reset| reset.invalidate_registry);
        let type_reset_pending = pending_identity_resets
            .iter()
            .any(|reset| reset.retire_before_publish);
        if (track_subjects && device_records.len() > 1)
            || invalidating
            || type_reset_pending
            || !deferred_type_resets.is_empty()
            || (device_records.len() > 1 && !pending_removals.is_empty())
        {
            // Storage and cache keep the last row for each canonical account.
            // Verify every row first, then return exactly that same snapshot.
            // The tail only ever looks accounts up, so the index is a
            // sorted Vec probed by binary search instead of another
            // hash table; `record_keys` stays position-aligned for
            // the removal filter below.
            let mut record_keys = Vec::with_capacity(device_records.len());
            for record in &device_records {
                record_keys.push(self.canonical_device_record_key(&record.user).await);
            }
            let mut order: Vec<usize> = (0..device_records.len()).collect();
            sort_roster_positions(&mut order, &|index| (record_keys[index].as_str(), 0));
            let mut last_by_account = Vec::with_capacity(order.len());
            let mut duplicate = false;
            for group in order.chunk_by(|a, b| record_keys[*a] == record_keys[*b]) {
                let (&last, earlier) = group.split_last().expect("non-empty group");
                if !earlier.is_empty() {
                    duplicate = true;
                    if track_subjects {
                        for &previous in earlier {
                            accepted_subjects[previous] = None;
                        }
                    }
                }
                last_by_account.push(last);
            }
            let last_position = |key: &wacore_binary::CompactString| {
                last_by_account
                    .binary_search_by(|position| record_keys[*position].as_str().cmp(key.as_str()))
                    .ok()
                    .map(|index| last_by_account[index])
            };
            if duplicate {
                pending_identity_resets.retain(|reset| {
                    reset
                        .record_position
                        .is_none_or(|position| accepted_subjects[position].is_some())
                });
            }
            let mut covered: Vec<(wacore_binary::CompactString, u16)> = Vec::new();
            if type_reset_pending || !deferred_type_resets.is_empty() {
                // Type retirement follows the final accepted row for
                // each canonical account, in group planning too. The
                // final row's own update and pre-loop stored type are
                // the single source for that decision, resolved on
                // demand from the winning position.
                let final_type_for = |key: &wacore_binary::CompactString| match last_position(key) {
                    Some(position) => FinalAccountType::resolve(
                        account_type_updates[position],
                        accepted_stored_types[position],
                    ),
                    None => FinalAccountType::Unknown,
                };
                // Combined raw and type resets keep their retirement.
                // They lose before-publish ordering only when the
                // final row restores the stored type.
                let mut reset_keys = Vec::with_capacity(pending_identity_resets.len());
                for reset in &pending_identity_resets {
                    reset_keys.push(self.canonical_device_record_key(&reset.user.user).await);
                }
                for (reset, key) in pending_identity_resets.iter_mut().zip(&reset_keys) {
                    if reset.retire_before_publish
                        && let FinalAccountType::Known(effective) = final_type_for(key)
                        && let Some(position) = last_position(key)
                        && !wacore::adv::usync_adv_account_type_changed(
                            accepted_stored_types[position],
                            effective,
                        )
                    {
                        reset.retire_before_publish = false;
                    }
                }
                for (reset, key) in pending_identity_resets.iter().zip(&reset_keys) {
                    if reset.retire_before_publish {
                        for device in &reset.previous.devices {
                            if device.device_id() != 0 {
                                covered.push((key.clone(), device.device_id()));
                            }
                        }
                    }
                }
                // Deferred type-only resets retire once per canonical
                // account, only when the final row really changes
                // the type. Retained companions survive otherwise.
                for (key, candidate) in deferred_type_resets {
                    let accepted = last_position(&key);
                    let keep = match accepted {
                        None => true,
                        Some(position) => match final_type_for(&key) {
                            FinalAccountType::Known(effective) => {
                                wacore::adv::usync_adv_account_type_changed(
                                    accepted_stored_types[position],
                                    effective,
                                )
                            }
                            FinalAccountType::Unknown => true,
                        },
                    };
                    if keep {
                        for device in &candidate.previous.devices {
                            if device.device_id() != 0 {
                                covered.push((key.clone(), device.device_id()));
                            }
                        }
                        pending_identity_resets.push(PendingIdentityReset {
                            user: candidate.user,
                            previous: candidate.previous,
                            replacement: accepted.map(|position| device_records[position].clone()),
                            invalidate_registry: candidate.invalidate_registry
                                && accepted.is_none(),
                            record_position: accepted,
                            retire_before_publish: true,
                        });
                    }
                }
            }
            if duplicate || !covered.is_empty() {
                // Keep only the winning row's own removal decisions,
                // and never a companion a surviving reset already
                // retires. Source positions index accepted records,
                // the same domain as last_by_account, so a removal's
                // canonical key is the one already resolved for its
                // source record; no memo map is needed.
                let mut covered_order: Vec<_> = (0..covered.len()).collect();
                let covered_key = |index: usize| (covered[index].0.as_str(), covered[index].1);
                sort_roster_positions(&mut covered_order, &covered_key);
                let mut kept_removals = Vec::with_capacity(pending_removals.len());
                for (source_position, user, device_id, key_index) in pending_removals.drain(..) {
                    let key = match source_position {
                        Some(position) => record_keys[position].clone(),
                        None => self.canonical_device_record_key(&user.user).await,
                    };
                    let source_wins = source_position
                        .is_none_or(|position| !duplicate || last_position(&key) == Some(position));
                    let is_covered = covered_order
                        .binary_search_by(|index| {
                            covered_key(*index).cmp(&(key.as_str(), device_id))
                        })
                        .is_ok();
                    if source_wins && !is_covered {
                        kept_removals.push((source_position, user, device_id, key_index));
                    }
                }
                pending_removals = kept_removals;
            }
            if duplicate {
                let mut position = 0;
                device_records.retain(|_| {
                    let accepted = accepted_subjects[position].is_some();
                    position += 1;
                    accepted
                });
                let mut position = 0;
                account_type_updates.retain(|_| {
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
            }
            if duplicate && !mode.is_group() {
                fetched_devices.clear();
                for (subject, record) in accepted_subjects.iter().flatten().zip(&device_records) {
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

        if let Some(sender) = group_sender
            && let Some((_, record)) = accepted_subjects
                .iter()
                .flatten()
                .zip(&device_records)
                .filter(|(subject, record)| {
                    sender.contains_address(subject) && sender.contains_key(&record.user)
                })
                .max_by_key(|(_, record)| signed_timestamp_bound(record))
        {
            fetched_devices.extend(record.devices.iter().map(|device| {
                sender
                    .lid
                    .with_device_hosting(device.device_id(), device.is_hosted())
            }));
        }

        // Return each stale fallback only when no current row for
        // its account won the batch; the accepted row's devices are
        // already in `fetched_devices`.
        if !stale_fallbacks.is_empty() && (!mode.is_group() || fetched_devices.is_empty()) {
            let mut returned: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for (canonical, subject, prior) in &stale_fallbacks {
                if batch_accounts
                    .get(canonical)
                    .is_some_and(|state| state.accepted)
                    || !returned.insert(canonical.as_str())
                {
                    continue;
                }
                let subject = group_sender.map_or(subject, |sender| &sender.lid);
                fetched_devices.extend(prior.devices.iter().map(|device| {
                    subject.with_device_hosting(device.device_id(), device.is_hosted())
                }));
            }
        }

        // Orphan companions merge only into resets that survived
        // final-type filtering. A cancelled type reset must not
        // retire sessions its roster never named.
        for reset in &mut pending_identity_resets {
            if reset.retire_before_publish {
                self.merge_cleanup_orphans(reset.user, &mut reset.previous)
                    .await?;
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
            cleanup_sender,
            fetched_devices,
            device_records,
            record_subjects: accepted_subjects,
            planned_users,
            account_type_updates,
            identity_updates,
            pending_identity_resets,
            pending_removals,
        })
    }

    async fn retire_device_reset(
        &self,
        reset: &PendingIdentityReset<'_>,
        maintenance: &SignalMaintenance<'_>,
        scope: Option<&DeviceRefreshScope>,
        sender_revision: Option<u64>,
        guard: &crate::client::device_topology::DeviceRegistryMutationGuard<'_>,
    ) -> Result<(), DeviceSyncError> {
        let lookup = self.resolve_device_cleanup_keys(reset.user).await;
        let revision = self
            .cleanup_execution_revision(&lookup, sender_revision)
            .ok_or(DeviceSyncErrorKind::StaleDeviceResponse)?;
        for device in &reset.previous.devices {
            self.ensure_device_cleanup_scope(scope, Some(revision))?;
            if device.device_id() != 0
                && let Err(e) = self
                    .delete_sender_key_rows_for_lookup(&lookup, device.device_id())
                    .await
            {
                self.sender_key_device_cache
                    .invalidate_entries_for_device(&reset.user.user, device.device_id())
                    .await;
                return Err(e.into());
            }
        }
        self.ensure_device_cleanup_scope(scope, Some(revision))?;
        maintenance
            .clear_device_record_for_lookup(&reset.user.user, &lookup, &reset.previous)
            .await?;
        if reset.invalidate_registry {
            self.ensure_device_cleanup_scope(scope, Some(revision))?;
            self.try_invalidate_device_cache_for_lookup_guarded(&reset.user.user, &lookup, guard)
                .await?;
        }
        Ok(())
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
            cleanup_sender,
            fetched_devices,
            device_records,
            record_subjects,
            planned_users,
            account_type_updates,
            identity_updates,
            mut pending_identity_resets,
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
            let ownership_try = self.persistence_manager.try_lock_device_ownership();
            let ownership = ownership_try.ok_or_else(|| DeviceListOwnershipBusy {
                generation: self.device_topology.current(),
            })?;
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

        // Type-only resets retire before the changed type publishes.
        // A failure there leaves the old stored type in place, so the
        // next identical reply still sees the transition and retries
        // the retirement instead of losing it behind a durable new
        // type. Raw resets keep the publish-first order below.
        for reset in pending_identity_resets
            .iter()
            .filter(|reset| reset.retire_before_publish)
        {
            let sender_revision = cleanup_sender.revision_for(reset.user);
            self.retire_device_reset(
                reset,
                maintenance.ok_or(DeviceListMaintenanceRequired)?,
                context.refresh_scope,
                sender_revision,
                guard,
            )
            .await?;
        }
        pending_identity_resets.retain(|reset| !reset.retire_before_publish);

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
        // SQLite is transactional), and this list is the only record
        // of what each user's new record was supposed to be. It is
        // consulted only on that failure path, which indexes it by
        // sorted position instead of rebuilding a hash map here.
        let mut planned_rosters: Vec<(String, PlannedDeviceRecord)> = Vec::new();
        if !pending_removals.is_empty() || !pending_identity_resets.is_empty() {
            for (record, update) in device_records.iter().zip(&account_type_updates) {
                let mut planned = PlannedDeviceRecord::from_record(record);
                planned.account_type = *update;
                // Duplicates stay: the failure-path index orders them
                // by batch position, so the last record for a user
                // wins, as a map insert did, without a quadratic
                // dedupe on construction.
                planned_rosters.push((record.user.to_string(), planned));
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
            .update_device_lists_guarded_scoped(
                device_records,
                &record_subjects,
                Some(account_type_updates),
                guard,
                context.refresh_scope,
            )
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
            &cleanup_sender,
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
            let (account, revision) = match context.refresh_scope {
                Some(scope) => (scope.account.clone(), scope.account_revision),
                None => origin.expect("unscoped commit captured its origin"),
            };
            self.requeue_planned_for_cache_repair(&planned_users, &account, revision, &error);
            // A live send can use the committed roster once every stale
            // alias is evicted. A queued flush still owes cache repair.
            if !aliases_evicted
                || context
                    .refresh_scope
                    .is_some_and(DeviceRefreshScope::requires_flush_ack)
            {
                return Err(error.into());
            }
        }

        self.ensure_refresh_cleanup_complete(context.refresh_scope, &planned_users)
            .await?;
        Ok(fetched_devices)
    }

    #[inline(never)]
    async fn ensure_refresh_cleanup_complete(
        &self,
        scope: Option<&DeviceRefreshScope>,
        users: &[Jid],
    ) -> Result<(), DeviceSyncError> {
        self.ensure_refresh_scope(scope)?;
        if let Some(scope) = scope
            && self.pending_device_sync.has_bound_cleanup(
                scope.account.as_ref(),
                scope.requires_flush_ack().then_some(scope.epoch),
                scope.account_revision,
            )
        {
            let cleanup_users = self
                .wait_in_refresh_scope(
                    scope,
                    self.cleanup_users_with_aliases(users, scope.group_sender.as_deref()),
                )
                .await?;
            if self.pending_device_sync.has_cleanup(
                &cleanup_users,
                scope.account.as_ref(),
                scope.requires_flush_ack().then_some(scope.epoch),
                scope.account_revision,
            ) {
                return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
            }
        }
        Ok(())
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
        planned_rosters: &[(String, PlannedDeviceRecord)],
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
        // Sorted index over the planned rosters, built once on this
        // failure path: probing it per cleanup user keeps a large
        // failed batch from rescanning every planned roster per user
        // under the registry guard, without reintroducing the hash
        // map the success path no longer builds. Batch position
        // breaks key ties, so a user's last record sorts last among
        // its duplicates and wins, as a map insert did.
        let mut planned_order: Vec<usize> = (0..planned_rosters.len()).collect();
        sort_roster_positions(&mut planned_order, &|index| {
            (planned_rosters[index].0.as_str(), 0)
        });
        let mut committed = std::collections::HashSet::new();
        let backend = self.persistence_manager.backend();
        for user in &cleanup_users {
            let lookup_keys = self.device_registry_lookup_keys(user).await;
            // The cleanup user must be judged against its own planned
            // record, never another alias's: a mapped PN/LID pair can
            // carry two different signed rows in one batch, and the
            // canonical row landing must not authorize the other
            // alias's cleanup (its removals are derived from a roster
            // that never landed).
            // Last planned record at or below this user in the
            // sorted index; the equality filter below rejects a
            // predecessor belonging to another user.
            let (mut lo, mut hi) = (0, planned_order.len());
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if planned_rosters[planned_order[mid]].0.as_str() <= user.user.as_str() {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let Some(planned) = lo
                .checked_sub(1)
                .map(|index| &planned_rosters[planned_order[index]])
                .filter(|(key, _)| key.as_str() == user.user.as_str())
                .map(|(_, planned)| planned)
            else {
                continue;
            };
            for key in &lookup_keys {
                match backend.get_devices(key).await {
                    Ok(Some(row)) => {
                        if !planned.matches(&row) {
                            break;
                        }
                        let type_matches = match planned.account_type {
                            wacore::store::traits::DeviceAccountTypeUpdate::Preserve
                                if key != user.user.as_str()
                                    && backend.supports_device_account_types() =>
                            {
                                match backend.get_devices(&user.user).await {
                                    Ok(Some(_)) => match (
                                        backend.get_device_account_type(&user.user).await,
                                        backend.get_device_account_type(key).await,
                                    ) {
                                        (Ok(source), Ok(stored)) => source == stored,
                                        _ => false,
                                    },
                                    Ok(None) => true,
                                    Err(_) => false,
                                }
                            }
                            wacore::store::traits::DeviceAccountTypeUpdate::Preserve => true,
                            wacore::store::traits::DeviceAccountTypeUpdate::Store(expected) => {
                                matches!(backend.get_device_account_type(key).await, Ok(Some(actual)) if actual == expected)
                            }
                            wacore::store::traits::DeviceAccountTypeUpdate::Clear => {
                                matches!(backend.get_device_account_type(key).await, Ok(None))
                            }
                        };
                        if type_matches {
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
        cleanup_sender: &CleanupSenderOrigin,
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
            cleanup_sender: &CleanupSenderOrigin,
        ) -> &'a mut RetainedDeviceCleanup {
            let sender_revision = cleanup_sender.revision_for(user);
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
                        sender_revision,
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
            entry_for(entries, index, user, cleanup_sender)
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
            entry_for(entries, index, reset.user, cleanup_sender).reset =
                Some(RetainedIdentityReset {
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
    async fn cleanup_users_with_aliases(
        &self,
        users: &[Jid],
        sender: Option<&GroupSenderRoster>,
    ) -> std::collections::HashSet<Jid> {
        let mut seen = std::collections::HashSet::with_capacity(users.len());
        if let Some(sender) = sender {
            // The published pair supersedes any older cached alias for the sender.
            seen.extend([sender.phone.to_non_ad(), sender.lid.to_non_ad()]);
        }
        for user in users {
            if sender.is_some_and(|sender| sender.contains_address(user)) {
                continue;
            }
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

    fn cleanup_sender_is_current(&self, revision: Option<u64>) -> bool {
        revision.is_none_or(|revision| self.persistence_manager.cleanup_pair_revision() == revision)
    }

    fn cleanup_execution_revision(
        &self,
        lookup: &UserLookupKeys,
        origin: Option<u64>,
    ) -> Option<u64> {
        let (device, revision) = self
            .persistence_manager
            .get_device_snapshot_and_cleanup_pair_revision();
        match origin {
            Some(origin) => (origin == revision).then_some(revision),
            None => {
                // An unbound lookup can cover several Signal namespaces.
                // If it now intersects our pairing, its old peer ownership
                // cannot authorize deleting current sender state.
                let touches_sender = device
                    .pn
                    .iter()
                    .chain(&device.lid)
                    .any(|own| lookup.includes_account(own));
                (!touches_sender).then_some(revision)
            }
        }
    }

    fn ensure_device_cleanup_scope(
        &self,
        scope: Option<&DeviceRefreshScope>,
        sender_revision: Option<u64>,
    ) -> Result<(), DeviceSyncError> {
        self.ensure_refresh_scope(scope)?;
        if !self.cleanup_sender_is_current(sender_revision) {
            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
        }
        Ok(())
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
        self.ensure_refresh_scope(scope)?;
        let retire = |entry: &mut crate::pending_device_sync::RetainedDeviceCleanup| {
            entry.removals.clear();
            entry.reset = None;
            entry.pending_registry_invalidation = None;
        };
        if entry.in_flight && !self.cleanup_sender_is_current(entry.sender_revision) {
            // A replacement can reuse the phone and device ID from this debt.
            retire(entry);
            return Ok(());
        }
        self.ensure_device_cleanup_scope(scope, entry.sender_revision)?;
        // Take the cleanup address and its durable evidence together.
        // Every operation below uses those same aliases, even if the
        // published pairing changes while a storage write is in flight.
        let read = self.load_retained_cleanup_view(&entry.user, entry.in_flight, scope);
        let (lookup, current) = match scope {
            Some(scope) => self.wait_in_refresh_scope(scope, read).await??,
            None => read.await?,
        };
        let Some(revision) = self.cleanup_execution_revision(&lookup, entry.sender_revision) else {
            self.ensure_refresh_scope(scope)?;
            if entry.in_flight {
                retire(entry);
                return Ok(());
            }
            return Err(DeviceSyncErrorKind::StaleDeviceResponse.into());
        };
        self.ensure_device_cleanup_scope(scope, Some(revision))?;
        if let Some(current) = &current {
            entry.removals.retain(|(device_id, key_index)| {
                !current.devices.iter().any(|device| {
                    device.device_id() == *device_id && device.key_index() == *key_index
                })
            });
            // A reset with a replacement runs only once the saved
            // row matches that replacement: while the row still
            // matches `previous`, the replacement never landed
            // (e.g. a rejected write) and clearing the previous
            // sessions would strand the surviving roster. The
            // retry query replans the reset if the replacement
            // lands later. Reset-only entries (no replacement)
            // keep the previous-row match.
            let own_commit = |reset: &crate::pending_device_sync::RetainedIdentityReset| {
                match &reset.replacement {
                    Some(replacement) => {
                        PlannedDeviceRecord::from_record(replacement).matches(current)
                    }
                    None => PlannedDeviceRecord::from_record(&reset.previous).matches(current),
                }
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
        while let Some(&(device_id, _)) = entry.removals.first() {
            let outcome = async {
                self.ensure_device_cleanup_scope(scope, Some(revision))?;
                if device_id != 0 {
                    let maintenance = maintenance.ok_or(DeviceListMaintenanceRequired)?;
                    self.delete_sessions_for_lookup_unflushed(&lookup, &[device_id])
                        .await;
                    maintenance.flush().await?;
                    self.ensure_device_cleanup_scope(scope, Some(revision))?;
                }
                self.delete_sender_key_rows_for_lookup(&lookup, device_id)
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
                    self.ensure_device_cleanup_scope(scope, Some(revision))?;
                    if device.device_id() != 0
                        && let Err(e) = self
                            .delete_sender_key_rows_for_lookup(&lookup, device.device_id())
                            .await
                    {
                        self.sender_key_device_cache
                            .invalidate_entries_for_device(&entry.user.user, device.device_id())
                            .await;
                        return Err(DeviceSyncError::from(e));
                    }
                }
                self.ensure_device_cleanup_scope(scope, Some(revision))?;
                maintenance
                    .ok_or(DeviceListMaintenanceRequired)?
                    .clear_device_record_for_lookup(&entry.user.user, &lookup, &reset.previous)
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
            self.ensure_device_cleanup_scope(scope, Some(revision))?;
            self.try_invalidate_device_cache_for_lookup_guarded(&entry.user.user, &lookup, guard)
                .await
                .map_err(DeviceSyncError::from)?;
            entry.pending_registry_invalidation = None;
        }
        Ok(())
    }

    #[inline(never)]
    async fn load_retained_cleanup_view(
        &self,
        user: &Jid,
        recheck: bool,
        scope: Option<&DeviceRefreshScope>,
    ) -> Result<
        (
            UserLookupKeys,
            Option<wacore::store::traits::DeviceListRecord>,
        ),
        wacore::store::error::StoreError,
    > {
        let paired = scope
            .and_then(|scope| scope.group_sender.as_deref())
            .filter(|sender| sender.contains_address(user))
            .map(|sender| UserLookupKeys::LidWithPn {
                lid: sender.lid.user.clone(),
                pn: sender.phone.user.clone(),
            })
            .or_else(|| self.paired_device_registry_keys(&user.user, Some(user.server)));
        if let Some(lookup) = paired {
            let current = if recheck {
                self.load_durable_paired_roster(&lookup).await?
            } else {
                None
            };
            return Ok((lookup, current));
        }

        let lookup = self.resolve_device_cleanup_keys(user).await;
        let mut current = None;
        if recheck {
            let backend = self.persistence_manager.backend_ref();
            for key in lookup.all_keys() {
                if let Some(row) = backend.get_devices(key).await? {
                    current = Some(row);
                    break;
                }
            }
        }
        Ok((lookup, current))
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
                // The stored value may carry the signed-bound marker;
                // the server only understands the bare hash. A
                // marker-only value has no hash to hint with.
                let phash = unmark_signed_phash(&phash);
                if !phash.is_empty() {
                    hashes.insert(bare.clone(), (phash.to_string(), record.timestamp));
                }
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
            group_sender: None,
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
    pub(super) fn signed_key_index_bytes(
        valid_indexes: Vec<u32>,
        current_index: u32,
    ) -> wacore::types::byte_roles::SignedKeyIndexBytes {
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
                if let Ok(signed) =
                    waproto::codec::adv_signed_key_index_list_decode(bytes.as_slice())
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
                && let Ok(mut signed) =
                    waproto::codec::adv_signed_key_index_list_decode(bytes.as_slice())
            {
                signed.account_signature_key = Some(
                    crate::test_utils::adv_test_account()
                        .public_key
                        .public_key_bytes()
                        .to_vec(),
                );
                *bytes = crate::SignedKeyIndexBytes::from_vec(
                    waproto::codec::adv_signed_key_index_list_to_vec(&signed),
                );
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
    pub(super) fn adv_wire_response(
        user: &Jid,
        signature: crate::SignedKeyIndexBytes,
    ) -> wacore_binary::Node {
        adv_wire_response_with_device(user, signature, 2)
    }

    /// Build a signed-list fixture with one chosen companion device.
    pub(super) fn adv_wire_response_with_device(
        user: &Jid,
        signature: crate::SignedKeyIndexBytes,
        companion: u16,
    ) -> wacore_binary::Node {
        adv_wire_response_with_hosting(user, signature, companion, false)
    }

    /// Build a wire fixture that preserves a companion's hosted addressing.
    pub(super) fn adv_wire_response_with_hosting(
        user: &Jid,
        signature: crate::SignedKeyIndexBytes,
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
                                    .bytes(signature.into_vec())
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
                            .fetch_user_devices_with_freshness(
                                std::sync::Arc::from(vec![user]),
                                freshness,
                                None,
                                None,
                            )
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
                answer_iq(
                    &client,
                    &id,
                    &adv_wire_response(&user, crate::SignedKeyIndexBytes::from_vec(vec![0xff])),
                )
                .await;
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
                    crate::SignedKeyIndexBytes::from_vec(vec![0xff])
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

    #[tokio::test]
    async fn account_type_transitions_clear_companion_state_on_usync() {
        use wacore::usync::{UserDeviceList, UsyncDevice};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let signed_for = |wire: Option<Type>| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            details.account_type = wire;
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        for (first_wire, second_wire, expect_clear, stored_after) in [
            (Some(Type::E2EE), Some(Type::HOSTED), true, Type::HOSTED),
            (Some(Type::HOSTED), Some(Type::E2EE), true, Type::E2EE),
            (Some(Type::E2EE), Some(Type::E2EE), false, Type::E2EE),
            (Some(Type::HOSTED), Some(Type::HOSTED), false, Type::HOSTED),
            (Some(Type::E2EE), Some(Type::NON_E2EE), true, Type::NON_E2EE),
            (Some(Type::NON_E2EE), Some(Type::E2EE), true, Type::E2EE),
            (None, Some(Type::HOSTED), true, Type::HOSTED),
            (Some(Type::HOSTED), None, true, Type::E2EE),
            (Some(Type::E2EE), None, false, Type::E2EE),
            (None, None, false, Type::E2EE),
        ] {
            let client = create_test_client().await;
            let user = Jid::pn("12025550141");
            let group = "120363000000000141@g.us";
            crate::test_utils::seed_adv_primary(&client, &user).await;
            let response_for = |wire: Option<Type>| DeviceListResponse {
                device_lists: vec![UserDeviceList {
                    user: user.clone(),
                    devices: vec![UsyncDevice::new(0, None), UsyncDevice::new(7, Some(1))],
                    phash: None,
                    key_index_bytes: Some(signed_for(wire)),
                }],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&response_for(first_wire), Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(wacore::adv::effective_adv_account_type(first_wire)),
                "stored type after establish {first_wire:?}"
            );
            let session = seed_fresh_session(&client, &user.with_device(7)).await;
            let companion = user.with_device(7).to_string();
            let primary = user.to_string();
            client
                .persistence_manager
                .set_sender_key_status(
                    group,
                    &[(primary.as_str(), true), (companion.as_str(), true)],
                )
                .await
                .unwrap();

            client
                .process_device_list_response(&response_for(second_wire), Freshness::Refresh)
                .await
                .unwrap();
            let record = client.load_device_record_for_jid(&user).await.unwrap();
            assert_eq!(record.raw_id, Some(1));
            assert!(
                record.devices.iter().any(|d| d.device_id() == 7),
                "the fetched companion stays in the rebuilt record for {first_wire:?}->{second_wire:?}"
            );
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(stored_after),
                "stored type after {first_wire:?}->{second_wire:?}"
            );
            assert_eq!(
                has_session(&client, &session).await,
                !expect_clear,
                "session state for {first_wire:?}->{second_wire:?}"
            );
            let rows = client
                .persistence_manager
                .get_sender_key_devices(group)
                .await
                .unwrap();
            assert_eq!(
                rows.iter()
                    .any(|(jid, has_key)| jid == &companion && *has_key),
                !expect_clear,
                "sender row for {first_wire:?}->{second_wire:?}: {rows:?}"
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn account_type_transitions_clear_companion_state_on_notification() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let signed_for = |wire: Option<Type>, valid_indexes: Vec<u32>| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(2_000_000_000);
            details.current_index = Some(1);
            details.valid_indexes = valid_indexes;
            details.account_type = wire;
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        for (first_wire, second_wire, expect_clear, stored_after) in [
            (Some(Type::E2EE), Some(Type::HOSTED), true, Type::HOSTED),
            (Some(Type::HOSTED), Some(Type::E2EE), true, Type::E2EE),
            (Some(Type::E2EE), Some(Type::E2EE), false, Type::E2EE),
            (Some(Type::HOSTED), None, true, Type::E2EE),
            (Some(Type::E2EE), Some(Type::NON_E2EE), true, Type::NON_E2EE),
        ] {
            let client = create_test_client().await;
            let user = Jid::pn("12025550142");
            let group = "120363000000000142@g.us";
            crate::test_utils::seed_adv_primary(&client, &user).await;
            let response = DeviceListResponse {
                device_lists: vec![wacore::usync::UserDeviceList {
                    user: user.clone(),
                    devices: vec![
                        wacore::usync::UsyncDevice::new(0, None),
                        wacore::usync::UsyncDevice::new(7, Some(1)),
                    ],
                    phash: None,
                    key_index_bytes: Some(signed_for(first_wire, vec![1])),
                }],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&response, Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(wacore::adv::effective_adv_account_type(first_wire))
            );
            let session = seed_fresh_session(&client, &user.with_device(7)).await;
            let companion = user.with_device(7).to_string();
            let primary = user.to_string();
            client
                .persistence_manager
                .set_sender_key_status(
                    group,
                    &[(primary.as_str(), true), (companion.as_str(), true)],
                )
                .await
                .unwrap();

            let info = wacore::stanza::devices::KeyIndexInfo {
                timestamp: 2_000_000_000,
                signed_bytes: Some(signed_for(second_wire, vec![1, 2]).into_vec()),
            };
            let elem = wacore::stanza::devices::DeviceElement {
                jid: user.with_device(9),
                key_index: Some(2),
                lid: None,
            };
            assert!(
                client
                    .patch_device_add(&user.user, &elem, Some(&info))
                    .await
            );
            let record = client.load_device_record_for_jid(&user).await.unwrap();
            assert_eq!(record.raw_id, Some(1));
            assert!(
                record.devices.iter().any(|d| d.device_id() == 7),
                "type-only transitions keep the filtered companion for {first_wire:?}->{second_wire:?}"
            );
            assert!(record.devices.iter().any(|d| d.device_id() == 9));
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(stored_after),
                "stored type after {first_wire:?}->{second_wire:?}"
            );
            assert_eq!(
                has_session(&client, &session).await,
                !expect_clear,
                "session state for {first_wire:?}->{second_wire:?}"
            );
            let rows = client
                .persistence_manager
                .get_sender_key_devices(group)
                .await
                .unwrap();
            assert_eq!(
                rows.iter()
                    .any(|(jid, has_key)| jid == &companion && *has_key),
                !expect_clear,
                "sender row for {first_wire:?}->{second_wire:?}: {rows:?}"
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn out_of_range_signed_usync_rejected_before_retirement() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let signed_with_ts = |wire: Type, ts: u64, valid: Vec<u32>| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(ts);
            details.current_index = Some(1);
            details.valid_indexes = valid;
            details.account_type = Some(wire);
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let response_with = |user: &Jid, signed: crate::SignedKeyIndexBytes| DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(7, Some(1)),
                ],
                phash: None,
                key_index_bytes: Some(signed),
            }],
            lid_mappings: Vec::new(),
        };

        let client = create_test_client().await;
        let user = Jid::pn("12025550144");
        let group = "120363000000000144@g.us";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .process_device_list_response(
                &response_with(&user, signed_with_ts(Type::HOSTED, 2_000_000_000, vec![1])),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        let companion = user.with_device(7).to_string();
        let primary = user.to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[(primary.as_str(), true), (companion.as_str(), true)],
            )
            .await
            .unwrap();

        let result = client
            .process_device_list_response(
                &response_with(&user, signed_with_ts(Type::E2EE, u64::MAX, vec![1])),
                Freshness::Refresh,
            )
            .await;
        assert!(
            result.is_err(),
            "a signed time beyond i64 must be rejected at admission: {result:?}"
        );
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::HOSTED),
            "rejection must happen before any type flip"
        );
        let record = client.load_device_record_for_jid(&user).await.unwrap();
        assert!(
            record.devices.iter().any(|d| d.device_id() == 7),
            "rejection must leave the roster intact"
        );
        assert!(
            has_session(&client, &session).await,
            "rejection must leave companion sessions intact"
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(
            rows.iter()
                .any(|(jid, has_key)| jid == &companion && *has_key),
            "rejection must leave sender-key marks intact: {rows:?}"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn unsupported_account_type_store_never_clears_on_usync() {
        use crate::store::release::tests::ProbeBackend;
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (mut probe, _dropped) = ProbeBackend::new();
        probe.force_no_device_account_types = true;
        let typed_calls = probe.typed_account_type_calls.clone();
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(std::sync::Arc::new(probe)).await;
        let user = Jid::pn("12025550143");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let signed_for = |wire: Option<Type>| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            details.account_type = wire;
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let response_for = |wire: Option<Type>| DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(7, Some(1)),
                ],
                phash: None,
                key_index_bytes: Some(signed_for(wire)),
            }],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&response_for(Some(Type::E2EE)), Freshness::Refresh)
            .await
            .unwrap();
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        for _ in 0..2 {
            client
                .process_device_list_response(&response_for(Some(Type::HOSTED)), Freshness::Refresh)
                .await
                .unwrap();
            assert!(
                has_session(&client, &session).await,
                "an unsupported store must not reset the same user on every sync"
            );
        }
        assert_eq!(
            typed_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "an unsupported store must never receive typed account-type calls"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn account_type_transition_write_failure_keeps_old_epoch() {
        use std::sync::atomic::Ordering;
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let user = Jid::pn("12025550144");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let signed_for = |wire: Option<Type>| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            details.account_type = wire;
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let response_for = |wire: Option<Type>| DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(7, Some(1)),
                ],
                phash: None,
                key_index_bytes: Some(signed_for(wire)),
            }],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&response_for(Some(Type::E2EE)), Freshness::Refresh)
            .await
            .unwrap();
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        let backend = client.persistence_manager.backend();

        client
            .fail_next_device_list_write
            .store(true, Ordering::SeqCst);
        let result = client
            .process_device_list_response(&response_for(Some(Type::HOSTED)), Freshness::Refresh)
            .await;
        assert!(result.is_err(), "the injected write failure must surface");
        assert!(
            !has_session(&client, &session).await,
            "pre-publish retirement already cleared the session before the failed publish"
        );
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::E2EE),
            "the stored type must stay in the old epoch after the failure"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn type_transition_aborted_after_commit_still_retires_on_retry() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (mut probe, _dropped) = ProbeBackend::new();
        let raw_backend = probe.backend.clone();
        let enabled = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = async_channel::unbounded();
        let (gate_tx, gate_rx) = async_channel::unbounded();
        probe.gate_method = "after:update_device_lists_with_account_types";
        let gate_exits = probe.after_gate_exits.clone();
        probe.gate_enabled = Some(enabled.clone());
        probe.entered = Some(entered_tx);
        probe.gate = Some(gate_rx);
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;

        let user = Jid::pn("12025550145");
        let group = "120363000000000145@g.us";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let signed_for = |wire: Option<Type>| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            details.account_type = wire;
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let response_for = |wire: Option<Type>| DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(7, Some(1)),
                ],
                phash: None,
                key_index_bytes: Some(signed_for(wire)),
            }],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&response_for(Some(Type::E2EE)), Freshness::Refresh)
            .await
            .unwrap();
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        let companion = user.with_device(7).to_string();
        let primary = user.to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[(primary.as_str(), true), (companion.as_str(), true)],
            )
            .await
            .unwrap();
        client.flush_signal_cache_batch_safe().await.unwrap();

        // Ordinary usync writes run in an owned worker that survives
        // caller cancellation. Park that worker at the postcommit gate,
        // abort the caller, then release the gate. The worker must
        // still finish the retirement on its own.
        let exits_before = gate_exits.load(Ordering::SeqCst);
        enabled.store(true, Ordering::SeqCst);
        let task_client = client.clone();
        let hosted_response = response_for(Some(Type::HOSTED));
        let task = tokio::spawn(async move {
            task_client
                .process_device_list_response(&hosted_response, Freshness::Refresh)
                .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .unwrap()
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::HOSTED),
            "the backend committed the new type before the gate"
        );
        // Retirement runs before publication, so the companion must
        // already be gone while the postcommit gate is still closed.
        // The probe counts workers exiting the gate, which is the
        // explicit completion witness after the gate opens.
        assert!(
            !has_session(&client, &session).await,
            "the session must retire before the postcommit gate"
        );
        let rows_before = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(
            !rows_before
                .iter()
                .any(|(jid, has_key)| jid == &companion && *has_key),
            "the companion mark must retire before the gate: {rows_before:?}"
        );
        assert_eq!(
            gate_exits.load(Ordering::SeqCst),
            exits_before,
            "the worker is still parked at the gate"
        );

        gate_tx.send(()).await.unwrap();
        let completed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while gate_exits.load(Ordering::SeqCst) <= exits_before {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            completed.is_ok(),
            "the owned worker must pass the postcommit gate after caller abort"
        );

        enabled.store(false, Ordering::SeqCst);
        client
            .process_device_list_response(&response_for(Some(Type::HOSTED)), Freshness::Refresh)
            .await
            .unwrap();
        assert!(!has_session(&client, &session).await);
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(
            !rows
                .iter()
                .any(|(jid, has_key)| jid == &companion && *has_key),
            "sender marks must be retired: {rows:?}"
        );

        let cold = crate::test_utils::create_iq_test_client_with_backend(raw_backend)
            .await
            .0;
        assert_eq!(
            cold.persistence_manager
                .backend()
                .get_device_account_type(&user.user)
                .await
                .unwrap(),
            Some(Type::HOSTED)
        );
        assert!(
            !has_session(&cold, &session).await,
            "cold reload must not resurrect the retired session"
        );
        client.signal_shutdown_sync();
        cold.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn type_transition_cleanup_failure_keeps_old_type_until_retry() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("delete_sender_key_device_rows", failing.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let user = Jid::pn("12025550146");
        let group = "120363000000000146@g.us";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let signed_for = |wire: Option<Type>| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            details.account_type = wire;
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let response_for = |wire: Option<Type>| DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(7, Some(1)),
                ],
                phash: None,
                key_index_bytes: Some(signed_for(wire)),
            }],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&response_for(Some(Type::E2EE)), Freshness::Refresh)
            .await
            .unwrap();
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        let companion = user.with_device(7).to_string();
        let primary = user.to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[(primary.as_str(), true), (companion.as_str(), true)],
            )
            .await
            .unwrap();
        client.flush_signal_cache_batch_safe().await.unwrap();
        let backend = client.persistence_manager.backend();

        failing.store(true, Ordering::SeqCst);
        let failed = client
            .process_device_list_response(&response_for(Some(Type::HOSTED)), Freshness::Refresh)
            .await;
        assert!(failed.is_err(), "the cleanup failure must surface");
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::E2EE),
            "the old type must remain as retry evidence after a cleanup failure"
        );
        assert!(has_session(&client, &session).await);

        failing.store(false, Ordering::SeqCst);
        client
            .process_device_list_response(&response_for(Some(Type::HOSTED)), Freshness::Refresh)
            .await
            .unwrap();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert!(
            !has_session(&client, &session).await,
            "the retry must retire the companion session"
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(
            !rows
                .iter()
                .any(|(jid, has_key)| jid == &companion && *has_key),
            "the retry must retire sender marks: {rows:?}"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn omitted_signed_list_flip_retires_companions_and_keeps_retry_evidence() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let signed_response = |user: &Jid| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            details.account_type = Some(Type::HOSTED);
            DeviceListResponse {
                device_lists: vec![wacore::usync::UserDeviceList {
                    user: user.clone(),
                    devices: vec![
                        wacore::usync::UsyncDevice::new(0, None),
                        wacore::usync::UsyncDevice::new(7, Some(1)),
                    ],
                    phash: None,
                    key_index_bytes: Some(crate::test_utils::sign_adv_key_index(
                        waproto::codec::adv_key_index_list_to_vec(&details),
                    )),
                }],
                lid_mappings: Vec::new(),
            }
        };
        let unsigned_response = |user: &Jid| DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![wacore::usync::UsyncDevice::new(0, None)],
                phash: None,
                key_index_bytes: None,
            }],
            lid_mappings: Vec::new(),
        };

        // Success path. An unsigned primary-only reply flips HOSTED to
        // E2EE and collapses the record to the primary.
        {
            let client = create_test_client().await;
            let user = Jid::pn("12025550147");
            let group = "120363000000000147@g.us";
            crate::test_utils::seed_adv_primary(&client, &user).await;
            client
                .process_device_list_response(&signed_response(&user), Freshness::Refresh)
                .await
                .unwrap();
            let session = seed_fresh_session(&client, &user.with_device(7)).await;
            let companion = user.with_device(7).to_string();
            let primary = user.to_string();
            client
                .persistence_manager
                .set_sender_key_status(
                    group,
                    &[(primary.as_str(), true), (companion.as_str(), true)],
                )
                .await
                .unwrap();
            client.flush_signal_cache_batch_safe().await.unwrap();

            client
                .process_device_list_response(&unsigned_response(&user), Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(Type::E2EE)
            );
            let record = client.load_device_record_for_jid(&user).await.unwrap();
            assert_eq!(record.devices.len(), 1);
            assert_eq!(record.devices[0].device_id(), 0);
            assert!(!has_session(&client, &session).await);
            let rows = client
                .persistence_manager
                .get_sender_key_devices(group)
                .await
                .unwrap();
            assert!(
                !rows
                    .iter()
                    .any(|(jid, has_key)| jid == &companion && *has_key),
                "omission must retire sender marks: {rows:?}"
            );
            client.signal_shutdown_sync();
        }

        // Failure path. A sender-row failure during omission cleanup
        // must keep HOSTED as retry evidence, then the retry lands.
        {
            let failing = Arc::new(AtomicBool::new(false));
            let (mut probe, _dropped) = ProbeBackend::new();
            probe.fail_before_method = Some(("delete_sender_key_device_rows", failing.clone()));
            let (client, _transport) =
                crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
            let user = Jid::pn("12025550148");
            let group = "120363000000000148@g.us";
            crate::test_utils::seed_adv_primary(&client, &user).await;
            client
                .process_device_list_response(&signed_response(&user), Freshness::Refresh)
                .await
                .unwrap();
            let session = seed_fresh_session(&client, &user.with_device(7)).await;
            let companion = user.with_device(7).to_string();
            let primary = user.to_string();
            client
                .persistence_manager
                .set_sender_key_status(
                    group,
                    &[(primary.as_str(), true), (companion.as_str(), true)],
                )
                .await
                .unwrap();
            client.flush_signal_cache_batch_safe().await.unwrap();
            let backend = client.persistence_manager.backend();

            failing.store(true, Ordering::SeqCst);
            let failed = client
                .process_device_list_response(&unsigned_response(&user), Freshness::Refresh)
                .await;
            assert!(failed.is_err(), "the omission cleanup failure must surface");
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(Type::HOSTED),
                "omission must keep HOSTED as retry evidence after cleanup failure"
            );
            failing.store(false, Ordering::SeqCst);
            client
                .process_device_list_response(&unsigned_response(&user), Freshness::Refresh)
                .await
                .unwrap();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(Type::E2EE)
            );
            assert!(
                !has_session(&client, &session).await,
                "the omission retry must retire the companion session"
            );
            let rows = client
                .persistence_manager
                .get_sender_key_devices(group)
                .await
                .unwrap();
            assert!(
                !rows
                    .iter()
                    .any(|(jid, has_key)| jid == &companion && *has_key),
                "the omission retry must retire sender marks: {rows:?}"
            );
            client.signal_shutdown_sync();
        }

        // Absent user. A reply that omits the user entirely changes
        // nothing, distinct from an unsigned primary-only reply for
        // that user.
        {
            let client = create_test_client().await;
            let user = Jid::pn("12025550149");
            crate::test_utils::seed_adv_primary(&client, &user).await;
            client
                .process_device_list_response(&signed_response(&user), Freshness::Refresh)
                .await
                .unwrap();
            let session = seed_fresh_session(&client, &user.with_device(7)).await;
            client.flush_signal_cache_batch_safe().await.unwrap();
            let empty = DeviceListResponse {
                device_lists: Vec::new(),
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&empty, Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(Type::HOSTED),
                "an entirely absent user keeps its stored type"
            );
            assert!(has_session(&client, &session).await);
            assert!(
                client
                    .load_device_record_for_jid(&user)
                    .await
                    .unwrap()
                    .devices
                    .iter()
                    .any(|device| device.device_id() == 7)
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn combined_raw_and_type_transition_retires_before_publish_on_cleanup_failure() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use waproto::whatsapp::ADVEncryptionType as Type;

        for (first, second) in [(Type::E2EE, Type::HOSTED), (Type::HOSTED, Type::E2EE)] {
            let failing = Arc::new(AtomicBool::new(false));
            let (mut probe, _dropped) = ProbeBackend::new();
            probe.fail_before_method = Some(("delete_sender_key_device_rows", failing.clone()));
            let (client, _transport) =
                crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
            let user = Jid::pn("12025550150");
            let group = "120363000000000150@g.us";
            crate::test_utils::seed_adv_primary(&client, &user).await;
            let signed_for = |wire: Type, raw_id: u32| {
                let mut details = waproto::whatsapp::ADVKeyIndexList::default();
                details.raw_id = Some(raw_id);
                details.timestamp = Some(1_700_000_000);
                details.current_index = Some(1);
                details.valid_indexes = vec![1];
                details.account_type = Some(wire);
                crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                    &details,
                ))
            };
            let response_for = |wire: Type, raw_id: u32| DeviceListResponse {
                device_lists: vec![wacore::usync::UserDeviceList {
                    user: user.clone(),
                    devices: vec![
                        wacore::usync::UsyncDevice::new(0, None),
                        wacore::usync::UsyncDevice::new(7, Some(1)),
                    ],
                    phash: None,
                    key_index_bytes: Some(signed_for(wire, raw_id)),
                }],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&response_for(first, 1), Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(first)
            );
            let session = seed_fresh_session(&client, &user.with_device(7)).await;
            let companion = user.with_device(7).to_string();
            let primary = user.to_string();
            client
                .persistence_manager
                .set_sender_key_status(
                    group,
                    &[(primary.as_str(), true), (companion.as_str(), true)],
                )
                .await
                .unwrap();
            client.flush_signal_cache_batch_safe().await.unwrap();

            failing.store(true, Ordering::SeqCst);
            let failed = client
                .process_device_list_response(&response_for(second, 2), Freshness::Refresh)
                .await;
            assert!(failed.is_err(), "the cleanup failure must surface");
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(first),
                "a combined transition must keep the old type as retry evidence"
            );
            assert_eq!(
                backend
                    .get_devices(&user.user)
                    .await
                    .unwrap()
                    .unwrap()
                    .raw_id,
                Some(1),
                "a combined transition must keep the old raw_id as retry evidence"
            );
            assert!(has_session(&client, &session).await);

            failing.store(false, Ordering::SeqCst);
            client
                .process_device_list_response(&response_for(second, 2), Freshness::Refresh)
                .await
                .unwrap();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(second)
            );
            let record = client.load_device_record_for_jid(&user).await.unwrap();
            assert_eq!(record.raw_id, Some(2));
            assert!(
                record.devices.iter().any(|d| d.device_id() == 7),
                "the fetched companion stays in the rebuilt record"
            );
            assert!(
                !has_session(&client, &session).await,
                "the retry must retire the companion session"
            );
            let rows = client
                .persistence_manager
                .get_sender_key_devices(group)
                .await
                .unwrap();
            assert!(
                !rows
                    .iter()
                    .any(|(jid, has_key)| jid == &companion && *has_key),
                "the retry must retire sender marks: {rows:?}"
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn duplicate_canonical_rows_last_row_type_wins_on_usync() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let signed_for = |wire: Option<Type>, valid_indexes: Vec<u32>| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(1);
            details.valid_indexes = valid_indexes;
            details.account_type = wire;
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let row = |user: &Jid, device: u16, key_index: u32, wire: Option<Type>| {
            wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(device, Some(key_index)),
                ],
                phash: None,
                key_index_bytes: Some(signed_for(wire, vec![key_index])),
            }
        };

        // Same PN account twice in one response. The durable type must
        // match the last row in both orders.
        for (first, second) in [(Type::HOSTED, Type::E2EE), (Type::E2EE, Type::HOSTED)] {
            let client = create_test_client().await;
            let user = Jid::pn("12025550151");
            crate::test_utils::seed_adv_primary(&client, &user).await;
            let established = Type::E2EE;
            let response = DeviceListResponse {
                device_lists: vec![row(&user, 7, 1, Some(established))],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&response, Freshness::Refresh)
                .await
                .unwrap();
            let duplicate = DeviceListResponse {
                device_lists: vec![
                    row(&user, 7, 1, Some(first)),
                    row(&user, 7, 1, Some(second)),
                ],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&duplicate, Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(second),
                "durable type must match the last duplicate row for {first:?} then {second:?}"
            );
            let record = client.load_device_record_for_jid(&user).await.unwrap();
            assert!(record.devices.iter().any(|d| d.device_id() == 7));
            client.signal_shutdown_sync();
        }

        // PN then LID rows for one canonical account. The last row
        // (LID, device 8) wins the record and the durable type under
        // the canonical LID key.
        {
            let client = create_test_client().await;
            let pn = Jid::pn("12025550152");
            let lid = Jid::lid("100000000000152");
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            crate::test_utils::seed_adv_primary(&client, &lid).await;
            let established = DeviceListResponse {
                device_lists: vec![row(&pn, 7, 1, Some(Type::E2EE))],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&established, Freshness::Refresh)
                .await
                .unwrap();
            let duplicate = DeviceListResponse {
                device_lists: vec![
                    row(&pn, 7, 1, Some(Type::HOSTED)),
                    row(&lid, 8, 2, Some(Type::E2EE)),
                ],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&duplicate, Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::E2EE),
                "canonical LID row must carry the last row type"
            );
            assert_eq!(
                backend.get_device_account_type(&pn.user).await.unwrap(),
                None
            );
            let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
            assert!(record.devices.iter().any(|d| d.device_id() == 8));
            assert!(!record.devices.iter().any(|d| d.device_id() == 7));
            client.signal_shutdown_sync();
        }

        // Signed row followed by an unsigned primary-only row for the
        // same account. The omitted row flips the running HOSTED type
        // to E2EE and collapses the record to the primary.
        {
            let client = create_test_client().await;
            let user = Jid::pn("12025550153");
            let group = "120363000000000153@g.us";
            crate::test_utils::seed_adv_primary(&client, &user).await;
            let established = DeviceListResponse {
                device_lists: vec![row(&user, 7, 1, Some(Type::E2EE))],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&established, Freshness::Refresh)
                .await
                .unwrap();
            let session = seed_fresh_session(&client, &user.with_device(7)).await;
            let companion = user.with_device(7).to_string();
            let primary = user.to_string();
            client
                .persistence_manager
                .set_sender_key_status(
                    group,
                    &[(primary.as_str(), true), (companion.as_str(), true)],
                )
                .await
                .unwrap();
            client.flush_signal_cache_batch_safe().await.unwrap();
            let unsigned = wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![wacore::usync::UsyncDevice::new(0, None)],
                phash: None,
                key_index_bytes: None,
            };
            let duplicate = DeviceListResponse {
                device_lists: vec![row(&user, 7, 1, Some(Type::HOSTED)), unsigned],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&duplicate, Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(Type::E2EE),
                "the omitted last row must flip the running HOSTED type to E2EE"
            );
            let record = client.load_device_record_for_jid(&user).await.unwrap();
            assert_eq!(record.devices.len(), 1);
            assert_eq!(record.devices[0].device_id(), 0);
            assert!(!has_session(&client, &session).await);
            let rows = client
                .persistence_manager
                .get_sender_key_devices(group)
                .await
                .unwrap();
            assert!(
                !rows
                    .iter()
                    .any(|(jid, has_key)| jid == &companion && *has_key),
                "omitted last row must retire sender marks: {rows:?}"
            );
            client.signal_shutdown_sync();
        }
    }

    /// Signed evidence from an earlier alias row bounds later rows
    /// for the same canonical account in one response, whichever
    /// alias each row names. An unsigned alias row inherits the
    /// signed timestamp, marker and raw_id, a delayed older Add
    /// stays stale, and an older signed duplicate cannot win.
    #[tokio::test]
    async fn alias_signed_bound_survives_unsigned_and_stale_duplicate_rows() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let signed_row =
            |user: &Jid, device: u16, key_index: u32, ts: u64, raw_id: u32, ty: Type| {
                let mut details = waproto::whatsapp::ADVKeyIndexList::default();
                details.raw_id = Some(raw_id);
                details.timestamp = Some(ts);
                details.current_index = Some(1);
                details.valid_indexes = vec![key_index];
                details.account_type = Some(ty);
                wacore::usync::UserDeviceList {
                    user: user.clone(),
                    devices: vec![
                        wacore::usync::UsyncDevice::new(0, None),
                        wacore::usync::UsyncDevice::new(device, Some(key_index)),
                    ],
                    phash: None,
                    key_index_bytes: Some(crate::test_utils::sign_adv_key_index(
                        waproto::codec::adv_key_index_list_to_vec(&details),
                    )),
                }
            };
        let unsigned_row = |user: &Jid| wacore::usync::UserDeviceList {
            user: user.clone(),
            devices: vec![wacore::usync::UsyncDevice::new(0, None)],
            phash: None,
            key_index_bytes: None,
        };
        async fn alias_client(pn: &Jid, lid: &Jid) -> std::sync::Arc<Client> {
            let client = create_test_client().await;
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
            crate::test_utils::seed_adv_primary(&client, pn).await;
            crate::test_utils::seed_adv_primary(&client, lid).await;
            client
        }

        // PN signed at 300, then LID unsigned. The unsigned row wins
        // the write but must carry the signed bound, and a delayed
        // Add at 150 must stay stale afterwards.
        {
            let pn = Jid::pn("12025550161");
            let lid = Jid::lid("100000000000161");
            let client = alias_client(&pn, &lid).await;
            let response = DeviceListResponse {
                device_lists: vec![
                    signed_row(&pn, 7, 1, 300, 42, Type::HOSTED),
                    unsigned_row(&lid),
                ],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&response, Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
            assert_eq!(
                record.timestamp, 300,
                "the unsigned LID row must inherit the signed PN timestamp"
            );
            assert_eq!(record.raw_id, Some(42));
            assert_eq!(
                signed_timestamp_bound(&record),
                Some(300),
                "the unsigned LID row must keep the signed marker"
            );
            assert_eq!(
                record
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0]
            );
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::E2EE),
                "the unsigned row still flips the running HOSTED type"
            );

            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(42);
            details.timestamp = Some(150);
            details.current_index = Some(9);
            details.valid_indexes = vec![9];
            details.account_type = Some(Type::E2EE);
            let info = wacore::stanza::devices::KeyIndexInfo {
                timestamp: 150,
                signed_bytes: Some(
                    crate::test_utils::sign_adv_key_index(
                        waproto::codec::adv_key_index_list_to_vec(&details),
                    )
                    .into_vec(),
                ),
            };
            let elem = wacore::stanza::devices::DeviceElement {
                jid: pn.with_device(9),
                key_index: Some(9),
                lid: None,
            };
            assert!(
                client.patch_device_add(&pn.user, &elem, Some(&info)).await,
                "the delayed Add is acknowledged without applying"
            );
            let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
            assert_eq!(record.timestamp, 300);
            assert_eq!(
                record
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0],
                "the delayed Add at 150 must not change the roster"
            );
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::E2EE)
            );
            client.signal_shutdown_sync();
        }

        // Reverse order: LID unsigned first, then PN signed at 300.
        // The signed row wins with its own timestamp, raw_id and type.
        {
            let pn = Jid::pn("12025550162");
            let lid = Jid::lid("100000000000162");
            let client = alias_client(&pn, &lid).await;
            let response = DeviceListResponse {
                device_lists: vec![
                    unsigned_row(&lid),
                    signed_row(&pn, 7, 1, 300, 42, Type::HOSTED),
                ],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&response, Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
            assert_eq!(record.timestamp, 300);
            assert_eq!(record.raw_id, Some(42));
            assert_eq!(signed_timestamp_bound(&record), Some(300));
            assert!(
                record.devices.iter().any(|device| device.device_id() == 7),
                "the signed PN roster must win"
            );
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::HOSTED)
            );
            client.signal_shutdown_sync();
        }

        // An older signed duplicate under the other alias cannot win
        // over the signed row this batch already accepted.
        {
            let pn = Jid::pn("12025550163");
            let lid = Jid::lid("100000000000163");
            let client = alias_client(&pn, &lid).await;
            let response = DeviceListResponse {
                device_lists: vec![
                    signed_row(&pn, 7, 1, 300, 42, Type::HOSTED),
                    signed_row(&lid, 8, 2, 150, 43, Type::E2EE),
                ],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&response, Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
            assert_eq!(record.timestamp, 300);
            assert_eq!(record.raw_id, Some(42));
            assert_eq!(signed_timestamp_bound(&record), Some(300));
            assert!(
                record.devices.iter().any(|device| device.device_id() == 7),
                "the accepted signed roster must stay"
            );
            assert!(
                !record.devices.iter().any(|device| device.device_id() == 8),
                "the older signed duplicate must not replace the roster"
            );
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::HOSTED),
                "the older signed duplicate must not change the type"
            );
            client.signal_shutdown_sync();
        }
    }

    #[test]
    fn wire_phash_cannot_mint_signed_bound() {
        assert_eq!(
            sanitize_wire_phash(Some("2:abc:signed-bound-v1")).as_deref(),
            Some("2:abc")
        );
        assert_eq!(sanitize_wire_phash(Some(":signed-bound-v1")), None);
        assert_eq!(
            sanitize_wire_phash(Some("2:abc")).as_deref(),
            Some("2:abc"),
            "valid server hash hints survive"
        );
        assert_eq!(
            mark_signed_phash(Some("2:abc:signed-bound-v1:signed-bound-v1")).as_ref(),
            "2:abc:signed-bound-v1",
            "marking normalizes to exactly one internal marker"
        );
    }

    #[test]
    fn unsigned_flip_requires_primary_only_hosted() {
        use waproto::whatsapp::ADVEncryptionType as Type;
        let row = |devices: Vec<u16>| wacore::usync::UserDeviceList {
            user: Jid::pn("12025550160"),
            devices: devices
                .into_iter()
                .map(|device| wacore::usync::UsyncDevice::new(device, None))
                .collect(),
            phash: None,
            key_index_bytes: None,
        };
        assert!(unsigned_hosted_flip(Some(Type::HOSTED), &row(vec![0])));
        assert!(!unsigned_hosted_flip(Some(Type::HOSTED), &row(vec![])));
        assert!(!unsigned_hosted_flip(Some(Type::HOSTED), &row(vec![0, 7])));
        assert!(!unsigned_hosted_flip(Some(Type::E2EE), &row(vec![0])));
        assert!(!unsigned_hosted_flip(None, &row(vec![0])));
    }

    /// A stale signed row falls back to the prior roster for the
    /// caller without republishing it: the write batch must not
    /// carry the fallback, and a fresh duplicate still publishes.
    #[tokio::test]
    async fn stale_signed_fallback_returns_prior_without_writing_it() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let signed_row = |user: &Jid, device: u16, ts: u64| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(ts);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            details.account_type = Some(Type::E2EE);
            wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(device, Some(1)),
                ],
                phash: None,
                key_index_bytes: Some(crate::test_utils::sign_adv_key_index(
                    waproto::codec::adv_key_index_list_to_vec(&details),
                )),
            }
        };

        // Only the stale row: prior devices return even though every
        // backend write would fail, proving no fallback write runs.
        {
            let failing = std::sync::Arc::new(AtomicBool::new(false));
            let (mut probe, _dropped) = ProbeBackend::new();
            probe.fail_before_method =
                Some(("update_device_lists_with_account_types", failing.clone()));
            let (client, _transport) =
                crate::test_utils::create_iq_test_client_with_backend(std::sync::Arc::new(probe))
                    .await;
            let user = Jid::pn("12025550164");
            crate::test_utils::seed_adv_primary(&client, &user).await;
            client
                .process_device_list_response(
                    &DeviceListResponse {
                        device_lists: vec![signed_row(&user, 7, 200)],
                        lid_mappings: Vec::new(),
                    },
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            failing.store(true, Ordering::SeqCst);
            let devices = client
                .process_device_list_response(
                    &DeviceListResponse {
                        device_lists: vec![signed_row(&user, 8, 100)],
                        lid_mappings: Vec::new(),
                    },
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            assert_eq!(
                devices,
                vec![user.clone(), user.with_device(7)],
                "the prior roster returns without a fallback write"
            );
            client.signal_shutdown_sync();
        }

        // Stale first, fresh duplicate second: the fresh row wins
        // and the fallback devices do not ride along.
        {
            let client = create_test_client().await;
            let user = Jid::pn("12025550165");
            crate::test_utils::seed_adv_primary(&client, &user).await;
            client
                .process_device_list_response(
                    &DeviceListResponse {
                        device_lists: vec![signed_row(&user, 7, 200)],
                        lid_mappings: Vec::new(),
                    },
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            let devices = client
                .process_device_list_response(
                    &DeviceListResponse {
                        device_lists: vec![signed_row(&user, 8, 100), signed_row(&user, 9, 300)],
                        lid_mappings: Vec::new(),
                    },
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            assert_eq!(devices, vec![user.clone(), user.with_device(9)]);
            let record = client.load_device_record_for_jid(&user).await.unwrap();
            assert_eq!(record.timestamp, 300);
            client.signal_shutdown_sync();
        }
    }

    /// Group staleness is per row: a mapped reply with a fresh row
    /// and a stale duplicate publishes the fresh row and its mapping
    /// in either order instead of rejecting the whole account.
    #[tokio::test]
    async fn group_stale_duplicate_row_does_not_reject_fresh_row() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let signed_row = |user: &Jid, device: u16, ts: u64| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(ts);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            details.account_type = Some(Type::E2EE);
            wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(device, Some(1)),
                ],
                phash: None,
                key_index_bytes: Some(crate::test_utils::sign_adv_key_index(
                    waproto::codec::adv_key_index_list_to_vec(&details),
                )),
            }
        };
        for (pn_user, lid_user, stale_first) in [
            ("12025550166", "100000000000166", true),
            ("12025550167", "100000000000167", false),
        ] {
            let client = create_test_client().await;
            let pn = Jid::pn(pn_user);
            let lid = Jid::lid(lid_user);
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            crate::test_utils::seed_adv_primary(&client, &lid).await;
            // Stored signed bound 200 under the canonical LID row.
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
            client
                .process_device_list_response(
                    &DeviceListResponse {
                        device_lists: vec![signed_row(&lid, 7, 200)],
                        lid_mappings: Vec::new(),
                    },
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            let fresh = signed_row(&pn, 9, 300);
            let stale = signed_row(&lid, 8, 100);
            let response = DeviceListResponse {
                device_lists: if stale_first {
                    vec![stale, fresh]
                } else {
                    vec![fresh, stale]
                },
                lid_mappings: vec![wacore::usync::UsyncLidMapping {
                    phone_number: pn.user.clone(),
                    lid: lid.user.clone(),
                }],
            };
            let devices = client
                .try_process_group_device_list_response(
                    &response,
                    std::slice::from_ref(&pn),
                    client.device_topology.current(),
                )
                .await
                .unwrap()
                .expect("group reply applies");
            assert!(
                devices.contains(&pn.with_device(9)),
                "the fresh row publishes (stale_first={stale_first}): {devices:?}"
            );
            assert!(
                !devices.contains(&pn.with_device(8)) && !devices.contains(&lid.with_device(8)),
                "the stale row does not publish (stale_first={stale_first})"
            );
            let record = client.load_device_record_for_jid(&lid).await.unwrap();
            assert_eq!(record.timestamp, 300);
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn skipped_empty_signed_row_does_not_seed_running_type_for_unsigned_row() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let user = Jid::pn("12025550154");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let signed_for = |wire: Type| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            details.account_type = Some(wire);
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let established = DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(7, Some(1)),
                ],
                phash: None,
                key_index_bytes: Some(signed_for(Type::E2EE)),
            }],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&established, Freshness::Refresh)
            .await
            .unwrap();
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        client.flush_signal_cache_batch_safe().await.unwrap();

        // First row is signed NON_E2EE but carries no devices, so the
        // CachePreferred planner skips it. It must not seed the running
        // type for the unsigned primary-only row that follows.
        let duplicate = DeviceListResponse {
            device_lists: vec![
                wacore::usync::UserDeviceList {
                    user: user.clone(),
                    devices: Vec::new(),
                    phash: None,
                    key_index_bytes: Some(signed_for(Type::NON_E2EE)),
                },
                wacore::usync::UserDeviceList {
                    user: user.clone(),
                    devices: vec![wacore::usync::UsyncDevice::new(0, None)],
                    phash: None,
                    key_index_bytes: None,
                },
            ],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&duplicate, Freshness::CachePreferred)
            .await
            .unwrap();
        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::E2EE),
            "a skipped signed row must not become authoritative for a later unsigned row"
        );
        let record = client.load_device_record_for_jid(&user).await.unwrap();
        assert_eq!(record.devices.len(), 1);
        assert_eq!(record.devices[0].device_id(), 0);
        assert!(!has_session(&client, &session).await);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn alias_skipped_row_and_raw_empty_reset_keep_accepted_replacement() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let signed_for = |wire: Type, raw_id: u32| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(raw_id);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(1);
            details.valid_indexes = vec![1];
            details.account_type = Some(wire);
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let signed_row = |user: &Jid, wire: Type, raw_id: u32| wacore::usync::UserDeviceList {
            user: user.clone(),
            devices: vec![
                wacore::usync::UsyncDevice::new(0, None),
                wacore::usync::UsyncDevice::new(7, Some(1)),
            ],
            phash: None,
            key_index_bytes: Some(signed_for(wire, raw_id)),
        };
        let empty_signed_row =
            |user: &Jid, wire: Type, raw_id: u32| wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: Vec::new(),
                phash: None,
                key_index_bytes: Some(signed_for(wire, raw_id)),
            };
        let unsigned_row = |user: &Jid| wacore::usync::UserDeviceList {
            user: user.clone(),
            devices: vec![wacore::usync::UsyncDevice::new(0, None)],
            phash: None,
            key_index_bytes: None,
        };

        // Skipped empty signed rows naming one alias, accepted unsigned
        // rows naming the other. The accepted replacement must keep
        // the stored E2EE type it preserved.
        for skipped_is_pn in [true, false] {
            let client = create_test_client().await;
            let pn = Jid::pn("12025550155");
            let lid = Jid::lid("100000000000155");
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            crate::test_utils::seed_adv_primary(&client, &lid).await;
            let established = DeviceListResponse {
                device_lists: vec![signed_row(&pn, Type::E2EE, 1)],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&established, Freshness::Refresh)
                .await
                .unwrap();
            let session = seed_fresh_session(&client, &lid.with_device(7)).await;
            client.flush_signal_cache_batch_safe().await.unwrap();

            let (skipped_user, accepted_user) = if skipped_is_pn {
                (&pn, &lid)
            } else {
                (&lid, &pn)
            };
            let duplicate = DeviceListResponse {
                device_lists: vec![
                    empty_signed_row(skipped_user, Type::NON_E2EE, 1),
                    unsigned_row(accepted_user),
                ],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&duplicate, Freshness::CachePreferred)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::E2EE),
                "accepted alias replacement must keep E2EE when skipped_is_pn={skipped_is_pn}"
            );
            let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
            assert_eq!(record.devices.len(), 1);
            assert_eq!(record.devices[0].device_id(), 0);
            assert!(!has_session(&client, &session).await);
            client.signal_shutdown_sync();
        }

        // Raw-only empty reset after publication must not delete the
        // accepted replacement record from the same response.
        {
            let client = create_test_client().await;
            let user = Jid::pn("12025550156");
            crate::test_utils::seed_adv_primary(&client, &user).await;
            let established = DeviceListResponse {
                device_lists: vec![signed_row(&user, Type::E2EE, 1)],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&established, Freshness::Refresh)
                .await
                .unwrap();
            let duplicate = DeviceListResponse {
                device_lists: vec![empty_signed_row(&user, Type::E2EE, 2), unsigned_row(&user)],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&duplicate, Freshness::CachePreferred)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            let record = backend
                .get_devices(&user.user)
                .await
                .unwrap()
                .expect("the accepted replacement must survive the raw empty reset");
            assert_eq!(record.devices.len(), 1);
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(Type::E2EE)
            );
            client.signal_shutdown_sync();
        }
    }

    /// Notification twin of the usync divergence. The established
    /// row arrives through usync, then a cache-first guarded write
    /// of `[0, 7, 9]` fails before the backend commit.
    async fn establish_and_diverge_notification(
        client: &Client,
        user: &Jid,
        failing_write: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        use std::sync::atomic::Ordering;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        client
            .process_device_list_response(
                &divergent_usync_response(user, Type::E2EE, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        failing_write.store(true, Ordering::SeqCst);
        let guard = client.device_topology.lock_registry().await;
        let divergent = client
            .update_device_list_guarded_with_account_type(
                DeviceListRecord {
                    user: user.user.clone().into(),
                    devices: [
                        DeviceInfo::new(0, None),
                        DeviceInfo::new(7, Some(7)),
                        DeviceInfo::new(9, Some(9)),
                    ]
                    .into(),
                    timestamp: 2000,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
                &guard,
            )
            .await;
        assert!(divergent.is_err());
        drop(guard);
        failing_write.store(false, Ordering::SeqCst);
        let backend = client.persistence_manager.backend();
        assert_eq!(
            client
                .device_registry_cache
                .get(&user.user)
                .await
                .unwrap()
                .devices
                .len(),
            3,
            "cache published the divergent row"
        );
        assert_eq!(
            backend
                .get_devices(&user.user)
                .await
                .unwrap()
                .unwrap()
                .devices
                .len(),
            2,
            "backend still holds the established row"
        );
    }

    #[tokio::test]
    async fn unsigned_pn_reply_preserves_selected_lid_type() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        for (lid_row_type, pn_type) in [(Some(Type::E2EE), Type::HOSTED), (None, Type::E2EE)] {
            let client = create_test_client().await;
            let pn = Jid::pn("12025550164");
            let lid = Jid::lid("100000000000164");
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            crate::test_utils::seed_adv_primary(&client, &lid).await;
            let backend = client.persistence_manager.backend();
            let row = |user: &str| DeviceListRecord {
                user: user.into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
                timestamp: 100,
                phash: None,
                raw_id: Some(1),
            };
            backend
                .update_device_list_with_account_type(
                    row(&pn.user),
                    DeviceAccountTypeUpdate::Store(pn_type),
                )
                .await
                .unwrap();
            if let Some(lid_type) = lid_row_type {
                backend
                    .update_device_list_with_account_type(
                        row(&lid.user),
                        DeviceAccountTypeUpdate::Store(lid_type),
                    )
                    .await
                    .unwrap();
            }
            let unsigned_primary_only = DeviceListResponse {
                device_lists: vec![wacore::usync::UserDeviceList {
                    user: pn.clone(),
                    devices: vec![wacore::usync::UsyncDevice::new(0, None)],
                    phash: None,
                    key_index_bytes: None,
                }],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&unsigned_primary_only, Freshness::Refresh)
                .await
                .unwrap();
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(lid_row_type.unwrap_or(pn_type)),
                "the selected durable source type must survive an unsigned PN reply"
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn divergent_cache_only_companion_retires_on_usync_transition() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        for (incoming_wire, fanout_includes_9, expect_retired) in [
            (Type::HOSTED, true, true),
            (Type::HOSTED, false, true),
            (Type::E2EE, true, false),
        ] {
            let (probe, failing_write, _) =
                divergent_probe("update_device_lists_with_account_types", false);
            let (client, _transport) = divergent_client(probe).await;
            let user = Jid::pn("12025550157");
            let group = "120363000000000157@g.us";
            crate::test_utils::seed_adv_primary(&client, &user).await;
            establish_and_diverge_usync(&client, &user, &failing_write).await;
            let seed = seed_divergent_companions(&client, &user, group).await;

            let incoming_devices: &[u16] = if fanout_includes_9 {
                &[0, 7, 9]
            } else {
                &[0, 7]
            };
            client
                .process_device_list_response(
                    &divergent_usync_response(&user, incoming_wire, 1, incoming_devices),
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(incoming_wire)
            );
            assert_divergent_companions(
                &client,
                &seed,
                group,
                expect_retired,
                &format!("fanout_includes_9={fanout_includes_9}"),
            )
            .await;
            assert_divergent_roster(&client, &user, incoming_devices).await;
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn divergent_cache_only_companion_retires_on_notification() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        for (incoming_wire, fanout_device, expect_retired) in [
            (Type::HOSTED, 9u16, true),
            (Type::HOSTED, 7u16, true),
            (Type::E2EE, 9u16, false),
        ] {
            let (probe, failing_write, _) =
                divergent_probe("update_device_list_with_account_type", false);
            let (client, _transport) = divergent_client(probe).await;
            let user = Jid::pn("12025550158");
            let group = "120363000000000158@g.us";
            crate::test_utils::seed_adv_primary(&client, &user).await;
            establish_and_diverge_notification(&client, &user, &failing_write).await;
            let seed = seed_divergent_companions(&client, &user, group).await;

            let valid: &[u32] = if fanout_device == 9 { &[7, 9] } else { &[7] };
            let info = wacore::stanza::devices::KeyIndexInfo {
                timestamp: 2_000_000_000,
                signed_bytes: Some(signed_divergent_key_index(incoming_wire, 1, valid).into_vec()),
            };
            let elem = wacore::stanza::devices::DeviceElement {
                jid: user.with_device(fanout_device),
                key_index: Some(u32::from(fanout_device)),
                lid: None,
            };
            assert!(
                client
                    .patch_device_add(&user.user, &elem, Some(&info))
                    .await
            );
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(incoming_wire)
            );
            assert_divergent_companions(
                &client,
                &seed,
                group,
                expect_retired,
                &format!("fanout device {fanout_device}"),
            )
            .await;
            let expected_roster: &[u16] = if fanout_device == 9 {
                &[0, 7, 9]
            } else {
                &[0, 7]
            };
            assert_divergent_roster(&client, &user, expected_roster).await;
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn divergent_cleanup_failure_keeps_old_type_until_retry_on_usync() {
        use std::sync::atomic::Ordering;
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (probe, failing_write, failing_cleanup) =
            divergent_probe("update_device_lists_with_account_types", true);
        let (client, _transport) = divergent_client(probe).await;
        let user = Jid::pn("12025550160");
        let group = "120363000000000160@g.us";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        establish_and_diverge_usync(&client, &user, &failing_write).await;
        let seed = seed_divergent_companions(&client, &user, group).await;
        let backend = client.persistence_manager.backend();

        failing_cleanup.store(true, Ordering::SeqCst);
        let failed = client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::HOSTED, 1, &[0, 7, 9]),
                Freshness::Refresh,
            )
            .await;
        assert!(failed.is_err(), "the cleanup failure must surface");
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::E2EE),
            "the old type must remain as retry evidence"
        );
        assert_divergent_companions(&client, &seed, group, false, "cleanup failure").await;

        failing_cleanup.store(false, Ordering::SeqCst);
        client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::HOSTED, 1, &[0, 7, 9]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert_divergent_companions(&client, &seed, group, true, "retry").await;
        assert_divergent_roster(&client, &user, &[0, 7, 9]).await;
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn divergent_cleanup_failure_keeps_old_type_until_retry_on_notification() {
        use std::sync::atomic::Ordering;
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (probe, failing_write, failing_cleanup) =
            divergent_probe("update_device_list_with_account_type", true);
        let (client, _transport) = divergent_client(probe).await;
        let user = Jid::pn("12025550161");
        let group = "120363000000000161@g.us";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        establish_and_diverge_notification(&client, &user, &failing_write).await;
        let seed = seed_divergent_companions(&client, &user, group).await;
        let backend = client.persistence_manager.backend();

        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 2_000_000_000,
            signed_bytes: Some(signed_divergent_key_index(Type::HOSTED, 1, &[7, 9]).into_vec()),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: user.with_device(9),
            key_index: Some(9),
            lid: None,
        };
        failing_cleanup.store(true, Ordering::SeqCst);
        assert!(
            !client
                .patch_device_add(&user.user, &elem, Some(&info))
                .await
        );
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::E2EE),
            "the old type must remain as retry evidence"
        );
        assert_divergent_companions(&client, &seed, group, false, "cleanup failure").await;

        failing_cleanup.store(false, Ordering::SeqCst);
        assert!(
            client
                .patch_device_add(&user.user, &elem, Some(&info))
                .await
        );
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert_divergent_companions(&client, &seed, group, true, "retry").await;
        assert_divergent_roster(&client, &user, &[0, 7, 9]).await;
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn divergent_cache_only_companion_retires_on_usync_alias_transition() {
        use std::sync::atomic::Ordering;
        use waproto::whatsapp::ADVEncryptionType as Type;

        for transition_is_lid in [true, false] {
            let (probe, failing_write, _) =
                divergent_probe("update_device_lists_with_account_types", false);
            let (client, _transport) = divergent_client(probe).await;
            let pn = Jid::pn("12025550162");
            let lid = Jid::lid("100000000000162");
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            crate::test_utils::seed_adv_primary(&client, &lid).await;
            client
                .process_device_list_response(
                    &divergent_usync_response(&pn, Type::E2EE, 1, &[0, 7]),
                    Freshness::Refresh,
                )
                .await
                .unwrap();

            failing_write.store(true, Ordering::SeqCst);
            assert!(
                client
                    .process_device_list_response(
                        &divergent_usync_response(&pn, Type::E2EE, 1, &[0, 7, 9]),
                        Freshness::Refresh,
                    )
                    .await
                    .is_err()
            );
            failing_write.store(false, Ordering::SeqCst);
            let backend = client.persistence_manager.backend();
            let established_row = match backend.get_devices(&pn.user).await.unwrap() {
                Some(record) => Some(record),
                None => backend.get_devices(&lid.user).await.unwrap(),
            };
            assert_eq!(
                established_row.unwrap().devices.len(),
                2,
                "backend still holds the established row"
            );

            let mut sessions = Vec::new();
            for alias in [&pn, &lid] {
                for device in [9u16, 7] {
                    sessions.push(seed_fresh_session(&client, &alias.with_device(device)).await);
                }
            }
            client.flush_signal_cache_batch_safe().await.unwrap();

            let transition_user = if transition_is_lid { &lid } else { &pn };
            client
                .process_device_list_response(
                    &divergent_usync_response(transition_user, Type::HOSTED, 1, &[0, 7, 9]),
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            for session in &sessions {
                assert!(
                    !has_session(&client, session).await,
                    "every alias companion must retire (lid transition={transition_is_lid})"
                );
            }
            let pn_type = backend.get_device_account_type(&pn.user).await.unwrap();
            let lid_type = backend.get_device_account_type(&lid.user).await.unwrap();
            assert_eq!(
                pn_type.or(lid_type),
                Some(Type::HOSTED),
                "stored type must publish HOSTED on an alias: pn={pn_type:?} lid={lid_type:?}"
            );
            let durable = match backend.get_devices(&pn.user).await.unwrap() {
                Some(record) => record,
                None => backend
                    .get_devices(&lid.user)
                    .await
                    .unwrap()
                    .expect("durable record must exist on an alias"),
            };
            assert_eq!(
                durable
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0, 7, 9],
                "durable roster after the alias transition"
            );
            client.signal_shutdown_sync();
        }
    }

    fn signed_divergent_key_index(
        wire: waproto::whatsapp::ADVEncryptionType,
        raw_id: u32,
        valid_indexes: &[u32],
    ) -> crate::SignedKeyIndexBytes {
        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(raw_id);
        details.timestamp = Some(2_000_000_000);
        details.current_index = Some(1);
        details.valid_indexes = valid_indexes.to_vec();
        details.account_type = Some(wire);
        crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(&details))
    }

    fn divergent_usync_response(
        user: &Jid,
        wire: waproto::whatsapp::ADVEncryptionType,
        raw_id: u32,
        devices: &[u16],
    ) -> DeviceListResponse {
        let valid_indexes: Vec<u32> = devices
            .iter()
            .copied()
            .filter(|device| *device != 0)
            .map(u32::from)
            .collect();
        DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: devices
                    .iter()
                    .map(|&device| {
                        wacore::usync::UsyncDevice::new(
                            device,
                            (device != 0).then_some(u32::from(device)),
                        )
                    })
                    .collect(),
                phash: None,
                key_index_bytes: Some(signed_divergent_key_index(wire, raw_id, &valid_indexes)),
            }],
            lid_mappings: Vec::new(),
        }
    }

    fn divergent_probe(
        write_method: &'static str,
        with_cleanup_failure: bool,
    ) -> (
        crate::store::release::tests::ProbeBackend,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        let failing_write = Arc::new(AtomicBool::new(false));
        let failing_cleanup = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_before_method = Some((write_method, failing_write.clone()));
        if with_cleanup_failure {
            probe.fail_before_method_2 =
                Some(("delete_sender_key_device_rows", failing_cleanup.clone()));
        }
        (probe, failing_write, failing_cleanup)
    }

    async fn divergent_client(
        probe: crate::store::release::tests::ProbeBackend,
    ) -> (
        std::sync::Arc<Client>,
        std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        crate::test_utils::create_iq_test_client_with_backend(std::sync::Arc::new(probe)).await
    }

    /// Establish durable E2EE `[0, 7]` beside a stale cache row `[0, 7, 9]`.
    async fn establish_and_diverge_usync(
        client: &Client,
        user: &Jid,
        failing_write: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        use std::sync::atomic::Ordering;
        use waproto::whatsapp::ADVEncryptionType as Type;

        client
            .process_device_list_response(
                &divergent_usync_response(user, Type::E2EE, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        failing_write.store(true, Ordering::SeqCst);
        let failed = client
            .process_device_list_response(
                &divergent_usync_response(user, Type::E2EE, 1, &[0, 7, 9]),
                Freshness::Refresh,
            )
            .await;
        assert!(failed.is_err());
        failing_write.store(false, Ordering::SeqCst);
        let backend = client.persistence_manager.backend();
        let mut stale = backend.get_devices(&user.user).await.unwrap().unwrap();
        stale.devices = [0, 7, 9]
            .into_iter()
            .map(|device| DeviceInfo::new(device, (device != 0).then_some(u32::from(device))))
            .collect();
        client
            .device_registry_cache
            .raw_insert_for_tests(user.user.as_str().into(), std::sync::Arc::new(stale))
            .await;
        assert_eq!(
            client
                .device_registry_cache
                .get(&user.user)
                .await
                .unwrap()
                .devices
                .len(),
            3,
            "the cache contains the divergent row"
        );
        assert_eq!(
            backend
                .get_devices(&user.user)
                .await
                .unwrap()
                .unwrap()
                .devices
                .len(),
            2,
            "backend still holds the established row"
        );
    }

    struct DivergentSeed {
        session9: ProtocolAddress,
        session7: ProtocolAddress,
        companion9: String,
        companion7: String,
        primary: String,
    }

    async fn seed_divergent_companions(client: &Client, user: &Jid, group: &str) -> DivergentSeed {
        let seed = DivergentSeed {
            session9: seed_fresh_session(client, &user.with_device(9)).await,
            session7: seed_fresh_session(client, &user.with_device(7)).await,
            companion9: user.with_device(9).to_string(),
            companion7: user.with_device(7).to_string(),
            primary: user.to_string(),
        };
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[
                    (seed.primary.as_str(), true),
                    (seed.companion7.as_str(), true),
                    (seed.companion9.as_str(), true),
                ],
            )
            .await
            .unwrap();
        client.flush_signal_cache_batch_safe().await.unwrap();
        seed
    }

    async fn assert_divergent_companions(
        client: &Client,
        seed: &DivergentSeed,
        group: &str,
        retired: bool,
        context: &str,
    ) {
        assert_eq!(
            has_session(client, &seed.session9).await,
            !retired,
            "cache-only companion 9 session: {context}"
        );
        assert_eq!(
            has_session(client, &seed.session7).await,
            !retired,
            "companion 7 session: {context}"
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert_eq!(
            rows.iter()
                .any(|(jid, has_key)| jid == &seed.companion9 && *has_key),
            !retired,
            "cache-only companion 9 mark: {context}: {rows:?}"
        );
        assert_eq!(
            rows.iter()
                .any(|(jid, has_key)| jid == &seed.companion7 && *has_key),
            !retired,
            "companion 7 mark: {context}: {rows:?}"
        );
    }

    async fn assert_divergent_roster(client: &Client, user: &Jid, expected: &[u16]) {
        let backend = client.persistence_manager.backend();
        let durable = backend
            .get_devices(&user.user)
            .await
            .unwrap()
            .expect("durable record must exist");
        let durable_ids: Vec<u16> = durable
            .devices
            .iter()
            .map(|device| device.device_id())
            .collect();
        assert_eq!(durable_ids.as_slice(), expected, "durable roster");
        for device in &durable.devices {
            assert_eq!(
                device.key_index(),
                (device.device_id() != 0).then_some(u32::from(device.device_id())),
                "durable key index for device {}",
                device.device_id()
            );
        }
        let cached = client
            .device_registry_cache
            .get(&user.user)
            .await
            .expect("cache record must exist");
        let cached_ids: Vec<u16> = cached
            .devices
            .iter()
            .map(|device| device.device_id())
            .collect();
        assert_eq!(cached_ids.as_slice(), expected, "cached roster");
    }

    #[tokio::test]
    async fn divergent_raw_and_combined_transitions_skip_ordinary_removal_scan() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (probe, failing_write, _failing_cleanup) =
            divergent_probe("update_device_lists_with_account_types", false);
        let (client, _transport) = divergent_client(probe).await;
        let user = Jid::pn("12025550163");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        establish_and_diverge_usync(&client, &user, &failing_write).await;

        struct PlannerSummary {
            removals: Vec<u16>,
            resets: usize,
            reset_ids: Vec<u16>,
            retire_before_publish: bool,
            record_ids: Vec<u16>,
            record_raw_id: Option<u32>,
        }
        let plan_summary = |wire: Type, raw_id: u32| {
            let client = std::sync::Arc::clone(&client);
            let user = user.clone();
            async move {
                let response = divergent_usync_response(&user, wire, raw_id, &[0, 7]);
                let guard = client.device_topology.lock_registry().await;
                let maintenance = client.begin_signal_maintenance().await.unwrap();
                let plan = client
                    .plan_device_list_response_guarded(
                        &response,
                        DeviceListApplyMode::StrictRefresh,
                        &guard,
                        DeviceListIdentityContext::default(),
                        Some(&maintenance),
                        DeviceListPlanEvidence::default(),
                    )
                    .await
                    .unwrap();
                let reset = plan.pending_identity_resets.first();
                if let Some(reset) = reset
                    && let Some(position) = reset.record_position
                {
                    let replacement = reset
                        .replacement
                        .as_ref()
                        .expect("a written reset carries its replacement");
                    assert!(
                        crate::client::same_device_record(
                            replacement,
                            &plan.device_records[position]
                        ),
                        "retained cleanup must carry the exact signed replacement"
                    );
                }
                PlannerSummary {
                    removals: plan
                        .pending_removals
                        .iter()
                        .map(|(_, _, device_id, _)| *device_id)
                        .collect(),
                    resets: plan.pending_identity_resets.len(),
                    reset_ids: reset
                        .map(|reset| {
                            reset
                                .previous
                                .devices
                                .iter()
                                .map(|device| device.device_id())
                                .collect()
                        })
                        .unwrap_or_default(),
                    retire_before_publish: reset.is_some_and(|reset| reset.retire_before_publish),
                    record_ids: plan.device_records[0]
                        .devices
                        .iter()
                        .map(|device| device.device_id())
                        .collect(),
                    record_raw_id: plan.device_records[0].raw_id,
                }
            }
        };

        // Raw-only divergence. The full retirement owns cleanup, so
        // the ordinary removal scan must not also schedule device 9.
        let summary = plan_summary(Type::E2EE, 2).await;
        assert!(
            summary.removals.is_empty(),
            "raw-only reset must skip the ordinary removal scan: {:?}",
            summary.removals
        );
        assert_eq!(summary.resets, 1);
        assert!(!summary.retire_before_publish);
        assert!(
            summary.reset_ids.contains(&9),
            "the raw reset must still retire cache-only companion 9"
        );
        assert_eq!(summary.record_raw_id, Some(2));
        assert_eq!(summary.record_ids.as_slice(), [0, 7]);

        // Combined raw and type divergence. No ordinary removal may
        // run, including an accidental primary removal.
        let summary = plan_summary(Type::HOSTED, 2).await;
        assert!(
            summary.removals.is_empty(),
            "combined reset must skip the ordinary removal scan: {:?}",
            summary.removals
        );
        assert_eq!(summary.resets, 1);
        assert!(summary.retire_before_publish);
        assert!(
            summary.reset_ids.contains(&9),
            "the combined reset must retire cache-only companion 9"
        );

        // Type-only control. The surviving reset retires every
        // previous companion, dropped cache-only 9 included, so the
        // ordinary removal scan contributes nothing.
        let summary = plan_summary(Type::HOSTED, 1).await;
        assert!(
            summary.removals.is_empty(),
            "a surviving type reset owns all companion cleanup: {:?}",
            summary.removals
        );
        assert_eq!(summary.resets, 1);
        assert!(
            summary.reset_ids.contains(&9),
            "the type reset must retire cache-only companion 9"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn divergent_cached_revoked_index_retires_on_same_type_usync() {
        use std::sync::atomic::Ordering;
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (probe, failing_write, _) =
            divergent_probe("update_device_lists_with_account_types", false);
        let (client, _transport) = divergent_client(probe).await;
        let user = Jid::pn("12025550167");
        let group = "120363000000000167@g.us";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let signed_custom = |wire: Type, current: u32, valid: &[u32]| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(current);
            details.valid_indexes = valid.to_vec();
            details.account_type = Some(wire);
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let response_with = |devices: Vec<wacore::usync::UsyncDevice>,
                             signed: crate::SignedKeyIndexBytes| {
            DeviceListResponse {
                device_lists: vec![wacore::usync::UserDeviceList {
                    user: user.clone(),
                    devices,
                    phash: None,
                    key_index_bytes: Some(signed),
                }],
                lid_mappings: Vec::new(),
            }
        };
        let dev = |id: u16, key: Option<u32>| wacore::usync::UsyncDevice::new(id, key);

        client
            .process_device_list_response(
                &response_with(
                    vec![dev(0, None), dev(7, Some(1))],
                    signed_custom(Type::E2EE, 1, &[1]),
                ),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        let session7 = seed_fresh_session(&client, &user.with_device(7)).await;
        let companion7 = user.with_device(7).to_string();
        let primary = user.to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[(primary.as_str(), true), (companion7.as_str(), true)],
            )
            .await
            .unwrap();
        client.flush_signal_cache_batch_safe().await.unwrap();

        failing_write.store(true, Ordering::SeqCst);
        assert!(
            client
                .process_device_list_response(
                    &response_with(
                        vec![dev(0, None), dev(7, Some(2)), dev(9, Some(2))],
                        signed_custom(Type::E2EE, 2, &[1, 2]),
                    ),
                    Freshness::Refresh,
                )
                .await
                .is_err()
        );
        failing_write.store(false, Ordering::SeqCst);
        let backend = client.persistence_manager.backend();
        let mut stale = backend.get_devices(&user.user).await.unwrap().unwrap();
        stale.devices = [
            DeviceInfo::new(0, None),
            DeviceInfo::new(7, Some(2)),
            DeviceInfo::new(9, Some(2)),
        ]
        .into();
        client
            .device_registry_cache
            .raw_insert_for_tests(user.user.as_str().into(), std::sync::Arc::new(stale))
            .await;
        let cached = client.device_registry_cache.get(&user.user).await.unwrap();
        assert_eq!(
            cached
                .devices
                .iter()
                .find(|device| device.device_id() == 7)
                .unwrap()
                .key_index(),
            Some(2),
            "setup: cache holds the unpublished index"
        );

        client
            .process_device_list_response(
                &response_with(
                    vec![dev(0, None), dev(7, None)],
                    signed_custom(Type::E2EE, 2, &[1]),
                ),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::E2EE)
        );
        assert!(
            !has_session(&client, &session7).await,
            "the revoked cached index must retire the companion session"
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(
            !rows
                .iter()
                .any(|(jid, has_key)| jid == &companion7 && *has_key),
            "the revoked cached index must retire the sender mark: {rows:?}"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn divergent_cleanup_failure_then_cache_eviction_retries_on_usync() {
        use std::sync::atomic::Ordering;
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (probe, failing_write, failing_cleanup) =
            divergent_probe("update_device_lists_with_account_types", true);
        let (client, _transport) = divergent_client(probe).await;
        let user = Jid::pn("12025550170");
        let group = "120363000000000170@g.us";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        establish_and_diverge_usync(&client, &user, &failing_write).await;
        let seed = seed_divergent_companions(&client, &user, group).await;
        let backend = client.persistence_manager.backend();

        failing_cleanup.store(true, Ordering::SeqCst);
        assert!(
            client
                .process_device_list_response(
                    &divergent_usync_response(&user, Type::HOSTED, 1, &[0, 7, 9]),
                    Freshness::Refresh,
                )
                .await
                .is_err()
        );
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::E2EE)
        );

        // Evict the divergent cache entry, as expiry would. The retry
        // must still retire cache-only companion 9.
        let guard = client.device_topology.lock_registry().await;
        client
            .device_registry_cache
            .invalidate(&guard, &user.user)
            .await;
        drop(guard);
        assert!(client.device_registry_cache.get(&user.user).await.is_none());

        failing_cleanup.store(false, Ordering::SeqCst);
        client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::HOSTED, 1, &[0, 7, 9]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert_divergent_companions(&client, &seed, group, true, "cold retry").await;
        assert_divergent_roster(&client, &user, &[0, 7, 9]).await;
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn alias_companion_outside_canonical_record_retires_on_add() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = Jid::pn("12025550168");
        let lid = Jid::lid("100000000000168");
        let group = "120363000000000168@g.us";
        client
            .add_lid_pn_mapping(
                &lid.user,
                &pn.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        crate::test_utils::seed_adv_primary(&client, &lid).await;
        let backend = client.persistence_manager.backend();
        let row = |user: &str, companion: u16| DeviceListRecord {
            user: user.into(),
            devices: [
                DeviceInfo::new(0, None),
                DeviceInfo::new(companion, Some(u32::from(companion))),
            ]
            .into(),
            timestamp: 100,
            phash: None,
            raw_id: Some(1),
        };
        backend
            .update_device_list_with_account_type(
                row(&lid.user, 7),
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        backend
            .update_device_list_with_account_type(
                row(&pn.user, 8),
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        let session_lid7 = seed_fresh_session(&client, &lid.with_device(7)).await;
        let session_pn8 = seed_fresh_session(&client, &pn.with_device(8)).await;
        let lid7 = lid.with_device(7).to_string();
        let pn8 = pn.with_device(8).to_string();
        let primary = lid.to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[
                    (primary.as_str(), true),
                    (lid7.as_str(), true),
                    (pn8.as_str(), true),
                ],
            )
            .await
            .unwrap();
        client.flush_signal_cache_batch_safe().await.unwrap();

        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 2_000_000_000,
            signed_bytes: Some(signed_divergent_key_index(Type::HOSTED, 1, &[7]).into_vec()),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: lid.with_device(7),
            key_index: Some(7),
            lid: None,
        };
        assert!(client.patch_device_add(&lid.user, &elem, Some(&info)).await);
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert!(
            !has_session(&client, &session_lid7).await,
            "canonical companion 7 must retire"
        );
        assert!(
            !has_session(&client, &session_pn8).await,
            "other-alias companion 8 must retire"
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        for companion in [&lid7, &pn8] {
            assert!(
                !rows
                    .iter()
                    .any(|(jid, has_key)| jid == companion && *has_key),
                "mark for {companion} must retire: {rows:?}"
            );
        }
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn divergent_cached_revoked_index_clears_mark_on_add() {
        use std::sync::atomic::Ordering;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (probe, failing_write, _) =
            divergent_probe("update_device_list_with_account_type", false);
        let (client, _transport) = divergent_client(probe).await;
        let user = Jid::pn("12025550169");
        let group = "120363000000000169@g.us";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let signed_custom = |wire: Type, current: u32, valid: &[u32]| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(2000);
            details.current_index = Some(current);
            details.valid_indexes = valid.to_vec();
            details.account_type = Some(wire);
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let established = DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(7, Some(1)),
                ],
                phash: None,
                key_index_bytes: Some(signed_custom(Type::E2EE, 1, &[1])),
            }],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&established, Freshness::Refresh)
            .await
            .unwrap();
        let companion7 = user.with_device(7).to_string();
        let primary = user.to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[(primary.as_str(), true), (companion7.as_str(), true)],
            )
            .await
            .unwrap();
        client.flush_signal_cache_batch_safe().await.unwrap();

        failing_write.store(true, Ordering::SeqCst);
        let guard = client.device_topology.lock_registry().await;
        let divergent = client
            .update_device_list_guarded_with_account_type(
                DeviceListRecord {
                    user: user.user.clone().into(),
                    devices: [
                        DeviceInfo::new(0, None),
                        DeviceInfo::new(7, Some(2)),
                        DeviceInfo::new(9, Some(2)),
                    ]
                    .into(),
                    timestamp: 2000,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
                &guard,
            )
            .await;
        assert!(divergent.is_err());
        drop(guard);
        failing_write.store(false, Ordering::SeqCst);

        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 2000,
            signed_bytes: Some(signed_custom(Type::E2EE, 2, &[1]).into_vec()),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: user.with_device(7),
            key_index: Some(1),
            lid: None,
        };
        assert!(
            client
                .patch_device_add(&user.user, &elem, Some(&info))
                .await
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(
            !rows
                .iter()
                .any(|(jid, has_key)| jid == &companion7 && *has_key),
            "the revoked cached index must clear the sender mark: {rows:?}"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn type_only_staging_retains_previous_index() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let user = Jid::pn("12025550171");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::E2EE, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        let session = seed_fresh_session(&client, &user.with_device(7)).await;
        client.flush_signal_cache_batch_safe().await.unwrap();

        // Device 7 arrives without a key-index attribute. Its signed
        // details still list the previously stored index as valid, so
        // staging must project with the previous record exactly like
        // final planning does for a type-only change.
        let mut details = waproto::whatsapp::ADVKeyIndexList::default();
        details.raw_id = Some(1);
        details.timestamp = Some(1_700_000_000);
        details.current_index = Some(1);
        details.valid_indexes = vec![1];
        details.account_type = Some(Type::HOSTED);
        let signed = crate::test_utils::sign_adv_key_index(
            waproto::codec::adv_key_index_list_to_vec(&details),
        );
        // The established row stores index 1 for device 7 through the
        // divergent helper's different convention, so rebuild the
        // stored record explicitly at index 1 first.
        let backend = client.persistence_manager.backend();
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        backend
            .update_device_list(DeviceListRecord {
                user: user.user.clone().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                timestamp: 100,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        let response = DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![wacore::usync::UsyncDevice::new(7, None)],
                phash: None,
                key_index_bytes: Some(signed),
            }],
            lid_mappings: vec![wacore::usync::UsyncLidMapping {
                phone_number: user.user.clone(),
                lid: "100000000000171".into(),
            }],
        };
        let fetched = client
            .process_device_list_response(&response, Freshness::Refresh)
            .await
            .expect("type-only staging must retain the previous index");
        assert!(fetched.iter().any(|jid| jid.device == 7), "{fetched:?}");
        assert_eq!(
            backend
                .get_device_account_type("100000000000171")
                .await
                .unwrap(),
            Some(Type::HOSTED)
        );
        assert!(
            !has_session(&client, &session).await,
            "the type change must retire the companion"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn warm_lid_cache_recovers_durable_pn_source_on_usync() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = Jid::pn("12025550182");
        let lid = Jid::lid("100000000000182");
        client
            .add_lid_pn_mapping(
                &lid.user,
                &pn.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        crate::test_utils::seed_adv_primary(&client, &lid).await;
        let backend = client.persistence_manager.backend();
        let devices: [DeviceInfo; 2] = [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))];
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.user.clone().into(),
                    devices: devices.into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        client
            .device_registry_cache
            .raw_insert_for_tests(
                lid.user.clone().into(),
                std::sync::Arc::new(DeviceListRecord {
                    user: lid.user.clone().into(),
                    devices: devices.into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                }),
            )
            .await;
        let session7 = seed_fresh_session(&client, &lid.with_device(7)).await;
        client.flush_signal_cache_batch_safe().await.unwrap();

        client
            .process_device_list_response(
                &divergent_usync_response(&lid, Type::HOSTED, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        assert!(
            backend.get_devices(&pn.user).await.unwrap().is_none(),
            "the durable PN source must finish its move to LID"
        );
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert!(
            !has_session(&client, &session7).await,
            "the type change must retire companion 7"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn unsigned_reply_clears_unknown_selected_lid_type() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let pn = Jid::pn("12025550183");
        let lid = Jid::lid("100000000000183");
        client
            .add_lid_pn_mapping(
                &lid.user,
                &pn.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        crate::test_utils::seed_adv_primary(&client, &lid).await;
        let backend = client.persistence_manager.backend();
        let row = |user: &str| DeviceListRecord {
            user: user.into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
            timestamp: 100,
            phash: None,
            raw_id: Some(1),
        };
        // Selected durable source: the LID row, carrying no type. The
        // leftover PN row carries HOSTED and must not be copied over.
        backend.update_device_list(row(&lid.user)).await.unwrap();
        backend
            .update_device_list_with_account_type(
                row(&pn.user),
                wacore::store::traits::DeviceAccountTypeUpdate::Store(Type::HOSTED),
            )
            .await
            .unwrap();
        let unsigned_primary_only = DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: pn.clone(),
                devices: vec![wacore::usync::UsyncDevice::new(0, None)],
                phash: None,
                key_index_bytes: None,
            }],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&unsigned_primary_only, Freshness::Refresh)
            .await
            .unwrap();
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            None,
            "an unknown selected type must stay unknown"
        );
        assert!(backend.get_devices(&pn.user).await.unwrap().is_none());
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn duplicate_type_switch_never_prunes_other_users_revoked_removal() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let user_a = Jid::pn("12025550187");
        let user_b = Jid::pn("12025550188");
        let user_c = Jid::pn("12025550189");
        crate::test_utils::seed_adv_primary(&client, &user_c).await;
        let group = "120363000000000187@g.us";
        crate::test_utils::seed_adv_primary(&client, &user_a).await;
        crate::test_utils::seed_adv_primary(&client, &user_b).await;
        client
            .process_device_list_response(
                &divergent_usync_response(&user_a, Type::E2EE, 1, &[0, 7, 9]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        let signed_custom = |current: u32, valid: &[u32]| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(current);
            details.valid_indexes = valid.to_vec();
            details.account_type = Some(Type::E2EE);
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let b_row =
            |key_index: u32, signed: crate::SignedKeyIndexBytes| wacore::usync::UserDeviceList {
                user: user_b.clone(),
                devices: vec![
                    wacore::usync::UsyncDevice::new(0, None),
                    wacore::usync::UsyncDevice::new(7, Some(key_index)),
                ],
                phash: None,
                key_index_bytes: Some(signed),
            };
        client
            .process_device_list_response(
                &DeviceListResponse {
                    device_lists: vec![b_row(1, signed_custom(1, &[1]))],
                    lid_mappings: Vec::new(),
                },
                Freshness::Refresh,
            )
            .await
            .unwrap();
        let session_a7 = seed_fresh_session(&client, &user_a.with_device(7)).await;
        let session_a9 = seed_fresh_session(&client, &user_a.with_device(9)).await;
        let session_b7 = seed_fresh_session(&client, &user_b.with_device(7)).await;
        let companion_a7 = user_a.with_device(7).to_string();
        let companion_a9 = user_a.with_device(9).to_string();
        let companion_b7 = user_b.with_device(7).to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[
                    (user_a.to_string().as_str(), true),
                    (companion_a7.as_str(), true),
                    (companion_a9.as_str(), true),
                    (user_b.to_string().as_str(), true),
                    (companion_b7.as_str(), true),
                ],
            )
            .await
            .unwrap();
        client.flush_signal_cache_batch_safe().await.unwrap();

        // An unrelated skipped empty row comes first. It shifts
        // response indices relative to accepted-record indices, which
        // must not corrupt source-row ownership of removals.
        let response = DeviceListResponse {
            device_lists: vec![
                divergent_usync_response(&user_c, Type::E2EE, 1, &[])
                    .device_lists
                    .into_iter()
                    .next()
                    .unwrap(),
                divergent_usync_response(&user_a, Type::HOSTED, 1, &[0, 7])
                    .device_lists
                    .into_iter()
                    .next()
                    .unwrap(),
                divergent_usync_response(&user_a, Type::HOSTED, 1, &[0, 7])
                    .device_lists
                    .into_iter()
                    .next()
                    .unwrap(),
                b_row(2, signed_custom(2, &[2])),
            ],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&response, Freshness::CachePreferred)
            .await
            .unwrap();

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(&user_a.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert_eq!(
            backend.get_device_account_type(&user_b.user).await.unwrap(),
            Some(Type::E2EE)
        );
        assert!(!has_session(&client, &session_a7).await, "A7 retires");
        assert!(!has_session(&client, &session_a9).await, "A9 retires");
        assert!(
            !has_session(&client, &session_b7).await,
            "B7 revoked index must retire despite A duplicates"
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        for companion in [&companion_a7, &companion_a9, &companion_b7] {
            assert!(
                !rows
                    .iter()
                    .any(|(jid, has_key)| jid == companion && *has_key),
                "mark for {companion} must retire: {rows:?}"
            );
        }
        let record_a = backend.get_devices(&user_a.user).await.unwrap().unwrap();
        assert_eq!(
            record_a
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>()
                .as_slice(),
            [0, 7]
        );
        let record_b = backend.get_devices(&user_b.user).await.unwrap().unwrap();
        assert_eq!(
            record_b
                .devices
                .iter()
                .find(|device| device.device_id() == 7)
                .unwrap()
                .key_index(),
            Some(2),
            "B7 stays in the roster at its new index"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn group_duplicate_rows_follow_final_type() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let user = Jid::pn("12025550184");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::E2EE, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await
            .unwrap();

        for (label, rows, expected_resets, expected_removals) in [
            (
                "hosted then e2ee",
                [(Type::HOSTED, &[0u16, 7][..]), (Type::E2EE, &[0, 7][..])],
                0usize,
                Vec::<u16>::new(),
            ),
            (
                "e2ee then hosted",
                [(Type::E2EE, &[0u16, 7][..]), (Type::HOSTED, &[0, 7][..])],
                1,
                Vec::<u16>::new(),
            ),
            (
                "hosted twice",
                [(Type::HOSTED, &[0u16, 7][..]), (Type::HOSTED, &[0, 7][..])],
                1,
                Vec::<u16>::new(),
            ),
            (
                "same type dropped then retained",
                [(Type::E2EE, &[0u16][..]), (Type::E2EE, &[0, 7][..])],
                0,
                Vec::new(),
            ),
        ] {
            let response = DeviceListResponse {
                device_lists: rows
                    .iter()
                    .map(|(wire, devices)| {
                        divergent_usync_response(&user, *wire, 1, devices)
                            .device_lists
                            .into_iter()
                            .next()
                            .unwrap()
                    })
                    .collect(),
                lid_mappings: Vec::new(),
            };
            let guard = client.device_topology.lock_registry().await;
            let maintenance = client.begin_signal_maintenance().await.unwrap();
            let plan = client
                .plan_device_list_response_guarded(
                    &response,
                    DeviceListApplyMode::GroupRefresh,
                    &guard,
                    DeviceListIdentityContext::default(),
                    Some(&maintenance),
                    DeviceListPlanEvidence::default(),
                )
                .await
                .unwrap();
            assert_eq!(
                plan.pending_identity_resets
                    .iter()
                    .filter(|reset| reset.retire_before_publish)
                    .count(),
                expected_resets,
                "{label}: group planning must schedule by final type"
            );
            let removal_devices: Vec<u16> = plan
                .pending_removals
                .iter()
                .map(|(_, _, device_id, _)| *device_id)
                .collect();
            assert_eq!(
                removal_devices, expected_removals,
                "{label}: group planning must prune superseded removals"
            );
        }
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn duplicate_cancellation_never_suppresses_other_users_removal() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let user_a = Jid::pn("12025550185");
        let user_b = Jid::pn("12025550186");
        let group = "120363000000000185@g.us";
        for user in [&user_a, &user_b] {
            crate::test_utils::seed_adv_primary(&client, user).await;
            client
                .process_device_list_response(
                    &divergent_usync_response(user, Type::E2EE, 1, &[0, 7]),
                    Freshness::Refresh,
                )
                .await
                .unwrap();
        }
        let session_a = seed_fresh_session(&client, &user_a.with_device(7)).await;
        let session_b = seed_fresh_session(&client, &user_b.with_device(7)).await;
        let companion_a = user_a.with_device(7).to_string();
        let companion_b = user_b.with_device(7).to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[
                    (user_a.to_string().as_str(), true),
                    (companion_a.as_str(), true),
                    (user_b.to_string().as_str(), true),
                    (companion_b.as_str(), true),
                ],
            )
            .await
            .unwrap();
        client.flush_signal_cache_batch_safe().await.unwrap();

        let unsigned_primary = |user: &Jid| wacore::usync::UserDeviceList {
            user: user.clone(),
            devices: vec![wacore::usync::UsyncDevice::new(0, None)],
            phash: None,
            key_index_bytes: None,
        };
        let response = DeviceListResponse {
            device_lists: vec![
                divergent_usync_response(&user_a, Type::HOSTED, 1, &[0, 7])
                    .device_lists
                    .into_iter()
                    .next()
                    .unwrap(),
                unsigned_primary(&user_a),
                unsigned_primary(&user_b),
            ],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&response, Freshness::Refresh)
            .await
            .unwrap();

        assert!(
            !has_session(&client, &session_a).await,
            "user A companion 7 must retire with its collapsed roster"
        );
        assert!(
            !has_session(&client, &session_b).await,
            "user B companion 7 must retire with its collapsed roster"
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        for companion in [&companion_a, &companion_b] {
            assert!(
                !rows
                    .iter()
                    .any(|(jid, has_key)| jid == companion && *has_key),
                "mark for {companion} must retire: {rows:?}"
            );
        }
        let backend = client.persistence_manager.backend();
        for user in [&user_a, &user_b] {
            let record = backend.get_devices(&user.user).await.unwrap().unwrap();
            assert_eq!(
                record
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0],
                "final roster for {user}"
            );
        }
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn duplicate_canonical_rows_retire_only_for_final_type() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let run = |order: &[Type]| order.to_vec();
        for (label, rows, expect_retired, expect_type) in [
            (
                "hosted then e2ee",
                run(&[Type::HOSTED, Type::E2EE]),
                false,
                Type::E2EE,
            ),
            (
                "e2ee then hosted",
                run(&[Type::E2EE, Type::HOSTED]),
                true,
                Type::HOSTED,
            ),
        ] {
            let client = create_test_client().await;
            let user = Jid::pn("12025550172");
            let group = "120363000000000172@g.us";
            crate::test_utils::seed_adv_primary(&client, &user).await;
            client
                .process_device_list_response(
                    &divergent_usync_response(&user, Type::E2EE, 1, &[0, 7]),
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            let seed = seed_divergent_companions(&client, &user, group).await;

            let response = DeviceListResponse {
                device_lists: rows
                    .iter()
                    .map(|wire| {
                        divergent_usync_response(&user, *wire, 1, &[0, 7])
                            .device_lists
                            .into_iter()
                            .next()
                            .unwrap()
                    })
                    .collect(),
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&response, Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(expect_type),
                "{label}: final row type must publish"
            );
            assert_divergent_companions(&client, &seed, group, expect_retired, label).await;
            client.signal_shutdown_sync();
        }

        // Alias rows for one account follow the same final-row rule.
        {
            let client = create_test_client().await;
            let pn = Jid::pn("12025550173");
            let lid = Jid::lid("100000000000173");
            let group = "120363000000000173@g.us";
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
            crate::test_utils::seed_adv_primary(&client, &pn).await;
            crate::test_utils::seed_adv_primary(&client, &lid).await;
            client
                .process_device_list_response(
                    &divergent_usync_response(&pn, Type::E2EE, 1, &[0, 7]),
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            let seed_pn = seed_divergent_companions(&client, &pn, group).await;
            let response = DeviceListResponse {
                device_lists: vec![
                    divergent_usync_response(&pn, Type::HOSTED, 1, &[0, 7])
                        .device_lists
                        .into_iter()
                        .next()
                        .unwrap(),
                    divergent_usync_response(&lid, Type::E2EE, 1, &[0, 7])
                        .device_lists
                        .into_iter()
                        .next()
                        .unwrap(),
                ],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&response, Freshness::Refresh)
                .await
                .unwrap();
            let backend = client.persistence_manager.backend();
            let stored = backend
                .get_device_account_type(&pn.user)
                .await
                .unwrap()
                .or(backend.get_device_account_type(&lid.user).await.unwrap());
            assert_eq!(stored, Some(Type::E2EE), "alias final row must publish");
            assert_divergent_companions(&client, &seed_pn, group, false, "alias rows").await;
            client.signal_shutdown_sync();
        }

        // A skipped empty signed row must not retire companions when
        // the accepted final row keeps the stored type.
        {
            let client = create_test_client().await;
            let user = Jid::pn("12025550174");
            let group = "120363000000000174@g.us";
            crate::test_utils::seed_adv_primary(&client, &user).await;
            client
                .process_device_list_response(
                    &divergent_usync_response(&user, Type::E2EE, 1, &[0, 7]),
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            let seed = seed_divergent_companions(&client, &user, group).await;
            let response = DeviceListResponse {
                device_lists: vec![
                    divergent_usync_response(&user, Type::HOSTED, 1, &[])
                        .device_lists
                        .into_iter()
                        .next()
                        .unwrap(),
                    divergent_usync_response(&user, Type::E2EE, 1, &[0, 7])
                        .device_lists
                        .into_iter()
                        .next()
                        .unwrap(),
                ],
                lid_mappings: Vec::new(),
            };
            client
                .process_device_list_response(&response, Freshness::CachePreferred)
                .await
                .unwrap();
            assert_divergent_companions(&client, &seed, group, false, "skipped empty row").await;
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn empty_type_reset_delete_failure_surfaces() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing = std::sync::Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("delete_devices", failing.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(std::sync::Arc::new(probe)).await;
        let user = Jid::pn("12025550175");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::E2EE, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        let backend = client.persistence_manager.backend();

        failing.store(true, Ordering::SeqCst);
        let failed = client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::HOSTED, 1, &[]),
                Freshness::CachePreferred,
            )
            .await;
        assert!(
            failed.is_err(),
            "an empty type reset whose delete fails must surface the error"
        );
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::E2EE),
            "the old type remains as retry evidence"
        );
        assert!(
            backend.get_devices(&user.user).await.unwrap().is_some(),
            "the old roster remains after a failed delete"
        );
        client.signal_shutdown_sync();
    }

    fn unknown_device_wire_response(
        user: &Jid,
        wire: waproto::whatsapp::ADVEncryptionType,
        devices: &[u16],
    ) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;

        let mut device_nodes = vec![NodeBuilder::new("device").attr("id", "0").build()];
        let mut valid_indexes = Vec::new();
        for device in devices.iter().copied().filter(|device| *device != 0) {
            device_nodes.push(
                NodeBuilder::new("device")
                    .attr("id", device.to_string())
                    .attr("key-index", device.to_string())
                    .build(),
            );
            valid_indexes.push(u32::from(device));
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
                                    .children(device_nodes)
                                    .build(),
                                NodeBuilder::new("key-index-list")
                                    .attr("ts", "1700000000")
                                    .bytes(
                                        signed_divergent_key_index(wire, 1, &valid_indexes)
                                            .into_vec(),
                                    )
                                    .build(),
                            ])
                            .build()])
                        .build()])
                    .build()])
                .build()])
            .build()
    }

    async fn seed_prior_e2ee_unknown_device(
        client: &Client,
        user: &Jid,
        group: &str,
    ) -> ProtocolAddress {
        use waproto::whatsapp::ADVEncryptionType as Type;

        crate::test_utils::seed_adv_primary(client, user).await;
        client
            .process_device_list_response(
                &divergent_usync_response(user, Type::E2EE, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        let session7 = seed_fresh_session(client, &user.with_device(7)).await;
        let companion7 = user.with_device(7).to_string();
        let primary = user.to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[(primary.as_str(), true), (companion7.as_str(), true)],
            )
            .await
            .unwrap();
        client.flush_signal_cache_batch_safe().await.unwrap();
        session7
    }

    async fn assert_prior_e2ee_intact(
        client: &Client,
        user: &Jid,
        group: &str,
        session7: &ProtocolAddress,
    ) {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::E2EE),
            "prior type must survive"
        );
        let record = backend
            .get_devices(&user.user)
            .await
            .unwrap()
            .expect("prior record must survive");
        assert_eq!(
            record
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>()
                .as_slice(),
            [0, 7]
        );
        assert!(
            has_session(client, session7).await,
            "prior session survives"
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        let companion7 = user.with_device(7).to_string();
        assert!(
            rows.iter()
                .any(|(jid, has_key)| jid == &companion7 && *has_key),
            "prior sender mark survives: {rows:?}"
        );
    }

    #[tokio::test]
    async fn offline_unknown_device_hosted_reply_retires_prior_companions() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (client, transport) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user = Jid::pn("12025550176");
        let group = "120363000000000176@g.us";
        let session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush_client = client.clone();
        let flush = tokio::spawn(async move { flush_client.flush_pending_device_sync().await });
        let sent = decode_sent_iq(&transport, 0).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        answer_iq(
            &client,
            &id,
            &unknown_device_wire_response(&user, Type::HOSTED, &[0, 7, 9]),
        )
        .await;
        flush.await.unwrap();

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        assert!(
            !has_session(&client, &session7).await,
            "prior companion session must retire"
        );
        let companion7 = user.with_device(7).to_string();
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(
            !rows
                .iter()
                .any(|(jid, has_key)| jid == &companion7 && *has_key),
            "prior companion mark must retire: {rows:?}"
        );
        let record = backend.get_devices(&user.user).await.unwrap().unwrap();
        assert_eq!(
            record
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>()
                .as_slice(),
            [0, 7, 9]
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn offline_unknown_device_failure_keeps_prior_evidence() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user = Jid::pn("12025550177");
        let group = "120363000000000177@g.us";
        let session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush_client = client.clone();
        let flush = tokio::spawn(async move { flush_client.flush_pending_device_sync().await });
        let sent = decode_sent_iq(&transport, 0).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let error = NodeBuilder::new("iq")
            .attr("id", id.as_str())
            .attr("type", "error")
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "synthetic failure")
                .build()])
            .build();
        answer_iq(&client, &id, &error).await;
        flush.await.unwrap();

        assert_prior_e2ee_intact(&client, &user, group, &session7).await;
        assert_eq!(client.pending_device_sync.len(), 1);
        assert!(
            client.pending_device_sync.contains_for_test(&user),
            "a failed flush re-enqueues the user"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn offline_unknown_device_omission_keeps_prior_evidence() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user = Jid::pn("12025550178");
        let group = "120363000000000178@g.us";
        let session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush_client = client.clone();
        let flush = tokio::spawn(async move { flush_client.flush_pending_device_sync().await });
        let sent = decode_sent_iq(&transport, 0).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let omission = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list").build()])
                .build()])
            .build();
        answer_iq(&client, &id, &omission).await;
        flush.await.unwrap();

        assert_prior_e2ee_intact(&client, &user, group, &session7).await;
        assert_eq!(client.pending_device_sync.len(), 1);
        assert!(client.pending_device_sync.contains_for_test(&user));
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn offline_unknown_device_without_prior_fetches_normally() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (client, transport) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user = Jid::pn("12025550179");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;

        let flush_client = client.clone();
        let flush = tokio::spawn(async move { flush_client.flush_pending_device_sync().await });
        let sent = decode_sent_iq(&transport, 0).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        answer_iq(
            &client,
            &id,
            &unknown_device_wire_response(&user, Type::HOSTED, &[0, 7]),
        )
        .await;
        flush.await.unwrap();

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        let record = backend.get_devices(&user.user).await.unwrap().unwrap();
        assert_eq!(
            record
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>()
                .as_slice(),
            [0, 7]
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn online_unknown_device_hosted_reply_retires_prior_companions() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (client, transport) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user = Jid::pn("12025550180");
        let group = "120363000000000180@g.us";
        let session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;

        client
            .schedule_unknown_device_sync(user.clone(), false)
            .await;
        let sent = decode_sent_iq(&transport, 0).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        answer_iq(
            &client,
            &id,
            &unknown_device_wire_response(&user, Type::HOSTED, &[0, 7, 9]),
        )
        .await;

        let backend = client.persistence_manager.backend();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if backend.get_device_account_type(&user.user).await.unwrap() == Some(Type::HOSTED)
                {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the spawned online refresh must publish");
        assert!(
            !has_session(&client, &session7).await,
            "prior companion session must retire"
        );
        let companion7 = user.with_device(7).to_string();
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        assert!(
            !rows
                .iter()
                .any(|(jid, has_key)| jid == &companion7 && *has_key),
            "prior companion mark must retire: {rows:?}"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn online_unknown_device_failure_keeps_prior_evidence() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let user = Jid::pn("12025550181");
        let group = "120363000000000181@g.us";
        let session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;

        client
            .schedule_unknown_device_sync(user.clone(), false)
            .await;
        let sent = decode_sent_iq(&transport, 0).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let error = NodeBuilder::new("iq")
            .attr("id", id.as_str())
            .attr("type", "error")
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "synthetic failure")
                .build()])
            .build();
        answer_iq(&client, &id, &error).await;

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while client.pending_device_sync.len() != 0 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the spawned online refresh must finish and release dedup");
        assert_prior_e2ee_intact(&client, &user, group, &session7).await;
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn same_type_duplicate_superseded_removal_survives() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let user = Jid::pn("12025550190");
        let group = "120363000000000190@g.us";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::E2EE, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        let seed = seed_divergent_companions(&client, &user, group).await;

        let response = DeviceListResponse {
            device_lists: vec![
                divergent_usync_response(&user, Type::E2EE, 1, &[0])
                    .device_lists
                    .into_iter()
                    .next()
                    .unwrap(),
                divergent_usync_response(&user, Type::E2EE, 1, &[0, 7])
                    .device_lists
                    .into_iter()
                    .next()
                    .unwrap(),
            ],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&response, Freshness::Refresh)
            .await
            .unwrap();
        assert_divergent_companions(&client, &seed, group, false, "same-type duplicate").await;
        assert_divergent_roster(&client, &user, &[0, 7]).await;
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn add_holds_mapping_through_cleanup_against_concurrent_remap() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let enabled = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = async_channel::unbounded();
        let (gate_tx, gate_rx) = async_channel::unbounded();
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.gate_method = "delete_sender_key_device_rows";
        probe.gate_enabled = Some(enabled.clone());
        probe.entered = Some(entered_tx);
        probe.gate = Some(gate_rx);
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let pn = Jid::pn("12025550191");
        let lid = Jid::lid("100000000000191");
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        let row = |user: &str, ts, companion: u16| DeviceListRecord {
            user: user.into(),
            devices: [
                DeviceInfo::new(0, None),
                DeviceInfo::new(companion, Some(u32::from(companion))),
            ]
            .into(),
            timestamp: ts,
            phash: None,
            raw_id: Some(1),
        };
        backend
            .update_device_list_with_account_type(
                row(&pn.user, 200, 7),
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        backend
            .update_device_list_with_account_type(
                row(&lid.user, 100, 8),
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();
        let session_pn7 = seed_fresh_session(&client, &pn.with_device(7)).await;
        client.flush_signal_cache_batch_safe().await.unwrap();

        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 2_000_000_000,
            signed_bytes: Some(signed_divergent_key_index(Type::HOSTED, 1, &[7]).into_vec()),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(7),
            key_index: Some(7),
            lid: None,
        };
        enabled.store(true, Ordering::SeqCst);
        let patch_client = client.clone();
        let patch_pn = pn.clone();
        let patch = tokio::spawn(async move {
            patch_client
                .patch_device_add(&patch_pn.user, &elem, Some(&info))
                .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .unwrap()
            .unwrap();

        let remap_done = Arc::new(AtomicBool::new(false));
        let remap_client = client.clone();
        let remap_flag = remap_done.clone();
        let remap_pn = pn.clone();
        let remap_lid = lid.clone();
        let remap = tokio::spawn(async move {
            remap_client
                .add_lid_pn_mapping(
                    &remap_lid.user,
                    &remap_pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
            remap_flag.store(true, Ordering::SeqCst);
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            client
                .lid_pn_cache
                .get_current_lid(&pn.user)
                .await
                .is_none(),
            "the mapping must stay unpublished while cleanup holds it"
        );
        assert!(!remap_done.load(Ordering::SeqCst));

        // The remap migration's own companion retirement deletes
        // sender-key rows too; the gate only holds the patch.
        enabled.store(false, Ordering::SeqCst);
        gate_tx.send(()).await.unwrap();
        assert!(patch.await.unwrap());
        remap.await.unwrap();
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED),
            "the remap migration must carry the new type to LID"
        );
        assert!(backend.get_devices(&pn.user).await.unwrap().is_none());
        assert!(
            !has_session(&client, &session_pn7).await,
            "PN companions retire under the stabilized mapping"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn add_replay_after_postcommit_failure_deletes_stale_pn() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing_after = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_after_method = Some("update_device_list_with_account_type");
        probe.fail_after_enabled = Some(failing_after.clone());
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let pn = Jid::pn("12025550192");
        let lid = Jid::lid("100000000000192");
        client
            .add_lid_pn_mapping(
                &lid.user,
                &pn.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.user.clone().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();

        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 2_000_000_000,
            signed_bytes: Some(signed_divergent_key_index(Type::HOSTED, 1, &[7]).into_vec()),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(7),
            key_index: Some(7),
            lid: None,
        };
        failing_after.store(true, Ordering::SeqCst);
        assert!(
            !client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "the uncertain post-commit failure withholds acknowledgement"
        );
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED),
            "setup: the flip committed before the reported failure"
        );
        assert!(backend.get_devices(&pn.user).await.unwrap().is_some());

        failing_after.store(false, Ordering::SeqCst);
        assert!(
            client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "the replay must converge"
        );
        assert!(
            backend.get_devices(&pn.user).await.unwrap().is_none(),
            "the replay must finish the owed PN deletion"
        );
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn cache_preferred_stale_reply_refetches_after_concurrent_type_commit() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use waproto::whatsapp::ADVEncryptionType as Type;

        // Same-account stale reply.
        {
            let (client, transport) = create_iq_test_client().await;
            let user = Jid::pn("12025550193");
            let group = "120363000000000193@g.us";
            let _session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;

            let fetch_client = client.clone();
            let fetch_user = user.clone();
            let fetch =
                tokio::spawn(
                    async move { fetch_client.fetch_user_devices(vec![fetch_user]).await },
                );
            let sent = decode_sent_iq(&transport, 0).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            client
                .process_device_list_response(
                    &divergent_usync_response(&user, Type::HOSTED, 1, &[0, 7]),
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            answer_iq(
                &client,
                &id,
                &unknown_device_wire_response(&user, Type::E2EE, &[0, 7]),
            )
            .await;
            let resent = decode_sent_iq(&transport, 1).await;
            let id2 = resent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id2,
                &unknown_device_wire_response(&user, Type::HOSTED, &[0, 7]),
            )
            .await;
            fetch.await.unwrap().unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(Type::HOSTED),
                "the stale E2EE reply must not overwrite the newer HOSTED type"
            );
            client.signal_shutdown_sync();
        }

        // Alias case: fetch by PN, commit HOSTED under LID, stale PN reply.
        {
            let (client, transport) = create_iq_test_client().await;
            let pn = Jid::pn("12025550194");
            let lid = Jid::lid("100000000000194");
            let group = "120363000000000194@g.us";
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
            let _session7 = seed_prior_e2ee_unknown_device(&client, &pn, group).await;

            let fetch_client = client.clone();
            let fetch_pn = pn.clone();
            let fetch =
                tokio::spawn(async move { fetch_client.fetch_user_devices(vec![fetch_pn]).await });
            let sent = decode_sent_iq(&transport, 0).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            client
                .process_device_list_response(
                    &divergent_usync_response(&lid, Type::HOSTED, 1, &[0, 7]),
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            answer_iq(
                &client,
                &id,
                &unknown_device_wire_response(&pn, Type::E2EE, &[0, 7]),
            )
            .await;
            let resent = decode_sent_iq(&transport, 1).await;
            let id2 = resent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id2,
                &unknown_device_wire_response(&pn, Type::HOSTED, &[0, 7]),
            )
            .await;
            fetch.await.unwrap().unwrap();
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::HOSTED),
                "alias stale reply must not overwrite"
            );
            client.signal_shutdown_sync();
        }

        // Unrelated concurrent update applies without a refetch.
        {
            let (client, transport) = create_iq_test_client().await;
            let user_a = Jid::pn("12025550195");
            let user_b = Jid::pn("12025550196");
            let group_a = "120363000000000195@g.us";
            let group_b = "120363000000000196@g.us";
            let _session_a = seed_prior_e2ee_unknown_device(&client, &user_a, group_a).await;
            let _session_b = seed_prior_e2ee_unknown_device(&client, &user_b, group_b).await;

            let fetch_client = client.clone();
            let fetch_user_b = user_b.clone();
            let fetch =
                tokio::spawn(
                    async move { fetch_client.fetch_user_devices(vec![fetch_user_b]).await },
                );
            let sent = decode_sent_iq(&transport, 0).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            client
                .process_device_list_response(
                    &divergent_usync_response(&user_a, Type::HOSTED, 1, &[0, 7]),
                    Freshness::Refresh,
                )
                .await
                .unwrap();
            answer_iq(
                &client,
                &id,
                &unknown_device_wire_response(&user_b, Type::E2EE, &[0, 7]),
            )
            .await;
            fetch.await.unwrap().unwrap();
            assert_eq!(
                transport.sent().len(),
                1,
                "an unrelated concurrent update must not force a refetch"
            );
            let backend = client.persistence_manager.backend();
            assert_eq!(
                backend.get_device_account_type(&user_b.user).await.unwrap(),
                Some(Type::E2EE)
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn staged_type_only_projection_uses_durable_index() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let user = Jid::pn("12025550197");
        let lid = "100000000000197";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list(DeviceListRecord {
                user: user.user.clone().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
                timestamp: 100,
                phash: None,
                raw_id: Some(1),
            })
            .await
            .unwrap();
        let divergent_cache = || DeviceListRecord {
            user: user.user.clone().into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
            timestamp: 200,
            phash: None,
            raw_id: Some(1),
        };
        client
            .device_registry_cache
            .raw_insert_for_tests(
                user.user.clone().into(),
                std::sync::Arc::new(divergent_cache()),
            )
            .await;
        let signed_custom = |valid: &[u32]| {
            let mut details = waproto::whatsapp::ADVKeyIndexList::default();
            details.raw_id = Some(1);
            details.timestamp = Some(1_700_000_000);
            details.current_index = Some(7);
            details.valid_indexes = valid.to_vec();
            details.account_type = Some(Type::E2EE);
            crate::test_utils::sign_adv_key_index(waproto::codec::adv_key_index_list_to_vec(
                &details,
            ))
        };
        let response_for = |valid: &[u32]| DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: vec![wacore::usync::UsyncDevice::new(7, None)],
                phash: None,
                key_index_bytes: Some(signed_custom(valid)),
            }],
            lid_mappings: vec![wacore::usync::UsyncLidMapping {
                phone_number: user.user.clone(),
                lid: lid.into(),
            }],
        };
        let fetched = client
            .process_device_list_response(&response_for(&[1]), Freshness::Refresh)
            .await
            .expect("staging must project with the durable index");
        assert!(fetched.iter().any(|jid| jid.device == 7), "{fetched:?}");
        let record = backend.get_devices(lid).await.unwrap().unwrap();
        assert_eq!(
            record
                .devices
                .iter()
                .find(|device| device.device_id() == 7)
                .unwrap()
                .key_index(),
            Some(1)
        );

        client
            .device_registry_cache
            .raw_insert_for_tests(
                user.user.clone().into(),
                std::sync::Arc::new(divergent_cache()),
            )
            .await;
        assert!(
            client
                .process_device_list_response(&response_for(&[2]), Freshness::Refresh)
                .await
                .is_err(),
            "when the durable index fails validation both passes reject"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn empty_unsigned_row_preserves_hosted_roster() {
        use waproto::whatsapp::ADVEncryptionType as Type;

        let client = create_test_client().await;
        let user = Jid::pn("12025550198");
        let group = "120363000000000198@g.us";
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::HOSTED, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        let seed = seed_divergent_companions(&client, &user, group).await;

        let empty_unsigned = DeviceListResponse {
            device_lists: vec![wacore::usync::UserDeviceList {
                user: user.clone(),
                devices: Vec::new(),
                phash: None,
                key_index_bytes: None,
            }],
            lid_mappings: Vec::new(),
        };
        client
            .process_device_list_response(&empty_unsigned, Freshness::CachePreferred)
            .await
            .unwrap();
        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::HOSTED),
            "an empty unsigned row must preserve the HOSTED type"
        );
        assert_divergent_companions(&client, &seed, group, false, "empty unsigned").await;
        assert_divergent_roster(&client, &user, &[0, 7]).await;
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn typed_backend_without_enumeration_fails_transition_explicitly() {
        use crate::store::release::tests::ProbeBackend;
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (mut probe, _dropped) = ProbeBackend::new();
        probe.force_no_signal_enumeration = true;
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(std::sync::Arc::new(probe)).await;
        let user = Jid::pn("12025550199");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::E2EE, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        let session7 = seed_fresh_session(&client, &user.with_device(7)).await;
        client.flush_signal_cache_batch_safe().await.unwrap();

        let failed = client
            .process_device_list_response(
                &divergent_usync_response(&user, Type::HOSTED, 1, &[0, 7]),
                Freshness::Refresh,
            )
            .await;
        let error = failed.expect_err("typed storage without enumeration must fail closed");
        let mut text = String::new();
        let mut source: Option<&(dyn std::error::Error + 'static)> =
            Some(&error as &(dyn std::error::Error + 'static));
        while let Some(current) = source {
            text.push_str(&current.to_string());
            text.push(':');
            source = current.source();
        }
        assert!(
            text.contains("requires signal address enumeration"),
            "the failure must name the missing capability: {text}"
        );
        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(&user.user).await.unwrap(),
            Some(Type::E2EE),
            "the old type remains when cleanup cannot be proven"
        );
        assert!(has_session(&client, &session7).await);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn add_flip_delete_failure_withholds_ack_and_replay_converges() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let failing_delete = std::sync::Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = ProbeBackend::new();
        probe.fail_before_method = Some(("delete_devices", failing_delete.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(std::sync::Arc::new(probe)).await;
        let pn = Jid::pn("12025550200");
        let lid = Jid::lid("100000000000200");
        client
            .add_lid_pn_mapping(
                &lid.user,
                &pn.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        crate::test_utils::seed_adv_primary(&client, &pn).await;
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                DeviceListRecord {
                    user: pn.user.clone().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
                    timestamp: 100,
                    phash: None,
                    raw_id: Some(1),
                },
                DeviceAccountTypeUpdate::Store(Type::E2EE),
            )
            .await
            .unwrap();

        let info = wacore::stanza::devices::KeyIndexInfo {
            timestamp: 2_000_000_000,
            signed_bytes: Some(signed_divergent_key_index(Type::HOSTED, 1, &[7]).into_vec()),
        };
        let elem = wacore::stanza::devices::DeviceElement {
            jid: pn.with_device(7),
            key_index: Some(7),
            lid: None,
        };
        failing_delete.store(true, Ordering::SeqCst);
        assert!(
            !client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "a failed flip deletion must withhold acknowledgement"
        );
        assert_eq!(
            backend.get_device_account_type(&lid.user).await.unwrap(),
            Some(Type::HOSTED),
            "setup: the flip write committed before the failed delete"
        );
        assert!(backend.get_devices(&pn.user).await.unwrap().is_some());

        failing_delete.store(false, Ordering::SeqCst);
        assert!(
            client.patch_device_add(&pn.user, &elem, Some(&info)).await,
            "the replay must converge"
        );
        assert!(backend.get_devices(&pn.user).await.unwrap().is_none());
        assert!(backend.get_devices(&lid.user).await.unwrap().is_some());
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn cache_preferred_stale_reply_committed_while_worker_waits_same_account() {
        use crate::test_utils::{answer_iq, decode_sent_iq, wait_for_lock_waiter};
        use std::sync::Arc;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;

        // Same-account: the newer typed commit lands after the reply
        // arrives but while the apply worker waits on the session
        // lock. The stale reply must not overwrite it.
        {
            let (client, transport) = create_iq_test_client().await;
            let user = Jid::pn("12025550210");
            let group = "120363000000000210@g.us";
            let _session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;

            let lock = client
                .session_lock_for(user.to_protocol_address().as_str())
                .await;
            let session_guard = lock.lock().await;
            let baseline = Arc::strong_count(&lock);
            let fetch_client = client.clone();
            let fetch_user = user.clone();
            let fetch =
                tokio::spawn(
                    async move { fetch_client.fetch_user_devices(vec![fetch_user]).await },
                );
            let sent = decode_sent_iq(&transport, 0).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id,
                &unknown_device_wire_response(&user, Type::E2EE, &[0, 7]),
            )
            .await;
            wait_for_lock_waiter(&lock, baseline).await;
            assert!(!fetch.is_finished());
            let backend = client.persistence_manager.backend();
            let registry_guard = client.device_topology.lock_registry().await;
            client
                .update_device_list_guarded_with_account_type_checked(
                    DeviceListRecord {
                        user: user.user.clone().into(),
                        devices: [
                            DeviceInfo::new(0, None),
                            DeviceInfo::new(7, Some(7)),
                            DeviceInfo::new(9, Some(9)),
                        ]
                        .into(),
                        timestamp: 200,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                    &registry_guard,
                )
                .await
                .unwrap();
            drop(registry_guard);
            drop(session_guard);

            let resent = decode_sent_iq(&transport, 1).await;
            let id2 = resent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id2,
                &unknown_device_wire_response(&user, Type::HOSTED, &[0, 7, 9]),
            )
            .await;
            fetch.await.unwrap().unwrap();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(Type::HOSTED),
                "the stale reply must not overwrite the concurrent commit"
            );
            let record = backend.get_devices(&user.user).await.unwrap().unwrap();
            assert_eq!(
                record
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0, 7, 9]
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn cache_preferred_stale_alias_reply_committed_while_worker_waits_refetches() {
        use crate::test_utils::{answer_iq, decode_sent_iq, wait_for_lock_waiter};
        use std::sync::Arc;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;
        // Alias acquired during flight, then a typed commit under it.
        {
            let (client, transport) = create_iq_test_client().await;
            let pn = Jid::pn("12025550211");
            let lid = Jid::lid("100000000000211");
            let group = "120363000000000211@g.us";
            let _session7 = seed_prior_e2ee_unknown_device(&client, &pn, group).await;

            let lock = client
                .session_lock_for(pn.to_protocol_address().as_str())
                .await;
            let session_guard = lock.lock().await;
            let baseline = Arc::strong_count(&lock);
            let fetch_client = client.clone();
            let fetch_pn = pn.clone();
            let fetch =
                tokio::spawn(async move { fetch_client.fetch_user_devices(vec![fetch_pn]).await });
            let sent = decode_sent_iq(&transport, 0).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id,
                &unknown_device_wire_response(&pn, Type::E2EE, &[0, 7]),
            )
            .await;
            wait_for_lock_waiter(&lock, baseline).await;
            // Publish the mapping through a spawned learn. Its
            // migration awaits the held session lock, so witness the
            // durable mapping row instead of awaiting the learn here.
            let learn_client = client.clone();
            let learn_pn = pn.clone();
            let learn_lid = lid.clone();
            let learn = tokio::spawn(async move {
                learn_client
                    .add_lid_pn_mapping(
                        &learn_lid.user,
                        &learn_pn.user,
                        crate::lid_pn_cache::LearningSource::Usync,
                    )
                    .await
                    .unwrap();
            });
            let backend = client.persistence_manager.backend();
            for _ in 0..500 {
                if backend.get_lid_mapping(&lid.user).await.unwrap().is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(
                backend.get_lid_mapping(&lid.user).await.unwrap().is_some(),
                "the alias must publish while cleanup waits"
            );
            let registry_guard = client.device_topology.lock_registry().await;
            client
                .update_device_list_guarded_with_account_type_checked(
                    DeviceListRecord {
                        user: lid.user.clone().into(),
                        devices: [
                            DeviceInfo::new(0, None),
                            DeviceInfo::new(7, Some(7)),
                            DeviceInfo::new(9, Some(9)),
                        ]
                        .into(),
                        timestamp: 200,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                    &registry_guard,
                )
                .await
                .unwrap();
            drop(registry_guard);
            drop(session_guard);

            let resent = decode_sent_iq(&transport, 1).await;
            let id2 = resent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id2,
                &unknown_device_wire_response(&pn, Type::HOSTED, &[0, 7, 9]),
            )
            .await;
            fetch.await.unwrap().unwrap();
            learn.await.unwrap();
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::HOSTED),
                "alias stale reply must not overwrite"
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn cache_preferred_stale_same_type_reply_committed_while_worker_waits_refetches() {
        use crate::test_utils::{answer_iq, decode_sent_iq, wait_for_lock_waiter};
        use std::sync::Arc;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;
        // Same-type advance: the newer roster carries the same E2EE
        // type as the stale reply, so the account type alone cannot
        // tell them apart. The stale reply must still lose.
        {
            let (client, transport) = create_iq_test_client().await;
            let user = Jid::pn("12025550214");
            let group = "120363000000000214@g.us";
            let _session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;

            let lock = client
                .session_lock_for(user.to_protocol_address().as_str())
                .await;
            let session_guard = lock.lock().await;
            let baseline = Arc::strong_count(&lock);
            let fetch_client = client.clone();
            let fetch_user = user.clone();
            let fetch =
                tokio::spawn(
                    async move { fetch_client.fetch_user_devices(vec![fetch_user]).await },
                );
            let sent = decode_sent_iq(&transport, 0).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id,
                &unknown_device_wire_response(&user, Type::E2EE, &[0, 7]),
            )
            .await;
            wait_for_lock_waiter(&lock, baseline).await;
            assert!(!fetch.is_finished());
            let backend = client.persistence_manager.backend();
            let registry_guard = client.device_topology.lock_registry().await;
            client
                .update_device_list_guarded_with_account_type_checked(
                    DeviceListRecord {
                        user: user.user.clone().into(),
                        devices: [
                            DeviceInfo::new(0, None),
                            DeviceInfo::new(7, Some(7)),
                            DeviceInfo::new(9, Some(9)),
                        ]
                        .into(),
                        timestamp: 200,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::E2EE),
                    &registry_guard,
                )
                .await
                .unwrap();
            drop(registry_guard);
            drop(session_guard);

            let resent = decode_sent_iq(&transport, 1).await;
            let id2 = resent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id2,
                &unknown_device_wire_response(&user, Type::E2EE, &[0, 7, 9]),
            )
            .await;
            fetch.await.unwrap().unwrap();
            assert_eq!(
                backend.get_device_account_type(&user.user).await.unwrap(),
                Some(Type::E2EE),
                "the stale same-type reply must not overwrite the concurrent commit"
            );
            let record = backend.get_devices(&user.user).await.unwrap().unwrap();
            assert_eq!(
                record
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0, 7, 9]
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn cache_preferred_stale_same_type_alias_reply_while_worker_waits_refetches() {
        use crate::test_utils::{answer_iq, decode_sent_iq, wait_for_lock_waiter};
        use std::sync::Arc;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;
        // Alias acquired during flight, then a same-type commit under
        // it. The stale PN reply carries no type change either, so
        // only the topology record can reject it.
        {
            let (client, transport) = create_iq_test_client().await;
            let pn = Jid::pn("12025550215");
            let lid = Jid::lid("100000000000215");
            let group = "120363000000000215@g.us";
            let _session7 = seed_prior_e2ee_unknown_device(&client, &pn, group).await;

            let lock = client
                .session_lock_for(pn.to_protocol_address().as_str())
                .await;
            let session_guard = lock.lock().await;
            let baseline = Arc::strong_count(&lock);
            let fetch_client = client.clone();
            let fetch_pn = pn.clone();
            let fetch =
                tokio::spawn(async move { fetch_client.fetch_user_devices(vec![fetch_pn]).await });
            let sent = decode_sent_iq(&transport, 0).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id,
                &unknown_device_wire_response(&pn, Type::E2EE, &[0, 7]),
            )
            .await;
            wait_for_lock_waiter(&lock, baseline).await;
            let learn_client = client.clone();
            let learn_pn = pn.clone();
            let learn_lid = lid.clone();
            let learn = tokio::spawn(async move {
                learn_client
                    .add_lid_pn_mapping(
                        &learn_lid.user,
                        &learn_pn.user,
                        crate::lid_pn_cache::LearningSource::Usync,
                    )
                    .await
                    .unwrap();
            });
            let backend = client.persistence_manager.backend();
            for _ in 0..500 {
                if backend.get_lid_mapping(&lid.user).await.unwrap().is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(
                backend.get_lid_mapping(&lid.user).await.unwrap().is_some(),
                "the alias must publish while cleanup waits"
            );
            let registry_guard = client.device_topology.lock_registry().await;
            client
                .update_device_list_guarded_with_account_type_checked(
                    DeviceListRecord {
                        user: lid.user.clone().into(),
                        devices: [
                            DeviceInfo::new(0, None),
                            DeviceInfo::new(7, Some(7)),
                            DeviceInfo::new(9, Some(9)),
                        ]
                        .into(),
                        timestamp: 200,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::E2EE),
                    &registry_guard,
                )
                .await
                .unwrap();
            drop(registry_guard);
            drop(session_guard);

            let resent = decode_sent_iq(&transport, 1).await;
            let id2 = resent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id2,
                &unknown_device_wire_response(&pn, Type::E2EE, &[0, 7, 9]),
            )
            .await;
            fetch.await.unwrap().unwrap();
            learn.await.unwrap();
            assert_eq!(
                backend.get_device_account_type(&lid.user).await.unwrap(),
                Some(Type::E2EE),
                "alias stale same-type reply must not overwrite"
            );
            let record = backend.get_devices(&lid.user).await.unwrap().unwrap();
            assert_eq!(
                record
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0, 7, 9]
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn cache_preferred_stale_reply_after_topology_history_loss_refetches() {
        use crate::test_utils::{answer_iq, decode_sent_iq, wait_for_lock_waiter};
        use std::sync::Arc;
        use waproto::whatsapp::ADVEncryptionType as Type;
        // Lost journal history must fail closed. Overflow evicts the
        // entries past the pre-IQ stamp and a global record clears
        // them, so neither can prove the reply still current. Both
        // blocks expect a refetch instead of applying the stale reply.
        for (user_text, group, overflow) in [
            ("12025550216", "120363000000000216@g.us", true),
            ("12025550217", "120363000000000217@g.us", false),
        ] {
            let (client, transport) = create_iq_test_client().await;
            let user = Jid::pn(user_text);
            let _session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;

            let lock = client
                .session_lock_for(user.to_protocol_address().as_str())
                .await;
            let session_guard = lock.lock().await;
            let baseline = Arc::strong_count(&lock);
            let fetch_client = client.clone();
            let fetch_user = user.clone();
            let fetch =
                tokio::spawn(
                    async move { fetch_client.fetch_user_devices(vec![fetch_user]).await },
                );
            let sent = decode_sent_iq(&transport, 0).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id,
                &unknown_device_wire_response(&user, Type::E2EE, &[0, 7]),
            )
            .await;
            wait_for_lock_waiter(&lock, baseline).await;
            assert!(!fetch.is_finished());
            if overflow {
                for i in 0..crate::client::device_topology::TOPOLOGY_LOG_CAPACITY + 16 {
                    let flooded = format!("overflow-{i}");
                    client.device_topology.record([flooded.as_str()]);
                }
            } else {
                client.device_topology.record_global();
            }
            drop(session_guard);

            let resent = decode_sent_iq(&transport, 1).await;
            let id2 = resent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id2,
                &unknown_device_wire_response(&user, Type::E2EE, &[0, 7, 9]),
            )
            .await;
            fetch.await.unwrap().unwrap();
            let backend = client.persistence_manager.backend();
            let record = backend.get_devices(&user.user).await.unwrap().unwrap();
            assert_eq!(
                record
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0, 7, 9],
                "lost history must refetch, not apply the stale reply (overflow={overflow})"
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn cache_preferred_partial_reply_committed_while_worker_waits_applies() {
        use crate::test_utils::{answer_iq, decode_sent_iq, wait_for_lock_waiter};
        use std::sync::Arc;
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType as Type;
        // Partial omission: B changes while the worker waits, the
        // reply names only A. A applies, B keeps its committed roster.
        {
            let (client, transport) = create_iq_test_client().await;
            let user_a = Jid::pn("12025550212");
            let user_b = Jid::pn("12025550213");
            let group_a = "120363000000000212@g.us";
            let group_b = "120363000000000213@g.us";
            let _session_a = seed_prior_e2ee_unknown_device(&client, &user_a, group_a).await;
            let _session_b = seed_prior_e2ee_unknown_device(&client, &user_b, group_b).await;

            let lock = client
                .session_lock_for(user_a.to_protocol_address().as_str())
                .await;
            let session_guard = lock.lock().await;
            let baseline = Arc::strong_count(&lock);
            let fetch_client = client.clone();
            let fetch_targets = vec![user_a.clone(), user_b.clone()];
            let fetch =
                tokio::spawn(async move { fetch_client.fetch_user_devices(fetch_targets).await });
            let sent = decode_sent_iq(&transport, 0).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            answer_iq(
                &client,
                &id,
                &unknown_device_wire_response(&user_a, Type::E2EE, &[0, 7]),
            )
            .await;
            wait_for_lock_waiter(&lock, baseline).await;
            let backend = client.persistence_manager.backend();
            let registry_guard = client.device_topology.lock_registry().await;
            client
                .update_device_list_guarded_with_account_type_checked(
                    DeviceListRecord {
                        user: user_b.user.clone().into(),
                        devices: [
                            DeviceInfo::new(0, None),
                            DeviceInfo::new(7, Some(7)),
                            DeviceInfo::new(9, Some(9)),
                        ]
                        .into(),
                        timestamp: 200,
                        phash: None,
                        raw_id: Some(1),
                    },
                    DeviceAccountTypeUpdate::Store(Type::HOSTED),
                    &registry_guard,
                )
                .await
                .unwrap();
            drop(registry_guard);
            drop(session_guard);
            fetch.await.unwrap().unwrap();
            assert_eq!(transport.sent().len(), 1, "partial reply needs no refetch");
            assert_eq!(
                backend.get_device_account_type(&user_b.user).await.unwrap(),
                Some(Type::HOSTED)
            );
            let record_b = backend.get_devices(&user_b.user).await.unwrap().unwrap();
            assert_eq!(
                record_b
                    .devices
                    .iter()
                    .map(|device| device.device_id())
                    .collect::<Vec<_>>()
                    .as_slice(),
                [0, 7, 9]
            );
            assert_eq!(
                backend.get_device_account_type(&user_a.user).await.unwrap(),
                Some(Type::E2EE)
            );
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn cache_preferred_partial_reply_preserves_changed_other_account() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (client, transport) = create_iq_test_client().await;
        let user_a = Jid::pn("12025550201");
        let user_b = Jid::pn("12025550202");
        let group_a = "120363000000000201@g.us";
        let group_b = "120363000000000202@g.us";
        let _session_a = seed_prior_e2ee_unknown_device(&client, &user_a, group_a).await;
        let _session_b = seed_prior_e2ee_unknown_device(&client, &user_b, group_b).await;

        let fetch_client = client.clone();
        let fetch_targets = vec![user_a.clone(), user_b.clone()];
        let fetch =
            tokio::spawn(async move { fetch_client.fetch_user_devices(fetch_targets).await });
        let sent = decode_sent_iq(&transport, 0).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        client
            .process_device_list_response(
                &divergent_usync_response(&user_b, Type::HOSTED, 1, &[0, 7, 9]),
                Freshness::Refresh,
            )
            .await
            .unwrap();
        // Partial first reply naming only A, still at the old type.
        // B changed during the flight but is not in this reply, so
        // the partial applies without a refetch and B keeps the
        // roster its concurrent commit already published.
        answer_iq(
            &client,
            &id,
            &unknown_device_wire_response(&user_a, Type::E2EE, &[0, 7]),
        )
        .await;
        fetch.await.unwrap().unwrap();
        assert_eq!(
            transport.sent().len(),
            1,
            "no refetch for an omitted account"
        );

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend.get_device_account_type(&user_b.user).await.unwrap(),
            Some(Type::HOSTED)
        );
        let record_b = backend.get_devices(&user_b.user).await.unwrap().unwrap();
        assert_eq!(
            record_b
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>()
                .as_slice(),
            [0, 7, 9],
            "the changed account B roster must apply on retry"
        );
        assert_eq!(
            backend.get_device_account_type(&user_a.user).await.unwrap(),
            Some(Type::E2EE)
        );
        client.signal_shutdown_sync();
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
                        signed_key_index_bytes(vec![1], 1).as_slice(),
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
                            key_index_bytes: Some(crate::SignedKeyIndexBytes::from_vec(
                                waproto::codec::adv_signed_key_index_list_to_vec(&signed),
                            )),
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
                        assert_eq!(
                            changes[0].previous_identity_key,
                            trusted.map(IdentityKeyBytes::into_bytes)
                        );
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
                            Some(IdentityKeyBytes::from_bytes(
                                *account.public_key.public_key_bytes()
                            ))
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
                            Some(IdentityKeyBytes::from_bytes(
                                *account.public_key.public_key_bytes()
                            ))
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
                Some(IdentityKeyBytes::from_bytes(
                    *crate::test_utils::adv_test_account()
                        .public_key
                        .public_key_bytes()
                ))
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
            Some(IdentityKeyBytes::from_bytes(
                *paired.public_key.public_key_bytes()
            ))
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
                Some(IdentityKeyBytes::from_bytes(
                    *paired.public_key.public_key_bytes()
                ))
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
        let mut signed = waproto::codec::adv_signed_key_index_list_decode(
            signed_key_index_bytes(vec![1], 1).as_slice(),
        )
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
                    key_index_bytes: Some(crate::SignedKeyIndexBytes::from_vec(
                        waproto::codec::adv_signed_key_index_list_to_vec(&signed),
                    )),
                },
                UserDeviceList {
                    user: other,
                    devices: vec![UsyncDevice::new(0, None)],
                    phash: None,
                    key_index_bytes: Some(crate::SignedKeyIndexBytes::from_vec(vec![255])),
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
            Some(IdentityKeyBytes::from_bytes(
                *old.public_key.public_key_bytes()
            ))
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
                        crate::SignedKeyIndexBytes::from_vec(vec![0xff])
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
                tokio::spawn(async move { client.fetch_user_devices_scoped(users, None).await })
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
                            crate::SignedKeyIndexBytes::from_vec(vec![0xff])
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
                        adv_wire_response(
                            &queried,
                            crate::SignedKeyIndexBytes::from_vec(vec![0xff]),
                        )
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
                        .fetch_user_devices_with_freshness(
                            std::sync::Arc::from(vec![user]),
                            freshness,
                            None,
                            None,
                        )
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
                    adv_wire_response(&user, crate::SignedKeyIndexBytes::from_vec(vec![0xff]))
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
        tampered.as_mut_slice()[0] ^= 1;
        for signature in [
            None,
            Some(crate::SignedKeyIndexBytes::from_vec(vec![0xff])),
            Some(tampered),
        ] {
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
            (
                Some(crate::SignedKeyIndexBytes::from_vec(vec![0xff])),
                vec![UsyncDevice::new(7, Some(3))],
            ),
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
    async fn refresh_survives_a_verdict_only_forget() {
        use wacore::usync::{UserDeviceList, UsyncDevice};

        let client = create_test_client().await;
        let user = Jid::pn("12025550101");
        let response = authenticated_response_fixture(
            &client,
            DeviceListResponse {
                device_lists: vec![UserDeviceList {
                    user: user.clone(),
                    devices: vec![UsyncDevice::new(0, None)],
                    phash: None,
                    key_index_bytes: None,
                }],
                lid_mappings: Vec::new(),
            },
        )
        .await;
        let generation = client.device_topology.current();
        let guard = client.device_topology.lock_registry().await;
        client
            .device_topology
            .record_forget_registry(&guard, [user.user.as_str()]);
        drop(guard);
        let published = client
            .try_process_refreshed_device_list_response(&response, Freshness::Refresh, generation)
            .await
            .unwrap();
        assert!(
            published.is_some(),
            "forgetting an absence must not reject a fresh response"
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
                // Signed-domain seed: the fixture below is signed at
                // 1_700_000_000, so the prior row sits at its bound.
                timestamp: 1_700_000_000,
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
                    // Signed-domain seed at the fixture's signing time.
                    timestamp: 1_700_000_000,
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
                // Signed-domain seed at the fixture's signing time.
                timestamp: 1_700_000_000,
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
                                .bytes(signature.clone().into_vec())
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
        let signed_now = waproto::codec::adv_signed_key_index_list_decode(
            signed_key_index_bytes(vec![1], 1).as_slice(),
        )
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
                sender_revision: None,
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
            sender_revision: None,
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
            sender_revision: None,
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
        use waproto::whatsapp::ADVEncryptionType;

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
            sender_revision: None,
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
        let answer_a = unknown_device_wire_response(&user_a, ADVEncryptionType::E2EE, &[0, 2, 7]);
        pds_flush_answering_node(&client, &transport, &answer_a).await;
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
        let answer_b = unknown_device_wire_response(&user_b, ADVEncryptionType::E2EE, &[0, 2, 7]);
        pds_flush_answering_node(&client, &transport, &answer_b).await;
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
        pds_flush_answering_node(&client, &transport, &answer_b).await;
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
    async fn pending_device_sync_partial_commit_requires_matching_account_type() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType;

        let (client, _) = create_iq_test_client().await;
        let user = Jid::pn("12025550149");
        let record = DeviceListRecord {
            user: user.user.as_str().into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
            timestamp: 100,
            phash: None,
            raw_id: Some(1),
        };
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                record.clone(),
                DeviceAccountTypeUpdate::Store(ADVEncryptionType::E2EE),
            )
            .await
            .unwrap();
        let mut planned = PlannedDeviceRecord::from_record(&record);
        planned.account_type = DeviceAccountTypeUpdate::Store(ADVEncryptionType::HOSTED);
        let planned_rosters = vec![(user.user.to_string(), planned)];
        let removals = [(Some(0), &user, 7, Some(7))];
        let committed = client
            .committed_cleanup_users(&removals, &[], &planned_rosters)
            .await;
        assert!(
            !committed.contains(&user),
            "matching roster bytes must not prove a different account type committed"
        );
        backend
            .update_device_list_with_account_type(
                record,
                DeviceAccountTypeUpdate::Store(ADVEncryptionType::HOSTED),
            )
            .await
            .unwrap();
        let committed = client
            .committed_cleanup_users(&removals, &[], &planned_rosters)
            .await;
        assert!(
            committed.contains(&user),
            "the matching type and roster prove the commit"
        );
        client.signal_shutdown_sync();
    }

    /// The hand heapsort orders by user with batch position breaking
    /// ties, so each user's last planned record sorts last among its
    /// duplicates — the property the failure-path lookup relies on.
    #[test]
    fn sort_planned_order_orders_by_user_then_position() {
        let planned: Vec<(String, PlannedDeviceRecord)> =
            ["b", "a", "c", "a", "b", "a", "d", "c", "b", "a"]
                .iter()
                .map(|user| {
                    (
                        user.to_string(),
                        PlannedDeviceRecord {
                            devices: Vec::new(),
                            raw_id: None,
                            phash: None,
                            account_type: wacore::store::traits::DeviceAccountTypeUpdate::Preserve,
                        },
                    )
                })
                .collect();
        let mut order: Vec<usize> = (0..planned.len()).collect();
        let key = |index: usize| (planned[index].0.as_str(), 0);
        sort_roster_positions(&mut order, &key);
        assert_eq!(order, [1, 3, 5, 9, 0, 4, 8, 2, 7, 6]);
        let mut empty: Vec<usize> = Vec::new();
        sort_roster_positions(&mut empty, &key);
        let mut single = vec![0];
        sort_roster_positions(&mut single, &key);
        assert_eq!(single, [0]);
    }

    /// Duplicate planned records for one user resolve last-record-wins
    /// through the sorted failure-path index, as the map insert they
    /// replaced did, while another user's own record still proves its
    /// commit independently.
    #[tokio::test]
    async fn pending_device_sync_partial_commit_last_planned_record_wins() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let (client, _) = create_iq_test_client().await;
        let user = Jid::pn("12025551131");
        let other = Jid::pn("12025551132");
        let row = |jid: &Jid, raw_id: u32| DeviceListRecord {
            user: jid.user.as_str().into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
            timestamp: 100,
            phash: None,
            raw_id: Some(raw_id),
        };
        let backend = client.persistence_manager.backend();
        for jid in [&user, &other] {
            backend.update_device_list(row(jid, 1)).await.unwrap();
        }
        let removals = [(Some(0), &user, 7, Some(7)), (Some(1), &other, 7, Some(7))];
        let planned_rosters = vec![
            (
                other.user.to_string(),
                PlannedDeviceRecord::from_record(&row(&other, 1)),
            ),
            (
                user.user.to_string(),
                PlannedDeviceRecord::from_record(&row(&user, 1)),
            ),
            (
                user.user.to_string(),
                PlannedDeviceRecord::from_record(&row(&user, 2)),
            ),
        ];
        let committed = client
            .committed_cleanup_users(&removals, &[], &planned_rosters)
            .await;
        assert!(
            !committed.contains(&user),
            "the last planned record supersedes the matching earlier one"
        );
        assert!(
            committed.contains(&other),
            "another user's matching record still proves its commit"
        );
        let planned_rosters = vec![
            (
                user.user.to_string(),
                PlannedDeviceRecord::from_record(&row(&user, 2)),
            ),
            (
                other.user.to_string(),
                PlannedDeviceRecord::from_record(&row(&other, 1)),
            ),
            (
                user.user.to_string(),
                PlannedDeviceRecord::from_record(&row(&user, 1)),
            ),
        ];
        let committed = client
            .committed_cleanup_users(&removals, &[], &planned_rosters)
            .await;
        assert!(
            committed.contains(&user) && committed.contains(&other),
            "a matching last planned record proves the commit"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn pending_device_sync_partial_commit_requires_matching_carried_alias_type() {
        use wacore::store::traits::{DeviceAccountTypeUpdate, DeviceInfo, DeviceListRecord};
        use waproto::whatsapp::ADVEncryptionType;

        let (client, _) = create_iq_test_client().await;
        let user = Jid::pn("12025550150");
        let lid = Jid::lid("100000000000150");
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::new(
                lid.user.as_str(),
                user.user.as_str(),
                crate::lid_pn_cache::LearningSource::Usync,
            ))
            .await;
        let row = |jid: &Jid| DeviceListRecord {
            user: jid.user.as_str().into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
            timestamp: 100,
            phash: None,
            raw_id: Some(1),
        };
        let backend = client.persistence_manager.backend();
        backend
            .update_device_list_with_account_type(
                row(&user),
                DeviceAccountTypeUpdate::Store(ADVEncryptionType::E2EE),
            )
            .await
            .unwrap();
        backend
            .update_device_list_with_account_type(
                row(&lid),
                DeviceAccountTypeUpdate::Store(ADVEncryptionType::HOSTED),
            )
            .await
            .unwrap();
        let planned_rosters = vec![(
            user.user.to_string(),
            PlannedDeviceRecord::from_record(&row(&user)),
        )];
        let removals = [(Some(0), &user, 7, Some(7))];
        let committed = client
            .committed_cleanup_users(&removals, &[], &planned_rosters)
            .await;
        assert!(
            !committed.contains(&user),
            "a flipped Preserve must carry the source type before cleanup is authorized"
        );
        backend
            .update_device_list_with_account_type(
                row(&lid),
                DeviceAccountTypeUpdate::Store(ADVEncryptionType::E2EE),
            )
            .await
            .unwrap();
        let committed = client
            .committed_cleanup_users(&removals, &[], &planned_rosters)
            .await;
        assert!(committed.contains(&user));
        client.signal_shutdown_sync();
    }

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
                                .bytes(signed_key_index_bytes(vec![1], 1).into_vec())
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
                            .bytes(signed_key_index_bytes(vec![1], 1).into_vec())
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
        let shadow_bytes = store
            .map
            .lock()
            .unwrap()
            .get(&("device_registry".to_string(), user.user.to_string()))
            .cloned()
            .expect("the failed delete leaves the host row");
        let shadow: DeviceListRecord = serde_json::from_slice(&shadow_bytes).unwrap();
        assert_eq!(
            shadow
                .devices
                .iter()
                .map(|d| d.device_id())
                .collect::<Vec<_>>(),
            vec![0, 2, 7]
        );
        assert!(
            client.device_registry_cache.get(&user.user).await.is_none(),
            "the stale host row is suppressed"
        );
        assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);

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
        let shadow_bytes = store
            .map
            .lock()
            .unwrap()
            .get(&("device_registry".to_string(), pn.user.to_string()))
            .cloned()
            .expect("the stale PN row survives in the host store");
        let shadow: DeviceListRecord = serde_json::from_slice(&shadow_bytes).unwrap();
        assert_eq!(
            shadow
                .devices
                .iter()
                .map(|device| device.device_id())
                .collect::<Vec<_>>(),
            vec![0, 7],
            "the surviving PN row still lists the removed device"
        );
        assert!(
            client
                .device_registry_cache
                .get(pn.user.as_str())
                .await
                .is_none(),
            "the stale PN row is suppressed"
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
                .recover_ordinary_adv_identity(failure.into(), None, Some(&scope))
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
