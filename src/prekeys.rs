//! Pre-key management for Signal Protocol.
//!
//! Pre-key IDs use a persistent monotonic counter (Device::next_pre_key_id)
//! matching WhatsApp Web's NEXT_PK_ID pattern. IDs only increase to prevent
//! collisions when prekeys are consumed non-sequentially from the store.
use wacore::types::byte_roles::IdentityKeyBytes;

use crate::client::Client;
use futures::FutureExt as _;
use log;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use wacore::iq::prekeys::{
    DigestKeyBundleSpec, IdentityKeyEntry, IdentityKeysSpec, PreKeyCountSpec, PreKeyFetchReason,
    PreKeyFetchSpec, PreKeyParseError, PreKeyUploadSpec,
};
use wacore::libsignal::protocol::{IdentityKey, KeyPair, PreKeyBundle, PublicKey};
use wacore::libsignal::store::record_helpers::encode_pre_key_record_to;
use wacore::store::commands::DeviceCommand;
use wacore::store::traits::{PackedPreKeys, PreKeyUploadState};
use wacore_binary::Jid;

pub use wacore::prekeys::PreKeyUtils;

/// Default number of one-time pre-keys generated and uploaded per batch.
/// Mirrors WA Web's UPLOAD_KEYS_COUNT (`WAWebUploadPreKeysJob`).
pub(crate) const DEFAULT_WANTED_PRE_KEY_COUNT: usize = 812;

const MIN_PRE_KEY_COUNT: usize = 5;

pub(crate) const ADV_BOOTSTRAP_CONCURRENCY: usize = 8;

/// Cold members asked for in one identity IQ before a group refresh.
/// WhatsApp Web's `getAndStoreIdentityKeys` sends every missing wid in a
/// single IQ with no chunking; 100 is the largest batch measured accepted
/// live (#2265: 112 accounts in two chunks, 432 ms), so the stanza stays
/// bounded at a proven size instead of growing with the group.
const COLD_IDENTITY_BATCH_SIZE: usize = 100;

/// How long a batched identity key may wait for its per-account bootstrap.
/// Web persists the answer immediately; here verification and persistence
/// stay on the per-account path, so the key is only parked long enough for
/// the refresh that asked for it to reach that member.
const PARKED_IDENTITY_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// Cover a burst of group sends while limiting how long a recovered
/// contact can go without a fresh single lookup. Batches always retry.
const GROUP_IDENTITY_MISS_TTL: std::time::Duration = std::time::Duration::from_secs(60);
const GROUP_IDENTITY_MISS_CAPACITY: u64 = 1024;

/// Total time a group refresh may spend on speculative identity batches,
/// admission included, before falling through to the per-member path. The
/// batch is an optimization over lookups that still run afterwards, so a
/// stalled batch must not hold the refresh for the IQ timeout per chunk;
/// live batches answer in well under a second (#2265).
const COLD_IDENTITY_BATCH_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(thiserror::Error)]
pub(crate) enum AdvPrimaryBundleError {
    #[error("primary identity unavailable for ADV verification")]
    Missing,
    /// The identity query succeeded and carried no entry for the contact.
    /// Unlike `Missing`, the completed answer proves the lookup ran to
    /// completion, which is what lets a later device-list query be skipped.
    #[error("primary identity absent from the identity query response")]
    Absent,
    #[error("could not authenticate primary bundle: {0}")]
    Invalid(#[source] PrimaryIdentityError),
}

impl std::fmt::Debug for AdvPrimaryBundleError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// A bootstrapped primary key plus the alias it was queried under, when the
/// query ran under a phone number's LID alias. Persistence binds the key to
/// that alias so a mapping change during the lookup cannot pair the answer
/// with a different owner.
pub(crate) struct QueriedAccountIdentity {
    pub key: IdentityKeyBytes,
    pub alias: Option<Jid>,
    /// Identity epoch a group-refresh batch fetched this key in, when the
    /// key came from that batch. Persistence must run in this epoch, not a
    /// fresh one, so its continuity check covers the whole interval since
    /// the batch asked. `None` means the key was queried just now and the
    /// caller's epoch already covers it.
    pub parked_epoch: Option<Option<u64>>,
}

pub(crate) enum AdvIdentityQueryError {
    Iq(Box<crate::request::IqError>),
    Bundle(Box<AdvPrimaryBundleError>),
    Identity(Box<wacore::iq::prekeys::IdentityKeyUserError>),
}

impl std::fmt::Debug for AdvIdentityQueryError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::fmt::Display for AdvIdentityQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Iq(error) => std::fmt::Display::fmt(error, f),
            Self::Bundle(error) => std::fmt::Display::fmt(error, f),
            Self::Identity(error) => std::fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for AdvIdentityQueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Iq(error) => Some(error.as_ref()),
            Self::Bundle(error) => Some(error.as_ref()),
            Self::Identity(error) => Some(error.as_ref()),
        }
    }
}

impl From<crate::request::IqError> for AdvIdentityQueryError {
    fn from(error: crate::request::IqError) -> Self {
        Self::Iq(Box::new(error))
    }
}

impl From<AdvPrimaryBundleError> for AdvIdentityQueryError {
    fn from(error: AdvPrimaryBundleError) -> Self {
        Self::Bundle(Box::new(error))
    }
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum PrimaryIdentityError {
    #[error("{0}")]
    Signal(#[from] wacore::libsignal::protocol::SignalProtocolError),
    #[error("invalid primary signed prekey signature length")]
    InvalidSignatureLength,
    #[error("invalid primary signed prekey signature")]
    InvalidSignature,
}

impl std::fmt::Debug for PrimaryIdentityError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum CachedAdvIdentityError {
    #[error("{0}")]
    Store(#[source] wacore::error::BoxedErrorSource<wacore::store::error::StoreError>),
    #[error("invalid stored primary identity")]
    InvalidStored,
    #[error("invalid paired primary identity")]
    InvalidPaired,
}

impl std::fmt::Debug for CachedAdvIdentityError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl From<wacore::store::error::StoreError> for CachedAdvIdentityError {
    fn from(error: wacore::store::error::StoreError) -> Self {
        Self::Store(wacore::error::BoxedErrorSource::new(error))
    }
}

/// Failure while allocating, persisting or uploading prekeys.
pub struct PreKeyUploadError(Box<PreKeyUploadErrorKind>);

impl PreKeyUploadError {
    pub fn new(kind: PreKeyUploadErrorKind) -> Self {
        Self(Box::new(kind))
    }

    pub fn kind(&self) -> &PreKeyUploadErrorKind {
        &self.0
    }

    pub fn into_kind(self) -> PreKeyUploadErrorKind {
        *self.0
    }
}

impl std::fmt::Display for PreKeyUploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&*self.0, f)
    }
}

impl std::fmt::Debug for PreKeyUploadError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)?;
        let mut source = std::error::Error::source(&*self.0).and_then(|error| error.source());
        for _ in 0..16 {
            let Some(error) = source else { break };
            write!(f, ": {error}")?;
            source = error.source();
        }
        Ok(())
    }
}

impl std::error::Error for PreKeyUploadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.0)
    }
}

/// The operation that prevented a prekey upload.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum PreKeyUploadErrorKind {
    #[error("{0}")]
    Store(#[source] wacore::store::error::StoreError),
    #[error("{0}")]
    Signal(#[source] wacore::libsignal::protocol::SignalProtocolError),
    #[error("{0}")]
    Curve(#[source] wacore::libsignal::core::CurveError),
    #[error("{0}")]
    Decode(#[source] waproto::protobuf::DecodeError),
    #[error("{0}")]
    Iq(#[source] crate::request::IqError),
    #[error("failed to flush prekey watermarks: {0}")]
    FlushWatermarks(#[source] wacore::store::error::StoreError),
    #[error("failed to flush prekey watermark after mark: {0}")]
    FlushMarkedWatermark(#[source] wacore::store::error::StoreError),
    #[error("failed to flush abandon watermark: {0}")]
    FlushAbandonWatermark(#[source] wacore::store::error::StoreError),
    #[error("no prekey available to upload")]
    NoPrekey,
    #[error("no decodable prekey available to upload")]
    NoDecodablePrekey,
    #[error("record missing public key")]
    MissingPublicKey,
    #[error("Connection lost during pre-key upload retry")]
    ConnectionLost,
}

impl std::fmt::Debug for PreKeyUploadErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

macro_rules! prekey_upload_error_from {
    ($($source:ty => $variant:ident),+ $(,)?) => {
        $(impl From<$source> for PreKeyUploadError {
            fn from(error: $source) -> Self {
                Self::new(PreKeyUploadErrorKind::$variant(error))
            }
        })+
    };
}

prekey_upload_error_from!(
    wacore::store::error::StoreError => Store,
    wacore::libsignal::protocol::SignalProtocolError => Signal,
    wacore::libsignal::core::CurveError => Curve,
    waproto::protobuf::DecodeError => Decode,
    crate::request::IqError => Iq,
);

/// Separate from Signal locks: a slow cold lookup must not block a warm
/// companion waiting for offline-processing admission. Only active flights
/// remain registered; a lease releases its joiners even when cancelled.
pub(crate) struct AdvBootstrapRegistry {
    flights: std::sync::Mutex<std::collections::HashMap<(u64, Jid), Arc<AdvBootstrapFlight>>>,
    queries: async_lock::Semaphore,
    /// Identity keys a group-refresh batch already fetched, by LID primary,
    /// waiting for the per-account bootstrap that verifies and persists
    /// them. Taken once; a primary-identity change for that account (or
    /// its alias) since the batch, or the TTL, discards them.
    parked: std::sync::Mutex<std::collections::HashMap<Jid, ParkedIdentityKey>>,
    group_misses: std::sync::OnceLock<Box<GroupIdentityMisses>>,
    /// Keep device-list queries in the lazy registry so clients that
    /// only attach ACK delivery need no discovery state.
    pub(crate) device_list_flights: crate::usync::DeviceListFlights,
    /// Cold PN-to-LID lookups in flight from the DM send path, keyed by
    /// (connection generation, own PN, own LID, bare peer PN). An entry
    /// exists only while its leader fetches; the lease removes it on
    /// completion or drop, so nothing is remembered past the live
    /// query. The flight type lives with the lookup it shares in
    /// `send/mod.rs`.
    pub(crate) lid_flights:
        std::sync::Mutex<std::collections::HashMap<LidFlightKey, Arc<crate::send::LidQueryFlight>>>,
}

type GroupIdentityMisses = crate::portable_cache::SyncTtlCache<Jid, GroupIdentityMiss>;

/// Scope of one cold LID lookup flight: the connection generation and
/// own account identity it started under, plus the peer it asks about.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct LidFlightKey {
    pub(crate) generation: u64,
    pub(crate) account_revision: u64,
    pub(crate) account_pn: Option<Jid>,
    pub(crate) account_lid: Option<Jid>,
    pub(crate) peer: Jid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GroupIdentityMiss {
    generation: u64,
    primary_epoch: u64,
    mapping_epoch: u64,
    topology_generation: u64,
    /// The identity query succeeded without an entry for the contact.
    /// Only then may a later device-list query be skipped; an errored
    /// entry keeps the #2314 identity-stage reuse but no more.
    answered_absent: bool,
}

struct ParkedIdentityKey {
    key: IdentityKeyBytes,
    epoch: Option<u64>,
    /// Connection generation that fetched the answer; the registry
    /// outlives reconnects, the answer must not.
    generation: u64,
    expires_at: wacore::time::Instant,
}

impl Default for AdvBootstrapRegistry {
    fn default() -> Self {
        Self {
            flights: Default::default(),
            queries: async_lock::Semaphore::new(ADV_BOOTSTRAP_CONCURRENCY),
            parked: Default::default(),
            group_misses: Default::default(),
            device_list_flights: crate::usync::DeviceListFlights::new(),
            lid_flights: Default::default(),
        }
    }
}

#[derive(thiserror::Error)]
pub(crate) enum AdvBootstrapError {
    #[error("connection changed during ADV bootstrap")]
    ScopeChanged,
    #[error("connection closed during ADV bootstrap")]
    ConnectionClosed,
    #[error("ADV persistence admission closed")]
    AdmissionClosed,
    #[error("client ownership unavailable during bootstrap")]
    ClientOwnershipUnavailable,
    #[error("bootstrap identity worker stopped")]
    WorkerStopped,
    #[error("ADV persistence worker stopped")]
    PersistenceWorkerStopped,
    #[error("{0}")]
    Cached(#[from] CachedAdvIdentityError),
    #[error("{0}")]
    Query(#[from] AdvIdentityQueryError),
    #[error("{0}")]
    Persistence(#[source] crate::usync::AdvIdentityPersistenceError),
    #[error("{0}")]
    Conflict(#[from] crate::usync::DeviceListIdentityConflict),
    #[error("{0}")]
    Shared(#[source] Arc<AdvBootstrapError>),
}

impl std::fmt::Debug for AdvBootstrapError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl From<crate::usync::AdvIdentityPersistenceError> for AdvBootstrapError {
    fn from(error: crate::usync::AdvIdentityPersistenceError) -> Self {
        match error {
            crate::usync::AdvIdentityPersistenceError::Conflict(c) => Self::Conflict(c),
            crate::usync::AdvIdentityPersistenceError::Account(
                crate::usync::DeviceListIdentityError::Conflict(c),
            ) => Self::Conflict(c),
            e => Self::Persistence(e),
        }
    }
}

impl From<crate::usync::DeviceListIdentityError> for AdvBootstrapError {
    fn from(error: crate::usync::DeviceListIdentityError) -> Self {
        match error {
            crate::usync::DeviceListIdentityError::Cached(e) => Self::Cached(e),
            crate::usync::DeviceListIdentityError::Conflict(e) => Self::Conflict(e),
        }
    }
}

impl From<crate::usync::AdvBootstrapPersistenceError> for AdvBootstrapError {
    fn from(error: crate::usync::AdvBootstrapPersistenceError) -> Self {
        match error {
            crate::usync::AdvBootstrapPersistenceError::ClientOwnershipUnavailable => {
                Self::ClientOwnershipUnavailable
            }
            crate::usync::AdvBootstrapPersistenceError::WorkerStopped => Self::WorkerStopped,
            crate::usync::AdvBootstrapPersistenceError::ScopeChanged => Self::ScopeChanged,
            crate::usync::AdvBootstrapPersistenceError::AdmissionClosed => Self::AdmissionClosed,
            crate::usync::AdvBootstrapPersistenceError::Persistence(e) => e.into(),
        }
    }
}

type AdvBootstrapResult = Result<IdentityKeyBytes, Arc<AdvBootstrapError>>;

struct AdvBootstrapFlight {
    result: std::sync::Mutex<Option<AdvBootstrapResult>>,
    released: async_channel::Receiver<std::convert::Infallible>,
}

struct AdvBootstrapLease {
    registry: Arc<AdvBootstrapRegistry>,
    key: (u64, Jid),
    flight: Arc<AdvBootstrapFlight>,
    _release: async_channel::Sender<std::convert::Infallible>,
}

impl Drop for AdvBootstrapLease {
    /// Remove only this lease's flight so cancellation wakes joiners without erasing a replacement.
    fn drop(&mut self) {
        let mut flights = self
            .registry
            .flights
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if flights
            .get(&self.key)
            .is_some_and(|flight| Arc::ptr_eq(flight, &self.flight))
        {
            flights.remove(&self.key);
        }
    }
}

impl AdvBootstrapRegistry {
    /// Lower bound for owned heap: registry, retained map capacity, keys and
    /// registered flights. Runtime/channel waiter allocations and the opaque
    /// allocation behind an error are deliberately not estimated.
    pub(crate) fn retained_bytes(&self) -> usize {
        use wacore::stats::HeapSize;
        let flights = self.flights.lock().unwrap_or_else(|p| p.into_inner());
        let parked = self.parked.lock().unwrap_or_else(|p| p.into_inner());
        let lid_flights = self.lid_flights.lock().unwrap_or_else(|p| p.into_inner());
        size_of::<Self>()
            + 2 * size_of::<usize>()
            + self.group_misses.get().map_or(0, |misses| {
                size_of::<GroupIdentityMisses>()
                    + misses.memory_stats(|jid, _| jid.heap_bytes()).bytes as usize
            })
            + wacore::stats::hash_table_bytes(
                flights.capacity(),
                size_of::<((u64, Jid), Arc<AdvBootstrapFlight>)>(),
            )
            + wacore::stats::hash_table_bytes(
                parked.capacity(),
                size_of::<(Jid, ParkedIdentityKey)>(),
            )
            + wacore::stats::hash_table_bytes(
                lid_flights.capacity(),
                size_of::<(LidFlightKey, Arc<crate::send::LidQueryFlight>)>(),
            )
            + lid_flights
                .keys()
                .map(|key| {
                    // The map and leader lease each own the key.
                    2 * (key.account_pn.as_ref().map_or(0, HeapSize::heap_bytes)
                        + key.account_lid.as_ref().map_or(0, HeapSize::heap_bytes)
                        + key.peer.heap_bytes())
                        + size_of::<crate::send::LidQueryFlight>()
                        + 2 * size_of::<usize>()
                })
                .sum::<usize>()
            + parked
                .keys()
                .map(|primary| primary.heap_bytes())
                .sum::<usize>()
            + flights
                .keys()
                .map(|(_, primary)| {
                    // The map and leader lease each own the account key.
                    2 * primary.heap_bytes()
                        + size_of::<AdvBootstrapFlight>()
                        + 2 * size_of::<usize>()
                })
                .sum::<usize>()
            + self.device_list_flights.retained_bytes()
    }

    fn park_identity_keys(
        &self,
        epoch: Option<u64>,
        generation: u64,
        now: wacore::time::Instant,
        keys: impl IntoIterator<Item = (Jid, IdentityKeyBytes)>,
    ) {
        let mut parked = self.parked.lock().unwrap_or_else(|p| p.into_inner());
        // Expired entries nobody consumed must not accumulate across refreshes.
        parked.retain(|_, entry| entry.expires_at > now);
        for (primary, key) in keys {
            parked.insert(
                primary,
                ParkedIdentityKey {
                    key,
                    epoch,
                    generation,
                    expires_at: now.checked_add(PARKED_IDENTITY_TTL).unwrap_or(now),
                },
            );
        }
    }

    /// Take a parked key once, inside its TTL, with the identity epoch
    /// the batch fetched it in. Whether that epoch still covers this
    /// account is the caller's per-account continuity check; comparing
    /// epochs for equality here discarded nearly every key in a cold
    /// refresh, because the snapshot is the global journal generation
    /// and every member the same refresh persists advances it (#2265).
    fn take_parked_identity_key(
        &self,
        primary: &Jid,
        generation: u64,
        now: wacore::time::Instant,
    ) -> Option<(IdentityKeyBytes, Option<u64>)> {
        let mut parked = self.parked.lock().unwrap_or_else(|p| p.into_inner());
        // An expired entry is unusable by any generation: drop it
        // even on mismatch so mismatched callers cannot pin it in
        // the map forever.
        if parked
            .get(primary)
            .is_some_and(|entry| entry.expires_at <= now)
        {
            parked.remove(primary);
            return None;
        }
        // A generation mismatch leaves the entry parked for its own
        // connection: a retired bootstrap must not consume, or even
        // remove, a key a replacement connection parked.
        if parked
            .get(primary)
            .is_none_or(|entry| entry.generation != generation)
        {
            return None;
        }
        let entry = parked.remove(primary)?;
        Some((entry.key, entry.epoch))
    }

    /// Whether any batch answer is waiting, so a warm refresh pays one
    /// lock instead of an alias lookup per member.
    fn has_parked_identity_keys(&self) -> bool {
        !self
            .parked
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
    }

    /// The epoch of a parked answer still inside its TTL, so an
    /// overlapping refresh can tell whether it already covers this
    /// primary instead of spending a second batch on it.
    fn parked_identity_epoch(
        &self,
        primary: &Jid,
        generation: u64,
        now: wacore::time::Instant,
    ) -> Option<Option<u64>> {
        self.parked
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(primary)
            .filter(|entry| entry.expires_at > now && entry.generation == generation)
            .map(|entry| entry.epoch)
    }

    /// Join an account/generation flight, or become its leader until the returned lease drops.
    fn claim(
        self: &Arc<Self>,
        generation: u64,
        primary: &Jid,
    ) -> Result<AdvBootstrapLease, Arc<AdvBootstrapFlight>> {
        let key = (generation, primary.clone());
        let mut flights = self.flights.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(flight) = flights.get(&key) {
            return Err(flight.clone());
        }
        let (release, released) = async_channel::bounded(1);
        let flight = Arc::new(AdvBootstrapFlight {
            result: Default::default(),
            released,
        });
        flights.insert(key.clone(), flight.clone());
        Ok(AdvBootstrapLease {
            registry: self.clone(),
            key,
            flight,
            _release: release,
        })
    }
}

/// Keep trust conflicts downcastable for per-contact group rejection; share other error sources.
fn shared_adv_bootstrap_error(error: Arc<AdvBootstrapError>) -> AdvBootstrapError {
    match error.as_ref() {
        AdvBootstrapError::Conflict(conflict) => AdvBootstrapError::Conflict(*conflict),
        _ => AdvBootstrapError::Shared(error),
    }
}

/// Reject work after shutdown or a connection-generation change, including delayed IQ replies.
pub(crate) fn ensure_adv_bootstrap_scope(
    generation: &portable_atomic::AtomicU64,
    expected: u64,
    shutdown: &wacore::runtime::ShutdownSignal,
) -> Result<(), AdvBootstrapError> {
    if shutdown.is_fired() || generation.load(Ordering::Acquire) != expected {
        return Err(AdvBootstrapError::ScopeChanged);
    }
    Ok(())
}

/// Whether `upload_pre_keys` should upload, given the `force` flag and the server's
/// reported pre-key count. The prekey-low path forces, matching WA Web's
/// `handlePreKeyLow` which uploads unconditionally, so `force` bypasses the count guard.
fn should_upload_pre_keys(force: bool, server_count: usize) -> bool {
    force || server_count < MIN_PRE_KEY_COUNT
}

/// WA Web uses 24-bit PreKey IDs (max 2^24 - 1); IDs wrap modulo this.
const MAX_PREKEY_ID: u32 = 16_777_215;

/// Next one-time prekey id to mint from the persistent monotonic counter, falling back to
/// `max_store_id + 1` on migration (when the counter is unset) and wrapping into the 24-bit
/// range. Shared by the batch upload path and the retry-receipt single-key allocation so both
/// draw from the same `NEXT_PK_ID` namespace and never collide (matching WA Web).
fn start_prekey_id(next_pre_key_id: u32, max_store_id: u32) -> u32 {
    let raw = if next_pre_key_id > 0 {
        std::cmp::max(next_pre_key_id as u64, max_store_id as u64 + 1)
    } else {
        max_store_id as u64 + 1
    };
    ((raw - 1) % MAX_PREKEY_ID as u64) as u32 + 1
}

/// One upload pass's accounting, mirroring WA Web `getOrGenPreKeys` semantics
/// (`WAWebSignalStoreApi`): the upload window starts at the FIRST_UNUPLOAD
/// watermark and re-offers leftover generated-but-unuploaded keys, generating
/// only enough new ones to reach the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PreKeyUploadPlan {
    /// First id of the upload window (the FIRST_UNUPLOAD watermark after
    /// migration init / self-heal).
    window_start: u32,
    /// Leftover generated-but-unuploaded keys already in the store.
    available: u32,
    /// New keys to generate (`wanted - available`, floored at 0).
    gen_count: u32,
    /// First id of the newly generated range (`window_start + available`).
    gen_start: u32,
    /// NEXT_PK_ID after generation (`gen_start + gen_count`).
    new_next: u32,
}

fn prekey_watermarks_need_recovery(first: u32, next: u32) -> bool {
    first == 0 || first > next
}

/// Compute the upload window and generation range from the two watermarks.
///
/// `first_unupload == 0` is the unset/legacy state: the window starts fresh at
/// the legacy-safe `start_prekey_id` (which skips stored-but-unconfirmed rows
/// from the pre-watermark model) with no leftovers. The same reset handles a
/// corrupt `first > next` pair and a window that would cross the 24-bit id
/// boundary; the wrap collapse keeps the window contiguous and is the same
/// accepted tradeoff as the old per-id modulo (the server consumes keys well
/// before a 16M cycle).
fn plan_prekey_upload(
    first_unupload: u32,
    next: u32,
    max_store_id: u32,
    wanted: usize,
) -> PreKeyUploadPlan {
    let wanted = wanted as u64;
    let first = first_unupload as u64;
    let next_eff = next as u64;

    let fresh_window = |start: u64| {
        let start = if start + wanted - 1 > MAX_PREKEY_ID as u64 {
            1
        } else {
            start
        };
        PreKeyUploadPlan {
            window_start: start as u32,
            available: 0,
            gen_count: wanted as u32,
            gen_start: start as u32,
            new_next: (start + wanted) as u32,
        }
    };

    if prekey_watermarks_need_recovery(first_unupload, next) {
        return fresh_window(start_prekey_id(next, max_store_id) as u64);
    }
    // Cap leftovers at the target: surplus stays in the window for next time
    // (WA Web p <= 0 path uploads only getPreKeysByRange(s, wanted)). New
    // generation always starts at NEXT (savePreKeys semantics), so a capped
    // window never regresses the counter.
    let available = (next_eff - first).min(wanted);
    let gen_count = wanted - available;
    if first + wanted - 1 > MAX_PREKEY_ID as u64
        || (gen_count > 0 && next_eff + gen_count - 1 > MAX_PREKEY_ID as u64)
    {
        // Window or generation would cross the id boundary: collapse to a
        // fresh window at 1 (old high-id rows are overwritten progressively,
        // same acceptance as the previous modulo wrap).
        return fresh_window(1);
    }
    PreKeyUploadPlan {
        window_start: first as u32,
        available: available as u32,
        gen_count: gen_count as u32,
        gen_start: next_eff as u32,
        new_next: (next_eff + gen_count) as u32,
    }
}

/// The upload IQ encodes the pre-key `<list>` length as a u16
/// (`Encoder::write_list_start`), so a larger batch fails to encode after the
/// keys were already generated and stored. Well below MAX_PREKEY_ID, so a single
/// batch never reuses an ID either.
const MAX_PRE_KEY_UPLOAD_BATCH: usize = u16::MAX as usize;

/// Below MIN_PRE_KEY_COUNT the pool ends up flagged-but-empty or loops on
/// re-upload (the count guard never clears); above MAX_PRE_KEY_UPLOAD_BATCH the
/// upload IQ fails to encode. Only an explicitly misconfigured count hits either.
fn clamp_wanted_pre_key_count(n: usize) -> usize {
    n.clamp(MIN_PRE_KEY_COUNT, MAX_PRE_KEY_UPLOAD_BATCH)
}

/// Whether the query verdict is a definitive missing primary. Refusals and
/// absent entries land here. Backoff, throttling and faults do not.
fn is_missing_primary(error: &AdvIdentityQueryError) -> bool {
    matches!(
        error,
        AdvIdentityQueryError::Bundle(bundle)
            if matches!(**bundle, AdvPrimaryBundleError::Missing | AdvPrimaryBundleError::Absent)
    )
}

/// Delegate to `IdentityKeysSpec` unchanged, and only when its parsed
/// entries are empty classify the raw answer: a completed absent
/// verdict requires a single empty `<list/>`, so unattributed,
/// unexpected, or unrelated children keep the prior missing verdict
/// instead of authorizing a device-list skip. Successful hits pay no
/// second parse or scan.
struct IdentityKeysAuditSpec(IdentityKeysSpec);

impl wacore::iq::spec::IqSpec for IdentityKeysAuditSpec {
    type Response = (Vec<IdentityKeyEntry>, bool);
    type Error = PreKeyParseError;

    fn build_iq(&self) -> crate::request::InfoQuery<'static> {
        self.0.build_iq()
    }

    fn parse_response(
        &self,
        response: &wacore_binary::NodeRef<'_>,
    ) -> Result<Self::Response, Self::Error> {
        let entries = self.0.parse_response(response)?;
        let clean_empty = entries.is_empty() && single_empty_list(response);
        Ok((entries, clean_empty))
    }
}

fn single_empty_list(response: &wacore_binary::NodeRef<'_>) -> bool {
    let Some(children) = response.children() else {
        return false;
    };
    if children.len() != 1 {
        return false;
    }
    let list = &children[0];
    if list.tag.as_ref() != "list" {
        return false;
    }
    match &list.content {
        None => true,
        Some(wacore_binary::NodeContentRef::Nodes(nodes)) => nodes.is_empty(),
        Some(_) => false,
    }
}

/// Whether a successful identity-query response carried no entry for the
/// contact, as opposed to an errored entry or a refused query.
fn is_absent_primary(error: &AdvIdentityQueryError) -> bool {
    matches!(
        error,
        AdvIdentityQueryError::Bundle(bundle) if matches!(**bundle, AdvPrimaryBundleError::Absent)
    )
}

/// Whether a refused or malformed single-primary bundle answer may spend
/// an identity-query fallback. Authentication failures, throttling and
/// server faults keep their verdict instead.
fn bundle_query_fallback(error: &AdvIdentityQueryError) -> bool {
    bundle_query_refused(error)
        || matches!(
            error,
            AdvIdentityQueryError::Iq(iq)
                if matches!(
                    **iq,
                    crate::request::IqError::ParseError(_)
                        | crate::request::IqError::UnexpectedResponseType { .. }
                )
        )
}

fn bundle_query_refused(error: &AdvIdentityQueryError) -> bool {
    is_missing_primary(error)
        || matches!(
            error,
            AdvIdentityQueryError::Iq(iq)
                if matches!(
                    **iq,
                    crate::request::IqError::ServerError {
                            code: 400 | 403 | 404 | 406,
                            backoff: None,
                            ..
                        }
                )
        )
}

pub(crate) fn authenticated_primary_identity(
    bundle: &PreKeyBundle,
) -> Result<IdentityKey, PrimaryIdentityError> {
    let identity = *bundle.identity_key()?;
    let signature: &[u8; 64] = bundle
        .signed_pre_key_signature()?
        .try_into()
        .map_err(|_| PrimaryIdentityError::InvalidSignatureLength)?;
    if !identity
        .public_key()
        .verify_signature(&bundle.signed_pre_key_public()?.serialize(), signature)
    {
        return Err(PrimaryIdentityError::InvalidSignature);
    }
    Ok(identity)
}

fn authenticate_cold_primary_bundles(
    outcome: &mut wacore::prekeys::PreKeyFetchOutcome,
    companions: &[Jid],
    primaries: &[Jid],
    recovered: &std::collections::HashMap<Jid, IdentityKeyBytes>,
    mut authenticate: impl FnMut(&PreKeyBundle) -> Result<IdentityKey, PrimaryIdentityError>,
) -> Result<(), PrimaryIdentityError> {
    // Validate every primary before publication. The fetch owns its immutable
    // bundles, so publishing can read their keys without repeating crypto.
    for primary in primaries {
        if let Some(bundle) = outcome.bundles.get(primary) {
            authenticate(bundle)?;
        }
    }
    // Do not let a companion certificate replace an omitted primary bundle. A
    // primary whose identity was recovered through the identity query anchors
    // the companion instead, but only when the bundle's account key is that
    // recovered key.
    for companion in companions {
        let primary = wacore::types::jid::adv_account_jid(companion);
        if outcome.bundles.contains_key(&primary) {
            continue;
        }
        let anchored = outcome
            .bundles
            .get(companion)
            .and_then(|bundle| bundle.account_identity())
            .is_some_and(|account| {
                recovered.get(&primary).is_some_and(|key| {
                    account.public_key().public_key_bytes().as_slice() == key.as_bytes() as &[u8]
                })
            });
        if !anchored {
            outcome.bundles.remove(companion);
        }
    }
    Ok(())
}

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum PreKeyFetchError {
    #[error("{0}")]
    Cached(#[from] CachedAdvIdentityError),
    #[error("{0}")]
    Iq(#[from] crate::request::IqError),
    #[error("{0}")]
    Primary(#[from] PrimaryIdentityError),
    #[error("{0}")]
    Signal(#[from] wacore::libsignal::protocol::SignalProtocolError),
    #[error("{0}")]
    Persistence(#[from] crate::usync::AdvBootstrapPersistenceError),
    #[error("primary identity changed during companion bootstrap")]
    PrimaryIdentityChanged,
}

impl std::fmt::Debug for PreKeyFetchError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

enum ClassicPreKeyUpload {
    SetAttempted,
    Skipped,
}

impl Client {
    /// Allocate flight coordination only when an account needs cold ADV discovery.
    pub(crate) fn adv_bootstrap(&self) -> &Arc<AdvBootstrapRegistry> {
        self.inbound_queues().adv_bootstrap()
    }

    /// Observe the registry without allocating it, so checks and drops
    /// stay free on clients that never needed cold discovery.
    fn adv_bootstrap_if_initialized(&self) -> Option<&Arc<AdvBootstrapRegistry>> {
        self.inbound_queues
            .get()
            .and_then(|queues| queues.adv_bootstrap_if_initialized())
    }

    /// Consult misses before claiming a shared flight. A retry or incoming
    /// message joining a group flight must never inherit a cached rejection:
    /// those callers never ask here. With `answered_absent_only` the verdict
    /// must also come from a completed identity answer with no entry, which
    /// is the only shape allowed to skip a later device-list query.
    pub(crate) async fn group_identity_missing(
        &self,
        primary: &Jid,
        generation: u64,
        answered_absent_only: bool,
    ) -> bool {
        self.group_identity_miss_snapshot(primary, generation, answered_absent_only)
            .await
            .is_some()
    }

    /// The still-valid miss for one primary, with the member index the
    /// validity check just built from its resolved alias. The batch
    /// check reuses both for its final synchronous recheck instead of
    /// resolving aliases a second time.
    async fn group_identity_miss_snapshot(
        &self,
        primary: &Jid,
        generation: u64,
        answered_absent_only: bool,
    ) -> Option<(GroupIdentityMiss, crate::client::member_index::MemberIndex)> {
        let registry = self.adv_bootstrap_if_initialized()?;
        let miss = registry
            .group_misses
            .get()
            .and_then(|cache| cache.with(|entries| entries.get(primary).copied()))?;
        if answered_absent_only && !miss.answered_absent {
            return None;
        }
        let alias = self.device_list_identity_alias(primary).await;
        let target = alias.as_ref().filter(|jid| jid.is_lid()).unwrap_or(primary);
        let mut members = crate::client::member_index::MemberIndex::builder(2);
        members.insert(primary.user.as_str());
        if let Some(alias) = &alias {
            members.insert(alias.user.as_str());
        }
        let members = members.build();
        let users = || {
            std::iter::once(primary.user.as_str()).chain(alias.iter().map(|jid| jid.user.as_str()))
        };
        (miss.generation == generation
            && self
                .lid_pn_cache
                .identity_continuity
                .unchanged_for(Some(miss.mapping_epoch), users())
            && self
                .signal_cache
                .identity_continuity
                .unchanged_primary_for(Some(miss.primary_epoch), users())
            && self
                .device_topology
                .unchanged_for(miss.topology_generation, &members)
            && registry
                .parked_identity_epoch(target, generation, self.runtime.monotonic_time())
                .is_none())
        .then_some((miss, members))
    }

    /// Whether any verdict is remembered, without allocating the cache
    /// or examining a contact. Cold resolves short-circuit on this.
    pub(crate) fn has_remembered_group_miss(&self) -> bool {
        self.adv_bootstrap_if_initialized()
            .and_then(|registry| registry.group_misses.get())
            .is_some_and(|cache| cache.entry_count() > 0)
    }

    /// Whether a whole unresolved batch may skip its device-list fetch:
    /// every member is an ordinary phone or LID primary with a
    /// completed absent verdict and no stored identity in either
    /// namespace, all confirmed under one guard acquisition with no
    /// network await, so the decision holds before any install can
    /// interleave. Hosted and other namespaces keep the unmodified
    /// fetch, which preserves their fallback filtering. Any member
    /// that still needs a query, or any doubt, returns false. The
    /// verdicts are rechecked synchronously at the end, so a forget
    /// landing while a later member reads still fails the batch
    /// closed. The sampled generation is rechecked live at the end.
    pub(crate) async fn group_absent_confirmed(
        &self,
        users: &[Jid],
        generation: u64,
        shutdown: &wacore::runtime::ShutdownSignal,
    ) -> bool {
        if users.iter().any(|user| {
            !matches!(
                user.server,
                wacore_binary::Server::Pn | wacore_binary::Server::Lid
            )
        }) {
            return false;
        }
        let Some(registry) = self.adv_bootstrap_if_initialized() else {
            return false;
        };
        let Some(cache) = registry.group_misses.get() else {
            return false;
        };
        for user in users {
            let primary = wacore::types::jid::adv_account_jid(user);
            let absent = cache
                .with(|entries| entries.get(&primary).copied())
                .is_some_and(|miss| miss.answered_absent);
            if !absent {
                return false;
            }
        }
        // Race the whole read-only check against the caller's captured
        // shutdown, guard acquisition and identity reads alike.
        // Subscribing afresh at the end would miss a shutdown that fired
        // while this check was parked on a session lock or a backend
        // identity read, and dropping the raced future releases the
        // guards it holds.
        let check = async {
            let Ok((_sessions, _mapping)) = self
                .device_list_identity_guards(
                    users,
                    #[cfg(feature = "metrics")]
                    None,
                )
                .await
            else {
                return false;
            };
            let mut checked: Vec<(
                Jid,
                GroupIdentityMiss,
                crate::client::member_index::MemberIndex,
            )> = Vec::with_capacity(users.len());
            for user in users {
                let primary = wacore::types::jid::adv_account_jid(user);
                match self.device_list_account_identity(&primary).await {
                    Ok(None) => {}
                    _ => return false,
                }
                let Some((miss, members)) = self
                    .group_identity_miss_snapshot(&primary, generation, true)
                    .await
                else {
                    return false;
                };
                checked.push((primary, miss, members));
            }
            // A forget needs no session or mapping guard, so it can
            // land while a later member above is still reading. Recheck
            // every verdict and topology stamp synchronously, with the
            // member indexes the snapshots already built. An unrelated
            // touch does not intersect a member index and keeps the
            // skip, and no registry guard is held across reads.
            checked.iter().all(|(primary, miss, members)| {
                cache.with(|entries| entries.get(primary).copied()) == Some(*miss)
                    && self
                        .device_topology
                        .unchanged_for(miss.topology_generation, members)
            })
        };
        use futures::FutureExt as _;
        futures::pin_mut!(check);
        let confirmed = futures::select_biased! {
            _ = wacore::runtime::wait_for_shutdown(shutdown).fuse() => return false,
            confirmed = check.fuse() => confirmed,
        };
        confirmed
            && ensure_adv_bootstrap_scope(&self.connection_generation, generation, shutdown).is_ok()
    }

    fn remember_group_identity_miss(&self, primary: &Jid, miss: GroupIdentityMiss) {
        self.adv_bootstrap()
            .group_misses
            .get_or_init(|| {
                Box::new(
                    GroupIdentityMisses::new(
                        GROUP_IDENTITY_MISS_CAPACITY,
                        Some(GROUP_IDENTITY_MISS_TTL),
                    )
                    .on_runtime(&self.runtime),
                )
            })
            .with(|entries| {
                entries.remove(primary);
                entries.prune_expired_if_full();
                entries.insert_absent(primary.clone(), miss);
            });
    }

    /// Drop any remembered verdict for this contact. Synchronous and
    /// allocation-free when cold discovery was never attached, so
    /// guarded writers that already hold the registry lock can call it
    /// inline; their own registry recording is the topology touch.
    pub(crate) fn forget_group_identity_miss(&self, primary: &Jid) {
        if let Some(cache) = self
            .adv_bootstrap_if_initialized()
            .and_then(|registry| registry.group_misses.get())
        {
            cache.with(|entries| {
                entries.remove(primary);
            });
        }
    }

    /// Forget a primary, its known alias, and an already-known counterpart
    /// (with its alias), deduplicated. Aliases resolve before the guard;
    /// removals and the single topology touch then happen synchronously
    /// under it, so cancellation cannot split them. The touch stales
    /// in-flight miss snapshots for these contacts even when no verdict
    /// or registry record existed yet, and log overflow fails closed
    /// the same way. No per-contact state is retained.
    #[inline(never)]
    pub(crate) async fn forget_group_identity_misses_for(
        &self,
        primary: &Jid,
        known_alias: Option<&Jid>,
    ) {
        self.forget_group_identity_misses_inner(primary, known_alias, false)
            .await;
    }

    pub(crate) async fn record_hashed_device_update(&self, primary: &Jid) {
        self.forget_group_identity_misses_inner(primary, None, true)
            .await;
    }

    async fn forget_group_identity_misses_inner(
        &self,
        primary: &Jid,
        known_alias: Option<&Jid>,
        device_update: bool,
    ) {
        let primary = primary.to_non_ad();
        let known_alias = known_alias.map(|known| known.to_non_ad());
        let mut subjects: [Option<Jid>; 4] = [Some(primary), None, known_alias, None];
        for index in [0usize, 2] {
            if let Some(subject) = &subjects[index] {
                let resolved = self.device_list_identity_alias(subject).await;
                subjects[index + 1] = resolved;
            }
        }
        for index in 1..subjects.len() {
            if let Some(candidate) = &subjects[index]
                && subjects[..index]
                    .iter()
                    .flatten()
                    .any(|seen| seen == candidate)
            {
                subjects[index] = None;
            }
        }
        let guard = self.device_topology.lock_registry().await;
        for subject in subjects.iter().flatten() {
            self.forget_group_identity_miss(subject);
        }
        let users = subjects
            .iter()
            .flatten()
            .map(|subject| subject.user.as_str());
        if device_update {
            self.device_topology.record_registry(&guard, users);
        } else {
            self.device_topology.record_forget_registry(&guard, users);
        }
    }

    /// Read a fresh, signed primary key without publishing a trust change.
    pub(crate) async fn fetch_adv_account_identity(
        &self,
        jid: &Jid,
    ) -> Result<IdentityKeyBytes, AdvIdentityQueryError> {
        let primary = wacore::types::jid::adv_account_jid(jid);
        self.query_adv_account_identity(&primary, Some(PreKeyFetchReason::Identity))
            .await
    }

    /// [`Self::fetch_adv_account_identity`] bound to a captured
    /// connection, for refresh work that waited on recovery locks.
    pub(crate) async fn fetch_adv_account_identity_in_scope(
        &self,
        jid: &Jid,
        scope: &crate::client::BoundConnection<'_>,
    ) -> Result<IdentityKeyBytes, AdvIdentityQueryError> {
        let primary = wacore::types::jid::adv_account_jid(jid);
        self.query_adv_account_identity_scoped(
            &primary,
            Some(PreKeyFetchReason::Identity),
            Some(scope),
        )
        .await
    }

    /// Cold bootstrap prefers the signed primary bundle: its identity is
    /// authenticated by the signed pre-key, so it is the anchor a companion
    /// certificate and a signed device list actually verify against. The
    /// identity-only query WhatsApp Web uses is unauthenticated, and a
    /// server can answer it successfully with a key that anchors neither
    /// (the E2E mock does exactly that for LID primaries), which poisons
    /// the persisted anchor and leaves every companion message
    /// unverifiable. Since 2026-12-07 the real server answers the
    /// single-primary bundle fetch with 400, so a refusal or a malformed
    /// bundle answer falls back to the identity query. A bundle that fails
    /// authentication does not: its signature verdict stands. Throttling
    /// and faults do not fall back either, and when the identity query
    /// also fails its verdict stands, so a refused contact stays missing.
    ///
    /// A phone-number primary also tries its trusted LID alias before the
    /// phone-number identity query. The server refuses both single-contact
    /// IQs under the phone-number JID while accepting the identity query for
    /// the same account under its LID, so a cold member otherwise loses
    /// every companion device on every group refresh. The alias is only used
    /// while the cached mapping resolves reciprocally. A key fetched under
    /// the alias carries it as provenance, and persistence rechecks that
    /// exact alias under the mapping lock before the key may anchor the
    /// phone-number account.
    ///
    /// One scoped exception to bundle-first: a key a group-refresh batch
    /// already fetched is consumed before the bundle IQ. That is the
    /// WhatsApp Web path — `getAndStoreIdentityKeys` asks for the missing
    /// identities in one IQ and persists the answer as the anchor
    /// directly, with no signed bundle — and spending the bundle IQ first
    /// only bought a refusal the server has returned since 2026-12-07,
    /// one round trip per cold member (#2265). The exception is exactly
    /// the batch: with no parked key, cold bootstrap keeps the signed
    /// bundle preference above and the single identity query stays a
    /// fallback. Alias provenance and per-account persistence are the
    /// same either way; only the order and the persistence epoch differ.
    async fn query_account_identity_key(
        &self,
        primary: &Jid,
        group: Option<GroupIdentityMiss>,
        scope: Option<&crate::usync::DeviceRefreshScope>,
    ) -> Result<QueriedAccountIdentity, AdvIdentityQueryError> {
        // The parked take compares against the caller's captured
        // generation, never a live reload: a bootstrap whose scope
        // retired before this call must not consume a key the
        // replacement connection parked. Unscoped callers capture
        // the live generation here, with no await before the take.
        let generation = scope.map_or_else(
            || self.connection_generation.load(Ordering::Acquire),
            |scope| scope.generation(),
        );
        if let Some(queried) = self
            .take_parked_account_identity(primary, generation, scope)
            .await
        {
            return Ok(queried);
        }
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return Err(crate::request::IqError::NotConnected.into());
        }
        let connection = scope.map(|scope| scope.connection_for(self));
        match self
            .query_adv_account_identity_scoped(primary, None, connection.as_ref())
            .await
        {
            Ok(key) => Ok(QueriedAccountIdentity {
                key,
                alias: None,
                parked_epoch: None,
            }),
            Err(error) if bundle_query_fallback(&error) => {
                match self.query_lid_alias_identity(primary, scope).await {
                    Ok((Some(queried), _)) => Ok(queried),
                    Ok((None, alias_clean)) => {
                        match self.query_identity_key_only(primary, None, scope).await {
                            Ok((key, parked_epoch)) => Ok(QueriedAccountIdentity {
                                key,
                                alias: None,
                                parked_epoch,
                            }),
                            Err(fallback) => {
                                if let Some(mut miss) = group
                                    && is_missing_primary(&fallback)
                                    && bundle_query_refused(&error)
                                {
                                    miss.answered_absent =
                                        alias_clean && is_absent_primary(&fallback);
                                    self.remember_group_identity_miss(primary, miss);
                                }
                                log::debug!(
                                    "identity-query fallback for {} also failed: {fallback:?}; \
                                 returning its verdict over the bundle error {error:?}",
                                    primary.observe()
                                );
                                Err(fallback)
                            }
                        }
                    }
                    Err(alias_error) => Err(alias_error),
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Consume the parked batch answer for this primary, if one is still
    /// usable: under the primary itself for a LID, under its trusted
    /// reciprocal LID alias (carried as provenance) for a phone number.
    /// `generation` is the caller's captured scope generation: the
    /// entry comparison runs against it, never against a live reload,
    /// so a bootstrap whose connection retired before this call (or
    /// while the alias await below waited) cannot consume a key
    /// parked by the replacement connection. When a full refresh
    /// scope is carried, it is rechecked before the direct LID take
    /// and again after the PN alias wait: losing the account binding
    /// while generation still matches must not spend the one-shot
    /// key, which the next live lookup still needs.
    async fn take_parked_account_identity(
        &self,
        primary: &Jid,
        generation: u64,
        scope: Option<&crate::usync::DeviceRefreshScope>,
    ) -> Option<QueriedAccountIdentity> {
        if primary.is_lid() {
            if scope.is_some_and(|scope| !scope.is_live(self)) {
                return None;
            }
            let (key, epoch) =
                self.take_unchanged_parked_identity_key(&primary.to_non_ad(), None, generation)?;
            return Some(QueriedAccountIdentity {
                key,
                alias: None,
                parked_epoch: Some(epoch),
            });
        }
        let alias = self.trusted_lid_alias(primary).await?;
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return None;
        }
        if self.connection_generation.load(Ordering::Acquire) != generation {
            return None;
        }
        let (key, epoch) =
            self.take_unchanged_parked_identity_key(&alias, Some(primary), generation)?;
        Some(QueriedAccountIdentity {
            key,
            alias: Some(alias),
            parked_epoch: Some(epoch),
        })
    }

    /// Take a parked key only while this account's primary identity —
    /// and its alias's, when the key was asked under one — is unchanged
    /// since the batch fetched it. The question is per-account, not
    /// global: other members of the same refresh persisting their
    /// anchors advances the journal generation without touching this
    /// account, and must not discard its key (#2265). A key that fails
    /// the check is dropped; the account is asked for on its own.
    fn take_unchanged_parked_identity_key(
        &self,
        target: &Jid,
        also: Option<&Jid>,
        generation: u64,
    ) -> Option<(IdentityKeyBytes, Option<u64>)> {
        let (key, epoch) = self.adv_bootstrap().take_parked_identity_key(
            &target.to_non_ad(),
            generation,
            self.runtime.monotonic_time(),
        )?;
        let users = std::iter::once(target.user.as_str()).chain(also.map(|jid| jid.user.as_str()));
        self.signal_cache
            .identity_continuity
            .unchanged_primary_for(epoch, users)
            .then_some((key, epoch))
    }

    /// The LID alias of a phone-number primary while the mapping cache
    /// agrees in both directions. A one-way entry names no verified account,
    /// so it is never queried and never persisted against.
    async fn trusted_lid_alias(&self, primary: &Jid) -> Option<Jid> {
        if !primary.is_pn() {
            return None;
        }
        let alias = self.device_list_identity_alias(primary).await?;
        if !alias.is_lid()
            || self.device_list_identity_alias(&alias).await.as_ref()
                != Some(&primary.with_device(0))
        {
            log::debug!(
                "phone-number primary {} has no reciprocal LID alias; not querying one",
                primary.observe()
            );
            return None;
        }
        Some(alias)
    }

    /// Ask for the primary under its trusted LID alias with the identity
    /// query, the same unauthenticated query WhatsApp Web's
    /// `getAndStoreIdentityKeys` sends. There is no evidence the server
    /// accepts a signed bundle fetch under the LID either, so no second
    /// bundle IQ is spent on the alias. `Ok(None)` means no usable alias
    /// answered with a definitive missing verdict and the caller keeps its
    /// phone-number fallback. The bool is false only when the alias query
    /// itself was refused, which makes a later phone-number absence
    /// ambiguous for device-list skipping. Backoff and faults propagate.
    async fn query_lid_alias_identity(
        &self,
        primary: &Jid,
        scope: Option<&crate::usync::DeviceRefreshScope>,
    ) -> Result<(Option<QueriedAccountIdentity>, bool), AdvIdentityQueryError> {
        let Some(alias) = self.trusted_lid_alias(primary).await else {
            return Ok((None, true));
        };
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return Err(crate::request::IqError::NotConnected.into());
        }
        match self
            .query_identity_key_only(&alias, Some(primary), scope)
            .await
        {
            Ok((key, parked_epoch)) => Ok((
                Some(QueriedAccountIdentity {
                    key,
                    alias: Some(alias),
                    parked_epoch,
                }),
                true,
            )),
            Err(error) if is_absent_primary(&error) => Ok((None, true)),
            Err(error) if is_missing_primary(&error) => {
                log::debug!(
                    "LID-alias identity query for {} (primary {}) refused; \
                     trying the phone-number identity query",
                    alias.observe(),
                    primary.observe()
                );
                Ok((None, false))
            }
            Err(error) => Err(error),
        }
    }

    /// Fetch the cold members of a group refresh in batched identity IQs
    /// and park the answers for their per-account bootstraps.
    ///
    /// WhatsApp Web's `WAWebGetIdentityKeysJob.getAndStoreIdentityKeys`
    /// filters to the wids whose identity it does not store and asks for
    /// all of them in one `encrypt`/`identity` IQ, then persists the
    /// answer as the anchor directly. Deliberate divergences: the batch
    /// is chunked at a live-proven size, and the keys are parked instead
    /// of persisted on the spot, so alias binding stays per-account and
    /// persistence batches in `persist_parked_cold_identities` under
    /// each account's own epoch. Consumption follows Web, though: a parked key is
    /// taken before any signed-bundle IQ (see
    /// `query_account_identity_key`), once, while the account's primary
    /// identity is unchanged since the batch fetched it.
    ///
    /// Only LID addressing is batched. Web asks under the wid as listed,
    /// but the server refuses phone-number identity queries (#2256) and a
    /// phone-number batch has no live data behind it, so a phone-number
    /// member joins only through its trusted reciprocal LID alias. A
    /// refused or failed batch, a member missing from the answer, a
    /// per-user error entry, and a member with no known LID all fall
    /// through to the single lookup exactly as before — Web's parser
    /// instead throws on any per-user error and drops the whole batch.
    /// Best effort throughout: this never fails the refresh.
    #[inline(never)]
    pub(crate) async fn park_cold_identity_keys(&self, primaries: &[Jid]) {
        use futures::StreamExt as _;
        // Overlap the stored-identity reads at the same bound the
        // per-member path used; a cold cache must not pay them serially
        // before any bootstrap starts. Buffered keeps target order.
        let resolved: Vec<Option<Jid>> = futures::stream::iter(primaries.iter().cloned())
            .map(|primary| async move {
                let primary = wacore::types::jid::adv_account_jid(&primary);
                // Web filters to missing wids before asking; a warm member
                // must not spend batch space or have its anchor re-asked.
                if self
                    .cached_adv_account_identity(&primary)
                    .await
                    .ok()
                    .flatten()
                    .is_some()
                {
                    return None;
                }
                // A stored reciprocal-alias identity already answers
                // preparation (device_list_account_identity), so the
                // member is warm even when its own row is absent.
                let alias = self.device_list_identity_alias(&primary).await;
                let alias = match alias {
                    Some(alias)
                        if self.device_list_identity_alias(&alias).await.as_ref()
                            == Some(&primary.with_device(0)) =>
                    {
                        Some(alias)
                    }
                    _ => None,
                };
                if let Some(alias) = &alias
                    && self
                        .cached_adv_account_identity(alias)
                        .await
                        .ok()
                        .flatten()
                        .is_some()
                {
                    return None;
                }
                if primary.is_lid() {
                    Some(primary)
                } else {
                    alias.filter(|alias| alias.is_lid())
                }
            })
            .buffered(ADV_BOOTSTRAP_CONCURRENCY)
            .collect()
            .await;
        let mut targets: Vec<Jid> = Vec::new();
        for target in resolved.into_iter().flatten() {
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
        if targets.len() < 2 {
            // One cold member costs the same single IQ either way; only a
            // batch saves the shared admission queue.
            return;
        }
        let epoch = self.signal_cache.identity_continuity.primary_snapshot();
        let generation = self.connection_generation.load(Ordering::Acquire);
        let batches = async {
            for chunk in targets.chunks(COLD_IDENTITY_BATCH_SIZE) {
                // One shared permit per batch IQ, like a single lookup: active
                // batches stay inside the bootstrap bound, and a refresh that
                // waited here rechecks parked answers below instead of
                // repeating a batch an overlapping refresh already fetched.
                let _query = self.adv_bootstrap().queries.acquire().await;
                let chunk: Vec<Jid> = chunk
                    .iter()
                    .filter(|target| {
                        // A parked answer covers this member only while
                        // its own primary identity is unchanged since
                        // that batch; other accounts persisting in the
                        // meantime do not stale it (#2265).
                        !self
                            .adv_bootstrap()
                            .parked_identity_epoch(
                                target,
                                generation,
                                self.runtime.monotonic_time(),
                            )
                            .is_some_and(|parked_epoch| {
                                self.signal_cache
                                    .identity_continuity
                                    .unchanged_primary_for(parked_epoch, [target.user.as_str()])
                            })
                    })
                    .cloned()
                    .collect();
                if chunk.len() < 2 {
                    continue;
                }
                match self.execute(IdentityKeysSpec::new(chunk.clone())).await {
                    Ok(entries) => {
                        self.adv_bootstrap().park_identity_keys(
                            epoch,
                            generation,
                            self.runtime.monotonic_time(),
                            entries.into_iter().filter_map(|entry| {
                                // Only answers to members actually asked for park;
                                // an unasked entry names no refresh member.
                                let asked = entry.jid.to_non_ad();
                                chunk
                                    .contains(&asked)
                                    .then(|| entry.identity.ok().map(|key| (asked, key)))
                                    .flatten()
                            }),
                        );
                    }
                    Err(error) => {
                        log::debug!(
                            "batched identity query for {} cold members failed: {error:?}; \
                         members fall through to single lookups",
                            chunk.len()
                        );
                    }
                }
            }
        };
        if wacore::runtime::timeout(&*self.runtime, COLD_IDENTITY_BATCH_BUDGET, batches)
            .await
            .is_err()
        {
            log::debug!(
                "batched identity queries exceeded their budget; \
                 remaining members fall through to single lookups"
            );
        }
    }

    /// Persist every parked key covering `primaries` in one batch, so a
    /// cold group refresh pays chunked storage transactions instead of
    /// one serialized write per member under the mapping, flush, and
    /// identity locks (#2265's remaining ~13 ms per account). Taking a
    /// key here is the same consumption the per-account bootstrap would
    /// do — single-use, per-account epoch, alias provenance — and an
    /// entry the batch skips (conflict, moved alias, stale epoch) falls
    /// through to that bootstrap, which re-asks on its own. Best effort
    /// per entry; only a storage failure propagates, as it would from
    /// the first per-account write.
    #[inline(never)]
    pub(crate) async fn persist_parked_cold_identities(
        &self,
        primaries: &[Jid],
    ) -> Result<(), AdvBootstrapError> {
        if !self.adv_bootstrap().has_parked_identity_keys() {
            return Ok(());
        }
        // Admission scope for the writes below, as in the ordinary
        // bootstrap: a reconnect while waiting on locks or storage
        // rejects the parked answers instead of anchoring them late.
        let generation = self.connection_generation.load(Ordering::Acquire);
        let shutdown = self.connection_shutdown_signal();
        ensure_adv_bootstrap_scope(&self.connection_generation, generation, &shutdown)?;
        let mut seen = std::collections::HashSet::new();
        let mut entries = Vec::new();
        for primary in primaries {
            let primary = wacore::types::jid::adv_account_jid(primary);
            if seen.insert(primary.clone())
                && let Some(queried) = self
                    .take_parked_account_identity(&primary, generation, None)
                    .await
            {
                entries.push((primary, queried));
            }
        }
        if entries.is_empty() {
            return Ok(());
        }
        // One entry takes the same tracked, scoped batch path: a
        // singleton alias conflict then skips like any batch entry and
        // per-member preparation classifies it, instead of aborting
        // the whole refresh.
        self.persist_parked_identities_batch(entries, generation, shutdown)
            .await
            .map_err(AdvBootstrapError::from)
    }

    /// The identity-only query, with the parked epoch when a batch
    /// answer that landed during the bundle IQ covers it instead.
    /// `also` names the phone-number primary when `primary` is its LID
    /// alias, so the continuity check covers both.
    async fn query_identity_key_only(
        &self,
        primary: &Jid,
        also: Option<&Jid>,
        scope: Option<&crate::usync::DeviceRefreshScope>,
    ) -> Result<(IdentityKeyBytes, Option<Option<u64>>), AdvIdentityQueryError> {
        // A retired scope refuses before the parked key is consumed,
        // so the entry stays parked for a live caller. A live scope
        // (or none) keeps the parked fast path below, with no IQ.
        // The take compares against the scope generation captured
        // here at entry, never a live reload after the liveness
        // check, so a connection change in between cannot let this
        // retired query consume the replacement's entry.
        let generation = scope.map_or_else(
            || self.connection_generation.load(Ordering::Acquire),
            |scope| scope.generation(),
        );
        if scope.is_some_and(|scope| !scope.is_live(self)) {
            return Err(crate::request::IqError::NotConnected.into());
        }
        if let Some((key, epoch)) =
            self.take_unchanged_parked_identity_key(primary, also, generation)
        {
            return Ok((key, Some(epoch)));
        }
        let connection = scope.map(|scope| scope.connection_for(self));
        let (entries, clean_empty) = match match &connection {
            Some(connection) => {
                self.execute_in_scope(
                    IdentityKeysAuditSpec(IdentityKeysSpec::new(vec![primary.clone()])),
                    connection,
                )
                .await
            }
            None => {
                self.execute(IdentityKeysAuditSpec(IdentityKeysSpec::new(vec![
                    primary.clone(),
                ])))
                .await
            }
        } {
            Ok(pair) => pair,
            // The IQ names this one contact, so a whole-IQ refusal is a verdict on
            // it: since 2026-12-07 the server answers some contacts with 400.
            // A server-directed backoff is throttling, not a verdict.
            Err(crate::request::IqError::ServerError {
                code: 400 | 403 | 404 | 406,
                backoff: None,
                ..
            }) => return Err(AdvPrimaryBundleError::Missing.into()),
            Err(error) => return Err(error.into()),
        };
        let entry = entries
            .into_iter()
            .find(|entry| entry.jid.to_non_ad() == primary.to_non_ad())
            .ok_or_else(|| {
                if clean_empty {
                    AdvPrimaryBundleError::Absent
                } else {
                    AdvPrimaryBundleError::Missing
                }
            })?;
        match entry.identity {
            Ok(identity) => Ok((identity, None)),
            // Group refresh leaves a refused contact out of the fanout; a
            // throttled or faulted lookup must fail the send instead.
            Err(error) if error.is_refusal() => Err(AdvPrimaryBundleError::Missing.into()),
            Err(error) => Err(AdvIdentityQueryError::Identity(Box::new(error))),
        }
    }

    /// Fetch and authenticate a primary without installing it. Cold bootstrap
    /// and rotation recovery decide separately whether it may become trusted.
    #[inline(never)]
    fn query_adv_account_identity<'a>(
        &'a self,
        primary: &'a Jid,
        reason: Option<PreKeyFetchReason>,
    ) -> wacore::runtime::BoxFuture<'a, Result<IdentityKeyBytes, AdvIdentityQueryError>> {
        self.query_adv_account_identity_scoped(primary, reason, None)
    }

    #[inline(never)]
    fn query_adv_account_identity_scoped<'a, 'b>(
        &'a self,
        primary: &'a Jid,
        reason: Option<PreKeyFetchReason>,
        scope: Option<&'a crate::client::BoundConnection<'b>>,
    ) -> wacore::runtime::BoxFuture<'a, Result<IdentityKeyBytes, AdvIdentityQueryError>> {
        Box::pin(async move {
            let spec = match reason {
                Some(reason) => PreKeyFetchSpec::with_reason(vec![primary.clone()], reason),
                None => PreKeyFetchSpec::new(vec![primary.clone()]),
            };
            let response = match scope {
                Some(scope) => self.execute_in_scope(spec, scope).await?,
                None => self.execute(spec).await?,
            };
            let Some(bundle) = response.bundles.get(primary) else {
                // A per-user rejection carries its code: a refusal is a
                // verdict on this contact, throttling or a fault is not.
                // Losing the code here would let a 429 masquerade as a
                // missing primary and spend the identity-query fallback.
                if let Some(rejected) = response
                    .rejected
                    .iter()
                    .find(|entry| entry.jid.to_non_ad() == primary.to_non_ad())
                    && !matches!(rejected.code, 400 | 403 | 404 | 406)
                {
                    return Err(AdvIdentityQueryError::Identity(Box::new(
                        wacore::iq::prekeys::IdentityKeyUserError::Server {
                            code: rejected.code,
                            text: String::new(),
                        },
                    )));
                }
                return Err(AdvPrimaryBundleError::Missing.into());
            };
            Ok(IdentityKeyBytes::from_bytes(
                *authenticated_primary_identity(bundle)
                    .map_err(AdvPrimaryBundleError::Invalid)?
                    .public_key()
                    .public_key_bytes(),
            ))
        })
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.session.fetch_pre_keys", level = "debug", skip_all, fields(count = jids.len()), err(Debug)))]
    pub(crate) async fn fetch_pre_keys(
        &self,
        jids: &[Jid],
        reason: Option<PreKeyFetchReason>,
    ) -> Result<wacore::prekeys::PreKeyFetchOutcome, PreKeyFetchError> {
        self.fetch_pre_keys_scoped(jids, reason, false).await
    }

    /// [`Self::fetch_pre_keys`] under the caller's session locks: identity
    /// collection reads the guard's anchor bindings, never mapping state
    /// that could re-enter host code needing those locks.
    pub(crate) async fn fetch_pre_keys_guarded(
        &self,
        jids: &[Jid],
        reason: Option<PreKeyFetchReason>,
        guard: &wacore::client::context::SessionLockGuard,
    ) -> Result<wacore::prekeys::PreKeyFetchOutcome, PreKeyFetchError> {
        self.fetch_pre_keys_scoped_guarded(jids, reason, false, Some(guard))
            .await
    }

    /// [`Self::fetch_pre_keys`], plus Kyber prekeys when `pq_support`.
    pub(crate) async fn fetch_pre_keys_scoped(
        &self,
        jids: &[Jid],
        reason: Option<PreKeyFetchReason>,
        pq_support: bool,
    ) -> Result<wacore::prekeys::PreKeyFetchOutcome, PreKeyFetchError> {
        self.fetch_pre_keys_scoped_guarded(jids, reason, pq_support, None)
            .await
    }

    async fn fetch_pre_keys_scoped_guarded(
        &self,
        jids: &[Jid],
        reason: Option<PreKeyFetchReason>,
        pq_support: bool,
        guard: Option<&wacore::client::context::SessionLockGuard>,
    ) -> Result<wacore::prekeys::PreKeyFetchOutcome, PreKeyFetchError> {
        let bootstrap_epoch = self.signal_cache.identity_continuity.primary_snapshot();
        let account_identities = self.collect_account_identities(jids, guard).await;
        let mut primary_snapshots = Vec::new();
        for jid in jids.iter().filter(|jid| jid.device == 0) {
            primary_snapshots.push((jid.clone(), self.cached_adv_account_identity(jid).await?));
        }
        let cold_companions: Vec<_> = jids
            .iter()
            .filter(|jid| jid.device != 0 && !account_identities.contains_key(*jid))
            .cloned()
            .collect();
        let mut requested = jids.to_vec();
        let mut bootstrap_primaries = Vec::new();
        for jid in &cold_companions {
            let primary = wacore::types::jid::adv_account_jid(jid);
            if !bootstrap_primaries.contains(&primary) {
                bootstrap_primaries.push(primary.clone());
            }
            if !requested.contains(&primary) {
                requested.push(primary);
            }
        }
        let refetch_reason = reason.clone();
        let spec = match reason {
            Some(r) => PreKeyFetchSpec::with_reason(requested, r),
            None => PreKeyFetchSpec::new(requested),
        };

        // Pre-load companion account identities as ADV fallback (WA parity).
        let spec = spec
            .with_account_identities(account_identities)
            .with_pq_support(pq_support);

        let mut outcome = self.execute(spec).await?;
        // A refused cold primary leaves companions unanchored; recover its
        // anchor as bootstrap does. Only explicit refusals spend round
        // trips, and failure drops only that primary's companions.
        let missing_primaries: Vec<Jid> = bootstrap_primaries
            .iter()
            .filter(|primary| {
                // Verdict codes only: throttling/faults keep the prompt drop.
                !outcome.bundles.contains_key(*primary)
                    && outcome.rejected.iter().any(|entry| {
                        entry.jid.device == 0
                            && entry.jid.to_non_ad() == primary.to_non_ad()
                            && matches!(entry.code, 400 | 403 | 404 | 406)
                    })
            })
            .cloned()
            .collect();
        let mut recovered_identities: std::collections::HashMap<Jid, IdentityKeyBytes> =
            std::collections::HashMap::new();
        if !missing_primaries.is_empty() {
            use futures::StreamExt as _;
            let recovered: Vec<(Jid, Result<QueriedAccountIdentity, AdvIdentityQueryError>)> =
                futures::stream::iter(missing_primaries)
                    .map(|primary| async move {
                        // The shared permit bounds recovery across sends.
                        let _query = self.adv_bootstrap().queries.acquire().await;
                        let result = self.query_account_identity_key(&primary, None, None).await;
                        (primary, result)
                    })
                    .buffer_unordered(ADV_BOOTSTRAP_CONCURRENCY)
                    .collect()
                    .await;
            for (primary, result) in recovered {
                match result {
                    Ok(queried) => {
                        let key = queried.key;
                        // Alias conflict is local; queried alias fences moves.
                        if !matches!(
                            self.persist_adv_bootstrap_identity_with_alias_in_epoch(
                                &primary,
                                &key,
                                queried.parked_epoch.unwrap_or(bootstrap_epoch),
                                queried.alias,
                                None,
                            )
                            .await,
                            Ok(true)
                        ) {
                            log::debug!(
                                "cold primary identity recovery for {} conflicts with a \
                                 stored alias; its companions stay unkeyed this round",
                                primary.observe()
                            );
                            continue;
                        }
                        recovered_identities.insert(primary, key);
                    }
                    Err(error) => {
                        log::debug!(
                            "cold primary identity recovery for {} failed: {error:?}; \
                             its companions stay unkeyed this round",
                            primary.observe()
                        );
                    }
                }
            }
        }
        authenticate_cold_primary_bundles(
            &mut outcome,
            &cold_companions,
            &bootstrap_primaries,
            &recovered_identities,
            authenticated_primary_identity,
        )?;
        // Remember cold anchors first: fanout validates before installing
        // any primary, and the fence excludes publication lock-free.
        let mut conflicted = Vec::new();
        for jid in &bootstrap_primaries {
            let Some(bundle) = outcome.bundles.get(jid) else {
                continue;
            };
            let identity = *bundle.identity_key()?;
            let persisted = self
                .persist_adv_bootstrap_identity_in_epoch(
                    jid,
                    &IdentityKeyBytes::from_bytes(*identity.public_key().public_key_bytes()),
                    bootstrap_epoch,
                )
                .await;
            match persisted {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    if jids.contains(jid)
                        || jids
                            .iter()
                            .all(|device| wacore::types::jid::adv_account_jid(device) == *jid)
                    {
                        return Err(error.into());
                    }
                    // One unreadable account must not discard the rest of
                    // the batch; its companions stay unkeyed this round.
                    log::debug!(
                        "remembering the bootstrap anchor for {} failed: {error:?}; \
                         its companions stay unkeyed this round",
                        jid.observe()
                    );
                    conflicted.push(jid.clone());
                    outcome.bundles.retain(|device, _| {
                        device != jid
                            && !(cold_companions.contains(device)
                                && wacore::types::jid::adv_account_jid(device) == *jid)
                    });
                    continue;
                }
            }
            // A stale alias key predating the fetch drops only this
            // implicit account in a multi-account batch; a mid-fetch
            // change, an explicit primary, or a fetch naming only this
            // account fails, so a caller asking for one contact learns
            // its anchor conflicts instead of silently losing it.
            let explicit = jids.contains(jid)
                || jids
                    .iter()
                    .all(|device| wacore::types::jid::adv_account_jid(device) == *jid);
            // Under the caller's locks only the captured alias is read;
            // a host cache callback here could wait on those locks.
            let alias = match guard {
                Some(guard) => guard.anchor_alias(jid).and_then(|alias| alias.cloned()),
                None if explicit => None,
                None => self.device_list_identity_alias(jid).await,
            };
            let users = [
                jid.user.as_str(),
                alias.as_ref().map_or("", |a| a.user.as_str()),
            ];
            if explicit
                || !self
                    .signal_cache
                    .identity_continuity
                    .unchanged_primary_for(bootstrap_epoch, users)
            {
                return Err(PreKeyFetchError::PrimaryIdentityChanged);
            }
            conflicted.push(jid.clone());
            outcome.bundles.retain(|device, _| {
                device != jid
                    && !(cold_companions.contains(device)
                        && wacore::types::jid::adv_account_jid(device) == *jid)
            });
        }
        // Re-fetch only companions still lacking an own-slot anchor: an
        // omitted one must not delay the batch; unreadable drops alone.
        let mut anchors: Vec<(Jid, IdentityKeyBytes)> = Vec::new();
        // Anchors rescued from an alias slot, per primary: remembering one
        // fills the LID slot, so sibling companions reuse it instead of
        // reading the now-filled slot as a reason to skip the re-fetch.
        let mut rescued: Vec<(Jid, IdentityKeyBytes)> = Vec::new();
        for companion in &cold_companions {
            if outcome.bundles.contains_key(companion) {
                continue;
            }
            let primary = wacore::types::jid::adv_account_jid(companion);
            if conflicted.contains(&primary) {
                continue;
            }
            let anchor = match recovered_identities.get(&primary).or_else(|| {
                rescued
                    .iter()
                    .find(|(account, _)| *account == primary)
                    .map(|(_, key)| key)
            }) {
                Some(key) => Some(*key),
                None if primary.is_lid()
                    && matches!(self.cached_adv_account_identity(companion).await, Ok(None)) =>
                {
                    // The alias may have been learned during this fetch,
                    // after the caller's locks bound no alias for this
                    // account. Remember the anchor in the LID slot first:
                    // validation reads that locked slot, so a bundle
                    // certified by the alias key is not dropped as
                    // unanchored. The source alias rides along so the
                    // write is refused if the mapping moved off it, and a
                    // failed write only leaves this companion unkeyed.
                    // Resolve the source alias first, then capture the
                    // epoch before reading its key: learning the alias
                    // during this fetch is the rescue's premise, not a
                    // change to refuse, but a reset retiring the key
                    // after the read must refuse the write. Under the
                    // caller's locks only the in-memory reciprocal pair
                    // is read, never a host cache callback.
                    let bound = guard.and_then(|g| g.anchor_alias(&primary));
                    let alias = match bound {
                        // The bound alias anchors only while the pair
                        // still resolves back locally; a mapping that
                        // moved during the fetch retires that key.
                        Some(Some(alias))
                            if !self
                                .lid_pn_cache
                                .pair_moved_local(&primary.user, &alias.user)
                                .await =>
                        {
                            Some(alias.clone())
                        }
                        Some(Some(_)) => None,
                        // Persistence re-resolves the alias through the
                        // mapping store; under the caller's locks a custom
                        // store callback must never run, and its epoch is
                        // unavailable anyway, so this companion stays
                        // unkeyed this round.
                        Some(None) if self.lid_pn_cache.has_custom_store() => None,
                        Some(None) => self
                            .lid_pn_cache
                            .reciprocal_phone_number_local(&primary.user)
                            .await
                            .map(|pn| Jid::pn(&*pn)),
                        // Planning drifted outside the held bindings;
                        // no live alias lookup under the session fence.
                        None if guard.is_some_and(|g| g.is_bound()) => None,
                        None => self.reciprocal_identity_alias(&primary).await,
                    };
                    let epoch = self.signal_cache.identity_continuity.primary_snapshot();
                    let found = self
                        .companion_anchor_identity(companion, alias.as_ref())
                        .await
                        .ok()
                        .flatten()
                        .map(|key| (key, alias));
                    match found {
                        // A bound alias validates the re-fetch against its
                        // own slot under the held locks; remembering the
                        // anchor in the LID slot is only needed when
                        // validation will read that slot instead.
                        Some((key, _)) if matches!(bound, Some(Some(_))) => {
                            rescued.push((primary.clone(), key));
                            Some(key)
                        }
                        Some((key, alias)) => {
                            match self
                                .persist_adv_bootstrap_identity_with_alias_in_epoch(
                                    &primary, &key, epoch, alias, None,
                                )
                                .await
                            {
                                Ok(true) => {
                                    rescued.push((primary.clone(), key));
                                    Some(key)
                                }
                                Ok(false) => None,
                                Err(error) => {
                                    log::debug!(
                                        "remembering the rescued anchor for {} failed: {error:?}; \
                                     its companions stay unkeyed this round",
                                        primary.observe()
                                    );
                                    None
                                }
                            }
                        }
                        None => None,
                    }
                }
                None => None,
            };
            if let Some(anchor) = anchor {
                anchors.push((companion.clone(), anchor));
            }
        }
        let mut missing_companions: Vec<Jid> = Vec::new();
        for companion in &cold_companions {
            if anchors.iter().any(|(device, _)| device == companion)
                && !missing_companions.contains(companion)
            {
                missing_companions.push(companion.clone());
            }
        }
        if !missing_companions.is_empty() {
            let spec = match &refetch_reason {
                Some(reason) => {
                    PreKeyFetchSpec::with_reason(missing_companions.clone(), reason.clone())
                }
                None => PreKeyFetchSpec::new(missing_companions.clone()),
            }
            .with_account_identities(anchors.into_iter().collect())
            .with_pq_support(pq_support);
            match self.execute(spec).await {
                Ok(refetched) => {
                    for (jid, bundle) in refetched.bundles {
                        if missing_companions.contains(&jid) {
                            // A working bundle supersedes the stale refusal,
                            // which would read as unregistered downstream.
                            outcome.rejected.retain(|entry| entry.jid != jid);
                            outcome.bundles.insert(jid, bundle);
                        }
                    }
                    for rejected in refetched.rejected {
                        if missing_companions.contains(&rejected.jid) {
                            // The refetch verdict replaces the stale entry,
                            // code included, for downstream handling.
                            outcome.rejected.retain(|entry| entry.jid != rejected.jid);
                            outcome.rejected.push(rejected);
                        }
                    }
                }
                Err(error) => {
                    log::debug!(
                        "companion re-fetch after primary identity recovery failed: {error:?}; \
                     those companions stay unkeyed this round"
                    );
                }
            }
        }
        // Keep the public fetch outcome scoped to the caller's requested devices.
        for (jid, previous) in primary_snapshots {
            if let Some(bundle) = outcome.bundles.get_mut(&jid) {
                bundle.set_identity_snapshot(previous.map(|key| key.into_bytes()));
            }
        }
        outcome.bundles.retain(|jid, _| jids.contains(jid));
        outcome.rejected.retain(|entry| jids.contains(&entry.jid));

        for jid in outcome.bundles.keys() {
            log::debug!("Successfully parsed pre-key bundle for {}", jid.observe());
        }

        Ok(outcome)
    }

    /// Read trust without requesting network data. Notification handling runs
    /// on the read loop and must never wait for an IQ response of its own.
    pub(crate) async fn cached_adv_account_identity(
        &self,
        jid: &Jid,
    ) -> Result<Option<IdentityKeyBytes>, CachedAdvIdentityError> {
        use wacore::types::jid::JidExt;
        let primary = wacore::types::jid::adv_account_jid(jid);
        let backend = self.persistence_manager.backend();
        let cached: Option<IdentityKeyBytes> = match self
            .signal_cache
            .get_identity(&primary.to_protocol_address(), &*backend)
            .await?
        {
            Some(identity) => Some(
                IdentityKeyBytes::try_from(identity.as_ref())
                    .map_err(|_| CachedAdvIdentityError::InvalidStored)?,
            ),
            None => None,
        };
        #[cfg(feature = "mobile-core")]
        if let Some(session) = self.primary_mobile_session() {
            let snapshot = self.persistence_manager.get_device_snapshot();
            let is_self = [snapshot.pn.as_ref(), snapshot.lid.as_ref()]
                .into_iter()
                .flatten()
                .any(|own| own.user == primary.user && own.server == primary.server);
            if is_self {
                session
                    .validate_device(&snapshot)
                    .map_err(|_| CachedAdvIdentityError::InvalidPaired)?;
                let trusted = IdentityKeyBytes::from_bytes(
                    *snapshot.identity_key.public_key.public_key_bytes(),
                );
                if cached.is_some_and(|cached| cached != trusted) {
                    return Err(CachedAdvIdentityError::InvalidStored);
                }
                return Ok(Some(trusted));
            }
        }
        if cached.is_some() {
            return Ok(cached);
        }
        let snapshot = self.persistence_manager.get_device_snapshot();
        let is_self = [snapshot.pn.as_ref(), snapshot.lid.as_ref()]
            .into_iter()
            .flatten()
            .any(|own| own.user == primary.user && own.server == primary.server);
        if is_self
            && let Some(key) = snapshot
                .account
                .as_ref()
                .and_then(|account| account.account_signature_key.as_deref())
        {
            return Ok(Some(
                IdentityKeyBytes::try_from(key)
                    .map_err(|_| CachedAdvIdentityError::InvalidPaired)?,
            ));
        }
        Ok(None)
    }

    /// Establish the primary identity before trusting any companion metadata.
    /// First contact uses the primary's signed prekey, just as a direct primary
    /// session does. Device-list blobs never rotate an already stored identity.
    pub(crate) async fn ensure_adv_account_identity(
        &self,
        jid: &Jid,
    ) -> Result<IdentityKeyBytes, AdvBootstrapError> {
        self.ensure_adv_account_identity_for_refresh(jid, false, None)
            .await
    }

    pub(crate) async fn ensure_adv_account_identity_for_refresh(
        &self,
        jid: &Jid,
        group_refresh: bool,
        scope: Option<&crate::usync::DeviceRefreshScope>,
    ) -> Result<IdentityKeyBytes, AdvBootstrapError> {
        use wacore::types::jid::JidExt;
        // A scoped refresh keeps its originating generation and
        // shutdown instead of recapturing the live connection after
        // the identity-guard waits that precede this call.
        let (generation, shutdown) = match scope {
            Some(scope) => (scope.generation(), scope.shutdown_signal().clone()),
            None => (
                self.connection_generation.load(Ordering::Acquire),
                self.connection_shutdown_signal(),
            ),
        };
        let primary = wacore::types::jid::adv_account_jid(jid);
        // With a scope, every origin recheck also validates account,
        // binding, and socket identity, not only generation/shutdown.
        let ensure_origin = |client: &Self| -> Result<(), AdvBootstrapError> {
            if let Some(scope) = scope
                && !scope.is_live(client)
            {
                return Err(AdvBootstrapError::ScopeChanged);
            }
            ensure_adv_bootstrap_scope(&client.connection_generation, generation, &shutdown)
        };
        let bootstrap = async {
            ensure_origin(self)?;
            {
                // An existing account operation may be publishing the anchor.
                // Read behind it, then release the lock before cold admission.
                let address = primary.to_protocol_address();
                let lock = self.session_lock_for(address.as_str()).await;
                let _guard = lock.lock().await;
                ensure_origin(self)?;
                let cached = self.cached_adv_account_identity(&primary).await?;
                ensure_origin(self)?;
                if let Some(identity) = cached {
                    return Ok(identity);
                }
                // Installing the first key does not change its retirement
                // epoch. Keep the primary lock through the miss decision.
                if group_refresh
                    && self
                        .group_identity_missing(&primary, generation, false)
                        .await
                {
                    ensure_origin(self)?;
                    return Err(AdvBootstrapError::Query(
                        AdvPrimaryBundleError::Missing.into(),
                    ));
                }
            }
            loop {
                match self.adv_bootstrap().claim(generation, &primary) {
                    Ok(lease) => {
                        let result = self
                            .bootstrap_adv_account_identity(
                                &primary,
                                generation,
                                &shutdown,
                                group_refresh,
                                scope,
                            )
                            .await
                            .map_err(Arc::new);
                        ensure_origin(self)?;
                        *lease
                            .flight
                            .result
                            .lock()
                            .unwrap_or_else(|p| p.into_inner()) = Some(result.clone());
                        return result.map_err(shared_adv_bootstrap_error);
                    }
                    Err(flight) => {
                        let _ = flight.released.recv().await;
                        ensure_origin(self)?;
                        let result = flight
                            .result
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone();
                        if let Some(result) = result {
                            return result.map_err(shared_adv_bootstrap_error);
                        }
                        // Cancellation belongs to the leader, not its valid joiners.
                    }
                }
            }
        };
        futures::select_biased! {
            _ = wacore::runtime::wait_for_shutdown(&shutdown).fuse() => {
                Err(AdvBootstrapError::ConnectionClosed)
            },
            result = Box::pin(bootstrap).fuse() => result,
        }
    }

    /// Bound cold IQ concurrency, then recheck trust under the account fence before owned persistence.
    /// Cancelling the caller cannot release the admitted writer's fence or storage ownership.
    async fn bootstrap_adv_account_identity(
        &self,
        primary: &Jid,
        generation: u64,
        shutdown: &wacore::runtime::ShutdownSignal,
        group_refresh: bool,
        scope: Option<&crate::usync::DeviceRefreshScope>,
    ) -> Result<IdentityKeyBytes, AdvBootstrapError> {
        use wacore::types::jid::JidExt;
        let ensure_origin = |client: &Self| -> Result<(), AdvBootstrapError> {
            if let Some(scope) = scope
                && !scope.is_live(client)
            {
                return Err(AdvBootstrapError::ScopeChanged);
            }
            ensure_adv_bootstrap_scope(&client.connection_generation, generation, shutdown)
        };
        let query = self.adv_bootstrap().queries.acquire().await;
        ensure_origin(self)?;
        // A previous flight may have published while this caller waited for
        // admission. No Signal lock is held across either admission or the IQ.
        let cached = self.cached_adv_account_identity(primary).await?;
        ensure_origin(self)?;
        if let Some(identity) = cached {
            return Ok(identity);
        }
        let epoch = self.signal_cache.identity_continuity.primary_snapshot();
        // Snapshot before either IQ. A mapping learned during the final
        // refusal must not be mistaken for an alias we already queried.
        let group = if group_refresh && let Some(primary_epoch) = epoch {
            self.lid_pn_cache
                .identity_continuity
                .snapshot()
                .map(|mapping_epoch| GroupIdentityMiss {
                    generation,
                    primary_epoch,
                    mapping_epoch,
                    topology_generation: self.device_topology.current(),
                    answered_absent: false,
                })
        } else {
            None
        };
        let queried = self
            .query_account_identity_key(primary, group, scope)
            .await?;
        let key = queried.key;
        let queried_alias = queried.alias;
        let epoch = queried.parked_epoch.unwrap_or(epoch);
        drop(query);
        let address = primary.to_protocol_address();
        let lock = self.session_lock_for(address.as_str()).await;
        let guard = lock.lock_arc().await;
        ensure_origin(self)?;
        // Recovery or a primary message may have established a different
        // anchor during the query. Validate the caller against current trust;
        // a delayed cold response must never replace it.
        let cached = self.cached_adv_account_identity(primary).await?;
        ensure_origin(self)?;
        if let Some(identity) = cached {
            return Ok(identity);
        }
        let work = self
            .inbound_queues()
            .work
            .try_track()
            .ok_or(AdvBootstrapError::AdmissionClosed)?;
        let client = self
            .self_weak
            .get()
            .and_then(|weak| weak.upgrade())
            .ok_or(AdvBootstrapError::ClientOwnershipUnavailable)?;
        let current_generation = self.connection_generation.clone();
        let shutdown = shutdown.clone();
        let scope = scope.cloned();
        let primary_owned = primary.clone();
        let (send, receive) = futures::channel::oneshot::channel();
        // Once storage is admitted, its writer owns the primary fence and the
        // drain tracking until the backend finishes. Cancelling an IQ caller
        // must not let recovery overtake a host write that continues detached.
        self.runtime.spawn_detached(Box::pin(async move {
            let _guard = guard;
            let _work = work;
            let result = async {
                ensure_adv_bootstrap_scope(&current_generation, generation, &shutdown)?;
                if let Some(scope) = &scope
                    && !scope.is_live(&client)
                {
                    return Err(AdvBootstrapError::ScopeChanged);
                }
                let accepted = client
                    .persist_adv_bootstrap_identity_inner_with_alias(
                        &primary_owned,
                        &key,
                        epoch,
                        queried_alias.as_ref(),
                        scope.as_ref(),
                    )
                    .await?;
                ensure_adv_bootstrap_scope(&current_generation, generation, &shutdown)?;
                if let Some(scope) = &scope
                    && !scope.is_live(&client)
                {
                    return Err(AdvBootstrapError::ScopeChanged);
                }
                if !accepted {
                    return Err(AdvBootstrapError::Conflict(
                        crate::usync::DeviceListIdentityConflict::Bootstrap,
                    ));
                }
                Ok(key)
            }
            .await;
            let _ = send.send(result);
        }));
        receive
            .await
            .map_err(|_| AdvBootstrapError::PersistenceWorkerStopped)?
    }

    /// Load each companion's account identity key for the prekey parser;
    /// missing primaries join the fetch request.
    async fn collect_account_identities(
        &self,
        jids: &[Jid],
        guard: Option<&wacore::client::context::SessionLockGuard>,
    ) -> std::collections::HashMap<Jid, IdentityKeyBytes> {
        use futures::StreamExt;
        // Companions of one account share its anchor; read each account
        // once, overlapped. Empty LID slot stays cold: the primary joins
        // the fetch so bootstrap fences publication; PN fallback rescues
        // later. A failed slot read also stays cold, and under the
        // caller's locks only the bound alias's slot is read.
        let mut companions: Vec<Jid> = Vec::new();
        for jid in jids.iter().filter(|j| j.device != 0) {
            let account = wacore::types::jid::adv_account_jid(jid);
            if !companions
                .iter()
                .any(|c| wacore::types::jid::adv_account_jid(c) == account)
            {
                companions.push(jid.clone());
            }
        }
        let accounts: Vec<(Jid, IdentityKeyBytes)> = futures::stream::iter(companions)
            .map(|jid| async move {
                let account = wacore::types::jid::adv_account_jid(&jid);
                if account.is_lid()
                    && matches!(self.cached_adv_account_identity(&jid).await, Ok(None))
                {
                    return None;
                }
                let identity = match guard.and_then(|g| g.anchor_alias(&account)) {
                    Some(alias) => self.companion_anchor_identity(&jid, alias).await,
                    None if guard.is_some_and(|g| g.is_bound()) => Ok(None),
                    None => self.companion_account_identity(&jid).await,
                };
                identity.ok().flatten().map(|identity| (account, identity))
            })
            .buffer_unordered(16)
            .filter_map(|entry| async move { entry })
            .collect()
            .await;
        jids.iter()
            .filter(|j| j.device != 0)
            .filter_map(|jid| {
                let account = wacore::types::jid::adv_account_jid(jid);
                accounts
                    .iter()
                    .find(|(a, _)| *a == account)
                    .map(|(_, identity)| (jid.clone(), *identity))
            })
            .collect()
    }

    /// Query the WhatsApp server for how many pre-keys it currently has for this device.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.server_pre_key_count",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub(crate) async fn get_server_pre_key_count(&self) -> Result<usize, crate::request::IqError> {
        let response = self.execute(PreKeyCountSpec::new()).await?;
        Ok(response.count)
    }

    /// Upload prekeys at login if the persisted flag indicates they're needed.
    /// Matches WA Web's PassiveTasks.js:30 which checks `getServerHasPreKeys()`.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.upload_pre_keys_at_login",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub(crate) async fn upload_pre_keys_at_login(&self) -> Result<(), PreKeyUploadError> {
        let has_prekeys = self
            .persistence_manager
            .get_device_snapshot()
            .server_has_prekeys;

        if has_prekeys {
            log::debug!("Server has prekeys (persisted flag), skipping login upload.");
            return Ok(());
        }

        // Serialize with prekey-low/digest paths to avoid duplicate uploads
        let _guard = self.prekey_upload_lock.lock().await;

        // Re-check after acquiring lock (another task may have uploaded)
        if self
            .persistence_manager
            .get_device_snapshot()
            .server_has_prekeys
        {
            return Ok(());
        }

        log::info!("Server missing prekeys (persisted flag), uploading.");
        // Operation-level outcome (the login path skips the retry wrapper).
        let r = self.upload_pre_keys_inner().await;
        wacore::telemetry::prekey_upload(if r.is_ok() { "ok" } else { "fail" });
        r
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.upload_pre_keys",
            level = "debug",
            skip_all,
            fields(force = force, wanted = ?wanted),
            err(Debug)
        )
    )]
    async fn upload_pre_keys_with_count(
        &self,
        force: bool,
        wanted: Option<usize>,
        outcome: &mut ClassicPreKeyUpload,
    ) -> Result<(), PreKeyUploadError> {
        // Decision is should_upload_pre_keys(force, count), but a forced upload short-circuits
        // and skips the server-count IQ entirely: WA Web's handlePreKeyLow uploads
        // unconditionally, so a stale or transiently-failing count must never block or delay
        // the replenish. Only a non-forced caller queries the count and applies the guard.
        if !force {
            let server_count = self.get_server_pre_key_count().await?;

            if !should_upload_pre_keys(force, server_count) {
                log::debug!("Server has {server_count} pre-keys, no upload needed.");
                return Ok(());
            }

            log::debug!("Server has {server_count} pre-keys, uploading.");
        }

        let wanted = wanted.unwrap_or_else(|| self.wanted_pre_key_count.load(Ordering::Relaxed));
        self.upload_pre_keys_inner_with_count(wanted, outcome).await
    }

    /// Get-or-generate ONE one-time prekey, mirroring WA Web's
    /// `getOrGenSinglePreKey` = `getOrGenPreKeys(1)`: reuse the first
    /// generated-but-unuploaded window key when one exists (it stays in the
    /// window and is uploaded by the next batch, like WA Web), else generate a
    /// fresh key at `NEXT_PK_ID` and advance the counter at generation time.
    /// The caller must hold `prekey_upload_lock` to serialize the watermark
    /// math with the upload path.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.get_or_gen_prekey",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub(crate) async fn get_or_gen_single_pre_key(
        &self,
    ) -> Result<(u32, PublicKey), PreKeyUploadError> {
        let device_snapshot = self.persistence_manager.get_device_snapshot();
        let backend = device_snapshot.backend.clone();
        let max_id = if prekey_watermarks_need_recovery(
            device_snapshot.first_unupload_pre_key_id,
            device_snapshot.next_pre_key_id,
        ) {
            backend.get_max_prekey_id().await?
        } else {
            0
        };
        let plan = plan_prekey_upload(
            device_snapshot.first_unupload_pre_key_id,
            device_snapshot.next_pre_key_id,
            max_id,
            1,
        );

        if plan.gen_count == 0 {
            // Load the whole remaining window: a consumed head (a previously
            // reused retry key the peer already spent) must not abandon the
            // still-live keys behind it, so the heal advances FIRST to the
            // next stored id instead of past the window. WA Web throws on a
            // missing head; healing is strictly better and stays in the same
            // id namespace.
            let window_ids: Vec<u32> =
                (plan.window_start..device_snapshot.next_pre_key_id).collect();
            let mut rows = backend.load_prekeys_batch(&window_ids).await?;
            rows.sort_unstable_by_key(|(id, _)| *id);
            if let Some((id, record)) = rows.into_iter().next() {
                if id != plan.window_start {
                    log::warn!(
                        "prekey window head {} missing from store; advancing to {id}",
                        plan.window_start
                    );
                    self.persistence_manager
                        .process_command(DeviceCommand::SetPreKeyWatermarks {
                            next_pre_key_id: device_snapshot.next_pre_key_id,
                            first_unupload_pre_key_id: id,
                        })
                        .await;
                }
                let structure = waproto::codec::pre_key_record_decode(&record)?;
                let record = wacore::libsignal::store::record_helpers::prekey_structure_to_record(
                    structure,
                )?;
                return Ok((id, record.key_pair()?.public_key));
            }
            log::warn!(
                "prekey window [{}, {}) fully consumed; generating fresh",
                plan.window_start,
                device_snapshot.next_pre_key_id
            );
        }

        let id = if plan.gen_count > 0 {
            plan.gen_start
        } else {
            // Empty window: generate at NEXT and collapse FIRST onto it. This
            // path bypasses the planner's boundary handling, so wrap to 1 at
            // the 24-bit edge like the planner's collapse does.
            let raw = device_snapshot
                .next_pre_key_id
                .max(plan.window_start.saturating_add(1));
            if raw > MAX_PREKEY_ID { 1 } else { raw }
        };
        let key_pair = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let mut encoded_record = Vec::new();
        encode_pre_key_record_to(id, &key_pair, &mut encoded_record);
        backend
            .store_prekey(id, &encoded_record, PreKeyUploadState::Pending)
            .await?;
        self.persistence_manager
            .process_command(DeviceCommand::SetPreKeyWatermarks {
                next_pre_key_id: id.saturating_add(1),
                first_unupload_pre_key_id: if plan.gen_count > 0 {
                    plan.window_start
                } else {
                    id
                },
            })
            .await;
        // Same durability pairing as the batch path: the stored key is
        // durable, so its watermarks must not ride the lazy saver. A failed
        // flush fails the allocation; the retry dance recovers later.
        self.persistence_manager.flush().await.map_err(|error| {
            PreKeyUploadError::new(PreKeyUploadErrorKind::FlushWatermarks(error))
        })?;
        Ok((id, key_pair.public_key))
    }

    /// WA Web `markKeyAsUploaded`: exclude a retry-distributed one-time prekey
    /// from the next batch upload's server offer, so the same id is never both
    /// direct-distributed AND pooled. The `_guard` proof makes holding
    /// `prekey_upload_lock` a compile-time requirement: the snapshot read and
    /// the watermark write must be atomic against the batch upload path, or a
    /// stale `next_pre_key_id` could roll the upper watermark back. Idempotent.
    pub(crate) async fn mark_single_prekey_uploaded(
        &self,
        _guard: &async_lock::MutexGuard<'_, ()>,
        id: u32,
    ) -> Result<(), PreKeyUploadError> {
        let device_snapshot = self.persistence_manager.get_device_snapshot();
        if device_snapshot.first_unupload_pre_key_id != id {
            return Ok(());
        }
        let next_first = if id >= MAX_PREKEY_ID { 1 } else { id + 1 };
        // Only when marking the terminal id itself (id == MAX) does a preceding
        // allocation leave NEXT at MAX+1 (out of range); collapse it onto the
        // wrapped low watermark so the next window is empty ([next_first,
        // next_first)). Keying on NEXT alone would wrongly discard a non-terminal
        // high-end window whose head sits just below MAX.
        let next_pre_key_id =
            if id >= MAX_PREKEY_ID && device_snapshot.next_pre_key_id > MAX_PREKEY_ID {
                next_first
            } else {
                device_snapshot.next_pre_key_id
            };
        self.persistence_manager
            .process_command(DeviceCommand::SetPreKeyWatermarks {
                next_pre_key_id,
                first_unupload_pre_key_id: next_first,
            })
            .await;
        self.persistence_manager.flush().await.map_err(|error| {
            PreKeyUploadError::new(PreKeyUploadErrorKind::FlushMarkedWatermark(error))
        })?;
        Ok(())
    }

    /// Generate and upload the configured number of pre-keys (see
    /// [`Client::set_wanted_pre_key_count`]). Shared by `upload_pre_keys` and
    /// `upload_pre_keys_at_login` to avoid redundant server count queries.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.upload_pre_keys_inner",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    async fn upload_pre_keys_inner(&self) -> Result<(), PreKeyUploadError> {
        let wanted = self.wanted_pre_key_count.load(Ordering::Relaxed);
        self.upload_pre_keys_inner_with_count(wanted, &mut ClassicPreKeyUpload::Skipped)
            .await
    }

    async fn upload_pre_keys_inner_with_count(
        &self,
        wanted: usize,
        outcome: &mut ClassicPreKeyUpload,
    ) -> Result<(), PreKeyUploadError> {
        self.upload_pre_keys_pass(true, wanted, outcome).await
    }

    /// One upload pass. `allow_collapse_retry` permits a single inline rerun
    /// after collapsing a fully consumed window, so a one-shot caller (the
    /// login path logs and moves on) still ends the pass with fresh keys; the
    /// rerun cannot hit the empty branch again because the collapsed plan
    /// generates a full batch.
    async fn upload_pre_keys_pass(
        &self,
        allow_collapse_retry: bool,
        configured: usize,
        outcome: &mut ClassicPreKeyUpload,
    ) -> Result<(), PreKeyUploadError> {
        // INVARIANT: every caller holds `prekey_upload_lock` (login, prekey-low
        // notification, refresh, digest repair), serializing the watermark math
        // with the retry-receipt single-key path.
        let device_snapshot = self.persistence_manager.get_device_snapshot();
        let backend = device_snapshot.backend.clone();

        let wanted = clamp_wanted_pre_key_count(configured);
        if wanted != configured {
            log::warn!("wanted_pre_key_count {configured} out of range, clamped to {wanted}");
        }

        // WA Web getOrGenPreKeys: re-offer the leftover generated-but-unuploaded
        // window first and only generate enough new keys to reach the target.
        let max_id = if prekey_watermarks_need_recovery(
            device_snapshot.first_unupload_pre_key_id,
            device_snapshot.next_pre_key_id,
        ) {
            backend.get_max_prekey_id().await?
        } else {
            0
        };
        if device_snapshot.first_unupload_pre_key_id == 0 {
            log::info!(
                "Initialising prekey upload window (legacy counter = {}, MAX(key_id) = {})",
                device_snapshot.next_pre_key_id,
                max_id
            );
        }
        let plan = plan_prekey_upload(
            device_snapshot.first_unupload_pre_key_id,
            device_snapshot.next_pre_key_id,
            max_id,
            wanted,
        );

        // Public keys of the freshly generated batch, kept from generation so the
        // upload never reads them back out of the store and never decodes protobuf
        // to recover a key it just held in hand. Empty when the plan only re-offers
        // leftover window keys (gen_count == 0).
        let mut fresh_pre_keys: Vec<(u32, PublicKey)> = Vec::new();
        if plan.gen_count > 0 {
            let gen_start = plan.gen_start;
            let gen_count = plan.gen_count as usize;
            // Per-key X25519 generation and protobuf encoding are CPU-bound, and the
            // batch size is caller-configurable, so offload the whole batch to keep
            // the async executor responsive. Records are encoded into one contiguous
            // buffer with zero-copy Bytes slices instead of an alloc per record.
            let (encoded_batch, generated) = wacore::runtime::blocking(&*self.runtime, move || {
                // Seed one CSPRNG and advance it per key, rather than reseeding from
                // entropy on every iteration.
                let mut rng = rand::make_rng::<rand::rngs::StdRng>();
                // Encode each record into the shared buffer and drop it immediately so the
                // whole batch of PreKeyRecordStructures (each owns two heap Vecs of key bytes)
                // is never resident at once — that batch was the dominant controllable peak on
                // the connect path. MAX_RECORD_LEN keeps the buffer to a single allocation;
                // being just a capacity hint, it uses the type-level upper bound (1-byte id
                // tag + <=5-byte u32 varint + two 34 B key fields = 74) rather than depending
                // on the tighter 24-bit id cap.
                const MAX_RECORD_LEN: usize = 74;
                let mut pubkeys = Vec::with_capacity(gen_count);
                let mut ends = Vec::with_capacity(gen_count);
                let mut buf = Vec::with_capacity(gen_count * MAX_RECORD_LEN);
                let mut record = waproto::whatsapp::PreKeyRecordStructure::default();
                const KEY_BATCH: usize = 8;
                let mut encode = |i: usize, key_pair: KeyPair| {
                    let pre_key_id = gen_start + i as u32;
                    record.id = Some(pre_key_id);
                    let public = record.public_key.get_or_insert_default();
                    public.clear();
                    public.extend_from_slice(key_pair.public_key.public_key_bytes());
                    let private = record.private_key.get_or_insert_default();
                    private.clear();
                    private.extend_from_slice(key_pair.private_key.serialize());
                    waproto::codec::pre_key_record_encode_into(&record, &mut buf);
                    // MAX_PRE_KEY_UPLOAD_BATCH * MAX_RECORD_LEN fits in u32.
                    ends.push(buf.len() as u32);
                    pubkeys.push((pre_key_id, key_pair.public_key));
                };
                let full = gen_count / KEY_BATCH * KEY_BATCH;
                for start in (0..full).step_by(KEY_BATCH) {
                    for (i, pair) in KeyPair::generate_batch::<KEY_BATCH>(&mut rng)
                        .into_iter()
                        .enumerate()
                    {
                        encode(start + i, pair);
                    }
                }
                for i in full..gen_count {
                    encode(i, KeyPair::generate(&mut rng));
                }
                PackedPreKeys::new(gen_start, bytes::Bytes::from(buf), ends)
                    .map(|encoded| (encoded, pubkeys))
            })
            .await?;

            // Persist the freshly generated prekeys before uploading them so they are
            // already available for local decryption if the server starts sending
            // pkmsg traffic immediately after accepting the upload.
            // Propagate errors — uploading a key we can't store locally would cause
            // decryption failures when the server hands it out.
            backend
                .store_packed_prekeys(encoded_batch, PreKeyUploadState::Pending)
                .await?;
            fresh_pre_keys = generated;
        }

        // Advance NEXT at GENERATION time (WA Web savePreKeys) and initialise
        // FIRST for a legacy device, in one command. From here the window
        // covers every stored-but-unuploaded key, so a failure below never
        // leads to regenerating over live ids.
        self.persistence_manager
            .process_command(DeviceCommand::SetPreKeyWatermarks {
                next_pre_key_id: plan.new_next,
                first_unupload_pre_key_id: plan.window_start,
            })
            .await;
        // The generated rows are already durable; the watermarks ride the lazy
        // device saver. Flush them now so a crash before the IQ cannot reload
        // pre-generation watermarks and orphan the stored window. A failed
        // flush aborts the pass: proceeding would upload keys whose
        // accounting is not durable, the exact state this barrier prevents.
        self.persistence_manager.flush().await.map_err(|error| {
            PreKeyUploadError::new(PreKeyUploadErrorKind::FlushWatermarks(error))
        })?;

        // Only the leftover (already-stored) window keys are read back and decoded;
        // the fresh ones are already in `fresh_pre_keys`. On the common connect path
        // the window is all-fresh, so this reads and decodes nothing. Leftover gaps
        // are tolerated (a window key consumed via a retry receipt leaves a hole).
        let leftover_ids: Vec<u32> = (0..plan.available).map(|i| plan.window_start + i).collect();
        let mut leftover_rows = if leftover_ids.is_empty() {
            Vec::new()
        } else {
            backend.load_prekeys_batch(&leftover_ids).await?
        };
        leftover_rows.sort_unstable_by_key(|(id, _)| *id);

        if plan.gen_count == 0 && leftover_rows.is_empty() {
            // A fully consumed/missing leftover window with no generation would bail
            // forever (available > 0 keeps gen_count at 0). Collapse the window and
            // rerun the pass so a one-shot caller still uploads.
            self.persistence_manager
                .process_command(DeviceCommand::SetPreKeyWatermarks {
                    next_pre_key_id: plan.new_next,
                    first_unupload_pre_key_id: plan.new_next,
                })
                .await;
            if allow_collapse_retry {
                log::warn!(
                    "prekey window [{}, {}) fully missing; collapsed, regenerating",
                    plan.window_start,
                    plan.new_next
                );
                return Box::pin(self.upload_pre_keys_pass(false, configured, outcome)).await;
            }
            return Err(PreKeyUploadError::new(PreKeyUploadErrorKind::NoPrekey));
        }

        let pre_key_pairs = if leftover_rows.is_empty() {
            fresh_pre_keys
        } else {
            let mut pairs: Vec<(u32, PublicKey)> =
                Vec::with_capacity(leftover_rows.len() + fresh_pre_keys.len());
            // Leftover keys live only in the store, so decode them in full — the same
            // `PreKeyRecordStructure::decode` the consume path runs, so a record
            // accepted here is one this device can later decrypt with. Fresh keys skip
            // decode entirely; their public keys never left memory.
            for (id, record) in &leftover_rows {
                let public_key = waproto::codec::pre_key_record_decode(&record[..])
                    .map_err(PreKeyUploadError::from)
                    .and_then(|s| {
                        let raw = s.public_key.ok_or_else(|| {
                            PreKeyUploadError::new(PreKeyUploadErrorKind::MissingPublicKey)
                        })?;
                        PublicKey::from_djb_public_key_bytes(&raw).map_err(PreKeyUploadError::from)
                    });
                match public_key {
                    Ok(public_key) => pairs.push((*id, public_key)),
                    Err(e) => log::warn!("skipping undecodable prekey record {id}: {e:?}"),
                }
            }
            // Fresh ids exceed every leftover id and were generated in ascending
            // order, so appending keeps `pairs` sorted (last_id reads the tail).
            pairs.extend(fresh_pre_keys);
            pairs
        };
        if pre_key_pairs.is_empty() {
            return Err(PreKeyUploadError::new(
                PreKeyUploadErrorKind::NoDecodablePrekey,
            ));
        }
        let last_id = pre_key_pairs
            .last()
            .map(|(id, _)| *id)
            .expect("non-empty checked above");
        let uploaded_count = pre_key_pairs.len();
        let pre_key_ids: Vec<u32> = pre_key_pairs.iter().map(|(id, _)| *id).collect();

        let spec = PreKeyUploadSpec::new(
            device_snapshot.registration_id,
            device_snapshot.identity_key.public_key,
            device_snapshot.signed_pre_key_id,
            device_snapshot.signed_pre_key.public_key,
            device_snapshot.signed_pre_key_signature,
            pre_key_pairs,
        );

        // Mark the window uploaded BEFORE the send, like WA Web's
        // markKeyAsUploaded (PreKeysJob.js runs it ahead of the IQ). On a
        // mid-flight failure the server state is unknown, so the keys are
        // abandoned rather than re-offered: re-uploading an id a peer may
        // already have consumed would corrupt the server pool. The keys stay
        // stored locally and remain decryptable if the upload did land.
        self.persistence_manager
            .process_command(DeviceCommand::SetPreKeyWatermarks {
                next_pre_key_id: plan.new_next,
                first_unupload_pre_key_id: plan.window_start.max(last_id.saturating_add(1)),
            })
            .await;
        // The abandon watermark must be durable BEFORE the fallible send: a
        // crash after a failed IQ would otherwise reload FIRST=window_start
        // and re-offer ids that may already be in the server pool. A failed
        // flush aborts instead of sending with non-durable abandonment.
        self.persistence_manager.flush().await.map_err(|error| {
            PreKeyUploadError::new(PreKeyUploadErrorKind::FlushAbandonWatermark(error))
        })?;

        // WAWebUploadPreKeysJob clears the PQ migration before every classic
        // SET, so the Kyber keys are uploaded again after it. The reset sits
        // on the send boundary, after every fallible local preparation: a
        // failed flush or a cancellation before this point leaves the
        // migration intact for the next upload trigger to recover, while a
        // SET that might have reached the server (reset landed, outcome
        // attempted) still schedules PQ recovery.
        self.reset_pq_migration().await?;
        *outcome = ClassicPreKeyUpload::SetAttempted;
        self.execute(spec).await?;

        // Mark the uploaded prekeys as server-synced. UPDATE semantics: a
        // window key consumed by an inbound pkmsg while the IQ was in flight
        // (retry-receipt keys are reachable that way, and consumption is not
        // serialized by prekey_upload_lock) must stay deleted, not be
        // resurrected by an upsert of the stale record.
        let uploaded_ids: Vec<u32> = pre_key_ids;
        if let Err(e) = backend.mark_prekeys_uploaded(&uploaded_ids).await {
            log::warn!("Failed to mark prekeys as uploaded: {:?}", e);
        }

        // Persist flag matching WA Web's setServerHasPreKeys(true) (PreKeysJob.js:79)
        self.persistence_manager
            .modify_device(|d| d.server_has_prekeys = true)
            .await;

        log::debug!(
            "Successfully uploaded {} pre-keys ({} reused from the window) starting from {}.",
            uploaded_count,
            plan.available,
            plan.window_start
        );

        Ok(())
    }

    /// Upload pre-keys with Fibonacci retry backoff matching WA Web's `PromiseRetryLoop`.
    ///
    /// Retry schedule: 1s, 2s, 3s, 5s, 8s, 13s, ... capped at 610s.
    /// Verified against WA Web JS: `{ algo: { type: "fibonacci", first: 1e3, second: 2e3 }, max: 61e4 }`
    ///
    /// `max` caps the delay, not the attempt count: `WAWebUploadPreKeysJob` ends its
    /// loop only by calling `endWithValue` on `success`, and its error arms (>=500,
    /// 406, anything else — 429 lands in the last) all fall through to the same
    /// retry. So the absence of an attempt limit here is the mirror, not a gap; the
    /// disconnect bail below is an exit WA Web does not even have (it awaits
    /// `waitForConnection()` instead).
    ///
    /// When `force` is true, bypasses the count guard (used by digest repair path).
    pub(crate) async fn upload_pre_keys_with_retry(
        &self,
        force: bool,
    ) -> Result<(), PreKeyUploadError> {
        self.upload_pre_keys_with_retry_count(force, None)
            .await
            .map(drop)
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.upload_pre_keys_retry",
            level = "debug",
            skip_all,
            fields(force = force, wanted = ?wanted),
            err(Debug)
        )
    )]
    async fn upload_pre_keys_with_retry_count(
        &self,
        force: bool,
        wanted: Option<usize>,
    ) -> Result<ClassicPreKeyUpload, PreKeyUploadError> {
        let mut delay_a: u64 = 1;
        let mut delay_b: u64 = 2;
        const MAX_DELAY_SECS: u64 = 610;
        let mut outcome = ClassicPreKeyUpload::Skipped;

        loop {
            let result = self
                .upload_pre_keys_with_count(force, wanted, &mut outcome)
                .await;
            match result {
                Ok(()) => {
                    log::info!("Pre-key upload succeeded");
                    // Operation-level outcome: one emit per logical upload, not per attempt.
                    wacore::telemetry::prekey_upload("ok");
                    return Ok(outcome);
                }
                Err(e) => {
                    let delay = delay_a.min(MAX_DELAY_SECS);
                    log::warn!("Pre-key upload failed, retrying in {}s: {:?}", delay, e);

                    self.runtime
                        .sleep(std::time::Duration::from_secs(delay))
                        .await;

                    // Bail if disconnected during retry wait
                    if !self.is_logged_in() {
                        wacore::telemetry::prekey_upload("fail");
                        return Err(PreKeyUploadError::new(
                            PreKeyUploadErrorKind::ConnectionLost,
                        ));
                    }

                    // Clamped like `fibonacci_backoff`: the sleep is already
                    // capped, so past MAX the state only exists to overflow
                    // (u64 at ~90 retries, a debug panic).
                    let next = delay_a.saturating_add(delay_b).min(MAX_DELAY_SECS);
                    delay_a = delay_b;
                    delay_b = next;
                }
            }
        }
    }

    async fn upload_pre_keys_and_schedule_pq(
        &self,
        guard: async_lock::MutexGuard<'_, ()>,
        force: bool,
        wanted: Option<usize>,
    ) -> Result<(), PreKeyUploadError> {
        let generation = self.connection_generation.load(Ordering::Acquire);
        let outcome = self.upload_pre_keys_with_retry_count(force, wanted).await?;
        drop(guard);
        if matches!(outcome, ClassicPreKeyUpload::SetAttempted)
            && self.pq_signal_policy() == crate::pq_signal::PqSignalPolicy::FollowServer
            && let Some(client) = self.self_weak.get().and_then(|weak| weak.upgrade())
        {
            self.runtime.spawn_detached(Box::pin(async move {
                if client.connection_generation.load(Ordering::Acquire) == generation
                    && !client.is_shutting_down()
                    && let Err(error) = client.upload_pq_pre_keys().await
                {
                    log::warn!("Kyber prekey upload after classic SET failed: {error}");
                }
            }));
        }
        Ok(())
    }

    /// Force-refresh the server's one-time pre-key pool with a fresh batch.
    ///
    /// Intended for callers that just restored a device from an external source
    /// into an `InMemoryBackend`. The server
    /// may still hold pre-key IDs whose private key material the caller cannot
    /// reconstruct; any `pkmsg` referencing those IDs will fail forever with
    /// `InvalidPreKeyId`. Uploading a fresh batch gives the server new IDs the
    /// caller *does* have locally, and old unmatched IDs drain as peers consume
    /// them.
    ///
    /// Acquires `prekey_upload_lock` for the duration so this force-upload
    /// cannot race on `start_id` with the count-based and digest-repair paths.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.refresh_pre_keys",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub async fn refresh_pre_keys(&self) -> Result<(), PreKeyUploadError> {
        let guard = self.prekey_upload_lock.lock().await;
        self.upload_pre_keys_and_schedule_pq(guard, true, None)
            .await
    }

    /// Force-refresh the server pool using a caller-selected batch size without
    /// changing the client's configured background replenishment size. The
    /// count is clamped to the same protocol-safe bounds as regular uploads.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.refresh_pre_keys_with_count",
            level = "debug",
            skip_all,
            fields(count = count),
            err(Debug)
        )
    )]
    pub async fn refresh_pre_keys_with_count(&self, count: usize) -> Result<(), PreKeyUploadError> {
        let guard = self.prekey_upload_lock.lock().await;
        self.upload_pre_keys_and_schedule_pq(guard, true, Some(count))
            .await
    }

    /// Ensure the server pool is above the low-water mark.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.ensure_pre_keys",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub async fn ensure_pre_keys(&self) -> Result<(), PreKeyUploadError> {
        let guard = self.prekey_upload_lock.lock().await;
        self.upload_pre_keys_and_schedule_pq(guard, false, None)
            .await
    }

    /// Validate server key bundle digest, re-uploading only when the server has no record.
    ///
    /// Matches WA Web's `WAWebDigestKeyJob.digestKey()`:
    /// 1. Queries server for key bundle digest (identity + signed prekey + prekey IDs + SHA-1 hash)
    /// 2. If server returns 404 (no record): triggers `upload_pre_keys_with_retry()`
    /// 3. If server returns 406/503/other error: logs and does nothing
    /// 4. On success: loads local keys and computes SHA-1 over the same material
    /// 5. If validation fails (regId mismatch, missing prekey, hash mismatch): logs warning,
    ///    does NOT re-upload — WA Web catches all `validateLocalKeyBundle` exceptions without
    ///    re-uploading; the normal `RotateKeyJob` will eventually refresh keys
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.session.validate_digest_key",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub async fn validate_digest_key(&self) -> Result<(), PreKeyUploadError> {
        // Hold the lock across the whole pass so the 404 re-upload can't race with
        // `upload_pre_keys_at_login`, `handle_prekey_low`, or `refresh_pre_keys` on
        // `next_pre_key_id` allocation.
        let guard = self.prekey_upload_lock.lock().await;

        let response = match self.execute(DigestKeyBundleSpec::new()).await {
            Ok(resp) => resp,
            Err(crate::request::IqError::ServerError { code: 404, .. }) => {
                log::warn!("digestKey: no record found for current user, re-uploading");
                return self
                    .upload_pre_keys_and_schedule_pq(guard, true, None)
                    .await;
            }
            Err(crate::request::IqError::ServerError { code: 406, .. }) => {
                log::warn!("digestKey: malformed request");
                return Ok(());
            }
            Err(crate::request::IqError::ServerError { code: 503, .. }) => {
                log::warn!("digestKey: service unavailable");
                return Ok(());
            }
            Err(crate::request::IqError::ParseError(e)) => {
                // WA Web catches parse failures without re-uploading
                log::debug!("digestKey: unparseable digest response ({e}), skipping");
                return Ok(());
            }
            Err(e) => {
                if !self.is_shutting_down() {
                    log::warn!("digestKey: server error: {:?}", e);
                }
                return Ok(());
            }
        };

        // WA Web's validateLocalKeyBundle validates but catches ALL exceptions without
        // re-uploading. The catch block in digestKey() sets a=false for any throw from y(),
        // meaning only 404 triggers re-upload. We match that: log warnings, return Ok(()).
        let device_snapshot = self.persistence_manager.get_device_snapshot();
        if response.reg_id != device_snapshot.registration_id {
            log::warn!(
                "digestKey: registration ID mismatch (server={}, local={}), skipping",
                response.reg_id,
                device_snapshot.registration_id
            );
            return Ok(());
        }

        // Compute local SHA-1 digest over the same material as WA Web's validateLocalKeyBundle:
        // identity_pub_key + signed_prekey_pub + signed_prekey_signature + (for each prekey ID: load 32-byte pubkey)
        let identity_bytes = IdentityKeyBytes::from_bytes(
            *device_snapshot.identity_key.public_key.public_key_bytes(),
        );
        let skey_pub_bytes = crate::SignedPreKeyPublicKey::from_bytes(
            *device_snapshot.signed_pre_key.public_key.public_key_bytes(),
        );
        let skey_sig_bytes = &device_snapshot.signed_pre_key_signature;

        let backend = self
            .persistence_manager
            .get_device_snapshot()
            .backend
            .clone();

        // Batch-load all prekeys referenced by the server digest
        let loaded = match backend.load_prekeys_batch(&response.prekey_ids).await {
            Ok(v) => v,
            Err(e) => {
                log::warn!("digestKey: failed to batch-load prekeys: {:?}, skipping", e);
                return Ok(());
            }
        };

        let local_hash = if response.is_pq_hash() {
            pq_digest_prekey_records(
                &*self.runtime,
                &identity_bytes,
                &skey_pub_bytes,
                skey_sig_bytes,
                &response,
                loaded,
                &*backend,
            )
            .await
        } else {
            digest_prekey_records(
                &identity_bytes,
                &skey_pub_bytes,
                skey_sig_bytes,
                &response.prekey_ids,
                loaded,
            )
        };
        let local_hash = match local_hash {
            Ok(hash) => hash,
            Err(PrekeyDigestError::Missing(id)) => {
                log::warn!("digestKey: missing local prekey {id}, skipping");
                return Ok(());
            }
            Err(PrekeyDigestError::Storage(id)) => {
                log::warn!("digestKey: failed to load Kyber prekey {id} from storage, skipping");
                return Ok(());
            }
            Err(PrekeyDigestError::Invalid(id)) => {
                log::warn!("digestKey: prekey {id} has no public key, skipping");
                return Ok(());
            }
        };

        if local_hash != response.hash {
            log::warn!(
                "digestKey: hash mismatch (server={}, local={}), skipping",
                hex::encode(&response.hash),
                hex::encode(local_hash.as_slice())
            );
            return Ok(());
        }

        log::debug!("digestKey: key bundle validation successful");
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PrekeyDigestError {
    Missing(u32),
    Invalid(u32),
    /// The Kyber lookup itself failed; absence was not established.
    Storage(u32),
}

/// The 32-byte digest `WARequestPreKeyDigestProtocol` compares when the
/// server's hash covers Kyber keys. Each listed one-time Kyber key and the
/// listed last-resort key must be stored, like the classic prekeys, or the
/// result is `UnknownPreKey` (here [`PrekeyDigestError::Missing`]).
async fn pq_digest_prekey_records(
    runtime: &dyn wacore::runtime::Runtime,
    identity: &IdentityKeyBytes,
    signed: &crate::SignedPreKeyPublicKey,
    signature: &crate::SignedPreKeySignature,
    response: &wacore::iq::prekeys::DigestKeyBundleResponse,
    loaded: Vec<(u32, bytes::Bytes)>,
    backend: &dyn wacore::store::traits::Backend,
) -> Result<crate::PreKeyBundleHash, PrekeyDigestError> {
    use wacore::libsignal::protocol::KyberPreKeyRecord;

    async fn kyber(
        backend: &dyn wacore::store::traits::Backend,
        id: u32,
        kind: wacore::store::traits::KyberKeyKind,
    ) -> Result<KyberPreKeyRecord, PrekeyDigestError> {
        let row = backend
            .load_kyber_prekey(id)
            .await
            .map_err(|_| PrekeyDigestError::Storage(id))?
            .filter(|row| row.kind == kind)
            .ok_or(PrekeyDigestError::Missing(id))?;
        KyberPreKeyRecord::deserialize(&row.record).map_err(|_| PrekeyDigestError::Invalid(id))
    }

    let by_id: std::collections::HashMap<_, _> = loaded.into_iter().collect();
    let mut classic = Vec::with_capacity(response.prekey_ids.len());
    for &id in &response.prekey_ids {
        let record = by_id.get(&id).ok_or(PrekeyDigestError::Missing(id))?;
        let public = wacore::prekeys::extract_prekey_public_key(record)
            .ok_or(PrekeyDigestError::Invalid(id))?;
        classic.push(record.slice_ref(public));
    }
    let last_resort = match response.pq_last_resort_id {
        Some(id) => {
            Some(kyber(backend, id, wacore::store::traits::KyberKeyKind::LastResort).await?)
        }
        None => None,
    };
    let mut one_time = Vec::with_capacity(response.pq_prekey_ids.len());
    for &id in &response.pq_prekey_ids {
        one_time.push((
            id,
            kyber(backend, id, wacore::store::traits::KyberKeyKind::OneTime).await?,
        ));
    }
    one_time.sort_unstable_by_key(|(id, _)| *id);

    let (identity, signed, signature) = (*identity, *signed, *signature);
    wacore::runtime::blocking(runtime, move || {
        let last_resort = last_resort.map(|record| {
            (
                crate::KyberPublicKey::from_vec(record.public_key()),
                crate::KyberPreKeySignature::from_bytes(*record.signature()),
            )
        });
        let one_time: Vec<crate::KyberPublicKey> = one_time
            .into_iter()
            .map(|(_, record)| crate::KyberPublicKey::from_vec(record.public_key()))
            .collect();
        wacore::prekeys::try_compute_pq_key_bundle_digest(
            &identity,
            &signed,
            &signature,
            classic
                .iter()
                .map(|public| Ok::<_, PrekeyDigestError>(public.as_ref())),
            last_resort
                .as_ref()
                .map(|(public, signature)| (public, signature)),
            one_time.iter(),
        )
    })
    .await
}

fn digest_prekey_records(
    identity: &IdentityKeyBytes,
    signed: &crate::SignedPreKeyPublicKey,
    signature: &crate::SignedPreKeySignature,
    requested: &[u32],
    loaded: Vec<(u32, bytes::Bytes)>,
) -> Result<crate::PreKeyBundleHash, PrekeyDigestError> {
    use wacore::prekeys::{extract_prekey_public_key, try_compute_key_bundle_digest};

    if requested.len() == loaded.len()
        && requested.windows(2).all(|pair| pair[0] < pair[1])
        && requested
            .iter()
            .zip(&loaded)
            .all(|(&id, (stored, _))| id == *stored)
    {
        return try_compute_key_bundle_digest(
            identity,
            signed,
            signature,
            loaded.iter().map(|(id, record)| {
                extract_prekey_public_key(record).ok_or(PrekeyDigestError::Invalid(*id))
            }),
        );
    }

    let by_id: std::collections::HashMap<_, _> = loaded.into_iter().collect();
    try_compute_key_bundle_digest(
        identity,
        signed,
        signature,
        requested.iter().map(|&id| {
            let record = by_id.get(&id).ok_or(PrekeyDigestError::Missing(id))?;
            extract_prekey_public_key(record).ok_or(PrekeyDigestError::Invalid(id))
        }),
    )
}

#[cfg(test)]
mod digest_record_tests {
    use super::*;
    use bytes::Bytes;
    use wacore::libsignal::protocol::{IdentityKeyPair, KyberPreKeyRecord, Timestamp};
    use wacore::store::InMemoryBackend;
    use wacore::store::traits::{
        KyberKeyKind, KyberPreKeyRow, PreKeyUploadState, SignalStore as _,
    };

    fn kyber(identity: &IdentityKeyPair, id: u32, last_resort: bool) -> KyberPreKeyRecord {
        KyberPreKeyRecord::generate(
            id.into(),
            identity,
            Timestamp::from_epoch_millis(1),
            last_resort,
            &mut rand::make_rng::<rand::rngs::StdRng>(),
        )
        .unwrap()
    }

    /// `WARequestPreKeyDigestProtocol` hashes the classic keys in server
    /// order, then the last-resort key and its signature, then the one-time
    /// Kyber keys sorted by id, whatever order the server listed them in.
    #[tokio::test]
    async fn the_pq_digest_sorts_kyber_keys_and_names_unknown_ids() {
        use sha2::Digest as _;
        let identity = IdentityKeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let backend = InMemoryBackend::new();
        let keys = [kyber(&identity, 7, false), kyber(&identity, 8, false)];
        let last_resort = kyber(&identity, 201, true);
        let rows: Vec<_> = keys
            .iter()
            .chain([&last_resort])
            .map(|record| KyberPreKeyRow {
                id: record.id().into(),
                record: record.serialize().into(),
                kind: KyberKeyKind::from_last_resort(record.is_last_resort()),
                upload_state: PreKeyUploadState::Uploaded,
                created_at_ms: 1,
            })
            .collect();
        backend.store_kyber_prekeys(&rows).await.unwrap();

        let mut response = wacore::iq::prekeys::DigestKeyBundleResponse {
            reg_id: 1,
            identity: IdentityKeyBytes::from_bytes([1; 32]),
            skey_id: 1,
            skey_pubkey: Some(crate::SignedPreKeyPublicKey::from_bytes([2; 32])),
            skey_signature: Some(crate::SignedPreKeySignature::from_bytes([3; 64])),
            prekey_ids: vec![2, 1],
            pq_prekey_ids: vec![8, 7],
            pq_last_resort_id: Some(201),
            hash: crate::PreKeyBundleHash::from_vec(vec![0; 32]),
        };
        let loaded = vec![(1, record(1)), (2, record(2))];
        let hash = pq_digest_prekey_records(
            &crate::runtime_impl::TokioRuntime,
            &IdentityKeyBytes::from_bytes([1; 32]),
            &crate::SignedPreKeyPublicKey::from_bytes([2; 32]),
            &crate::SignedPreKeySignature::from_bytes([3; 64]),
            &response,
            loaded.clone(),
            &backend,
        )
        .await
        .unwrap();

        let mut expected = sha2::Sha256::new();
        expected.update([1; 32]);
        expected.update([2; 32]);
        expected.update([3; 64]);
        // The classic records in server order: public keys `05 02`, `05 01`.
        expected.update([0x05, 2]);
        expected.update([0x05, 1]);
        expected.update(last_resort.public_key());
        expected.update(last_resort.signature());
        expected.update(keys[0].public_key());
        expected.update(keys[1].public_key());
        assert_eq!(
            hash,
            crate::PreKeyBundleHash::from_vec(expected.finalize().to_vec())
        );

        // A one-time id that is our last-resort key does not count as found.
        response.pq_prekey_ids = vec![201];
        assert_eq!(
            pq_digest_prekey_records(
                &crate::runtime_impl::TokioRuntime,
                &IdentityKeyBytes::from_bytes([1; 32]),
                &crate::SignedPreKeyPublicKey::from_bytes([2; 32]),
                &crate::SignedPreKeySignature::from_bytes([3; 64]),
                &response,
                loaded.clone(),
                &backend
            )
            .await,
            Err(PrekeyDigestError::Missing(201))
        );
        response.pq_prekey_ids = vec![];
        response.pq_last_resort_id = Some(9);
        assert_eq!(
            pq_digest_prekey_records(
                &crate::runtime_impl::TokioRuntime,
                &IdentityKeyBytes::from_bytes([1; 32]),
                &crate::SignedPreKeyPublicKey::from_bytes([2; 32]),
                &crate::SignedPreKeySignature::from_bytes([3; 64]),
                &response,
                loaded,
                &backend
            )
            .await,
            Err(PrekeyDigestError::Missing(9))
        );
    }

    /// A storage failure during the Kyber lookup is distinct from a
    /// confirmed-missing key: digest validation stays best-effort either
    /// way, but the log and the error name must not claim absence.
    #[tokio::test]
    async fn a_failed_kyber_lookup_is_not_reported_as_missing() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (mut probe, _) = ProbeBackend::new();
        let fail = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("load_kyber_prekey", fail.clone()));
        let backend: Arc<dyn crate::store::Backend> = Arc::new(probe);
        let response = wacore::iq::prekeys::DigestKeyBundleResponse {
            reg_id: 1,
            identity: IdentityKeyBytes::from_bytes([1; 32]),
            skey_id: 1,
            skey_pubkey: Some(crate::SignedPreKeyPublicKey::from_bytes([2; 32])),
            skey_signature: Some(crate::SignedPreKeySignature::from_bytes([3; 64])),
            prekey_ids: vec![2, 1],
            pq_prekey_ids: vec![7],
            pq_last_resort_id: None,
            hash: crate::PreKeyBundleHash::from_vec(vec![0; 32]),
        };
        let loaded = vec![(1, record(1)), (2, record(2))];
        assert_eq!(
            pq_digest_prekey_records(
                &crate::runtime_impl::TokioRuntime,
                &IdentityKeyBytes::from_bytes([1; 32]),
                &crate::SignedPreKeyPublicKey::from_bytes([2; 32]),
                &crate::SignedPreKeySignature::from_bytes([3; 64]),
                &response,
                loaded.clone(),
                &*backend,
            )
            .await,
            Err(PrekeyDigestError::Storage(7))
        );

        fail.store(false, Ordering::SeqCst);
        assert_eq!(
            pq_digest_prekey_records(
                &crate::runtime_impl::TokioRuntime,
                &IdentityKeyBytes::from_bytes([1; 32]),
                &crate::SignedPreKeyPublicKey::from_bytes([2; 32]),
                &crate::SignedPreKeySignature::from_bytes([3; 64]),
                &response,
                loaded,
                &*backend,
            )
            .await,
            Err(PrekeyDigestError::Missing(7))
        );
    }

    fn record(value: u8) -> Bytes {
        Bytes::from(vec![0x12, 2, 0x05, value])
    }

    #[test]
    fn preserves_digest_order_and_duplicate_ids() {
        for (requested, loaded, expected) in [
            (vec![1, 2], vec![(1, record(1)), (2, record(2))], vec![1, 2]),
            (vec![2, 1], vec![(1, record(1)), (2, record(2))], vec![2, 1]),
            (vec![1, 1], vec![(1, record(1)), (1, record(2))], vec![2, 2]),
        ] {
            let public_keys: Vec<_> = expected.into_iter().map(|value| [0x05, value]).collect();
            let keys: Vec<_> = public_keys.iter().map(|key| key.as_slice()).collect();
            assert_eq!(
                digest_prekey_records(
                    &IdentityKeyBytes::from_bytes([1; 32]),
                    &crate::SignedPreKeyPublicKey::from_bytes([2; 32]),
                    &crate::SignedPreKeySignature::from_bytes([3; 64]),
                    &requested,
                    loaded,
                )
                .unwrap(),
                wacore::prekeys::compute_key_bundle_digest(
                    &IdentityKeyBytes::from_bytes([1; 32]),
                    &crate::SignedPreKeyPublicKey::from_bytes([2; 32]),
                    &crate::SignedPreKeySignature::from_bytes([3; 64]),
                    &keys,
                )
            );
        }
    }

    #[test]
    fn rejects_missing_and_malformed_records() {
        assert_eq!(
            digest_prekey_records(
                &IdentityKeyBytes::from_bytes([0; 32]),
                &crate::SignedPreKeyPublicKey::from_bytes([0; 32]),
                &crate::SignedPreKeySignature::from_bytes([0; 64]),
                &[1, 2],
                vec![(1, record(1))],
            ),
            Err(PrekeyDigestError::Missing(2))
        );
        assert_eq!(
            digest_prekey_records(
                &IdentityKeyBytes::from_bytes([0; 32]),
                &crate::SignedPreKeyPublicKey::from_bytes([0; 32]),
                &crate::SignedPreKeySignature::from_bytes([0; 64]),
                &[1],
                vec![(1, Bytes::from_static(&[0x12, 8]))]
            ),
            Err(PrekeyDigestError::Invalid(1))
        );
    }
}

#[cfg(test)]
#[path = "prekeys/adv_bootstrap_tests.rs"]
mod adv_bootstrap_tests;

#[cfg(test)]
#[path = "prekeys/cold_primary_tests.rs"]
mod cold_primary_tests;

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_WANTED_PRE_KEY_COUNT, MAX_PRE_KEY_UPLOAD_BATCH, MAX_PREKEY_ID, MIN_PRE_KEY_COUNT,
        clamp_wanted_pre_key_count, plan_prekey_upload, should_upload_pre_keys, start_prekey_id,
    };

    #[test]
    fn primary_query_exposes_the_concrete_iq_error() {
        use std::error::Error as _;
        let error = super::AdvIdentityQueryError::from(crate::request::IqError::NotConnected);
        assert!(error.source().unwrap().is::<crate::request::IqError>());
    }

    #[tokio::test]
    async fn cached_primary_identity_rejects_malformed_bytes() {
        use wacore::types::jid::JidExt;
        let client = crate::test_utils::create_test_client().await;
        let user = wacore_binary::Jid::pn("15550000123");
        client
            .signal_cache
            .put_identity(&user.to_protocol_address(), &[1, 2, 3])
            .await;
        assert!(matches!(
            client.cached_adv_account_identity(&user).await,
            Err(super::CachedAdvIdentityError::InvalidStored)
        ));
    }

    #[test]
    fn watermark_failure_preserves_backend_source() {
        use std::error::Error as _;
        let backend = wacore::store::error::StoreError::Database(Box::new(std::io::Error::other(
            "prekey backend failure",
        )));
        let error =
            super::PreKeyUploadError::new(super::PreKeyUploadErrorKind::FlushWatermarks(backend));
        assert!(matches!(
            error.kind(),
            super::PreKeyUploadErrorKind::FlushWatermarks(_)
        ));
        assert!(format!("{error:?}").contains("prekey backend failure"));
        assert!(error.source().and_then(|source| source.source()).is_some());
    }

    #[tokio::test]
    async fn adv_bootstrap_fetches_primary_identity_before_persisting_trust() {
        use wacore::iq::prekeys::PreKeyBundleUserNode;
        use wacore::libsignal::protocol::{IdentityKey, KeyPair, PreKeyBundle};
        use wacore::protocol::ProtocolNode;
        use wacore::types::jid::JidExt;
        use wacore_binary::{Jid, builder::NodeBuilder};
        for (valid, draining, permit_held, fail_commit) in [
            (false, false, false, false),
            (true, false, false, false),
            (true, true, false, false),
            (true, true, true, false),
            (true, true, false, true),
            (true, true, true, true),
        ] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            if draining {
                client.inbound_commit_batch.reset();
                client.swap_message_semaphore(1);
                client
                    .signal_cache
                    .put_session(
                        &wacore::libsignal::protocol::ProtocolAddress::new("unrelated", 0.into()),
                        wacore::libsignal::protocol::SessionRecord::new_fresh(),
                    )
                    .await;
                let mut message = waproto::whatsapp::Message::default();
                message.conversation = Some("pending before trust bootstrap".into());
                let pending = wacore::types::events::InboundMessage::builder()
                    .message(std::sync::Arc::new(message))
                    .info(std::sync::Arc::new(crate::types::message::MessageInfo {
                        id: "BEFORE_ADV".into(),
                        source: crate::types::message::MessageSource {
                            chat: "12025550125@s.whatsapp.net".parse().unwrap(),
                            sender: "12025550125@s.whatsapp.net".parse().unwrap(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }))
                    .build();
                client.commit_or_batch_inbound(pending, false).await;
                client
                    .inbound_commit_batch
                    .fail_commits
                    .store(fail_commit, std::sync::atomic::Ordering::Release);
            }
            let primary = Jid::pn("12025550124");
            let companion = primary.with_device(7);
            let running = client.clone();
            let task = tokio::spawn(async move {
                let _permit = if permit_held {
                    Some(running.acquire_message_processing_permit().await)
                } else {
                    None
                };
                running.ensure_adv_account_identity(&companion).await
            });
            let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let id = request
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            assert_eq!(
                request
                    .get()
                    .get_optional_child("key")
                    .unwrap()
                    .get_optional_child("user")
                    .unwrap()
                    .attrs()
                    .optional_jid("jid"),
                Some(primary.clone())
            );
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            let account = KeyPair::generate(&mut rng);
            let prekey = KeyPair::generate(&mut rng);
            let mut signature = account
                .private_key
                .calculate_signature(&prekey.public_key.serialize(), &mut rng)
                .unwrap()
                .to_vec();
            if !valid {
                signature[0] ^= 1;
            }
            let bundle = PreKeyBundle::new(
                1,
                0u32.into(),
                None,
                1u32.into(),
                prekey.public_key,
                signature,
                IdentityKey::new(account.public_key),
            )
            .unwrap();
            // The invalid iteration sends the signature-corrupted bundle:
            // authentication failure must not spend the identity fallback.
            let user = PreKeyBundleUserNode::from_bundle(primary.clone(), &bundle, None)
                .unwrap()
                .into_node();
            let response = NodeBuilder::new("iq")
                .attr("id", id.as_str())
                .attr("type", "result")
                .children([NodeBuilder::new("list").children([user]).build()])
                .build();
            crate::test_utils::answer_iq(&client, &id, &response).await;
            let result = task.await.unwrap();
            assert_eq!(result.is_ok(), valid);
            let backend = client.persistence_manager.backend();
            if draining {
                assert!(
                    client.inbound_commit_batch.has_entries(),
                    "trust persistence must not drain unrelated plaintext"
                );
                assert!(
                    backend
                        .get_pending_inbound(
                            "12025550125@s.whatsapp.net",
                            "12025550125@s.whatsapp.net",
                            "BEFORE_ADV"
                        )
                        .await
                        .unwrap()
                        .is_none()
                );
                assert!(
                    backend
                        .get_session(
                            wacore::libsignal::protocol::ProtocolAddress::new(
                                "unrelated",
                                0.into()
                            )
                            .as_str()
                        )
                        .await
                        .unwrap()
                        .is_none(),
                    "unrelated ratchets must stay unflushed"
                );
            }
            let persisted = backend
                .load_identity(&primary.to_protocol_address().to_string())
                .await
                .unwrap();
            if valid {
                let key =
                    crate::IdentityKeyBytes::from_bytes(*account.public_key.public_key_bytes());
                assert_eq!(result.unwrap(), key);
                assert_eq!(persisted, Some(key.into_bytes()));
                let sent_before_warm_lookup = transport.sent_count();
                assert_eq!(
                    client
                        .ensure_adv_account_identity(&primary.with_device(9))
                        .await
                        .unwrap(),
                    key
                );
                assert_eq!(
                    transport.sent_count(),
                    sent_before_warm_lookup,
                    "warm trust must not fetch another primary bundle"
                );
            } else {
                assert_eq!(
                    transport.sent_count(),
                    1,
                    "an unauthenticated bundle must not spend the identity fallback"
                );
                assert!(
                    persisted.is_none(),
                    "invalid signatures must not persist trust"
                );
            }
            client.signal_shutdown_sync();
        }
    }

    #[tokio::test]
    async fn adv_uses_paired_primary_and_observes_signal_identity_rotation() {
        use wacore::libsignal::protocol::{IdentityKey, IdentityKeyStore, KeyPair};
        use wacore::store::commands::DeviceCommand;
        use wacore::types::jid::JidExt;
        use wacore_binary::Jid;
        let client = crate::test_utils::create_test_client().await;
        let own = Jid::pn("12025550125");
        let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let mut certificate = waproto::whatsapp::ADVSignedDeviceIdentity::default();
        certificate.account_signature_key = Some(account.public_key.public_key_bytes().to_vec());
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own.with_device(1))))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetAccount(Some(certificate)))
            .await;
        let key = crate::IdentityKeyBytes::from_bytes(*account.public_key.public_key_bytes());
        assert_eq!(
            client
                .ensure_adv_account_identity(&own.with_device(7))
                .await
                .unwrap(),
            key
        );
        let replacement = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let mut adapter = client.signal_adapter();
        adapter
            .identity_store
            .save_identity(
                &own.to_protocol_address(),
                &IdentityKey::new(replacement.public_key),
            )
            .await
            .unwrap();
        assert_eq!(
            client
                .ensure_adv_account_identity(&own.with_device(7))
                .await
                .unwrap()
                .as_bytes(),
            replacement.public_key.public_key_bytes()
        );
        client.signal_shutdown_sync();
    }

    #[test]
    fn plan_initialises_window_for_legacy_device() {
        // first unset: fresh window at the legacy-safe start (max(counter, store+1)),
        // full generation.
        let p = plan_prekey_upload(0, 7, 20, 812);
        assert_eq!(p.window_start, 21, "legacy start skips stored rows");
        assert_eq!(p.available, 0);
        assert_eq!(p.gen_count, 812);
        assert_eq!(p.gen_start, 21);
        assert_eq!(p.new_next, 833);
    }

    #[test]
    fn plan_generates_full_batch_on_empty_window() {
        let p = plan_prekey_upload(100, 100, 99, 812);
        assert_eq!(p.window_start, 100);
        assert_eq!(p.available, 0);
        assert_eq!(p.gen_count, 812);
        assert_eq!(p.gen_start, 100);
        assert_eq!(p.new_next, 912);
    }

    #[test]
    fn plan_reuses_leftovers_and_tops_up() {
        // 50 leftover unuploaded keys: only 762 new ones, window re-offers all 812.
        let p = plan_prekey_upload(100, 150, 149, 812);
        assert_eq!(p.window_start, 100);
        assert_eq!(p.available, 50);
        assert_eq!(p.gen_count, 762);
        assert_eq!(p.gen_start, 150, "generation starts at NEXT (savePreKeys)");
        assert_eq!(p.new_next, 912);
    }

    #[test]
    fn plan_full_window_generates_nothing_and_keeps_next() {
        // More leftovers than the target (WA Web p <= 0): upload the first
        // `wanted`, generate nothing, and never regress NEXT.
        let p = plan_prekey_upload(100, 1500, 1499, 812);
        assert_eq!(p.window_start, 100);
        assert_eq!(p.available, 812);
        assert_eq!(p.gen_count, 0);
        assert_eq!(p.new_next, 1500, "a capped window must not regress NEXT");
    }

    #[test]
    fn plan_heals_corrupt_first_past_next() {
        let p = plan_prekey_upload(500, 100, 600, 812);
        assert_eq!(p.window_start, 601, "heals via the legacy-safe start");
        assert_eq!(p.available, 0);
        assert_eq!(p.gen_count, 812);
    }

    #[test]
    fn plan_collapses_window_at_id_boundary() {
        // Window would cross the 24-bit boundary: collapse to a fresh window at 1.
        let p = plan_prekey_upload(
            MAX_PREKEY_ID - 10,
            MAX_PREKEY_ID - 5,
            MAX_PREKEY_ID - 6,
            812,
        );
        assert_eq!(p.window_start, 1);
        assert_eq!(p.available, 0);
        assert_eq!(p.gen_count, 812);
        assert_eq!(p.new_next, 813);
    }

    #[test]
    fn plan_single_key_reuses_window_head() {
        // getOrGenSinglePreKey = getOrGenPreKeys(1): a non-empty window means
        // no generation; the head key is the answer.
        let p = plan_prekey_upload(10, 12, 11, 1);
        assert_eq!(p.window_start, 10);
        assert_eq!(p.available, 1);
        assert_eq!(p.gen_count, 0);
        assert_eq!(p.new_next, 12);
    }

    #[test]
    fn default_matches_wa_web_upload_keys_count() {
        // WAWebUploadPreKeysJob's UPLOAD_KEYS_COUNT; drift here diverges from WA Web.
        assert_eq!(DEFAULT_WANTED_PRE_KEY_COUNT, 812);
    }

    #[test]
    fn clamp_wanted_pre_key_count_bounds() {
        assert_eq!(clamp_wanted_pre_key_count(0), MIN_PRE_KEY_COUNT);
        assert_eq!(clamp_wanted_pre_key_count(2), MIN_PRE_KEY_COUNT);
        assert_eq!(clamp_wanted_pre_key_count(4), MIN_PRE_KEY_COUNT);
        assert_eq!(
            clamp_wanted_pre_key_count(MIN_PRE_KEY_COUNT),
            MIN_PRE_KEY_COUNT
        );
        assert_eq!(clamp_wanted_pre_key_count(812), 812);
        assert_eq!(
            clamp_wanted_pre_key_count(MAX_PRE_KEY_UPLOAD_BATCH),
            MAX_PRE_KEY_UPLOAD_BATCH
        );
        assert_eq!(
            clamp_wanted_pre_key_count(MAX_PRE_KEY_UPLOAD_BATCH + 1),
            MAX_PRE_KEY_UPLOAD_BATCH
        );
        assert_eq!(
            clamp_wanted_pre_key_count(usize::MAX),
            MAX_PRE_KEY_UPLOAD_BATCH
        );
    }

    #[test]
    fn start_prekey_id_uses_counter_and_wraps() {
        // Counter ahead of the store: use the counter (monotonic, never reuses an id).
        assert_eq!(start_prekey_id(10, 5), 10);
        // Store ahead of (or equal to) the counter: use max_store + 1.
        assert_eq!(start_prekey_id(3, 100), 101);
        // Migration (counter unset = 0): max_store + 1.
        assert_eq!(start_prekey_id(0, 5), 6);
        // Wraps into the 24-bit range instead of pinning above MAX_PREKEY_ID.
        assert_eq!(start_prekey_id(MAX_PREKEY_ID + 1, 0), 1);
        assert_eq!(start_prekey_id(MAX_PREKEY_ID, 0), MAX_PREKEY_ID);
    }

    #[test]
    fn force_upload_bypasses_count_guard() {
        // WA Web's handlePreKeyLow uploads unconditionally, so the prekey-low path forces
        // and the count guard must not apply.
        assert!(should_upload_pre_keys(true, 1000), "force always uploads");
        assert!(
            !should_upload_pre_keys(false, MIN_PRE_KEY_COUNT),
            "count guard skips when not forced and at/above threshold"
        );
        assert!(
            should_upload_pre_keys(false, MIN_PRE_KEY_COUNT - 1),
            "below threshold uploads even without force"
        );
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod window_tests {
    use super::ClassicPreKeyUpload;
    use wacore::libsignal::protocol::PublicKey;

    #[tokio::test]
    async fn failed_watermark_flush_stops_prekey_upload() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let (mut backend, _) = ProbeBackend::new();
        let fail_save = Arc::new(AtomicBool::new(false));
        backend.fail_before_method = Some(("save", fail_save.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
        fail_save.store(true, Ordering::Release);
        let _guard = client.prekey_upload_lock.lock().await;
        let error = client
            .upload_pre_keys_inner_with_count(5, &mut ClassicPreKeyUpload::Skipped)
            .await
            .unwrap_err();
        assert!(matches!(
            error.kind(),
            super::PreKeyUploadErrorKind::FlushWatermarks(_)
        ));
        assert!(format!("{error:?}").contains("synthetic save failure"));
        assert_eq!(transport.sent_count(), 0);
    }

    /// The PQ migration reset sits on the send boundary: when the abandon
    /// watermark flush (the last fallible local step) fails, the SET never
    /// starts and the migration flag stays set for the next trigger.
    #[tokio::test]
    async fn failed_abandon_watermark_flush_keeps_pq_migration() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let (mut backend, _) = ProbeBackend::new();
        let fail_save = Arc::new(AtomicBool::new(false));
        backend.fail_before_method = Some(("save", fail_save.clone()));
        let (entered_tx, entered_rx) = async_channel::unbounded();
        let (release_tx, release_rx) = async_channel::unbounded();
        let gate_enabled = Arc::new(AtomicBool::new(false));
        // Park before every device save executes. The first park is the
        // generation-watermark flush; fail-save is armed at the second, so
        // the abandon-watermark flush (always a later save) is the one
        // that fails, whichever task (upload or background saver) drives it.
        backend.gate_method = "save";
        backend.entered = Some(entered_tx);
        backend.gate = Some(release_rx);
        backend.gate_enabled = Some(gate_enabled.clone());
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
        let backend = client.persistence_manager.backend();
        backend.set_pq_migrated(true).await.unwrap();

        gate_enabled.store(true, Ordering::Release);
        let mut upload = tokio::spawn({
            let client = client.clone();
            async move {
                let _guard = client.prekey_upload_lock.lock().await;
                client
                    .upload_pre_keys_inner_with_count(5, &mut ClassicPreKeyUpload::Skipped)
                    .await
            }
        });
        let mut parks = 0;
        let error = loop {
            tokio::select! {
                entered = entered_rx.recv() => {
                    entered.expect("gate channel open");
                    parks += 1;
                    if parks >= 2 {
                        fail_save.store(true, Ordering::Release);
                    }
                    release_tx.send(()).await.unwrap();
                }
                result = &mut upload => {
                    break result.unwrap().unwrap_err();
                }
            }
        };
        assert!(matches!(
            error.kind(),
            super::PreKeyUploadErrorKind::FlushAbandonWatermark(_)
        ));
        assert!(
            backend.load_pq_migrated().await.unwrap(),
            "the SET never started, so PQ migration must stay intact"
        );
        assert_eq!(transport.sent_count(), 0);
    }

    fn snapshot(client: &crate::client::Client) -> (u32, u32) {
        let d = client.persistence_manager.get_device_snapshot();
        (d.next_pre_key_id, d.first_unupload_pre_key_id)
    }

    fn backend(
        client: &crate::client::Client,
    ) -> std::sync::Arc<dyn crate::store::traits::Backend> {
        client.persistence_manager.backend()
    }

    #[tokio::test]
    async fn explicit_upload_count_does_not_change_background_configuration() {
        let client = crate::test_utils::create_test_client_with_name("prekey_explicit_count").await;
        client.set_wanted_pre_key_count(5);

        let _ = client
            .upload_pre_keys_inner_with_count(7, &mut ClassicPreKeyUpload::Skipped)
            .await;

        assert_eq!(client.wanted_pre_key_count(), 5);
        assert_eq!(snapshot(&client), (8, 8));
        assert_eq!(
            backend(&client)
                .load_prekeys_batch(&[1, 2, 3, 4, 5, 6, 7])
                .await
                .unwrap()
                .len(),
            7
        );
    }

    /// A failed upload IQ must leave the watermarks past the generated window
    /// (WA Web abandons on unknown server state) and the next attempt must
    /// mint FRESH ids, never regenerating over the stored ones: that
    /// regeneration was the prekey-collision class on partial success.
    #[tokio::test]
    async fn failed_upload_abandons_window_and_never_remints_ids() {
        let client = crate::test_utils::create_test_client_with_name("prekey_window_fail").await;
        client.set_wanted_pre_key_count(5);

        let err = client.upload_pre_keys_inner().await;
        assert!(err.is_err(), "IQ must fail on a disconnected client");

        let (next, first) = snapshot(&client);
        assert_eq!(next, 6, "NEXT advances at generation time");
        assert_eq!(first, 6, "FIRST is marked past the window before the send");

        let rows = backend(&client)
            .load_prekeys_batch(&[1, 2, 3, 4, 5])
            .await
            .expect("load");
        assert_eq!(rows.len(), 5, "the generated window stays stored");
        let before: Vec<_> = rows.into_iter().collect();

        let _ = client.upload_pre_keys_inner().await;
        let (next, first) = snapshot(&client);
        assert_eq!(next, 11, "second attempt mints fresh ids 6..=10");
        assert_eq!(first, 11);

        let rows2 = backend(&client)
            .load_prekeys_batch(&[6, 7, 8, 9, 10])
            .await
            .expect("load");
        assert_eq!(rows2.len(), 5);

        let after = backend(&client)
            .load_prekeys_batch(&[1, 2, 3, 4, 5])
            .await
            .expect("load");
        assert_eq!(
            before, after,
            "abandoned rows must never be regenerated (collision class)"
        );
    }

    /// getOrGenSinglePreKey parity: the window head is reused until an upload
    /// (or consumption) moves past it, and a consumed head heals by skipping
    /// the dead slot instead of failing like WA Web does.
    #[tokio::test]
    async fn single_prekey_is_reused_until_consumed() {
        let client = crate::test_utils::create_test_client_with_name("prekey_single_reuse").await;

        let (id1, pk1) = client.get_or_gen_single_pre_key().await.expect("gen");
        let (id2, pk2) = client.get_or_gen_single_pre_key().await.expect("reuse");
        assert_eq!(id1, id2, "window head must be reused");
        assert_eq!(
            pk1.serialize(),
            pk2.serialize(),
            "same stored key, not a regenerated one"
        );
        let (next, first) = snapshot(&client);
        assert_eq!(first, id1);
        assert_eq!(next, id1 + 1);

        // The peer consumed it via pkmsg: the row is gone.
        backend(&client).remove_prekey(id1).await.expect("remove");
        let (id3, pk3) = client.get_or_gen_single_pre_key().await.expect("heal");
        assert_eq!(id3, id1 + 1, "dead slot skipped, fresh id minted");
        assert_ne!(pk3.serialize(), pk1.serialize());
        let (next, first) = snapshot(&client);
        assert_eq!(first, id3);
        assert_eq!(next, id3 + 1);
    }

    /// WA Web `markKeyAsUploaded`: a retry-distributed prekey must leave the
    /// unuploaded window so the next batch upload does not re-offer it (which
    /// would let a third party consume the same one-time id).
    #[tokio::test]
    async fn marking_retry_prekey_uploaded_excludes_it_from_reuse() {
        let client = crate::test_utils::create_test_client_with_name("prekey_mark_uploaded").await;

        let (id1, _) = client.get_or_gen_single_pre_key().await.expect("gen");
        let (next, first) = snapshot(&client);
        assert_eq!(first, id1);
        assert_eq!(next, id1 + 1);

        let guard = client.prekey_upload_lock.lock().await;
        client
            .mark_single_prekey_uploaded(&guard, id1)
            .await
            .expect("mark");
        drop(guard);
        let (next2, first2) = snapshot(&client);
        assert_eq!(
            first2,
            id1 + 1,
            "low watermark advances past the marked key"
        );
        assert_eq!(next2, id1 + 1, "window is now empty");

        // The next retry key is a fresh id, not a reuse of the marked one.
        let (id2, _) = client.get_or_gen_single_pre_key().await.expect("fresh");
        assert_ne!(id2, id1, "marked key must not be reused");

        // Marking with a now-stale id is a no-op (idempotent, head already moved).
        let guard = client.prekey_upload_lock.lock().await;
        client
            .mark_single_prekey_uploaded(&guard, id1)
            .await
            .expect("noop");
        drop(guard);
        let (_, first3) = snapshot(&client);
        assert_eq!(first3, id2, "stale mark leaves the current head untouched");
    }

    /// Marking a non-terminal head near the 24-bit edge must NOT collapse NEXT:
    /// only advancing past MAX itself wraps. Here the head sits at MAX-1 while
    /// the window still holds MAX; keying the collapse on NEXT alone would drop
    /// the surviving terminal key.
    #[tokio::test]
    async fn marking_near_boundary_head_preserves_terminal_window_key() {
        use wacore::store::commands::DeviceCommand;

        let client =
            crate::test_utils::create_test_client_with_name("prekey_mark_near_boundary").await;
        // Window [MAX-1, MAX+1): holds ids MAX-1 and MAX. NEXT is legitimately
        // out of range (exclusive upper bound past the terminal id).
        client
            .persistence_manager
            .process_command(DeviceCommand::SetPreKeyWatermarks {
                next_pre_key_id: super::MAX_PREKEY_ID + 1,
                first_unupload_pre_key_id: super::MAX_PREKEY_ID - 1,
            })
            .await;

        let guard = client.prekey_upload_lock.lock().await;
        client
            .mark_single_prekey_uploaded(&guard, super::MAX_PREKEY_ID - 1)
            .await
            .expect("mark");
        drop(guard);

        let (next, first) = snapshot(&client);
        assert_eq!(
            first,
            super::MAX_PREKEY_ID,
            "head advances onto the surviving key"
        );
        assert_eq!(
            next,
            super::MAX_PREKEY_ID + 1,
            "NEXT untouched: terminal key MAX is still in the window"
        );
    }

    /// Marking the terminal id itself DOES collapse: with NEXT already pinned at
    /// MAX+1, the window must wrap to an empty low range, not a ~16M span.
    #[tokio::test]
    async fn marking_terminal_head_collapses_wrapped_window() {
        use wacore::store::commands::DeviceCommand;

        let client = crate::test_utils::create_test_client_with_name("prekey_mark_terminal").await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetPreKeyWatermarks {
                next_pre_key_id: super::MAX_PREKEY_ID + 1,
                first_unupload_pre_key_id: super::MAX_PREKEY_ID,
            })
            .await;

        let guard = client.prekey_upload_lock.lock().await;
        client
            .mark_single_prekey_uploaded(&guard, super::MAX_PREKEY_ID)
            .await
            .expect("mark");
        drop(guard);

        let (next, first) = snapshot(&client);
        assert_eq!(first, 1, "head wraps to the low watermark");
        assert_eq!(
            next, 1,
            "NEXT collapses onto the wrapped head: window empty"
        );
    }

    #[tokio::test]
    async fn single_prekey_reads_max_only_when_watermarks_need_recovery() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::{Arc, atomic::AtomicBool};
        use wacore::store::commands::DeviceCommand;

        let (mut backend, _) = ProbeBackend::new();
        backend.fail_before_method = Some(("get_max_prekey_id", Arc::new(AtomicBool::new(true))));
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(backend)).await;
        let _guard = client.prekey_upload_lock.lock().await;
        assert!(client.get_or_gen_single_pre_key().await.is_err());

        client
            .persistence_manager
            .process_command(DeviceCommand::SetPreKeyWatermarks {
                next_pre_key_id: 10,
                first_unupload_pre_key_id: 10,
            })
            .await;
        let (id, _) = client.get_or_gen_single_pre_key().await.expect("mint key");
        assert_eq!(id, 10);
    }

    /// A consumed window head must not abandon the live keys behind it: the
    /// heal advances FIRST to the next stored id and reuses it.
    #[tokio::test]
    async fn consumed_head_advances_to_next_live_window_key() {
        use wacore::libsignal::protocol::KeyPair;
        use wacore::libsignal::store::record_helpers::new_pre_key_record;
        use wacore::store::commands::DeviceCommand;
        use waproto::protobuf::Message;

        let client = crate::test_utils::create_test_client_with_name("prekey_window_heal").await;
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut publics = std::collections::HashMap::new();
        for id in 10u32..13 {
            let kp = KeyPair::generate(&mut rng);
            publics.insert(id, kp.public_key);
            backend(&client)
                .store_prekey(
                    id,
                    &new_pre_key_record(id, &kp).encode_to_vec(),
                    wacore::store::traits::PreKeyUploadState::Pending,
                )
                .await
                .expect("store");
        }
        client
            .persistence_manager
            .process_command(DeviceCommand::SetPreKeyWatermarks {
                next_pre_key_id: 13,
                first_unupload_pre_key_id: 10,
            })
            .await;

        backend(&client).remove_prekey(10).await.expect("consume");
        let (id, pk) = client.get_or_gen_single_pre_key().await.expect("heal");
        assert_eq!(id, 11, "heal must advance to the next LIVE window key");
        assert_eq!(pk.serialize(), publics[&11].serialize());
        let (next, first) = snapshot(&client);
        assert_eq!(first, 11, "FIRST lands on the surviving key");
        assert_eq!(next, 13, "NEXT untouched: 12 is still in the window");

        // And the key behind it is still reachable afterwards.
        backend(&client).remove_prekey(11).await.expect("consume");
        let (id, _) = client.get_or_gen_single_pre_key().await.expect("heal 2");
        assert_eq!(id, 12);
    }

    /// A fully missing window must collapse AND regenerate within the same
    /// pass: the login path is one-shot, so bailing without minting would
    /// leave the device without prekeys until an unrelated trigger.
    #[tokio::test]
    async fn fully_missing_window_collapses_and_regenerates_in_one_pass() {
        use wacore::store::commands::DeviceCommand;

        let client =
            crate::test_utils::create_test_client_with_name("prekey_window_collapse").await;
        client.set_wanted_pre_key_count(5);
        // Watermarks claim a 5-key window, but nothing is stored (all consumed).
        client
            .persistence_manager
            .process_command(DeviceCommand::SetPreKeyWatermarks {
                next_pre_key_id: 15,
                first_unupload_pre_key_id: 10,
            })
            .await;

        // The IQ still fails (disconnected), but the SAME pass must have
        // collapsed and generated a fresh batch.
        let _ = client.upload_pre_keys_inner().await;
        let (next, first) = snapshot(&client);
        assert_eq!(next, 20, "fresh batch minted at the collapsed NEXT");
        assert_eq!(first, 20, "marked past the window before the send");
        let rows = backend(&client)
            .load_prekeys_batch(&[15, 16, 17, 18, 19])
            .await
            .expect("load");
        assert_eq!(rows.len(), 5, "regeneration happened within the pass");
    }

    /// A retry-receipt single key lives in the unuploaded window, so the next
    /// batch upload re-offers the SAME stored key and only tops up the rest
    /// (WA Web getOrGenPreKeys target-total semantics).
    #[tokio::test]
    async fn upload_window_includes_retry_single_key() {
        let client = crate::test_utils::create_test_client_with_name("prekey_window_topup").await;
        client.set_wanted_pre_key_count(5);

        let (retry_id, retry_pk) = client.get_or_gen_single_pre_key().await.expect("gen");
        let before = backend(&client)
            .load_prekeys_batch(&[retry_id])
            .await
            .expect("load");
        assert_eq!(before.len(), 1);

        let _ = client.upload_pre_keys_inner().await;
        let (next, _) = snapshot(&client);
        assert_eq!(
            next,
            retry_id + 5,
            "only wanted - available new keys are generated"
        );

        let after = backend(&client)
            .load_prekeys_batch(&[retry_id])
            .await
            .expect("load");
        assert_eq!(
            before, after,
            "the retry key is re-offered, not regenerated"
        );
        let window = backend(&client)
            .load_prekeys_batch(&[
                retry_id,
                retry_id + 1,
                retry_id + 2,
                retry_id + 3,
                retry_id + 4,
            ])
            .await
            .expect("load");
        assert_eq!(window.len(), 5, "window = retry key + top-up");

        use waproto::protobuf::Message;
        let structure =
            waproto::whatsapp::PreKeyRecordStructure::decode_from_slice(&after[0].1[..])
                .expect("decode structure");
        let reloaded = PublicKey::from_djb_public_key_bytes(
            structure.public_key.as_deref().expect("public key"),
        )
        .expect("pub");
        assert_eq!(
            reloaded.serialize(),
            retry_pk.serialize(),
            "stored record matches the key shipped in the receipt"
        );
    }
}
