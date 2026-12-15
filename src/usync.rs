//! User device list synchronization.
//!
//! Device list IQ specification is defined in `wacore::iq::usync`.

use crate::client::{Client, SignalMaintenance};
use crate::request::IqError;
use log::{debug, warn};
use wacore::iq::usync::{DeviceListResponse, DeviceListSpec};
use wacore_binary::{Jid, JidExt as _};

#[cfg(test)]
#[path = "usync/hosted_recovery_tests.rs"]
mod hosted_recovery_tests;

#[cfg(test)]
mod device_list_flights_tests;
#[cfg(test)]
mod group_cache_progress_tests;
#[cfg(test)]
mod ordinary_recovery_tests;

/// An authoritative refresh retries when a newer registry mutation wins while
/// its IQ is in flight. Bound retries so a continuously changing account never
/// turns one send into an unbounded request loop.
const DEVICE_REFRESH_MAX_ATTEMPTS: usize = 3;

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
    flights: std::sync::Mutex<
        std::collections::HashMap<
            u64,
            std::collections::HashMap<Jid, std::sync::Arc<DeviceListFlight>>,
        >,
    >,
}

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
    /// last flight ends. When the outer map empties, its storage is given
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
        let drained = if let Some(by_generation) = flights.get_mut(&self.generation) {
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
        } else {
            false
        };
        if drained {
            flights.remove(&self.generation);
        }
        if flights.is_empty() {
            flights.shrink_to_fit();
        } else {
            crate::client::release_after_burst_map(&mut flights);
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
            flights: std::sync::Mutex::new(std::collections::HashMap::new()),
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
        let by_generation = flights.entry(generation).or_default();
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
        let mut bytes = hash_table_bytes(
            flights.capacity(),
            size_of::<(
                u64,
                std::collections::HashMap<Jid, std::sync::Arc<DeviceListFlight>>,
            )>(),
        );
        for by_generation in flights.values() {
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
            .get(&generation)
            .and_then(|by_generation| by_generation.get(flight_key(user).as_ref()))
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
        let (entries, inner_capacity) =
            flights.values().fold((0, 0), |(entries, capacity), inner| {
                (entries + inner.len(), capacity + inner.capacity())
            });
        (entries, inner_capacity + flights.capacity())
    }
}

/// Race a registry probe against the captured shutdown. The biased
/// shutdown branch wins ties, so a probe completing in the same poll as
/// the signal still stops the operation instead of feeding stale rows
/// into the next claim.
#[inline(never)]
async fn race_scope_shutdown<T>(
    scope: &ColdFetchScope,
    future: impl Future<Output = T>,
) -> Result<T, DeviceSyncError> {
    use futures::FutureExt as _;
    futures::pin_mut!(future);
    futures::select_biased! {
        _ = wacore::runtime::wait_for_shutdown(&scope.shutdown).fuse() => Err(not_connected_error()),
        value = future.fuse() => Ok(value),
    }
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

/// One consistent connection scope for a whole cold operation: the
/// generation and the shutdown signal of the same connection. Captured
/// once at entry and rechecked against the live client after every wait
/// and registry reread, before any return, merge, or new claim. A retired
/// scope (generation moved, or the signal fired with no bump) stops the
/// operation with the connection error instead of mixing results across a
/// reconnect or pairing a retired generation with a fresh signal.
struct ColdFetchScope {
    generation: u64,
    shutdown: wacore::runtime::ShutdownSignal,
}

impl ColdFetchScope {
    fn capture(client: &Client) -> Self {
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
    fn ensure_current(&self, client: &Client) -> Result<(), DeviceSyncError> {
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
    use wacore_binary::Server;

    let DeviceSyncErrorKind::IqServerRefusal { users, .. } = error.0.as_mut() else {
        return error;
    };
    let requested: HashMap<_, _> = originals
        .iter()
        .map(|jid| ((jid.user.as_str(), jid.server), jid))
        .collect();
    let mut pairs = HashMap::new();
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

    let may_overlap = users.len() > 1;
    let mut translated = Vec::with_capacity(users.len());
    for user in users.drain(..) {
        let account = (user.user.as_str(), user.server.user_server());
        let alias = pairs
            .get(&account)
            .copied()
            .flatten()
            .filter(|other| pairs.get(other) == Some(&Some(account)));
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
    Trusted([u8; 32]),
    /// Keep a rejected group contact out of this publication even if trust changes.
    Rejected,
}

type PreparedDeviceListIdentities = Vec<(Jid, PreparedAccountIdentity)>;

struct DeviceListAuthentication {
    prepared: PreparedDeviceListIdentities,
    primary_epoch: Option<u64>,
    /// Leader lease share carried into the owned publication worker.
    lease: Option<FlightLeaseShare>,
}

#[derive(Clone)]
struct VerifiedDeviceListEnvelope {
    verified: wacore::adv::VerifiedKeyIndexList,
    key: [u8; 32],
    /// Staging's stored signed bound when this row was classified stale
    /// for a non-group call. Carried so the planner can discard the row
    /// without the mapping staging filtered out.
    signed_bound: Option<i64>,
}

/// Proofs stay positionally bound to these owned, immutable accepted rows.
struct StagedDeviceLists {
    response: DeviceListResponse,
    proofs: Vec<Option<VerifiedDeviceListEnvelope>>,
    /// Prior roster for each stale row, positionally aligned with
    /// `proofs`: staging resolved it through the proposed mapping it
    /// then filtered out, so planning cannot reload it by the row's
    /// own address alone. Read-only fallback evidence, never a write.
    stale_priors: Vec<Option<(Jid, wacore::store::traits::DeviceListRecord)>>,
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
    /// Maintenance owed only because a staged row changed the
    /// account type; a later row in the same batch can supersede
    /// that change back to the stored type, cancelling the debt.
    type_maintenance: bool,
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
            type_maintenance: false,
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
    account_type_changed: bool,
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
fn note_staged_maintenance(
    row: &mut StagedAccount,
    previous: Option<&wacore::store::traits::DeviceListRecord>,
    cleanup: Option<&wacore::store::traits::DeviceListRecord>,
    devices: &[wacore::store::traits::DeviceInfo],
    decoded: Option<&wacore::adv::DecodedKeyIndex>,
    account_type_changed: bool,
    mode: DeviceListApplyMode,
    retained: &mut std::collections::HashSet<u16>,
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
    authentication_epoch: Option<u64>,
    reactions: Option<&'a AdvIdentityReactions>,
}

/// Per-row evidence aligned with the response rows: verified signed
/// envelopes and the prior rosters stale rows fell back to.
#[derive(Default)]
struct DeviceListPlanEvidence<'a> {
    proofs: Option<&'a [Option<VerifiedDeviceListEnvelope>]>,
    stale_priors: Option<&'a [Option<(Jid, wacore::store::traits::DeviceListRecord)>]>,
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
    invalidate_registry: bool,
    // Type-only resets retire before the changed type publishes, so a
    // failure there keeps the old type as retry evidence. Raw resets
    // keep the established publish-first order.
    retire_before_publish: bool,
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

struct DeviceListPlan<'a> {
    fetched_devices: Vec<Jid>,
    device_records: Vec<wacore::store::traits::DeviceListRecord>,
    account_type_updates: Vec<wacore::store::traits::DeviceAccountTypeUpdate>,
    identity_updates: Vec<AdvIdentityUpdate<'a>>,
    pending_identity_resets: Vec<PendingIdentityReset<'a>>,
    pending_removals: Vec<(&'a Jid, u16, usize)>,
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
        let external_scope = if self.device_memos_enabled {
            None
        } else {
            Some(self.cold_scope_for_miss(generation_at_entry)?)
        };
        let probe = if let Some(scope) = &external_scope {
            race_scope_shutdown(scope, self.probe_device_registry_cache(&jids)).await?
        } else {
            self.probe_device_registry_cache(&jids).await
        };
        if probe.is_complete() {
            return Ok((probe.devices, true));
        }
        // Registry may stay locked through a storage ACK. Subscribe before
        // joining its queue, while keeping cache-only hits subscription-free.
        let scope = match external_scope {
            Some(scope) => {
                scope.ensure_current(self)?;
                scope
            }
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
        Box::pin(self.get_user_devices_cold(scope, jids, probe, probe_seq, group)).await
    }

    /// Cold miss loop for `get_user_devices_cached_first`, behind one
    /// boxed future so its state stays out of caller frames (send and
    /// receive futures embed this resolver). Runs only after the warm
    /// registry hit has already returned.
    async fn get_user_devices_cold(
        &self,
        mut scope: ColdFetchScope,
        jids: Vec<Jid>,
        probe: crate::client::DeviceRegistryProbe,
        mut probe_seq: u64,
        group: bool,
    ) -> Result<(Vec<Jid>, bool), DeviceSyncError> {
        let (mut all_devices, mut pending) =
            race_scope_shutdown(&scope, self.complete_device_registry_probe(probe, None)).await?;
        scope.ensure_current(self)?;
        if pending.is_empty() {
            return Ok((all_devices, true));
        }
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
                        (pending, probe_seq) = self
                            .absorb_covered_devices(&scope, &mut all_devices, pending)
                            .await?;
                        scope.ensure_current(self)?;
                        continue;
                    }
                    all_devices.extend(fallbacks);
                }
                // Neither primary fallback can be memoized as a complete list.
                all_devices.extend(pending);
                return Ok((all_devices, !confirmed_absent && unresolved.is_empty()));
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
                probe_seq = self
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
                let (still_missing, seq) = self
                    .wait_absorb_and_judge_refusal(&scope, &mut all_devices, covered, group, &wait)
                    .await?;
                pending = still_missing;
                probe_seq = seq;
                continue;
            }
            let (led, fetched) = Box::pin(self.cold_fetch_led(
                &scope,
                group,
                stale_gap,
                &uncovered,
                lease.clone(),
                lease.as_ref().map(|lease| lease.flight.clone()),
                &mut all_devices,
            ))
            .await?;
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
            let (still_missing, seq) = self
                .wait_absorb_and_judge_refusal(&scope, &mut all_devices, covered, group, &wait)
                .await?;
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
    ) -> Result<(std::borrow::Cow<'a, [Jid]>, Vec<Jid>), DeviceSyncError> {
        // Recheck uncovered users only when topology moved during
        // the probe gap. Unrelated updates move it too, so this is
        // one bounded recheck, never a loop.
        let mut trimmed: Vec<Jid> = Vec::new();
        if stale_gap {
            let (devices, still_missing) = race_scope_shutdown(
                scope,
                Box::pin(self.get_devices_from_registry_batch_ref(uncovered.as_ref())),
            )
            .await?;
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
            Ok(Vec::new())
        } else {
            let fetch_fut = async {
                if group {
                    // Keep the group-only sync out of the future carried by DM device lookups.
                    Box::pin(self.fetch_group_user_devices(
                        &led,
                        crate::cache::Freshness::CachePreferred,
                        lease_share.clone(),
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
        Ok((led, fetched))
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
    ) -> Result<(Vec<Jid>, u64), DeviceSyncError> {
        if !wait_device_list_flights(wait, &scope.shutdown).await || !scope.is_current(self) {
            return Err(not_connected_error());
        }
        let (still_missing, seq) = self
            .absorb_covered_devices(scope, all_devices, covered)
            .await?;
        scope.ensure_current(self)?;
        if !still_missing.is_empty()
            && let Some(refusal) = shared_refusal_for(wait, &still_missing, group)
        {
            return Err(refusal_error(&refusal));
        }
        Ok((still_missing, seq))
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
    ) -> Result<u64, DeviceSyncError> {
        let probe_seq = self.device_topology.current();
        let (devices, mut still_missing) = race_scope_shutdown(
            scope,
            Box::pin(self.get_devices_from_registry_batch_ref(subjects)),
        )
        .await?;
        wacore::types::jid::sort_dedup_by_user(&mut still_missing);
        *all_devices = devices;
        *pending = still_missing;
        unresolved.clear();
        Ok(probe_seq)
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
    ) -> Result<(Vec<Jid>, u64), DeviceSyncError> {
        let probe_seq = self.device_topology.current();
        let (devices, still_missing) = race_scope_shutdown(
            scope,
            Box::pin(self.get_devices_from_registry_batch(covered)),
        )
        .await?;
        self.remove_superseded_raced(scope, all_devices, &devices)
            .await?;
        all_devices.extend(devices);
        Ok((still_missing, probe_seq))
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
        self.fetch_user_devices_with_freshness(jids.into(), crate::cache::Freshness::Refresh, None)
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
            .fetch_group_user_devices(&users, crate::cache::Freshness::Refresh, None)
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
        lease: Option<FlightLeaseShare>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        if jids.is_empty() {
            return Ok(Vec::new());
        }
        let mut recovery_budget = GroupAdvRecoveryBudget {
            remaining: GROUP_ADV_RECOVERY_LIMIT,
            attempted: std::collections::HashSet::new(),
        };
        let mut pending: Option<Vec<Jid>> = None;
        for _ in 0..DEVICE_REFRESH_MAX_ATTEMPTS {
            let generation = self.device_topology.current();
            let authentication_epoch = self.signal_cache.identity_continuity.primary_snapshot();
            let attempt = pending.as_deref().unwrap_or(jids);
            let response = match self
                .execute_streaming(DeviceListSpec::new(
                    attempt.to_vec(),
                    self.generate_request_id(),
                ))
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    return Err(wrap_server_refusal(error.into(), attempt, false));
                }
            };
            self.recover_group_adv_identities(&response, &mut recovery_budget, lease.clone())
                .await;
            if let Some(devices) = self
                .try_process_group_device_list_response_in_epoch(
                    &response,
                    jids,
                    generation,
                    authentication_epoch,
                    freshness,
                    lease.clone(),
                )
                .await?
            {
                return Ok(devices);
            }
            if freshness == crate::cache::Freshness::CachePreferred {
                // A concurrent publication can satisfy the original cache miss.
                // Keep its current records and query only the unresolved accounts.
                let (devices, missing) = self.get_devices_from_registry_batch_ref(jids).await;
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
        lease: Option<FlightLeaseShare>,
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
                std::sync::Arc::from(vec![list.user.clone()]),
                crate::cache::Freshness::Refresh,
                lease.clone(),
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
            None,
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
        lease: Option<FlightLeaseShare>,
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
            lease,
        )
        .await
    }

    async fn fetch_user_devices_with_lease(
        &self,
        jids: std::sync::Arc<[Jid]>,
        lease: Option<FlightLeaseShare>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        self.fetch_user_devices_with_freshness(jids, crate::cache::Freshness::CachePreferred, lease)
            .await
    }

    async fn fetch_user_devices(&self, jids: Vec<Jid>) -> Result<Vec<Jid>, DeviceSyncError> {
        self.fetch_user_devices_with_lease(jids.into(), None).await
    }

    /// Force a network device fetch for unknown-device senders while
    /// retaining the prior record and type. The verified reply then
    /// compares against that evidence, so a real account-type change
    /// still retires stale companions. Omitted users stay untouched
    /// and a failed query keeps the old roster for the next attempt.
    pub(crate) async fn refresh_devices_from_network(
        &self,
        jids: &[Jid],
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        let mut jids: Vec<Jid> = jids.iter().map(|jid| jid.to_non_ad()).collect();
        wacore::types::jid::sort_dedup_by_user(&mut jids);
        self.fetch_user_devices(jids).await
    }

    /// Retry one failed ADV identity authoritatively, then rebuild its batch.
    #[inline(never)]
    fn fetch_user_devices_with_freshness(
        &self,
        jids: std::sync::Arc<[Jid]>,
        freshness: crate::cache::Freshness,
        lease: Option<FlightLeaseShare>,
    ) -> wacore::runtime::BoxFuture<'_, Result<Vec<Jid>, DeviceSyncError>> {
        // Cache misses and explicit refreshes reuse one retry/recovery body.
        Box::pin(async move {
            let originals = jids.clone();
            match self
                .fetch_user_devices_once(jids, freshness, lease.clone(), false)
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
                            true,
                        )
                        .await;
                    let refreshed = match refreshed {
                        Ok(devices) => devices,
                        Err(error) => {
                            match self
                                .recover_ordinary_adv_identity(error, lease.clone())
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
                    if !self.device_list_contains_user(&devices, &user).await {
                        // Partial replies may omit an unchanged user. Read its
                        // current record, since notifications may have superseded
                        // the targeted refresh while this batch was in flight.
                        let (current, missing) = self
                            .get_devices_from_registry_batch(vec![user.clone()])
                            .await;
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
    fn recover_ordinary_adv_identity(
        &self,
        error: DeviceSyncError,
        lease: Option<FlightLeaseShare>,
    ) -> wacore::runtime::BoxFuture<'_, Result<Vec<Jid>, DeviceSyncError>> {
        // Group and individual refreshes share the full authenticated recovery
        // state machine, including its network request and owned publication.
        Box::pin(async move {
            let DeviceSyncErrorKind::AdvVerification(failure) = error.kind() else {
                return Err(error);
            };
            if failure.hosted {
                return Err(error);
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
            let identity = self.fetch_adv_account_identity(user).await?;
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
                        lease,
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

    /// Fetch and verify a device list without starting ADV recovery recursively.
    #[inline(never)]
    fn fetch_user_devices_once(
        &self,
        mut subjects: std::sync::Arc<[Jid]>,
        freshness: crate::cache::Freshness,
        lease: Option<FlightLeaseShare>,
        targeted_recovery: bool,
    ) -> wacore::runtime::BoxFuture<'_, Result<Vec<Jid>, DeviceSyncError>> {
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
                let topology_generation = self.device_topology.current();
                let sid = self.generate_request_id();
                let authentication_epoch = self.signal_cache.identity_continuity.primary_snapshot();
                let response = match if complete {
                    self.execute_streaming(
                        DeviceListSpec::new(subjects.to_vec(), sid).require_complete_response(),
                    )
                    .await
                } else {
                    self.execute_streaming(DeviceListSpec::new(subjects.to_vec(), sid))
                        .await
                } {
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

                let processed = self
                    .try_process_refreshed_device_list_response_in_epoch(
                        &response,
                        freshness,
                        topology_generation,
                        authentication_epoch,
                        lease.clone(),
                    )
                    .await;
                if let Some(devices) = processed? {
                    return Ok(devices);
                }
                if !complete {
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
                                    authentication_epoch,
                                    lease.clone(),
                                )
                                .await;
                        }
                    }
                }
                if attempt + 1 == DEVICE_REFRESH_MAX_ATTEMPTS {
                    return Err(DeviceSyncErrorKind::AuthoritativeRefreshConflict.into());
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
            self.signal_cache.identity_continuity.primary_snapshot(),
            None,
        )
        .await
    }

    async fn process_device_list_response_in_epoch(
        &self,
        response: &DeviceListResponse,
        freshness: crate::cache::Freshness,
        authentication_epoch: Option<u64>,
        lease: Option<FlightLeaseShare>,
    ) -> Result<Vec<Jid>, DeviceSyncError> {
        self.apply_device_list_response_in_epoch(
            response,
            freshness.into(),
            None,
            None,
            authentication_epoch,
            lease,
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
        lease: Option<FlightLeaseShare>,
    ) -> Result<Option<Vec<Jid>>, DeviceSyncError> {
        self.apply_device_list_response_in_epoch(
            response,
            freshness.into(),
            Some(topology_generation),
            None,
            authentication_epoch,
            lease,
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
    #[allow(clippy::too_many_arguments)]
    fn apply_device_list_response_in_epoch<'a>(
        &'a self,
        response: &'a DeviceListResponse,
        mode: DeviceListApplyMode,
        topology_generation: Option<u64>,
        group_users: Option<&'a [Jid]>,
        authentication_epoch: Option<u64>,
        lease: Option<FlightLeaseShare>,
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<Vec<Jid>>, DeviceSyncError>> {
        // Share admission and hosted-worker dispatch across strict, cached and
        // group response callers, just as the guarded publication body is shared.
        Box::pin(async move {
            let prepared = DeviceListAuthentication {
                prepared: self.prepare_device_list_identities(response, mode).await?,
                primary_epoch: authentication_epoch,
                lease,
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
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<Vec<Jid>>, DeviceSyncError>> {
        Box::pin(async move {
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
                    self.stage_device_list_identities(
                        response,
                        mode,
                        &identities,
                        &mapping_guard,
                        &registry_guard,
                        maintenance.is_none(),
                    )
                    .await?,
                )
            };
            let response = staged.as_ref().map_or(response, |staged| &staged.response);
            if let Some(recovered) = recovered_identity {
                recovered
                    .snapshot
                    .validate_primary_epoch(&self.signal_cache.identity_continuity)?;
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
            let stale_priors = staged.as_ref().map(|staged| {
                staged
                    .response
                    .device_lists
                    .iter()
                    .zip(&staged.stale_priors)
                    .filter(|(list, _)| !rejected.contains(&&list.user))
                    .map(|(_, prior)| prior.clone())
                    .collect::<Vec<_>>()
            });
            let plan = Box::pin(self.plan_device_list_response_guarded(
                &accepted,
                mode,
                &registry_guard,
                identities,
                maintenance,
                DeviceListPlanEvidence {
                    proofs: proofs.as_deref(),
                    stale_priors: stale_priors.as_deref(),
                },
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
        let mut proofs = vec![None; response.device_lists.len()];
        let mut stale_priors: Vec<Option<(Jid, wacore::store::traits::DeviceListRecord)>> =
            vec![None; response.device_lists.len()];
        // Stored type per account address, for resolving type-only
        // maintenance against the batch's final accepted type.
        let mut stored_type_by_user: HashMap<Jid, Option<waproto::whatsapp::ADVEncryptionType>> =
            HashMap::new();
        for (position, list) in response.device_lists.iter().enumerate() {
            let user = list.user.with_device(0);
            stored_type_by_user.insert(user.clone(), stored_types[position]);
            if let Some(alias) = alias_for(&user) {
                stored_type_by_user.insert(alias.clone(), stored_types[position]);
            }
        }
        // Effective type per account from rows already staged in
        // this batch, so an unsigned flip after a signed HOSTED row
        // is admitted exactly as final planning would retire it.
        // Metadata-only staging is the only consumer.
        let mut running_types: HashMap<Jid, waproto::whatsapp::ADVEncryptionType> = HashMap::new();
        // Per-account running signed bound, mirroring final
        // planning: a duplicate row older than an accepted row in
        // this batch cannot win publication, so it must not cancel
        // maintenance debt or move the running type.
        let mut running_bounds: HashMap<Jid, i64> = HashMap::new();
        let mut retained = std::collections::HashSet::new();
        for (position, list) in response.device_lists.iter().enumerate() {
            let previous_record = projection_records.next().flatten();
            let cleanup_record = cleanup_records.next().flatten();
            let Some(bytes) = list.key_index_bytes.as_deref() else {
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
                    let base_type = running_types
                        .get(&unsigned_user)
                        .or_else(|| {
                            alias_for(&unsigned_user).and_then(|alias| running_types.get(alias))
                        })
                        .copied()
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
                            running_types.insert(
                                address.clone(),
                                waproto::whatsapp::ADVEncryptionType::E2EE,
                            );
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
            let batch_bound = running_bounds
                .get(&user)
                .or_else(|| alias_for(&user).and_then(|alias| running_bounds.get(alias)))
                .copied();
            let superseded_in_batch = batch_bound.is_some_and(|bound| signed_ts < bound);
            if prior_bound.is_some_and(|bound| signed_ts < bound) {
                // The fallback renders under the address the prior
                // roster is actually known by, never the rejected
                // reply's address for an unlearned mapping.
                stale_priors[position] = previous_record.clone().map(|prior| {
                    let address = match alias_for(&user) {
                        Some(alias) if alias.user.as_str() == prior.user.as_ref() => alias.clone(),
                        _ => user.clone(),
                    };
                    (address, prior)
                });
                proofs[position] = Some(VerifiedDeviceListEnvelope {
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
                    proofs[position] = Some(VerifiedDeviceListEnvelope {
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
                    running_types.insert(
                        address.clone(),
                        wacore::adv::effective_adv_account_type(verified.account_type()),
                    );
                    running_bounds.insert(address.clone(), signed_ts);
                }
            }
            proofs[position] = Some(VerifiedDeviceListEnvelope {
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
        let mut stale_only: std::collections::HashSet<Jid> = Default::default();
        let mut fresh_users: std::collections::HashSet<Jid> = Default::default();
        for (position, list) in response.device_lists.iter().enumerate() {
            let user = list.user.with_device(0);
            if staged_rejected(&accounts, &user) {
                continue;
            }
            if proofs[position]
                .as_ref()
                .is_some_and(|proof| proof.signed_bound.is_some())
            {
                stale_only.insert(user);
            } else if accounts.row(&user).is_none_or(|row| !row.empty) {
                fresh_users.insert(user);
            }
        }
        for user in &fresh_users {
            stale_only.remove(user);
            if let Some(alias) = alias_for(user) {
                stale_only.remove(alias);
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
            .all(|user| {
                !staged_rejected(&accounts, user)
                    && !stale_only.contains(user)
                    && accounts.row(user).is_none_or(|row| !row.empty)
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
                            && !stale_only.contains(user)
                            && accounts.row(user).is_none_or(|row| !row.empty)
                    })
                });
                for row in &mut accounts.rows {
                    row.requires_maintenance = false;
                    row.type_maintenance = false;
                }
                running_types.clear();
                running_bounds.clear();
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
                stored_type_by_user.clear();
                for (position, list) in response.device_lists.iter().enumerate() {
                    let user = list.user.with_device(0);
                    stored_type_by_user.insert(user.clone(), replan_stored_types[position]);
                    if let Some(alias) =
                        staged_mapping(&proposed, &user).or_else(|| staged_mapping(&current, &user))
                    {
                        stored_type_by_user.insert(alias.clone(), replan_stored_types[position]);
                    }
                }
                for (position, (((list, proof), previous), cleanup)) in response
                    .device_lists
                    .iter()
                    .zip(&proofs)
                    .zip(records)
                    .zip(cleanup_records)
                    .enumerate()
                {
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
                        running_bounds
                            .get(&user)
                            .or_else(|| alias.and_then(|alias| running_bounds.get(alias)))
                            .is_some_and(|bound| signed_ts < *bound)
                    });
                    if superseded_in_batch {
                        continue;
                    }
                    // Inline rather than `alias_for`: the retain above
                    // mutated `proposed`, which the closure borrows.
                    let base_type = running_types
                        .get(&user)
                        .or_else(|| {
                            staged_mapping(&proposed, &user)
                                .or_else(|| staged_mapping(&current, &user))
                                .and_then(|alias| running_types.get(alias))
                        })
                        .copied()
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
                                running_types.insert(address.clone(), effective);
                                if let Some(signed_ts) = signed_ts {
                                    running_bounds.insert(address.clone(), signed_ts);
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
                let final_type = running_types
                    .get(&row.user)
                    .or_else(|| alias.and_then(|alias| running_types.get(alias)))
                    .copied();
                let stored_type = stored_type_by_user
                    .get(&row.user)
                    .or_else(|| alias.and_then(|alias| stored_type_by_user.get(alias)))
                    .copied()
                    .flatten();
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
        let mut accepted_proofs = Vec::new();
        let mut accepted_stale_priors = Vec::new();
        for ((list, proof), stale_prior) in
            response.device_lists.iter().zip(proofs).zip(stale_priors)
        {
            if !staged_rejected(&accounts, &list.user.with_device(0)) {
                accepted_proofs.push(proof);
                accepted_stale_priors.push(stale_prior);
            }
        }
        Ok(StagedDeviceLists {
            response: accepted,
            proofs: accepted_proofs,
            stale_priors: accepted_stale_priors,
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
        self.persist_adv_bootstrap_identity_with_alias_in_epoch(primary, key, epoch, None)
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
    ) -> Result<bool, AdvIdentityPersistenceError> {
        use wacore::types::jid::JidExt;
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
        let alias = alias.map(|alias| alias.to_protocol_address());
        let backend = self.persistence_manager.backend();
        Ok(self
            .signal_cache
            .persist_identity_and_alias_in_epoch(
                &primary.to_protocol_address(),
                alias.as_ref(),
                key,
                backend.as_ref(),
                epoch,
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
    ) -> Result<PreparedDeviceListIdentities, DeviceSyncError> {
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
        let identity = match cached {
            Ok(Some(identity)) => Ok(identity),
            Ok(None) => {
                #[cfg(feature = "metrics")]
                let diag_boot_start = self.runtime.monotonic_time();
                let bootstrapped = self
                    .ensure_adv_account_identity_for_refresh(&user, mode.is_group())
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

    /// Stored account types aligned by position with `records`.
    /// Unsupported backends issue no reads and report unknown
    /// everywhere. A backend that returns the wrong count fails
    /// before any caller zips the result into writes.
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
            proofs,
            stale_priors,
        } = evidence;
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
        let track_subjects = !mode.is_group() && response.device_lists.len() > 1;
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
        let mut retained_ids = std::collections::HashSet::new();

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
        // cached device metadata it replaced.
        let mut cleanup_by_position: std::collections::HashMap<
            usize,
            (
                wacore::store::traits::DeviceListRecord,
                Vec<wacore::store::traits::DeviceInfo>,
            ),
        > = std::collections::HashMap::new();
        let mut deferred_type_resets: std::collections::HashMap<
            wacore_binary::CompactString,
            DeferredTypeReset<'_>,
        > = std::collections::HashMap::new();
        // Positions whose durable source was selected under a key the
        // reply does not name, and fallback selections by position.
        // Both stay empty on the ordinary coherent path.
        let mut backend_selected_positions: std::collections::HashSet<usize> =
            std::collections::HashSet::new();
        let mut fallback_selected_user: std::collections::HashMap<usize, std::sync::Arc<str>> =
            std::collections::HashMap::new();
        if supports_types && existing_records.iter().any(Option::is_some) {
            {
                let record_refs: Vec<Option<&wacore::store::traits::DeviceListRecord>> =
                    existing_records.iter().map(Option::as_ref).collect();
                // Canonical preference: a warm alias projection must
                // not let its older bound or type decide acceptance
                // over the canonical durable row. Divergent alias
                // devices still merge into the cleanup union below.
                let selection = self.select_durable_rows(&record_refs, true).await?;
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
                        fallback_selected_user.insert(position, backend_record.user.clone());
                    }
                    if backend_record.user.as_ref() != users[position].user.as_str() {
                        backend_selected_positions.insert(position);
                    }
                    if !crate::client::same_device_record(existing, backend_record) {
                        let union = crate::client::union_cleanup_record(backend_record, existing);
                        cleanup_by_position.insert(position, (union, existing.devices.to_vec()));
                        *slot = Some(backend_record.clone());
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
        let mut running_types: Option<
            std::collections::HashMap<
                wacore_binary::CompactString,
                waproto::whatsapp::ADVEncryptionType,
            >,
        > = None;
        // Signed bounds and accepted users from earlier rows of this
        // response, keyed by the canonical account the batch load
        // already resolved for each row. Duplicate rows for one
        // account under either valid alias must order against what
        // this batch already accepted, not only against the
        // pre-response row.
        let track_batch_bounds = response.device_lists.len() > 1;
        let mut batch_signed_bounds: std::collections::HashMap<
            wacore_binary::CompactString,
            (i64, Option<u32>),
        > = Default::default();
        let mut batch_accepted_users: std::collections::HashSet<wacore_binary::CompactString> =
            Default::default();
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
            let proof = proofs
                .and_then(|proofs| proofs.get(position))
                .and_then(Option::as_ref);
            let proof_signed_bound = proof.and_then(|proof| proof.signed_bound);
            let mut verified_identity = None;
            let verified_key_index = if let Some(bytes) = user_list.key_index_bytes.as_deref() {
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
                .and_then(|key| batch_signed_bounds.get(key))
                .map(|(ts, _)| *ts);
            let effective_bound = [prior_signed_bound, proof_signed_bound, batch_bound]
                .into_iter()
                .flatten()
                .max();
            if let (Some(signed), Some(bound)) = (signed_ts, effective_bound)
                && signed < bound
            {
                if batch_key.is_some_and(|key| batch_accepted_users.contains(key)) {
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
                let staged_prior = stale_priors
                    .and_then(|priors| priors.get(position))
                    .and_then(Option::as_ref);
                let (subject, prior) = match (&existing_record, staged_prior) {
                    (Some(prior), _) => (user_list.user.clone(), Some(prior.clone())),
                    (None, Some((address, prior))) => (address.clone(), Some(prior.clone())),
                    (None, None) => (user_list.user.clone(), None),
                };
                if !mode.is_group()
                    && let Some(prior) = prior
                    && !prior.devices.is_empty()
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
                        previous_identity: identities
                            .iter()
                            .filter_map(|(_, previous)| *previous)
                            .find(|previous| *previous != identity)
                            .or(previous_identity),
                        identities,
                        reset_primary_session: !hosted,
                        previous_record: if changed {
                            Some(match existing_record.take() {
                                Some(record) => {
                                    // The diverged cleanup union replaces the
                                    // backend record as the retirement base.
                                    let mut record = cleanup_by_position
                                        .remove(&position)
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
            let running_type = canonical_key.as_ref().and_then(|key| {
                running_types
                    .as_ref()
                    .and_then(|types| types.get(key).copied())
            });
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
                    } else if backend_selected_positions.contains(&position) {
                        // The selected durable row exists but carries
                        // no type. Clear explicitly so the writer
                        // cannot copy a stale alias type over it.
                        account_type_update = wacore::store::traits::DeviceAccountTypeUpdate::Clear;
                    }
                }
            }

            let (mut cleanup_record, cached_devices) = match cleanup_by_position.remove(&position) {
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
                    if reset_raw_changed {
                        pending_identity_resets.push(PendingIdentityReset {
                            user: &user_list.user,
                            previous,
                            // No replacement record will be written. Keeping the old
                            // snapshot would pair a new identity with stale devices
                            // and suppress the next authoritative network fetch.
                            invalidate_registry: true,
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
                let cached_by_id: std::collections::HashMap<
                    u16,
                    &wacore::store::traits::DeviceInfo,
                > = cached_devices
                    .as_ref()
                    .map(|cached| {
                        cached
                            .iter()
                            .map(|device| (device.device_id(), device))
                            .collect()
                    })
                    .unwrap_or_default();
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
                        && let Some(cached_device) = cached_by_id.get(&device.device_id())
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
                            &user_list.user,
                            device.device_id(),
                            device_records.len(),
                        ));
                    }
                }
            }

            if let Some(previous) = pending_identity_reset {
                let previous = cleanup_record.take().unwrap_or(previous);
                pending_identity_resets.push(PendingIdentityReset {
                    user: &user_list.user,
                    previous,
                    invalidate_registry: false,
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

            // An unsigned row that follows a signed row for this
            // account in the same batch inherits its type from that
            // row (see `running_types` below); it must also carry the
            // signed row's timestamp and raw_id, or the final record
            // silently drops the signed ordering bound.
            let running_signed = batch_key
                .and_then(|key| batch_signed_bounds.get(key))
                .copied();
            let final_raw_id = if signed_ts.is_some() {
                raw_id
            } else {
                running_signed.map_or(raw_id, |(_, raw)| raw)
            };
            let signed_provenance =
                signed_ts.is_some() || running_signed.is_some() || prior_signed_bound.is_some();
            device_records.push(wacore::store::traits::DeviceListRecord {
                user: fallback_selected_user
                    .remove(&position)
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
                batch_accepted_users.insert(key.clone());
                if let Some(signed) = signed_ts {
                    batch_signed_bounds.insert(key.clone(), (signed, raw_id));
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
                    running_types.get_or_insert_default().insert(key, effective);
                }
            }
            if track_subjects {
                accepted_subjects.push(Some(&user_list.user));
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
            let mut last_by_account =
                std::collections::HashMap::with_capacity(device_records.len());
            let mut duplicate = false;
            for (position, record) in device_records.iter().enumerate() {
                let key = self.canonical_device_record_key(&record.user).await;
                if let Some(previous) = last_by_account.insert(key, position) {
                    if track_subjects {
                        accepted_subjects[previous] = None;
                    }
                    duplicate = true;
                }
            }
            if invalidating {
                // A reset whose canonical account has an accepted
                // replacement in this batch must not invalidate that
                // replacement after publication. Decided once here,
                // by canonical identity, for both alias directions.
                for reset in &mut pending_identity_resets {
                    if reset.invalidate_registry {
                        let key = self.canonical_device_record_key(&reset.user.user).await;
                        if last_by_account.contains_key(&key) {
                            reset.invalidate_registry = false;
                        }
                    }
                }
            }
            let mut covered: std::collections::HashSet<(wacore_binary::CompactString, u16)> =
                std::collections::HashSet::new();
            if type_reset_pending || !deferred_type_resets.is_empty() {
                // Type retirement follows the final accepted row for
                // each canonical account, in group planning too. The
                // final row's own update and pre-loop stored type are
                // the single source for that decision, resolved on
                // demand from the winning position.
                let final_type_for =
                    |key: &wacore_binary::CompactString| match last_by_account.get(key) {
                        Some(position) => FinalAccountType::resolve(
                            account_type_updates[*position],
                            accepted_stored_types[*position],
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
                        && let Some(position) = last_by_account.get(key)
                        && !wacore::adv::usync_adv_account_type_changed(
                            accepted_stored_types[*position],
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
                                covered.insert((key.clone(), device.device_id()));
                            }
                        }
                    }
                }
                // Deferred type-only resets retire once per canonical
                // account, only when the final row really changes
                // the type. Retained companions survive otherwise.
                for (key, candidate) in deferred_type_resets {
                    let accepted = last_by_account.get(&key);
                    let keep = match accepted {
                        None => true,
                        Some(position) => match final_type_for(&key) {
                            FinalAccountType::Known(effective) => {
                                wacore::adv::usync_adv_account_type_changed(
                                    accepted_stored_types[*position],
                                    effective,
                                )
                            }
                            FinalAccountType::Unknown => true,
                        },
                    };
                    if keep {
                        for device in &candidate.previous.devices {
                            if device.device_id() != 0 {
                                covered.insert((key.clone(), device.device_id()));
                            }
                        }
                        pending_identity_resets.push(PendingIdentityReset {
                            user: candidate.user,
                            previous: candidate.previous,
                            invalidate_registry: candidate.invalidate_registry
                                && accepted.is_none(),
                            retire_before_publish: true,
                        });
                    }
                }
            }
            if duplicate || !covered.is_empty() {
                // Keep only the winning row's own removal decisions,
                // and never a companion a surviving reset already
                // retires. Source positions index accepted records,
                // the same domain as last_by_account.
                let mut canonical_by_user: std::collections::HashMap<
                    wacore_binary::CompactString,
                    wacore_binary::CompactString,
                > = std::collections::HashMap::new();
                let mut kept_removals = Vec::with_capacity(pending_removals.len());
                for (user, device_id, source_position) in pending_removals.drain(..) {
                    let key = match canonical_by_user.get(&user.user) {
                        Some(key) => key.clone(),
                        None => {
                            let key = self.canonical_device_record_key(&user.user).await;
                            canonical_by_user.insert(user.user.clone(), key.clone());
                            key
                        }
                    };
                    let source_wins =
                        !duplicate || last_by_account.get(&key) == Some(&source_position);
                    if source_wins && !covered.contains(&(key, device_id)) {
                        kept_removals.push((user, device_id, source_position));
                    }
                }
                pending_removals = kept_removals;
            }
            if track_subjects && device_records.len() > 1 && duplicate {
                fetched_devices.clear();
                for (subject, record) in accepted_subjects.into_iter().zip(&device_records) {
                    if let Some(subject) = subject {
                        fetched_devices.extend(record.devices.iter().map(|device| {
                            subject.with_device_hosting(device.device_id(), device.is_hosted())
                        }));
                    }
                }
            }
        }

        // Return each stale fallback only when no current row for
        // its account won the batch; the accepted row's devices are
        // already in `fetched_devices`.
        if !stale_fallbacks.is_empty() {
            let mut returned: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for (canonical, subject, prior) in &stale_fallbacks {
                if batch_accepted_users.contains(canonical) || !returned.insert(canonical.as_str())
                {
                    continue;
                }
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
            fetched_devices,
            device_records,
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
    ) -> Result<(), DeviceSyncError> {
        for device in &reset.previous.devices {
            if device.device_id() != 0
                && let Err(e) = self
                    .delete_sender_key_rows_for_device(&reset.user.user, device.device_id())
                    .await
            {
                self.sender_key_device_cache
                    .invalidate_entries_for_device(&reset.user.user, device.device_id())
                    .await;
                return Err(e.into());
            }
        }
        maintenance
            .clear_device_record(&reset.user.user, &reset.previous)
            .await?;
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
            fetched_devices,
            device_records,
            account_type_updates,
            identity_updates,
            pending_identity_resets,
            pending_removals,
        } = plan;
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
            self.retire_device_reset(reset, maintenance.ok_or(DeviceListMaintenanceRequired)?)
                .await?;
            if reset.invalidate_registry {
                self.try_invalidate_device_cache_guarded(&reset.user.user, guard)
                    .await?;
            }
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
        self.update_device_lists_guarded_with_account_types(
            device_records,
            account_type_updates,
            guard,
        )
        .await?;
        for (user, device_id, _source_position) in pending_removals {
            if device_id != 0 {
                let maintenance = maintenance.ok_or(DeviceListMaintenanceRequired)?;
                self.delete_sessions_for_devices_unflushed(&user.user, &[device_id])
                    .await;
                maintenance.flush().await?;
            }
            if let Err(e) = self
                .delete_sender_key_rows_for_device(&user.user, device_id)
                .await
            {
                // The replacement records are already durable; bias the live
                // cache toward redistribution so a removed-then-readded device
                // cannot ride a stale warm mark past the SKDM it needs.
                self.sender_key_device_cache
                    .invalidate_entries_for_device(&user.user, device_id)
                    .await;
                return Err(e.into());
            }
        }
        for reset in pending_identity_resets
            .iter()
            .filter(|reset| !reset.retire_before_publish)
        {
            self.retire_device_reset(reset, maintenance.ok_or(DeviceListMaintenanceRequired)?)
                .await?;
            if reset.invalidate_registry {
                self.invalidate_device_cache_guarded(&reset.user.user, guard)
                    .await;
            }
        }

        Ok(fetched_devices)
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
        let response = self.execute_streaming(spec).await?;
        // `process_device_list_response` only touches users the server actually
        // returned, so unchanged (omitted) own devices keep their cache.
        let devices = self
            .process_device_list_response_in_epoch(
                &response,
                crate::cache::Freshness::CachePreferred,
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

    /// WA Web: `doPendingDeviceSync()` — flush batched unknown-device users.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.usync.flush_pending_device_sync",
            level = "debug",
            skip_all
        )
    )]
    pub(crate) async fn flush_pending_device_sync(&self) {
        let pending = self.pending_device_sync.take_all();
        if pending.is_empty() {
            return;
        }

        debug!("Flushing pending device sync for {} users", pending.len());

        // Force the network fetch without deleting prior records.
        // The reply compares against them, and a failed query keeps
        // the old roster and type as retry evidence.
        match self.refresh_devices_from_network(&pending).await {
            Ok(devices) => {
                debug!(
                    "Pending device sync completed: {} devices across {} users",
                    devices.len(),
                    pending.len()
                );
            }
            Err(e) => {
                warn!(
                    "Pending device sync failed, re-enqueueing {} users: {e:?}",
                    pending.len()
                );
                for jid in &pending {
                    self.pending_device_sync.add(jid);
                }
            }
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
                            .fetch_user_devices_with_freshness(
                                std::sync::Arc::from(vec![user]),
                                freshness,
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
                signed_bytes: Some(signed_for(second_wire, vec![1, 2])),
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
        let response_with = |user: &Jid, signed: Vec<u8>| DeviceListResponse {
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
                signed_bytes: Some(crate::test_utils::sign_adv_key_index(
                    waproto::codec::adv_key_index_list_to_vec(&details),
                )),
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
                signed_bytes: Some(signed_divergent_key_index(incoming_wire, 1, valid)),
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
            signed_bytes: Some(signed_divergent_key_index(Type::HOSTED, 1, &[7, 9])),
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
    ) -> Vec<u8> {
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

    /// Establish E2EE `[0, 7]`, then publish `[0, 7, 9]` to the cache
    /// only through a typed write that fails before the backend commit.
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
                PlannerSummary {
                    removals: plan
                        .pending_removals
                        .iter()
                        .map(|(_, device_id, _)| *device_id)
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
        let response_with =
            |devices: Vec<wacore::usync::UsyncDevice>, signed: Vec<u8>| DeviceListResponse {
                device_lists: vec![wacore::usync::UserDeviceList {
                    user: user.clone(),
                    devices,
                    phash: None,
                    key_index_bytes: Some(signed),
                }],
                lid_mappings: Vec::new(),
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
            signed_bytes: Some(signed_divergent_key_index(Type::HOSTED, 1, &[7])),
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
            signed_bytes: Some(signed_custom(Type::E2EE, 2, &[1])),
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
        let b_row = |key_index: u32, signed: Vec<u8>| wacore::usync::UserDeviceList {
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
                .map(|(_, device_id, _)| *device_id)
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
                                    .bytes(signed_divergent_key_index(wire, 1, &valid_indexes))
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

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let user = Jid::pn("12025550176");
        let group = "120363000000000176@g.us";
        let session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;
        client.pending_device_sync.add(&user);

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

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let user = Jid::pn("12025550177");
        let group = "120363000000000177@g.us";
        let session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;
        client.pending_device_sync.add(&user);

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
        assert_eq!(
            client.pending_device_sync.take_all(),
            vec![user],
            "a failed flush re-enqueues the user"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn offline_unknown_device_omission_keeps_prior_evidence() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let user = Jid::pn("12025550178");
        let group = "120363000000000178@g.us";
        let session7 = seed_prior_e2ee_unknown_device(&client, &user, group).await;
        client.pending_device_sync.add(&user);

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
        assert_eq!(client.pending_device_sync.len(), 0);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn offline_unknown_device_without_prior_fetches_normally() {
        use crate::test_utils::{answer_iq, decode_sent_iq};
        use waproto::whatsapp::ADVEncryptionType as Type;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let user = Jid::pn("12025550179");
        crate::test_utils::seed_adv_primary(&client, &user).await;
        client.pending_device_sync.add(&user);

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

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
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

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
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
            signed_bytes: Some(signed_divergent_key_index(Type::HOSTED, 1, &[7])),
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
            signed_bytes: Some(signed_divergent_key_index(Type::HOSTED, 1, &[7])),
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
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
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
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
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
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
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
            signed_bytes: Some(signed_divergent_key_index(Type::HOSTED, 1, &[7])),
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
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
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
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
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
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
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
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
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
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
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
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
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

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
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
                tokio::spawn(async move { client.fetch_user_devices(users).await })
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
                        .fetch_user_devices_with_freshness(
                            std::sync::Arc::from(vec![user]),
                            freshness,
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
}
