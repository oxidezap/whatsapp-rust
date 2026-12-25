//! Blocking feature for managing blocked contacts.
//!
//! This module provides high-level APIs for blocking and unblocking contacts.
//! Protocol-level types are defined in `wacore::iq::blocklist`.

use crate::client::Client;
use crate::request::IqError;
use log::debug;
use portable_atomic::AtomicU64;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use thiserror::Error;
pub use wacore::iq::blocklist::BlocklistEntry;
use wacore::iq::blocklist::{
    GetBlocklistConditionalSpec, GetBlocklistOutcome, UpdateBlocklistSpec,
};
use wacore_binary::Jid;

/// Last full blocklist the server returned, paired with the `dhash` that
/// attests it. The pair is only ever served after the server answers
/// `match` to that hash on a conditional fetch (see
/// [`Blocking::get_blocklist`]); it is never served on its own. In memory
/// only, so a process restart pays one unconditional fetch, as before.
pub(crate) struct BlocklistCacheEntry {
    owner: (Option<Jid>, Option<Jid>),
    dhash: Box<str>,
    entries: Arc<BlocklistPayload>,
}

/// One fetched list and its retained-size estimate. When the cache stores
/// it, its estimate is credited to the shared counter below. The last
/// drop debits it, so readers parked on a replaced or invalidated list
/// stay charged exactly until they let go, with no registry and no
/// per-read allocation beyond the `Arc` clone they already make.
#[derive(Debug)]
pub(crate) struct BlocklistPayload {
    entries: Vec<BlocklistEntry>,
    retained_bytes: u64,
    counter: std::sync::OnceLock<Arc<AtomicU64>>,
}

impl BlocklistPayload {
    fn new(entries: Vec<BlocklistEntry>) -> Self {
        let retained_bytes = blocklist_payload_estimate(&entries, entries.capacity());
        Self {
            entries,
            retained_bytes,
            counter: std::sync::OnceLock::new(),
        }
    }
}

impl Drop for BlocklistPayload {
    fn drop(&mut self) {
        if let Some(counter) = self.counter.get() {
            counter.fetch_sub(self.retained_bytes, Ordering::Relaxed);
        }
    }
}

struct BlocklistCacheState {
    /// Bumped by every block/unblock invalidation. A fetch captures the
    /// epoch it sent under and refuses to store, clear or serve when the
    /// epoch has moved, so an older response cannot repopulate the cache
    /// after a mutation landed.
    epoch: u64,
    entry: Option<BlocklistCacheEntry>,
    /// Store generation, bumped by every successful store and retained
    /// across clears. A fetch captures it alongside the epoch it sent
    /// under. If a sibling stored (and perhaps cleared) in the meantime,
    /// the revision has moved and this fetch may not store, however the
    /// slot looks when its answer lands.
    revision: u64,
    /// Live credited payload bytes across every reader. Built lazily by
    /// the first store, so untouched, hashless and oversize clients
    /// never allocate it.
    counter: Option<Arc<AtomicU64>>,
}

/// Lazily built cell behind the client's `OnceLock`. A client that never
/// caches a hash (or whose startup fetch comes back without one) never
/// allocates this.
pub(crate) struct BlocklistCacheCell {
    state: std::sync::Mutex<BlocklistCacheState>,
    /// Test-only park point for one fetch, installed on this client’s
    /// cell. Production builds compile the field and its check out.
    #[cfg(test)]
    pub(crate) send_gate: std::sync::OnceLock<Arc<BlocklistSendGate>>,
}

#[cfg(test)]
pub(crate) struct BlocklistSendGate {
    pub(crate) entered: std::sync::atomic::AtomicBool,
    pub(crate) release: std::sync::Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
}

impl BlocklistCacheCell {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(BlocklistCacheState {
                epoch: 0,
                entry: None,
                revision: 0,
                counter: None,
            }),
            #[cfg(test)]
            send_gate: std::sync::OnceLock::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BlocklistCacheState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

/// Admission outcome for one mismatch. See `admit_blocklist_mismatch`.
#[derive(Debug, PartialEq, Eq)]
enum BlocklistStoreOutcome {
    Stored,
    /// A concurrent fetch already stored a newer pair for this account.
    /// The caller still succeeds, it just does not write.
    AlreadyNewer,
    /// Account, connection, shutdown or epoch moved under the fetch.
    Superseded,
    /// Nothing cacheable was offered (no hash, or over the size bound).
    /// Admission still decided whether the fetch was superseded.
    NotCacheable,
}

/// The exact pair a conditional fetch sent its hash for, captured under
/// the cache lock as one unit. A match answer serves this list to this
/// reader even if a sibling fetch has since cleared or replaced the
/// cache slot. It is never written back from a match.
struct BlocklistCapturedPair {
    dhash: Box<str>,
    entries: Arc<BlocklistPayload>,
}

/// Identity, generation, shutdown, epoch and captured pair when a fetch
/// goes out. The outcome is accepted only if every part still matches when
/// the answer arrives.
struct BlocklistFetchContext<'a> {
    owner: (Option<Jid>, Option<Jid>),
    epoch: u64,
    revision: u64,
    captured: Option<BlocklistCapturedPair>,
    /// Connection bound before the pair was read. Its generation,
    /// shutdown and socket are the connection half of every admission
    /// check, so the context carries no separate copies of them.
    scope: crate::client::BoundConnection<'a>,
}

/// Retention bound for the cached list copy. Past this estimate the fetch
/// still returns every entry, it just does not keep a second copy around.
const MAX_CACHED_BLOCKLIST_BYTES: u64 = 1 << 20;

/// Checked retained size of one payload allocation: the `Arc` header,
/// the payload struct, the `Vec` capacity (not just its length), and
/// each JID’s and username’s heap beyond inline storage. Hash and owner heap strings
/// are not payload bytes. They are charged only while the pair sits in
/// the cache slot, which the bound check and the report add separately.
/// Computed once when a mismatch arrives.
fn blocklist_payload_estimate(entries: &[BlocklistEntry], capacity: usize) -> u64 {
    use wacore::stats::HeapSize;

    fn widen(value: usize) -> u64 {
        u64::try_from(value).unwrap_or(u64::MAX)
    }

    // Strong and weak counters at the head of the `Arc` allocation.
    let mut total = widen(2 * size_of::<usize>())
        .saturating_add(widen(size_of::<BlocklistPayload>()))
        .saturating_add(widen(capacity).saturating_mul(widen(size_of::<BlocklistEntry>())));
    for entry in entries {
        total = total
            .saturating_add(widen(entry.jid.heap_bytes()))
            .saturating_add(widen(entry.username.as_ref().map_or(0, |u| u.heap_bytes())));
    }
    total
}

fn blocklist_owner_heap(owner: &(Option<Jid>, Option<Jid>)) -> u64 {
    use wacore::stats::HeapSize;

    u64::try_from(
        [&owner.0, &owner.1]
            .into_iter()
            .flatten()
            .map(|jid| jid.heap_bytes())
            .sum::<usize>(),
    )
    .unwrap_or(u64::MAX)
}

/// The one allocation behind the shared counter, charged once while it
/// exists. `Arc` header plus the atomic itself.
fn blocklist_counter_backing_bytes() -> u64 {
    (2 * size_of::<usize>() + size_of::<AtomicU64>()) as u64
}

/// Error returned by blocklist operations.
#[derive(Error)]
#[non_exhaustive]
pub enum BlockingError {
    /// The IQ to the server failed (transport, timeout, server rejection).
    #[error("{0}")]
    Iq(#[from] IqError),
    /// The target JID is not a user JID, or has no resolvable LID↔PN mapping
    /// (modern WA requires both sides for a block).
    #[error("invalid blocklist target: {0}")]
    InvalidJid(String),
    /// The LID/PN store lookup failed.
    #[error("{0}")]
    Store(#[from] wacore::store::error::StoreError),
    /// The fetch was superseded while in flight by an account, connection
    /// or blocklist change. Retry the call to fetch under the new state.
    #[error("blocklist fetch superseded by an account, connection or blocklist change")]
    Stale,
}

impl std::fmt::Debug for BlockingError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Feature handle for blocklist operations.
pub struct Blocking<'a> {
    client: &'a Client,
}

impl<'a> Blocking<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Resolve `bare` (LID or PN) into the `(lid, pn)` pair the server expects
    /// on blocklist stanzas.
    async fn resolve_lid_pn(&self, bare: Jid) -> Result<(Jid, Jid), BlockingError> {
        if !(bare.is_lid() || bare.is_pn()) {
            return Err(BlockingError::InvalidJid(
                "jid is neither PN nor LID".into(),
            ));
        }
        let entry = self.client.get_lid_pn_entry(&bare).await?.ok_or_else(|| {
            BlockingError::InvalidJid("no LID↔PN mapping for provided jid".into())
        })?;
        Ok(if bare.is_lid() {
            (bare, Jid::pn(&*entry.phone_number))
        } else {
            (Jid::lid(&*entry.lid), bare)
        })
    }

    /// Block a contact. Accepts either LID or PN; the wire stanza always
    /// carries both (`jid=LID, pn_jid=PN`) — modern WA rejects PN-only blocks.
    pub async fn block(&self, jid: &Jid) -> Result<(), BlockingError> {
        debug!(target: "Blocking", "Blocking contact");
        let (lid_jid, pn_jid) = self.resolve_lid_pn(jid.to_non_ad()).await?;
        self.execute_blocklist_update(UpdateBlocklistSpec::block_with_pn(&lid_jid, &pn_jid))
            .await?;
        debug!(target: "Blocking", "Successfully blocked contact");
        Ok(())
    }

    /// Unblock a contact. Stanza only needs the LID, but PN input is accepted
    /// and resolved through the mapping.
    pub async fn unblock(&self, jid: &Jid) -> Result<(), BlockingError> {
        debug!(target: "Blocking", "Unblocking contact");
        // The unblock stanza only needs the LID, so a LID input must not require a
        // PN↔LID mapping (resolve_lid_pn hard-fails when none exists).
        let bare = jid.to_non_ad();
        let lid_jid = if bare.is_lid() {
            bare
        } else {
            self.resolve_lid_pn(bare).await?.0
        };
        self.execute_blocklist_update(UpdateBlocklistSpec::unblock(&lid_jid))
            .await?;
        debug!(target: "Blocking", "Successfully unblocked contact");
        Ok(())
    }

    /// Send one block or unblock update on a freshly bound connection.
    /// The cached pair is invalidated on exit only once the sender
    /// accepted the stanza, and only if this connection and account are
    /// still current when the guard drops. An accepted update cancelled
    /// or timed out may have applied server-side, so it invalidates. A
    /// stopped driver, a capacity wait cancelled before acceptance, or a
    /// failed capture never reaches that point and leaves the pair and
    /// parked reads intact. Callers resolve first, so a failed preflight
    /// never reaches here.
    async fn execute_blocklist_update(
        &self,
        spec: UpdateBlocklistSpec,
    ) -> Result<(), BlockingError> {
        let scope = self
            .client
            .capture_connection_scope()
            .map_err(|_| BlockingError::Iq(IqError::NotConnected))?;
        let accepted = std::sync::atomic::AtomicBool::new(false);
        let owner = self.client.blocklist_owner();
        let _invalidate_if_accepted = scopeguard::guard(
            (self.client, &owner, &scope, &accepted),
            |(client, owner, scope, accepted)| {
                if accepted.load(Ordering::Acquire) {
                    client.invalidate_blocklist_cache_scoped(owner, scope);
                }
            },
        );
        self.client
            .execute_in_scope_accepted(spec, &scope, Some(&accepted))
            .await?;
        Ok(())
    }

    /// Get the full blocklist.
    ///
    /// Every call round-trips to the server. When a previous full fetch
    /// left a hash behind, the call sends it conditionally: a `match`
    /// answer returns that fetched list, a `mismatch` answer replaces it.
    /// A failed call errors and drops the cached pair it sent, so a later
    /// call fetches unconditionally instead of trusting unverified state.
    /// A fetch superseded in flight by an account, connection or
    /// blocklist change fails with [`BlockingError::Stale`].
    pub async fn get_blocklist(&self) -> Result<Vec<BlocklistEntry>, BlockingError> {
        debug!(target: "Blocking", "Fetching blocklist...");
        let payload = self.get_blocklist_shared().await?;
        debug!(
            target: "Blocking",
            "Fetched {} blocked contacts",
            payload.entries.len()
        );
        // Move the Vec out when this fetch holds the only reference (an
        // uncached mismatch). A cached list is shared with the cache and
        // possibly parked readers, so it still owes the caller a clone.
        Ok(match Arc::try_unwrap(payload) {
            Ok(mut payload) => std::mem::take(&mut payload.entries),
            Err(payload) => payload.entries.clone(),
        })
    }

    /// The blocklist as a shared immutable list, for internal callers.
    ///
    /// `is_blocked` and the startup fetch read membership or discard the
    /// result, so they must not pay for a `Vec` clone per call.
    pub(crate) async fn get_blocklist_shared(
        &self,
    ) -> Result<Arc<BlocklistPayload>, BlockingError> {
        let ctx = self.client.blocklist_fetch_context()?;
        self.execute_blocklist_fetch(ctx).await
    }

    /// Send and admit one fetch under a context captured earlier. Split
    /// from capture so a caller can hold the exact state a fetch was
    /// issued under, which the socket-replacement regression test does.
    async fn execute_blocklist_fetch(
        &self,
        mut ctx: BlocklistFetchContext<'_>,
    ) -> Result<Arc<BlocklistPayload>, BlockingError> {
        // Admission check immediately before the conditional send. Anything
        // captured has already moved on, so this fetch must not put the
        // captured hash on the wire for the new state.
        if self.client.blocklist_superseded(&ctx) {
            return Err(BlockingError::Stale);
        }
        // Test-only park point between admission and the scoped send. The
        // socket-replacement test holds a read here, swaps the socket,
        // then releases it into `execute_in_scope`, whose sender must
        // reject before enqueueing anything on the replacement.
        #[cfg(test)]
        if let Some(gate) = self
            .client
            .blocklist_cache_cell()
            .and_then(|cell| cell.send_gate.get())
        {
            gate.entered.store(true, Ordering::SeqCst);
            let release = gate
                .release
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .take();
            if let Some(release) = release {
                let _ = release.await;
            }
        }
        // The hash moves into the spec. Only the entries `Arc` travels on
        // into admission, where pointer identity does the comparing.
        let (sent_dhash, captured_entries) = match ctx.captured.take() {
            Some(pair) => (Some(pair.dhash), Some(pair.entries)),
            None => (None, None),
        };
        let spec = GetBlocklistConditionalSpec::new(sent_dhash);
        let outcome = match self.client.execute_in_scope(spec, &ctx.scope).await {
            Ok(outcome) => outcome,
            Err(error) => {
                if self.client.blocklist_superseded(&ctx) {
                    return Err(BlockingError::Stale);
                }
                // Only the pair this fetch actually sent may be dropped. A
                // newer pair stored in the meantime survives a late failure.
                self.client
                    .clear_blocklist_cache_if_matches(&ctx, captured_entries.as_ref());
                return Err(error.into());
            }
        };
        if self.client.blocklist_superseded(&ctx) {
            return Err(BlockingError::Stale);
        }
        match outcome {
            // Serve this reader’s captured list. The slot may have been
            // cleared or replaced by a sibling fetch since capture, and
            // neither changes what this match attests. Nothing is written
            // back from a match.
            GetBlocklistOutcome::Match => captured_entries.ok_or(BlockingError::Stale),
            GetBlocklistOutcome::Mismatch(mismatch) => {
                let payload = Arc::new(BlocklistPayload::new(mismatch.entries));
                // The bound covers everything retention would hold for
                // this pair: payload backing, hash bytes and owner heap.
                // The report charges hash and owner only while the pair
                // actually sits in the slot.
                let to_store = mismatch.dhash.and_then(|dhash| {
                    let retained_total = payload.retained_bytes.saturating_add(
                        (dhash.len() as u64).saturating_add(blocklist_owner_heap(&ctx.owner)),
                    );
                    (retained_total <= MAX_CACHED_BLOCKLIST_BYTES)
                        .then_some((dhash, Arc::clone(&payload)))
                });
                match self.client.admit_blocklist_mismatch(
                    &ctx,
                    captured_entries.as_ref(),
                    to_store,
                ) {
                    // A concurrent fetch already stored a newer pair, or
                    // nothing here was cacheable. This caller still
                    // succeeds with the list the server sent it. Only
                    // supersession by account, connection or update fails it.
                    BlocklistStoreOutcome::Stored
                    | BlocklistStoreOutcome::AlreadyNewer
                    | BlocklistStoreOutcome::NotCacheable => Ok(payload),
                    BlocklistStoreOutcome::Superseded => Err(BlockingError::Stale),
                }
            }
        }
    }

    /// Check if a contact is blocked.
    ///
    /// Ignores device IDs while preserving the PN/LID namespace. The other
    /// namespace is checked only when an explicit LID↔PN mapping is available.
    /// Non-PN/LID targets are rejected before sending an IQ; mapping lookup
    /// failures are returned rather than treated as an absent mapping.
    pub async fn is_blocked(&self, jid: &Jid) -> Result<bool, BlockingError> {
        let bare = jid.to_non_ad();
        if !(bare.is_lid() || bare.is_pn()) {
            return Err(BlockingError::InvalidJid(
                "jid is neither PN nor LID".into(),
            ));
        }
        let mapping = self.client.get_lid_pn_entry(&bare).await?;
        let alternative = mapping.map(|entry| {
            if bare.is_lid() {
                Jid::pn(&*entry.phone_number)
            } else {
                Jid::lid(&*entry.lid)
            }
        });
        let blocklist = self.get_blocklist_shared().await?;
        Ok(blocklist.entries.iter().any(|entry| {
            let entry = entry.jid.to_non_ad();
            entry == bare || alternative.as_ref() == Some(&entry)
        }))
    }
}

impl Client {
    /// Access blocking operations.
    pub fn blocking(&self) -> Blocking<'_> {
        Blocking::new(self)
    }

    fn blocklist_owner(&self) -> (Option<Jid>, Option<Jid>) {
        let device = self.persistence_manager.get_device_snapshot();
        (device.pn.clone(), device.lid.clone())
    }

    fn blocklist_cache_cell(&self) -> Option<&BlocklistCacheCell> {
        self.lazy_caches
            .get()
            .and_then(|caches| caches.blocklist_cache.get())
            .map(|cell| &**cell)
    }

    fn blocklist_cache_cell_or_init(&self) -> &BlocklistCacheCell {
        self.lazy_caches
            .get_or_init(|| Box::new(crate::client::LazyClientCaches::default()))
            .blocklist_cache
            .get_or_init(|| Box::new(BlocklistCacheCell::new()))
    }

    /// Capture the state a fetch is issued under. The connection scope is
    /// bound first, before the cached pair is read, so admission can
    /// reject a socket replaced after capture. Reads the cell with
    /// `get`, never `get_or_init`, so observing or fetching hashless
    /// allocates nothing.
    fn blocklist_fetch_context(&self) -> Result<BlocklistFetchContext<'_>, BlockingError> {
        // Capture failure is typed NotConnected, matching what the send
        // would have returned. There is no context to fall back to, so
        // no unscoped send happens from here.
        let scope = self
            .capture_connection_scope()
            .map_err(|_| BlockingError::Iq(IqError::NotConnected))?;
        let owner = self.blocklist_owner();
        let (epoch, revision, captured) = match self.blocklist_cache_cell() {
            Some(cell) => {
                let state = cell.lock();
                (
                    state.epoch,
                    state.revision,
                    state
                        .entry
                        .as_ref()
                        .filter(|entry| entry.owner == owner)
                        .map(|entry| BlocklistCapturedPair {
                            dhash: entry.dhash.clone(),
                            entries: Arc::clone(&entry.entries),
                        }),
                )
            }
            None => (0, 0, None),
        };
        Ok(BlocklistFetchContext {
            owner,
            epoch,
            revision,
            captured,
            scope,
        })
    }

    /// The bound connection and account parts of the context, checked
    /// again inside the cache lock wherever a serve or a mutation is
    /// admitted there. The epoch is checked by the caller under the same
    /// lock.
    fn blocklist_ctx_current(&self, ctx: &BlocklistFetchContext<'_>) -> bool {
        ctx.scope.ensure_current().is_ok() && self.blocklist_owner() == ctx.owner
    }

    /// True when anything the fetch was issued under has moved on: the
    /// account changed, the connection was replaced or shut down, or a
    /// block/unblock bumped the epoch while it was in flight.
    fn blocklist_superseded(&self, ctx: &BlocklistFetchContext) -> bool {
        if !self.blocklist_ctx_current(ctx) {
            return true;
        }
        self.blocklist_cache_cell()
            .is_some_and(|cell| cell.lock().epoch != ctx.epoch)
    }

    /// The cached hash, only for the account this client currently holds.
    #[cfg(test)]
    pub(crate) fn cached_blocklist_dhash(&self) -> Option<Box<str>> {
        let owner = self.blocklist_owner();
        let cell = self.blocklist_cache_cell()?;
        cell.lock()
            .entry
            .as_ref()
            .filter(|entry| entry.owner == owner)
            .map(|entry| entry.dhash.clone())
    }

    /// Decide one mismatch under the cache lock. The same decision covers
    /// a cacheable pair and an oversize or hashless one, so supersession
    /// fails the caller whichever path the size estimate took. Stores
    /// also need the captured revision: any store since capture, even
    /// one a sibling cleared afterwards, makes this fetch too late to
    /// write. Its caller still succeeds with its own list. An
    /// uncacheable mismatch clears the captured pair under the same
    /// lock. With no cell yet and nothing to store, allocates nothing.
    fn admit_blocklist_mismatch(
        &self,
        ctx: &BlocklistFetchContext<'_>,
        captured_entries: Option<&Arc<BlocklistPayload>>,
        to_store: Option<(Box<str>, Arc<BlocklistPayload>)>,
    ) -> BlocklistStoreOutcome {
        // Pick the cell first. Only a cacheable offer may build it, and
        // first initialization joins the same locked decision below.
        let cell = match (to_store.is_some(), self.blocklist_cache_cell()) {
            (true, Some(cell)) => cell,
            (true, None) => self.blocklist_cache_cell_or_init(),
            (false, Some(cell)) => cell,
            (false, None) => {
                // No cell exists yet, so the epoch is still the captured
                // zero. Decide currentness without allocating one.
                return if ctx.epoch == 0 && self.blocklist_ctx_current(ctx) {
                    BlocklistStoreOutcome::NotCacheable
                } else {
                    BlocklistStoreOutcome::Superseded
                };
            }
        };
        let mut state = cell.lock();
        if state.epoch != ctx.epoch || !self.blocklist_ctx_current(ctx) {
            return BlocklistStoreOutcome::Superseded;
        }
        match to_store {
            Some((dhash, entries)) => {
                // Any store since capture moved the revision, including
                // one a sibling cleared afterwards. This fetch may still
                // return its own list, but it must not write over it.
                if state.revision != ctx.revision {
                    return BlocklistStoreOutcome::AlreadyNewer;
                }
                // Credit this payload exactly once, at the moment it
                // becomes the cached list. Its last drop debits it,
                // whenever that happens and on whichever thread.
                let counter = state
                    .counter
                    .get_or_insert_with(|| Arc::new(AtomicU64::new(0)));
                if entries.counter.set(Arc::clone(counter)).is_ok() {
                    counter.fetch_add(entries.retained_bytes, Ordering::Relaxed);
                }
                state.revision = state.revision.wrapping_add(1);
                state.entry = Some(BlocklistCacheEntry {
                    owner: ctx.owner.clone(),
                    dhash,
                    entries,
                });
                BlocklistStoreOutcome::Stored
            }
            None => {
                if let (Some(existing), Some(captured)) = (&state.entry, captured_entries)
                    && Arc::ptr_eq(&existing.entries, captured)
                {
                    state.entry = None;
                }
                BlocklistStoreOutcome::NotCacheable
            }
        }
    }

    /// Drop the cached pair only when it is still the exact pair this
    /// fetch captured, under the same epoch, with the captured account,
    /// generation and shutdown still current. Never builds the lazy cell,
    /// and never clears a same-hash replacement a concurrent fetch
    /// stored after this one went out.
    fn clear_blocklist_cache_if_matches(
        &self,
        ctx: &BlocklistFetchContext<'_>,
        captured_entries: Option<&Arc<BlocklistPayload>>,
    ) {
        let Some(captured_entries) = captured_entries else {
            return;
        };
        let Some(cell) = self.blocklist_cache_cell() else {
            return;
        };
        let mut state = cell.lock();
        if state.epoch == ctx.epoch
            && self.blocklist_ctx_current(ctx)
            && state
                .entry
                .as_ref()
                .is_some_and(|entry| Arc::ptr_eq(&entry.entries, captured_entries))
        {
            state.entry = None;
        }
    }

    /// Invalidate for one accepted update, only while its captured
    /// account and bound connection are still current. Validation runs
    /// under the cache lock, so a retired-scope guard dropping late
    /// cannot bump the epoch or clear a replacement-validated pair, and
    /// cannot stale reads parked on the new scope. Bumping the epoch is
    /// what stops an older in-flight fetch from repopulating the cache.
    fn invalidate_blocklist_cache_scoped(
        &self,
        owner: &(Option<Jid>, Option<Jid>),
        scope: &crate::client::BoundConnection<'_>,
    ) {
        let mut state = self.blocklist_cache_cell_or_init().lock();
        if self.blocklist_owner() == *owner && scope.ensure_current().is_ok() {
            state.epoch = state.epoch.wrapping_add(1);
            state.entry = None;
        }
    }

    /// Retained size for `memory_report`, and the one home that charges
    /// the shared lazy wrapper and the payload counter backing. Payload
    /// bytes come from the counter, so lists captured by parked readers
    /// stay charged after the slot moves on and release at their last
    /// drop. Hash and owner heap are charged only while a pair sits in
    /// the slot. Entries count only that slot’s list. An untouched
    /// client reports zero without building anything.
    pub(crate) fn blocklist_cache_stats(&self) -> wacore::stats::CollectionStats {
        let Some(caches) = self.lazy_caches.get() else {
            return wacore::stats::CollectionStats::default();
        };
        let wrapper_bytes = size_of::<crate::client::LazyClientCaches>() as u64;
        let Some(cell) = caches.blocklist_cache.get().map(|cell| &**cell) else {
            return wacore::stats::CollectionStats::new(0, wrapper_bytes);
        };
        let mut bytes = wrapper_bytes.saturating_add(size_of::<BlocklistCacheCell>() as u64);
        let state = cell.lock();
        if let Some(counter) = &state.counter {
            bytes = bytes
                .saturating_add(blocklist_counter_backing_bytes())
                .saturating_add(counter.load(Ordering::Relaxed));
        }
        let entries = match &state.entry {
            None => 0,
            Some(entry) => {
                bytes = bytes
                    .saturating_add(u64::try_from(entry.dhash.len()).unwrap_or(u64::MAX))
                    .saturating_add(blocklist_owner_heap(&entry.owner));
                u64::try_from(entry.entries.entries.len()).unwrap_or(u64::MAX)
            }
        };
        wacore::stats::CollectionStats::new(entries, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
    use std::sync::atomic::Ordering;
    use wacore_binary::builder::NodeBuilder;

    /// IQ fixture client, authenticated the way the startup path is:
    /// blocklist reads capture a bound connection, which requires the
    /// authenticated generation to be published first.
    async fn authed_iq_client() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let (client, transport) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        (client, transport)
    }

    #[tokio::test]
    async fn invalid_query_rejected_before_iq() {
        let (client, transport) = authed_iq_client().await;
        for target in ["15555550100@g.us", "status@broadcast", "123@newsletter"] {
            let jid = target.parse().unwrap();
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                client.blocking().is_blocked(&jid),
            )
            .await
            .expect("invalid targets must fail without waiting for an IQ response");
            assert!(matches!(result, Err(BlockingError::InvalidJid(_))));
        }
        assert!(transport.sent().is_empty());
    }

    #[tokio::test]
    async fn mapping_backend_failure_is_returned_before_iq() {
        let uri = format!(
            "file:blocking_mapping_failure_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let backend = Arc::new(crate::store::SqliteStore::open(&uri).await.unwrap());
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(backend).await;
        tokio::task::spawn_blocking(move || {
            use diesel::{Connection, connection::SimpleConnection};
            let mut conn = diesel::SqliteConnection::establish(&uri).unwrap();
            conn.batch_execute("DROP TABLE lid_pn_mapping").unwrap();
        })
        .await
        .unwrap();

        for jid in [Jid::pn("15555550100"), Jid::lid("100000000000001")] {
            let error = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                client.blocking().is_blocked(&jid),
            )
            .await
            .expect("lookup failure must return without waiting for an IQ")
            .unwrap_err();
            let BlockingError::Store(_cause) = error else {
                panic!("expected the mapping backend error, got {error:?}");
            };
        }
        assert!(transport.sent().is_empty());
    }

    #[tokio::test]
    async fn blocklist_query_preserves_namespace_and_resolves_explicit_mapping() {
        let (client, transport) = authed_iq_client().await;
        let pn = Jid::pn("15555550100");
        let lid = Jid::lid("100000000000001");
        let cases = [
            (pn.clone(), Jid::lid(&*pn.user), false),
            (lid.clone(), Jid::pn(&*lid.user), false),
            (
                pn.clone(),
                format!("{}@g.us", pn.user).parse().unwrap(),
                false,
            ),
            (pn.with_device(7), pn.with_device(2), true),
            (lid.with_device(3), lid.with_device(8), true),
            (pn.clone(), lid.clone(), false),
            (pn.with_device(4), lid.with_device(2), true),
            (lid.with_device(5), pn.with_device(3), true),
        ];
        for (index, (query, blocked, expected)) in cases.into_iter().enumerate() {
            if index == 6 {
                client
                    .lid_pn_cache
                    .add(&LidPnEntry::new(
                        lid.user.to_string(),
                        pn.user.to_string(),
                        LearningSource::Usync,
                    ))
                    .await;
            }
            let task = {
                let client = client.clone();
                tokio::spawn(async move { client.blocking().is_blocked(&query).await })
            };
            let request = decode_sent_iq(&transport, index).await;
            let id = request
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            let response = NodeBuilder::new("iq")
                .attr("id", id.as_str())
                .attr("type", "result")
                .children([NodeBuilder::new("list")
                    .children([NodeBuilder::new("item").attr("jid", blocked).build()])
                    .build()])
                .build();
            answer_iq(&client, &id, &response).await;
            assert_eq!(task.await.unwrap().unwrap(), expected, "case {index}");
        }
        assert_eq!(transport.sent().len(), 8);
    }

    fn list_response(id: &str, dhash: &str, blocked: &[Jid]) -> wacore_binary::Node {
        // One children call with every item. Looping here would replace
        // the list each round and silently keep only the last entry.
        let items = blocked
            .iter()
            .map(|entry| NodeBuilder::new("item").attr("jid", entry).build());
        let list = NodeBuilder::new("list")
            .attr("dhash", dhash)
            .children(items);
        NodeBuilder::new("iq")
            .attr("id", id)
            .attr("type", "result")
            .children([list.build()])
            .build()
    }

    fn bare_result(id: &str) -> wacore_binary::Node {
        NodeBuilder::new("iq")
            .attr("id", id)
            .attr("type", "result")
            .build()
    }

    fn error_response(id: &str) -> wacore_binary::Node {
        NodeBuilder::new("iq")
            .attr("id", id)
            .attr("type", "error")
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "boom")
                .build()])
            .build()
    }

    async fn answer_next(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
        build: impl FnOnce(&str) -> wacore_binary::Node,
    ) -> Arc<wacore_binary::OwnedNodeRef> {
        let request = decode_sent_iq(transport, index).await;
        let id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        answer_iq(client, &id, &build(&id)).await;
        request
    }

    fn sent_dhash(request: &wacore_binary::OwnedNodeRef) -> Option<String> {
        request.get().get_optional_child("item").and_then(|item| {
            item.attrs()
                .optional_string("dhash")
                .map(|v| v.into_owned())
        })
    }

    #[tokio::test]
    async fn warm_calls_send_stored_dhash_and_match_reuses_the_full_list() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert_eq!(sent_dhash(&request), None, "cold call sends no hash");
        let entries = task.await.unwrap().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].jid.to_non_ad(), blocked);

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 1, bare_result).await;
        assert_eq!(
            sent_dhash(&request).as_deref(),
            Some("2:hash1"),
            "warm call must send the stored hash instead of downloading the list again"
        );
        let entries = task.await.unwrap().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].jid.to_non_ad(), blocked);

        let task = {
            let client = client.clone();
            let blocked = blocked.clone();
            tokio::spawn(async move { client.blocking().is_blocked(&blocked).await })
        };
        let request = answer_next(&client, &transport, 2, bare_result).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));
        assert!(task.await.unwrap().unwrap());
        assert_eq!(transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn mismatch_replaces_the_cached_list_and_hash() {
        let (client, transport) = authed_iq_client().await;
        let first = Jid::pn("15555550100");
        let second = Jid::pn("15555550101");

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&first))
        })
        .await;
        assert_eq!(task.await.unwrap().unwrap()[0].jid.to_non_ad(), first);

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 1, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&second))
        })
        .await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));
        assert_eq!(task.await.unwrap().unwrap()[0].jid.to_non_ad(), second);

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 2, bare_result).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash2"));
        assert_eq!(task.await.unwrap().unwrap()[0].jid.to_non_ad(), second);
        assert_eq!(transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn failed_warm_call_errors_instead_of_serving_cache_and_refetches_unconditionally() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 1, error_response).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));
        let error = task.await.unwrap().unwrap_err();
        assert!(
            matches!(
                error,
                BlockingError::Iq(IqError::ServerError { code: 500, .. })
            ),
            "a failed fetch must error, not fall back to the cached list: {error:?}"
        );

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 2, |id| {
            list_response(id, "2:hash3", std::slice::from_ref(&blocked))
        })
        .await;
        assert_eq!(
            sent_dhash(&request),
            None,
            "after a failed request the next call must not send the old hash"
        );
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn block_and_unblock_invalidate_the_cached_hash() {
        let (client, transport) = authed_iq_client().await;
        let pn = Jid::pn("15555550100");
        let lid = Jid::lid("100000000000001");

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&pn))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let task = {
            let client = client.clone();
            let lid = lid.clone();
            tokio::spawn(async move { client.blocking().unblock(&lid).await })
        };
        answer_next(&client, &transport, 1, bare_result).await;
        task.await.unwrap().unwrap();

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 2, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&pn))
        })
        .await;
        assert_eq!(
            sent_dhash(&request),
            None,
            "unblock must invalidate the cached hash"
        );
        assert!(task.await.unwrap().is_ok());

        client
            .lid_pn_cache
            .add(&LidPnEntry::new(
                lid.user.to_string(),
                pn.user.to_string(),
                LearningSource::Usync,
            ))
            .await;
        let task = {
            let client = client.clone();
            let pn = pn.clone();
            tokio::spawn(async move { client.blocking().block(&pn).await })
        };
        answer_next(&client, &transport, 3, bare_result).await;
        task.await.unwrap().unwrap();

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 4, |id| {
            list_response(id, "2:hash3", &[])
        })
        .await;
        assert_eq!(
            sent_dhash(&request),
            None,
            "block must invalidate the cached hash"
        );
        let entries = task.await.unwrap().unwrap();
        assert!(
            entries.is_empty(),
            "an empty <list> is an authoritative empty list"
        );
        assert_eq!(transport.sent().len(), 5);
    }

    async fn pending_iq(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> (Arc<wacore_binary::OwnedNodeRef>, String) {
        let request = decode_sent_iq(transport, index).await;
        let id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        (request, id)
    }

    /// Decode the first frame a replacement socket sends. Its send
    /// counter restarts at zero, so the shared index-based helper cannot
    /// read it.
    async fn decode_replacement_first_frame(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> Arc<wacore_binary::OwnedNodeRef> {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(frame) = transport.sent().get(index) {
                    return frame.clone();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the replacement-socket frame should reach the transport");
        let cipher = wacore::handshake::NoiseCipher::new(&[0u8; 32]).expect("cipher should build");
        let mut buf = frame[3..].to_vec();
        cipher
            .decrypt_in_place_with_counter(0, &mut buf)
            .expect("replacement socket frame should decrypt at counter zero");
        let node_bytes =
            wacore_binary::util::unpack(&buf).expect("replacement socket frame should unpack");
        Arc::new(
            wacore_binary::OwnedNodeRef::new(node_bytes.into_owned())
                .expect("replacement socket frame should decode"),
        )
    }

    async fn await_stale(
        task: tokio::task::JoinHandle<Result<Vec<BlocklistEntry>, BlockingError>>,
    ) {
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("fetch must settle without sending another query")
            .unwrap();
        assert!(
            matches!(result, Err(BlockingError::Stale)),
            "expected Stale, got {result:?}"
        );
    }

    #[tokio::test]
    async fn identity_change_during_fetch_is_stale_and_never_caches_under_new_owner() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request, id) = pending_iq(&transport, 0).await;
        assert_eq!(sent_dhash(&request), None);

        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "15550009999@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        answer_iq(
            &client,
            &id,
            &list_response(&id, "2:hash1", std::slice::from_ref(&blocked)),
        )
        .await;
        await_stale(task).await;
        assert_eq!(transport.sent().len(), 1);
        assert!(
            client.cached_blocklist_dhash().is_none(),
            "a response issued under the old identity must not be cached under the new one"
        );

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 1, |id| {
            list_response(id, "2:hash9", std::slice::from_ref(&blocked))
        })
        .await;
        assert_eq!(
            sent_dhash(&request),
            None,
            "the next fetch must not send the old hash"
        );
        assert_eq!(task.await.unwrap().unwrap().len(), 1);
        assert_eq!(transport.sent().len(), 2);
    }

    #[tokio::test]
    async fn generation_bump_during_fetch_is_stale_and_not_cached() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (_request, id) = pending_iq(&transport, 0).await;
        client.connection_generation.fetch_add(1, Ordering::SeqCst);
        answer_iq(
            &client,
            &id,
            &list_response(&id, "2:hash1", std::slice::from_ref(&blocked)),
        )
        .await;
        await_stale(task).await;
        assert!(client.cached_blocklist_dhash().is_none());
        assert_eq!(transport.sent().len(), 1);
    }

    #[tokio::test]
    async fn connection_shutdown_during_fetch_is_stale_and_not_cached() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (_request, id) = pending_iq(&transport, 0).await;
        client.notify_connection_shutdown();
        answer_iq(&client, &id, &list_response(&id, "2:hash1", &[blocked])).await;
        await_stale(task).await;
        assert!(client.cached_blocklist_dhash().is_none());
        assert_eq!(transport.sent().len(), 1);
    }

    #[tokio::test]
    async fn warm_match_after_unblock_invalidation_is_stale_without_second_query() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let lid = Jid::lid("100000000000001");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request, id) = pending_iq(&transport, 1).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));

        let unblock = {
            let client = client.clone();
            let lid = lid.clone();
            tokio::spawn(async move { client.blocking().unblock(&lid).await })
        };
        answer_next(&client, &transport, 2, bare_result).await;
        unblock.await.unwrap().unwrap();

        answer_iq(&client, &id, &bare_result(&id)).await;
        await_stale(task).await;
        assert_eq!(
            transport.sent().len(),
            3,
            "supersession must not send a fallback query"
        );

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 3, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&blocked))
        })
        .await;
        assert_eq!(sent_dhash(&request), None);
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 4);
    }

    #[tokio::test]
    async fn delayed_mismatch_after_failed_unblock_is_stale_and_does_not_repopulate() {
        let (client, transport) = authed_iq_client().await;
        let first = Jid::pn("15555550100");
        let second = Jid::pn("15555550101");
        let lid = Jid::lid("100000000000001");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&first))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (_request, id) = pending_iq(&transport, 1).await;

        let unblock = {
            let client = client.clone();
            let lid = lid.clone();
            tokio::spawn(async move { client.blocking().unblock(&lid).await })
        };
        answer_next(&client, &transport, 2, error_response).await;
        assert!(unblock.await.unwrap().is_err());

        answer_iq(&client, &id, &list_response(&id, "2:hash2", &[second])).await;
        await_stale(task).await;
        assert!(
            client.cached_blocklist_dhash().is_none(),
            "a response from before the failed update must not repopulate the cache"
        );
        assert_eq!(transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn late_error_after_newer_store_does_not_clear_newer_pair() {
        let (client, transport) = authed_iq_client().await;
        let first = Jid::pn("15555550100");
        let second = Jid::pn("15555550101");
        let lid = Jid::lid("100000000000001");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&first))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let stale_fetch = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (_request, stale_id) = pending_iq(&transport, 1).await;

        let unblock = {
            let client = client.clone();
            let lid = lid.clone();
            tokio::spawn(async move { client.blocking().unblock(&lid).await })
        };
        answer_next(&client, &transport, 2, bare_result).await;
        unblock.await.unwrap().unwrap();

        let fresh_fetch = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 3, |id| {
            list_response(id, "2:hash3", std::slice::from_ref(&second))
        })
        .await;
        assert_eq!(sent_dhash(&request), None);
        assert_eq!(
            fresh_fetch.await.unwrap().unwrap()[0].jid.to_non_ad(),
            second
        );

        answer_iq(&client, &stale_id, &error_response(&stale_id)).await;
        await_stale(stale_fetch).await;

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 4, bare_result).await;
        assert_eq!(
            sent_dhash(&request).as_deref(),
            Some("2:hash3"),
            "the late error must not clear the newer cached pair"
        );
        assert_eq!(task.await.unwrap().unwrap()[0].jid.to_non_ad(), second);
        assert_eq!(transport.sent().len(), 5);
    }

    #[tokio::test]
    async fn cancelled_fetch_leaves_cached_pair_intact() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request, _id) = pending_iq(&transport, 1).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));
        task.abort();
        assert!(task.await.is_err(), "the fetch task was cancelled");

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 2, bare_result).await;
        assert_eq!(
            sent_dhash(&request).as_deref(),
            Some("2:hash1"),
            "cancellation must not clear the cached pair"
        );
        assert_eq!(task.await.unwrap().unwrap().len(), 1);
        assert_eq!(transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn huge_list_is_returned_but_not_cached() {
        let (client, transport) = authed_iq_client().await;
        let many: Vec<Jid> = (0..60_000)
            .map(|i| Jid::pn(format!("155555{i:06}")))
            .collect();
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", &many)
        })
        .await;
        let entries = task.await.unwrap().unwrap();
        assert_eq!(entries.len(), 60_000, "membership is never truncated");

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 1, |id| {
            list_response(id, "2:hash2", &[])
        })
        .await;
        assert_eq!(
            sent_dhash(&request),
            None,
            "an oversized list must skip the cache instead of retaining it"
        );
        assert!(task.await.unwrap().unwrap().is_empty());
        assert_eq!(transport.sent().len(), 2);
    }

    #[tokio::test]
    async fn memory_report_counts_cached_pair_without_building_it() {
        let (client, transport) = authed_iq_client().await;
        let fresh = client.memory_report().await;
        assert_eq!(
            (fresh.blocklist_cache.entries, fresh.blocklist_cache.bytes),
            (0, 0),
            "a fresh client reports no blocklist cache and builds none to do it"
        );
        assert!(
            client.lazy_caches.get().is_none(),
            "reporting must not initialize the lazy caches"
        );

        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let report = client.memory_report().await;
        assert_eq!(report.blocklist_cache.entries, 1);
        assert!(report.blocklist_cache.bytes > 0);
        assert!(
            !report
                .unbounded_counts()
                .iter()
                .any(|(name, _)| *name == "blocklist_cache"),
            "a byte-capped cache stays out of the unbounded soak set"
        );
        let rendered = report.to_string();
        let capacity_start = rendered
            .find("--- Capacity-only caches ---")
            .expect("capacity-only heading");
        let bounded_start = rendered
            .find("--- Byte-bounded receive queues ---")
            .expect("byte-bounded heading");
        assert!(
            rendered[capacity_start..bounded_start].contains("blocklist_cache:"),
            "the blocklist line prints under the capacity-only heading:\n{rendered}"
        );
    }

    #[tokio::test]
    async fn incomplete_list_errors_instead_of_answering_not_blocked() {
        let (client, transport) = authed_iq_client().await;
        let pn = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            let pn = pn.clone();
            tokio::spawn(async move { client.blocking().is_blocked(&pn).await })
        };
        answer_next(&client, &transport, 0, |id| {
            NodeBuilder::new("iq")
                .attr("id", id)
                .attr("type", "result")
                .children([NodeBuilder::new("list")
                    .attr("dhash", "2:hash1")
                    .children([NodeBuilder::new("item").build()])
                    .build()])
                .build()
        })
        .await;
        let error = task.await.unwrap().unwrap_err();
        assert!(
            matches!(error, BlockingError::Iq(IqError::ParseError(_))),
            "a partial list must error, never read as not blocked: {error:?}"
        );
        assert_eq!(transport.sent().len(), 1);
    }

    #[tokio::test]
    async fn concurrent_cold_fetches_older_mismatch_last_does_not_overwrite_newer_pair() {
        let (client, transport) = authed_iq_client().await;
        let older = Jid::pn("15555550100");
        let newer = Jid::pn("15555550101");

        let first = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (_request_a, id_a) = pending_iq(&transport, 0).await;
        let second = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (_request_b, id_b) = pending_iq(&transport, 1).await;

        // The newer snapshot answers and stores first.
        answer_iq(
            &client,
            &id_b,
            &list_response(&id_b, "2:newer", std::slice::from_ref(&newer)),
        )
        .await;
        assert_eq!(second.await.unwrap().unwrap()[0].jid.to_non_ad(), newer);
        // The older snapshot answers last. Its caller still succeeds with
        // the list the server sent it, but it must not overwrite the pair.
        answer_iq(
            &client,
            &id_a,
            &list_response(&id_a, "2:older", std::slice::from_ref(&older)),
        )
        .await;
        assert_eq!(first.await.unwrap().unwrap()[0].jid.to_non_ad(), older);
        assert_eq!(transport.sent().len(), 2);

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 2, bare_result).await;
        assert_eq!(
            sent_dhash(&request).as_deref(),
            Some("2:newer"),
            "the older mismatch must not overwrite the newer cached pair"
        );
        assert_eq!(task.await.unwrap().unwrap()[0].jid.to_non_ad(), newer);
        assert_eq!(transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn concurrent_warmed_fetches_older_mismatch_last_does_not_overwrite_newer_pair() {
        let (client, transport) = authed_iq_client().await;
        let seeded = Jid::pn("15555550109");
        let older = Jid::pn("15555550100");
        let newer = Jid::pn("15555550101");

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&seeded))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let first = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request_a, id_a) = pending_iq(&transport, 1).await;
        assert_eq!(sent_dhash(&request_a).as_deref(), Some("2:hash1"));
        let second = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request_b, id_b) = pending_iq(&transport, 2).await;
        assert_eq!(sent_dhash(&request_b).as_deref(), Some("2:hash1"));

        answer_iq(
            &client,
            &id_b,
            &list_response(&id_b, "2:newer", std::slice::from_ref(&newer)),
        )
        .await;
        assert_eq!(second.await.unwrap().unwrap()[0].jid.to_non_ad(), newer);
        answer_iq(
            &client,
            &id_a,
            &list_response(&id_a, "2:older", std::slice::from_ref(&older)),
        )
        .await;
        assert_eq!(first.await.unwrap().unwrap()[0].jid.to_non_ad(), older);

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 3, bare_result).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:newer"));
        assert_eq!(task.await.unwrap().unwrap()[0].jid.to_non_ad(), newer);
        assert_eq!(transport.sent().len(), 4);
    }

    #[tokio::test]
    async fn simultaneous_warm_matches_both_succeed_on_the_same_hash() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let first = {
            let client = client.clone();
            let blocked = blocked.clone();
            tokio::spawn(async move { client.blocking().is_blocked(&blocked).await })
        };
        let (_request_a, id_a) = pending_iq(&transport, 1).await;
        let second = {
            let client = client.clone();
            let blocked = blocked.clone();
            tokio::spawn(async move { client.blocking().is_blocked(&blocked).await })
        };
        let (_request_b, id_b) = pending_iq(&transport, 2).await;

        answer_iq(&client, &id_a, &bare_result(&id_a)).await;
        answer_iq(&client, &id_b, &bare_result(&id_b)).await;
        assert!(first.await.unwrap().unwrap());
        assert!(second.await.unwrap().unwrap());
        assert_eq!(transport.sent().len(), 3, "one IQ per call, no joining");
    }

    #[tokio::test]
    async fn oversized_hash_with_empty_list_is_returned_but_not_cached() {
        let (client, transport) = authed_iq_client().await;
        let huge_hash = "x".repeat((1 << 20) + 16);
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, &huge_hash, &[])
        })
        .await;
        let entries = task.await.unwrap().unwrap();
        assert!(entries.is_empty(), "the empty list itself is authoritative");

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 1, |id| {
            list_response(id, "2:small", &[])
        })
        .await;
        assert_eq!(
            sent_dhash(&request),
            None,
            "an over-limit hash must not be retained for the next conditional send"
        );
        assert!(task.await.unwrap().unwrap().is_empty());
        assert_eq!(transport.sent().len(), 2);
    }

    #[test]
    fn cache_estimate_counts_capacity_and_heap_strings() {
        let entry = BlocklistEntry {
            jid: Jid::pn("15555550100"),
            timestamp: None,
            username: None,
        };
        let entries = [entry];
        let small = blocklist_payload_estimate(&entries, entries.len());
        assert!(small <= MAX_CACHED_BLOCKLIST_BYTES);
        assert!(small > entries.len() as u64 * size_of::<BlocklistEntry>() as u64);
        assert!(
            small > size_of::<BlocklistPayload>() as u64,
            "the Arc header and payload struct are part of the estimate"
        );

        // Capacity counts, not just length. One retained entry whose Vec
        // was grown far past its length must estimate over the bound.
        let grown_capacity =
            (MAX_CACHED_BLOCKLIST_BYTES as usize / size_of::<BlocklistEntry>()) + 1;
        let grown = blocklist_payload_estimate(&entries, grown_capacity);
        assert!(grown > MAX_CACHED_BLOCKLIST_BYTES);

        // A heap-backed user string costs its heap bytes on top of the
        // inline struct. A phone-length user sits inline and costs none.
        // Owner heap is charged separately, only while a pair is cached.
        let long_user = BlocklistEntry {
            jid: Jid::pn("1".repeat(100)),
            timestamp: None,
            username: None,
        };
        let with_long = blocklist_payload_estimate(std::slice::from_ref(&long_user), 1);
        assert!(with_long > small);
        let long_username = BlocklistEntry {
            jid: Jid::pn("15555550100"),
            timestamp: None,
            username: Some("u".repeat(100).into()),
        };
        assert!(blocklist_payload_estimate(std::slice::from_ref(&long_username), 1) > small);
        let long_owner = (Some(Jid::pn("1".repeat(100))), None);
        assert!(blocklist_owner_heap(&long_owner) > blocklist_owner_heap(&(None, None)));
    }

    #[tokio::test]
    async fn memory_report_group_only_client_charges_wrapper_once_in_blocklist_line() {
        let (client, _transport) = authed_iq_client().await;
        let _ = client.get_group_cache();
        let report = client.memory_report().await;
        assert_eq!(report.blocklist_cache.entries, 0);
        assert_eq!(
            report.blocklist_cache.bytes,
            size_of::<crate::client::LazyClientCaches>() as u64,
            "the live wrapper is charged once, in the blocklist line"
        );
        assert_eq!(
            report.group_cache.bytes, 0,
            "an empty group cache carries no wrapper charge of its own"
        );
    }

    #[tokio::test]
    async fn memory_report_after_invalidation_still_charges_live_cell() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let lid = Jid::lid("100000000000001");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let task = {
            let client = client.clone();
            let lid = lid.clone();
            tokio::spawn(async move { client.blocking().unblock(&lid).await })
        };
        answer_next(&client, &transport, 1, bare_result).await;
        task.await.unwrap().unwrap();

        let report = client.memory_report().await;
        assert_eq!(
            report.blocklist_cache.entries, 0,
            "no entries survive invalidation"
        );
        assert_eq!(
            report.blocklist_cache.bytes,
            size_of::<crate::client::LazyClientCaches>() as u64
                + size_of::<BlocklistCacheCell>() as u64
                + blocklist_counter_backing_bytes(),
            "the still-live wrapper, cell and counter are reported even with no entry"
        );
    }

    #[tokio::test]
    async fn memory_report_both_caches_charge_wrapper_and_cell_exactly_once() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());
        let _ = client.get_group_cache();

        let (retained_bytes, hash_len) = {
            let cell = client.blocklist_cache_cell().expect("cell initialized");
            let state = cell.lock();
            let entry = state.entry.as_ref().expect("entry stored");
            (entry.entries.retained_bytes, entry.dhash.len())
        };
        let report = client.memory_report().await;
        assert_eq!(report.blocklist_cache.entries, 1);
        assert_eq!(
            report.blocklist_cache.bytes,
            retained_bytes
                + hash_len as u64
                + blocklist_counter_backing_bytes()
                + size_of::<crate::client::LazyClientCaches>() as u64
                + size_of::<BlocklistCacheCell>() as u64,
            "payload, hash, counter, wrapper and cell, each backing counted once"
        );
        assert_eq!(
            report.group_cache.bytes, 0,
            "the wrapper is not charged a second time on the group line"
        );
    }

    #[tokio::test]
    async fn cancelled_unblock_after_submission_invalidates_parked_fetch() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let lid = Jid::lid("100000000000001");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        // Park a conditional fetch on the cached hash.
        let parked = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request, parked_id) = pending_iq(&transport, 1).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));

        // Submit the unblock until its frame is on the wire, then cancel
        // it. The server may already have applied the update, so the
        // parked fetch must not be served a stale match afterwards.
        let update = {
            let client = client.clone();
            let lid = lid.clone();
            tokio::spawn(async move { client.blocking().unblock(&lid).await })
        };
        decode_sent_iq(&transport, 2).await;
        update.abort();
        assert!(update.await.is_err(), "the update task was cancelled");

        answer_iq(&client, &parked_id, &bare_result(&parked_id)).await;
        await_stale(parked).await;
        assert_eq!(
            transport.sent().len(),
            3,
            "no fallback query after supersession"
        );

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 3, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&blocked))
        })
        .await;
        assert_eq!(
            sent_dhash(&request),
            None,
            "the cancelled update must have invalidated the cached hash"
        );
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 4);
    }

    #[tokio::test]
    async fn failed_block_preflight_leaves_cache_intact() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        // No mapping exists for this PN, so block fails before any IQ.
        // Nothing was submitted, so nothing may be invalidated.
        let unmapped = Jid::pn("15555550999");
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            client.blocking().block(&unmapped),
        )
        .await
        .expect("preflight failure must not wait for an IQ");
        assert!(matches!(result, Err(BlockingError::InvalidJid(_))));
        assert_eq!(transport.sent().len(), 1);

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 1, bare_result).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 2);
    }

    #[tokio::test]
    async fn sibling_match_after_error_clear_serves_its_captured_list() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        // Two warmed reads go out on the same hash. One will fail and
        // clear the slot. The other then receives its bare match.
        let failing = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request_a, id_a) = pending_iq(&transport, 1).await;
        assert_eq!(sent_dhash(&request_a).as_deref(), Some("2:hash1"));
        let matching = {
            let client = client.clone();
            let blocked = blocked.clone();
            tokio::spawn(async move { client.blocking().is_blocked(&blocked).await })
        };
        let (request_b, id_b) = pending_iq(&transport, 2).await;
        assert_eq!(sent_dhash(&request_b).as_deref(), Some("2:hash1"));

        answer_iq(&client, &id_a, &error_response(&id_a)).await;
        let error = failing.await.unwrap().unwrap_err();
        assert!(
            matches!(
                error,
                BlockingError::Iq(IqError::ServerError { code: 500, .. })
            ),
            "the failing read errors: {error:?}"
        );

        answer_iq(&client, &id_b, &bare_result(&id_b)).await;
        assert!(
            matching.await.unwrap().unwrap(),
            "the matched read serves the list for the hash it sent"
        );
        assert_eq!(
            transport.sent().len(),
            3,
            "no retry after the sibling match"
        );

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 3, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&blocked))
        })
        .await;
        assert_eq!(
            sent_dhash(&request),
            None,
            "the clearer emptied the slot, so the next read is unconditional"
        );
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 4);
    }

    #[tokio::test]
    async fn match_for_old_hash_after_newer_mismatch_serves_captured_list_only() {
        let (client, transport) = authed_iq_client().await;
        let seeded = Jid::pn("15555550109");
        let newer = Jid::pn("15555550101");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&seeded))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let first = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request_a, id_a) = pending_iq(&transport, 1).await;
        assert_eq!(sent_dhash(&request_a).as_deref(), Some("2:hash1"));
        let second = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request_b, id_b) = pending_iq(&transport, 2).await;
        assert_eq!(sent_dhash(&request_b).as_deref(), Some("2:hash1"));

        // A concurrent mismatch stores the newer pair first.
        answer_iq(
            &client,
            &id_a,
            &list_response(&id_a, "2:hash2", std::slice::from_ref(&newer)),
        )
        .await;
        assert_eq!(first.await.unwrap().unwrap()[0].jid.to_non_ad(), newer);
        // The older fetch then receives its bare match for the old hash.
        // It returns the old list to this reader only. The cache keeps
        // the newer pair for the next call.
        answer_iq(&client, &id_b, &bare_result(&id_b)).await;
        assert_eq!(second.await.unwrap().unwrap()[0].jid.to_non_ad(), seeded);
        assert_eq!(transport.sent().len(), 3);

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 3, bare_result).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash2"));
        assert_eq!(task.await.unwrap().unwrap()[0].jid.to_non_ad(), newer);
        assert_eq!(transport.sent().len(), 4);
    }

    #[tokio::test]
    async fn admission_rejects_oversize_after_epoch_move_and_allocates_nothing() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let ctx = client
            .blocklist_fetch_context()
            .expect("authenticated capture should succeed");
        client.invalidate_blocklist_cache_scoped(&ctx.owner, &ctx.scope);
        assert_eq!(
            client.admit_blocklist_mismatch(
                &ctx,
                ctx.captured.as_ref().map(|pair| &pair.entries),
                None,
            ),
            BlocklistStoreOutcome::Superseded,
            "an oversize or hashless mismatch after an update must not be admitted"
        );
        let entries = Arc::new(BlocklistPayload::new(vec![BlocklistEntry {
            jid: blocked.clone(),
            timestamp: None,
            username: None,
        }]));
        assert_eq!(
            client.admit_blocklist_mismatch(
                &ctx,
                ctx.captured.as_ref().map(|pair| &pair.entries),
                Some((Box::from("2:hash2"), entries)),
            ),
            BlocklistStoreOutcome::Superseded,
            "the cacheable path reaches the same epoch decision"
        );
    }

    #[tokio::test]
    async fn admission_without_cell_allocates_nothing_when_not_cacheable() {
        let (client, _transport) = authed_iq_client().await;
        let ctx = client
            .blocklist_fetch_context()
            .expect("authenticated capture should succeed");
        assert_eq!(
            client.admit_blocklist_mismatch(
                &ctx,
                ctx.captured.as_ref().map(|pair| &pair.entries),
                None,
            ),
            BlocklistStoreOutcome::NotCacheable
        );
        assert!(
            client.blocklist_cache_cell().is_none(),
            "deciding not to cache must not build the cache"
        );

        let stale_ctx = client
            .blocklist_fetch_context()
            .expect("authenticated capture should succeed");
        client.connection_generation.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            client.admit_blocklist_mismatch(
                &stale_ctx,
                stale_ctx.captured.as_ref().map(|pair| &pair.entries),
                None,
            ),
            BlocklistStoreOutcome::Superseded
        );
        assert!(client.blocklist_cache_cell().is_none());
    }

    #[tokio::test]
    async fn socket_replacement_after_capture_is_stale_and_sends_nothing() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let ctx = client
            .blocklist_fetch_context()
            .expect("authenticated capture should succeed");
        assert!(
            ctx.scope.ensure_current().is_ok(),
            "the fixture client must capture a bound connection"
        );
        assert!(ctx.captured.is_some());
        crate::test_utils::install_iq_test_socket(&client, transport.clone());

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.blocking().execute_blocklist_fetch(ctx),
        )
        .await
        .expect("admission must settle without sending");
        assert!(
            matches!(result, Err(BlockingError::Stale)),
            "a fetch captured on the replaced socket is superseded: {result:?}"
        );
        assert_eq!(
            transport.sent().len(),
            1,
            "no conditional frame for the old hash may reach the replacement socket"
        );

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = decode_replacement_first_frame(&transport, 1).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));
        let id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        answer_iq(&client, &id, &bare_result(&id)).await;
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 2);
    }

    #[tokio::test]
    async fn unauthenticated_read_fails_not_connected_at_capture_without_sending() {
        // This fixture does not publish an authenticated generation, so
        // binding a connection fails before anything is read from the
        // cache or put on the wire.
        let (client, transport) = create_iq_test_client().await;
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            client.blocking().get_blocklist(),
        )
        .await
        .expect("capture failure must settle without waiting for an IQ");
        assert!(
            matches!(result, Err(BlockingError::Iq(IqError::NotConnected))),
            "capture failure is typed NotConnected: {result:?}"
        );
        assert!(transport.sent().is_empty());
    }

    #[tokio::test]
    async fn parked_readers_retain_replaced_list_in_report_until_last_drop() {
        let (client, transport) = authed_iq_client().await;
        let first_list = Jid::pn("15555550100");
        let second_list = Jid::pn("15555550101");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&first_list))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        // Two readers park on the first list.
        let reader_one = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (_request_a, id_a) = pending_iq(&transport, 1).await;
        let reader_two = {
            let client = client.clone();
            let blocked = first_list.clone();
            tokio::spawn(async move { client.blocking().is_blocked(&blocked).await })
        };
        let (_request_b, id_b) = pending_iq(&transport, 2).await;

        // A replacement stores a second list while both readers hold the first.
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 3, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&second_list))
        })
        .await;
        assert_eq!(task.await.unwrap().unwrap()[0].jid.to_non_ad(), second_list);

        let during = client.memory_report().await;
        assert_eq!(
            during.blocklist_cache.entries, 1,
            "entries count only the list currently in the slot"
        );

        // First reader completes by match. One reader still holds the
        // first list, so its backing must still be charged.
        answer_iq(&client, &id_a, &bare_result(&id_a)).await;
        assert_eq!(
            reader_one.await.unwrap().unwrap()[0].jid.to_non_ad(),
            first_list
        );
        let one_left = client.memory_report().await;
        assert_eq!(
            during.blocklist_cache.bytes, one_left.blocklist_cache.bytes,
            "the shared list is charged once however many readers hold it"
        );

        // Second reader fails. Its drop releases the first list.
        answer_iq(&client, &id_b, &error_response(&id_b)).await;
        assert!(reader_two.await.unwrap().is_err());
        let after = client.memory_report().await;
        assert_eq!(after.blocklist_cache.entries, 1);
        assert!(
            one_left.blocklist_cache.bytes > after.blocklist_cache.bytes,
            "both lists are charged while parked readers hold them: {} <= {}",
            one_left.blocklist_cache.bytes,
            after.blocklist_cache.bytes
        );
        assert_eq!(transport.sent().len(), 4);
    }

    #[tokio::test]
    async fn invalidated_list_held_by_parked_reader_stays_charged_until_drop() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let lid = Jid::lid("100000000000001");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let parked = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (_request, parked_id) = pending_iq(&transport, 1).await;

        let unblock = {
            let client = client.clone();
            let lid = lid.clone();
            tokio::spawn(async move { client.blocking().unblock(&lid).await })
        };
        answer_next(&client, &transport, 2, bare_result).await;
        unblock.await.unwrap().unwrap();

        let during = client.memory_report().await;
        assert_eq!(during.blocklist_cache.entries, 0);
        answer_iq(&client, &parked_id, &bare_result(&parked_id)).await;
        await_stale(parked).await;
        let after = client.memory_report().await;
        assert_eq!(after.blocklist_cache.entries, 0);
        assert!(
            during.blocklist_cache.bytes > after.blocklist_cache.bytes,
            "the invalidated list stays charged while a reader holds it"
        );
        assert_eq!(transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn cancelled_parked_reader_releases_retained_list() {
        let (client, transport) = authed_iq_client().await;
        let first_list = Jid::pn("15555550100");
        let second_list = Jid::pn("15555550101");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&first_list))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let parked = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (_request, _parked_id) = pending_iq(&transport, 1).await;

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 2, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&second_list))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let during = client.memory_report().await;
        parked.abort();
        assert!(parked.await.is_err(), "the parked reader was cancelled");
        let after = client.memory_report().await;
        assert_eq!(during.blocklist_cache.entries, 1);
        assert_eq!(after.blocklist_cache.entries, 1);
        assert!(
            during.blocklist_cache.bytes > after.blocklist_cache.bytes,
            "cancellation drops the captured list and its charge"
        );
        assert_eq!(transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn late_cold_mismatch_after_sibling_error_clear_does_not_repopulate() {
        let (client, transport) = authed_iq_client().await;
        let older = Jid::pn("15555550100");
        let newer = Jid::pn("15555550101");
        let third = Jid::pn("15555550102");

        // A and B start cold. B stores H2 first.
        let first = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (_request_a, id_a) = pending_iq(&transport, 0).await;
        let second = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 1, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&newer))
        })
        .await;
        assert_eq!(second.await.unwrap().unwrap()[0].jid.to_non_ad(), newer);

        // C sends H2 and errors, clearing the slot.
        let clearing = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request_c, id_c) = pending_iq(&transport, 2).await;
        assert_eq!(sent_dhash(&request_c).as_deref(), Some("2:hash2"));
        answer_iq(&client, &id_c, &error_response(&id_c)).await;
        assert!(clearing.await.unwrap().is_err());

        // A's late H1 mismatch returns its own list but must not
        // repopulate the cleared slot.
        answer_iq(
            &client,
            &id_a,
            &list_response(&id_a, "2:hash1", std::slice::from_ref(&older)),
        )
        .await;
        assert_eq!(first.await.unwrap().unwrap()[0].jid.to_non_ad(), older);

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 3, |id| {
            list_response(id, "2:hash3", std::slice::from_ref(&third))
        })
        .await;
        assert_eq!(
            sent_dhash(&request),
            None,
            "a late mismatch after a clearer must not repopulate the slot"
        );
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 4);
    }

    #[tokio::test]
    async fn late_warm_mismatch_after_sibling_error_clear_does_not_repopulate() {
        let (client, transport) = authed_iq_client().await;
        let seeded = Jid::pn("15555550109");
        let older = Jid::pn("15555550100");
        let newer = Jid::pn("15555550101");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&seeded))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        // A and B both send H1. B stores H2. C sends H2 and errors.
        let first = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request_a, id_a) = pending_iq(&transport, 1).await;
        assert_eq!(sent_dhash(&request_a).as_deref(), Some("2:hash1"));
        let second = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 2, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&newer))
        })
        .await;
        assert_eq!(second.await.unwrap().unwrap()[0].jid.to_non_ad(), newer);

        let clearing = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request_c, id_c) = pending_iq(&transport, 3).await;
        assert_eq!(sent_dhash(&request_c).as_deref(), Some("2:hash2"));
        answer_iq(&client, &id_c, &error_response(&id_c)).await;
        assert!(clearing.await.unwrap().is_err());

        answer_iq(
            &client,
            &id_a,
            &list_response(&id_a, "2:hash1b", std::slice::from_ref(&older)),
        )
        .await;
        assert_eq!(first.await.unwrap().unwrap()[0].jid.to_non_ad(), older);

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 4, |id| {
            list_response(id, "2:hash3", std::slice::from_ref(&seeded))
        })
        .await;
        assert_eq!(sent_dhash(&request), None);
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 5);
    }

    #[tokio::test]
    async fn stopped_driver_update_attempts_leave_cache_and_parked_reads_intact() {
        let (client, transport) = authed_iq_client().await;
        let pn = Jid::pn("15555550100");
        let lid = Jid::lid("100000000000001");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&pn))
        })
        .await;
        assert!(task.await.unwrap().is_ok());
        client
            .lid_pn_cache
            .add(&LidPnEntry::new(
                lid.user.to_string(),
                pn.user.to_string(),
                LearningSource::Usync,
            ))
            .await;

        // A parked conditional read on the cached hash.
        let parked = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request, parked_id) = pending_iq(&transport, 1).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));

        client.set_driver_running_for_test(false, Ordering::SeqCst);
        let block_result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client.blocking().block(&pn),
        )
        .await
        .expect("stopped-driver block must settle");
        assert!(
            matches!(block_result, Err(BlockingError::Iq(IqError::NotConnected))),
            "stopped driver rejects before submission: {block_result:?}"
        );
        let unblock_result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client.blocking().unblock(&lid),
        )
        .await
        .expect("stopped-driver unblock must settle");
        assert!(
            matches!(
                unblock_result,
                Err(BlockingError::Iq(IqError::NotConnected))
            ),
            "stopped driver rejects before submission: {unblock_result:?}"
        );
        client.set_driver_running_for_test(true, Ordering::SeqCst);
        assert_eq!(transport.sent().len(), 2, "rejected updates sent no frame");

        // The parked read still matches its captured list, and the next
        // read still sends the hash.
        answer_iq(&client, &parked_id, &bare_result(&parked_id)).await;
        assert_eq!(parked.await.unwrap().unwrap()[0].jid.to_non_ad(), pn);
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 2, bare_result).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn malformed_timestamp_rejects_and_caches_nothing() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            NodeBuilder::new("iq")
                .attr("id", id)
                .attr("type", "result")
                .children([NodeBuilder::new("list")
                    .attr("dhash", "2:hash1")
                    .children([NodeBuilder::new("item")
                        .attr("jid", &blocked)
                        .attr("t", "bogus")
                        .build()])
                    .build()])
                .build()
        })
        .await;
        let error = task.await.unwrap().unwrap_err();
        assert!(
            matches!(error, BlockingError::Iq(IqError::ParseError(_))),
            "a present but unparsable t must fail the fetch: {error:?}"
        );

        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = answer_next(&client, &transport, 1, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&blocked))
        })
        .await;
        assert_eq!(
            sent_dhash(&request),
            None,
            "nothing was cached from the bad list"
        );
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 2);
    }

    #[tokio::test]
    async fn socket_replacement_at_send_gate_is_stale_with_no_frame_on_replacement() {
        let (client, transport) = authed_iq_client().await;
        let blocked = Jid::pn("15555550100");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&blocked))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let (release_tx, release_rx) = futures::channel::oneshot::channel::<()>();
        let gate = Arc::new(BlocklistSendGate {
            entered: std::sync::atomic::AtomicBool::new(false),
            release: std::sync::Mutex::new(Some(release_rx)),
        });
        assert!(
            client
                .blocklist_cache_cell_or_init()
                .send_gate
                .set(Arc::clone(&gate))
                .is_ok(),
            "gate installs once"
        );

        let gated = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.entered.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the warm read should park at the send gate");
        assert_eq!(transport.sent().len(), 1, "nothing sent while gated");

        crate::test_utils::install_iq_test_socket(&client, transport.clone());
        release_tx.send(()).expect("gate release should deliver");

        let result = tokio::time::timeout(std::time::Duration::from_secs(5), gated)
            .await
            .expect("the gated read must settle after release without hanging");
        assert!(
            matches!(result.unwrap(), Err(BlockingError::Stale)),
            "replacement at the gate supersedes the captured connection"
        );
        assert_eq!(
            transport.sent().len(),
            1,
            "no old-hash frame may reach the replacement socket"
        );

        // A fresh conditional read on the replacement socket succeeds.
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = decode_replacement_first_frame(&transport, 1).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));
        let id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        answer_iq(&client, &id, &bare_result(&id)).await;
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 2);
    }

    struct GatedTransport {
        inner: Arc<crate::transport::mock::CapturingMockTransport>,
        entered: Arc<std::sync::atomic::AtomicUsize>,
        release_sender: tokio::sync::watch::Sender<bool>,
        release_receiver: tokio::sync::watch::Receiver<bool>,
    }

    impl GatedTransport {
        fn new(inner: Arc<crate::transport::mock::CapturingMockTransport>) -> Self {
            // Starts open, so warm-up traffic flows. Tests close it to
            // stall the writer, then reopen to drain.
            let (release_sender, release_receiver) = tokio::sync::watch::channel(true);
            Self {
                inner,
                entered: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                release_sender,
                release_receiver,
            }
        }

        fn open(&self) {
            let _ = self.release_sender.send(true);
        }

        fn close(&self) {
            let _ = self.release_sender.send(false);
        }
    }

    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl crate::transport::Transport for GatedTransport {
        async fn send(&self, data: bytes::Bytes) -> Result<(), crate::transport::TransportError> {
            self.entered.fetch_add(1, Ordering::SeqCst);
            let mut release = self.release_receiver.clone();
            let _ = release.wait_for(|open| *open).await;
            self.inner.send(data).await
        }

        async fn disconnect(&self) {}
    }

    fn install_gated_socket(
        client: &Arc<Client>,
        gated: Arc<GatedTransport>,
    ) -> Arc<crate::socket::NoiseSocket> {
        use wacore::handshake::NoiseCipher;
        let socket = crate::socket::NoiseSocket::with_observers(
            client.runtime.clone(),
            gated as Arc<dyn crate::transport::Transport>,
            NoiseCipher::new(&[0u8; 32]).expect("cipher should build"),
            NoiseCipher::new(&[0u8; 32]).expect("cipher should build"),
            crate::socket::noise_socket::SendObservers::with_stats(client.stats.clone())
                .with_sent_frames(client.sent_frame_tap.clone()),
        );
        let socket = Arc::new(socket);
        *client.noise_socket.lock().unwrap() = Some(Arc::clone(&socket));
        socket
    }

    /// Close the gate, stall the writer on one leading filler, then
    /// admission-enqueue `filler_count` more jobs behind it, dropping
    /// each response receiver. Returns the transport-entry count sampled
    /// before the leading filler, so callers can witness later advances
    /// against it. Enqueue admission is the sender taking the job, not
    /// the write completing, so sequential awaits suffice.
    async fn stall_writer_and_fill_queue(
        socket: &Arc<crate::socket::NoiseSocket>,
        gated: &GatedTransport,
        filler_count: usize,
    ) -> usize {
        gated.close();
        let entered_before = gated.entered.load(Ordering::SeqCst);
        drop(
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                socket.enqueue_send_observed(bytes::Bytes::new(), None),
            )
            .await
            .expect("leading filler enqueue should be admitted in time")
            .expect("leading filler enqueue should succeed"),
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while gated.entered.load(Ordering::SeqCst) <= entered_before {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("sender should stall at the gate");
        for _ in 0..filler_count {
            drop(
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    socket.enqueue_send_observed(bytes::Bytes::new(), None),
                )
                .await
                .expect("filler enqueue should be admitted in time")
                .expect("filler enqueue should succeed"),
            );
        }
        entered_before
    }

    async fn decode_frame_with_counter(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
        counter: u32,
    ) -> Arc<wacore_binary::OwnedNodeRef> {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(frame) = transport.sent().get(index) {
                    return frame.clone();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("frame should reach the transport");
        let cipher = wacore::handshake::NoiseCipher::new(&[0u8; 32]).expect("cipher should build");
        let mut buf = frame[3..].to_vec();
        cipher
            .decrypt_in_place_with_counter(counter, &mut buf)
            .expect("frame should decrypt at its socket counter");
        let node_bytes = wacore_binary::util::unpack(&buf).expect("frame should unpack");
        Arc::new(
            wacore_binary::OwnedNodeRef::new(node_bytes.into_owned()).expect("frame should decode"),
        )
    }

    #[tokio::test]
    async fn update_cancelled_while_waiting_for_queue_capacity_leaves_pair_intact() {
        let (client, transport) = authed_iq_client().await;
        let pn = Jid::pn("15555550100");
        let lid = Jid::lid("100000000000001");
        // One gated socket for the whole test, so the parked read's
        // captured scope stays current while the writer stalls.
        let gated = Arc::new(GatedTransport::new(transport.clone()));
        let socket = install_gated_socket(&client, Arc::clone(&gated));
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&pn))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        // Park a conditional read on the cached hash.
        let parked = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request, parked_id) = pending_iq(&transport, 1).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));

        // Stall the writer at the transport gate, then fill its
        // eight-slot sender queue behind the stalled batch.
        stall_writer_and_fill_queue(&socket, &gated, 8).await;

        // The update now waits for queue capacity. It has not been
        // accepted by the sender, so cancelling it must not invalidate.
        let waiter_count = client.response_waiters_guard().len();
        let update = {
            let client = client.clone();
            let lid = lid.clone();
            tokio::spawn(async move { client.blocking().unblock(&lid).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while client.response_waiters_guard().len() <= waiter_count {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("update should register its waiter");
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        update.abort();
        assert!(update.await.is_err(), "the queued update was cancelled");
        assert_eq!(
            transport.sent().len(),
            2,
            "no update frame reached the transport"
        );

        // Release the writer, drain the fillers, and the parked read
        // still matches its captured pair.
        gated.open();
        answer_iq(&client, &parked_id, &bare_result(&parked_id)).await;
        assert_eq!(parked.await.unwrap().unwrap()[0].jid.to_non_ad(), pn);

        // Frames on this socket: warm and parked reads at counters 0
        // and 1, nine fillers at counters 2..11, so the next read is
        // index 11 at counter 11 and must still send the cached hash.
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = decode_frame_with_counter(&transport, 11, 11).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));
        let id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        answer_iq(&client, &id, &bare_result(&id)).await;
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 12);
    }

    #[tokio::test]
    async fn accepted_queued_update_cancelled_before_completion_still_invalidates() {
        let (client, transport) = authed_iq_client().await;
        let pn = Jid::pn("15555550100");
        let lid = Jid::lid("100000000000001");
        // One gated socket for the whole test, installed before warmup
        // and open, so the parked read, the accepted update and the
        // follow-up read all share its scope. Nothing retires, so the
        // epoch bump is the only thing that can stale the parked read.
        let gated = Arc::new(GatedTransport::new(transport.clone()));
        install_gated_socket(&client, Arc::clone(&gated));
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&pn))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        let parked = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let (request, parked_id) = pending_iq(&transport, 1).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));

        // Close the gate only after the parked read reached the
        // transport. One filler stalls the writer inside the transport
        // send, and seven more jobs fill the sender queue behind it,
        // leaving exactly one slot.
        let socket = client.get_noise_socket().unwrap();
        let entered_before = stall_writer_and_fill_queue(&socket, &gated, 7).await;

        // The update takes the last free slot. Poll it by hand: once
        // its waiter registers, one more poll drives the sender closure
        // into the enqueue, which completes at once with a slot free.
        // The writer is still blocked on the first filler, so the
        // update is queued, not dequeued, and the transport entry count
        // does not advance.
        let waiter_count = client.response_waiters_guard().len();
        let blocking = client.blocking();
        let mut update = Box::pin(blocking.unblock(&lid));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match futures::poll!(update.as_mut()) {
                    std::task::Poll::Ready(result) => {
                        panic!("update finished before queueing: {result:?}")
                    }
                    std::task::Poll::Pending => {
                        if client.response_waiters_guard().len() > waiter_count {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                }
            }
        })
        .await
        .expect("update should register its waiter");
        assert!(
            matches!(futures::poll!(update.as_mut()), std::task::Poll::Pending),
            "the next poll drives the enqueue to completion"
        );
        assert_eq!(
            gated.entered.load(Ordering::SeqCst),
            entered_before + 1,
            "the update is queued behind the stalled filler, not dequeued"
        );
        drop(update);

        // Acceptance was already real at enqueue, so the parked read
        // is stale on the same socket and scope.
        answer_iq(&client, &parked_id, &bare_result(&parked_id)).await;
        await_stale(parked).await;

        // Release the writer. The cancelled update was genuinely
        // enqueued before the abort, so its frame reaches the wire
        // after the filler frames, ahead of the follow-up read.
        gated.open();
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let update_frame = decode_sent_iq(&transport, 10).await;
        let action = update_frame
            .get()
            .get_optional_child("item")
            .and_then(|item| {
                item.attrs()
                    .optional_string("action")
                    .map(|v| v.into_owned())
            });
        assert_eq!(action.as_deref(), Some("unblock"));
        let request = answer_next(&client, &transport, 11, |id| {
            list_response(id, "2:hash2", std::slice::from_ref(&pn))
        })
        .await;
        assert_eq!(sent_dhash(&request), None);
        assert!(task.await.unwrap().is_ok());
        assert_eq!(transport.sent().len(), 12);
    }

    #[tokio::test]
    async fn list_response_helper_preserves_order_and_cardinality() {
        let (client, transport) = authed_iq_client().await;
        let first = Jid::pn("15555550100");
        let second = Jid::pn("15555550101");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", &[first.clone(), second.clone()])
        })
        .await;
        let entries = task.await.unwrap().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].jid.to_non_ad(), first);
        assert_eq!(entries[1].jid.to_non_ad(), second);
    }

    #[tokio::test]
    async fn old_scope_update_dropped_after_replacement_does_not_clear_new_pair() {
        let (client, transport) = authed_iq_client().await;
        let seeded = Jid::pn("15555550109");
        let fresh = Jid::pn("15555550101");
        let lid = Jid::lid("100000000000001");
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, |id| {
            list_response(id, "2:hash1", std::slice::from_ref(&seeded))
        })
        .await;
        assert!(task.await.unwrap().is_ok());

        // Submit an update on the original socket and leave it parked
        // awaiting its answer.
        let old_update = {
            let client = client.clone();
            let lid = lid.clone();
            tokio::spawn(async move { client.blocking().unblock(&lid).await })
        };
        let (update_request, update_id) = pending_iq(&transport, 1).await;
        assert!(update_request.get().get_optional_child("item").is_some());

        // Replace the socket and reconnect in a new generation, then a
        // fresh read validates and stores a replacement pair.
        crate::test_utils::install_iq_test_socket(&client, transport.clone());
        client.connection_generation.fetch_add(1, Ordering::SeqCst);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        let fresh_read = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = decode_replacement_first_frame(&transport, 2).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash1"));
        let fresh_id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        answer_iq(
            &client,
            &fresh_id,
            &list_response(&fresh_id, "2:hash2", std::slice::from_ref(&fresh)),
        )
        .await;
        assert_eq!(fresh_read.await.unwrap().unwrap()[0].jid.to_non_ad(), fresh);

        // Park a conditional read on the fresh pair.
        let parked = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let request = decode_frame_with_counter(&transport, 3, 1).await;
        assert_eq!(sent_dhash(&request).as_deref(), Some("2:hash2"));
        let parked_id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();

        // Now drop the old update. Its deferred invalidation is scoped
        // to the retired socket and must not clear the fresh pair or
        // stale the parked read.
        old_update.abort();
        assert!(old_update.await.is_err(), "the old update was cancelled");
        answer_iq(&client, &parked_id, &bare_result(&parked_id)).await;
        assert_eq!(parked.await.unwrap().unwrap()[0].jid.to_non_ad(), fresh);
        assert_eq!(transport.sent().len(), 4);
        let _ = update_id;
    }

    /// Small direct-encoding spec for the encoded prepared branch.
    struct DirectProbeSpec;

    impl wacore::iq::spec::IqSpec for DirectProbeSpec {
        type Response = ();
        type Error = std::convert::Infallible;

        fn build_iq(&self) -> wacore::request::InfoQuery<'static> {
            wacore::request::InfoQuery::get(
                "blocklist",
                Jid::new("", wacore_binary::Server::Pn),
                None,
            )
        }

        fn encode_iq_direct(
            &self,
            id: &str,
            out: &mut Vec<u8>,
        ) -> Result<bool, wacore_binary::error::BinaryError> {
            let node = wacore::request::RequestUtils::new("blocklist-probe".to_owned())
                .build_iq_node(self.build_iq(), Some(id.to_owned()));
            wacore_binary::marshal_to_vec(&node, out)?;
            Ok(true)
        }

        fn parse_response(
            &self,
            _: &wacore_binary::NodeRef<'_>,
        ) -> Result<Self::Response, Self::Error> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn encoded_acceptance_stays_false_while_blocked_at_capacity_then_true_after_enqueue() {
        let (client, transport) = authed_iq_client().await;
        let gated = Arc::new(GatedTransport::new(transport.clone()));
        let socket = install_gated_socket(&client, Arc::clone(&gated));
        // Stall the writer inside the transport gate, then fill the
        // eight-slot sender queue behind that batch.
        stall_writer_and_fill_queue(&socket, &gated, 8).await;

        // The encoded execute now waits for capacity. Poll it directly:
        // it borrows the captured scope, so it cannot move to a spawned
        // task. Acceptance must stay false until the queue admits it.
        let scope = client.capture_connection_scope().expect("scope capture");
        let accepted = std::sync::atomic::AtomicBool::new(false);
        let waiter_count = client.response_waiters_guard().len();
        let mut execute =
            Box::pin(client.execute_in_scope_accepted(DirectProbeSpec, &scope, Some(&accepted)));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                assert!(
                    matches!(futures::poll!(execute.as_mut()), std::task::Poll::Pending),
                    "the blocked execute must stay pending at capacity"
                );
                if client.response_waiters_guard().len() > waiter_count {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("encoded execute should register its waiter");
        assert!(
            matches!(futures::poll!(execute.as_mut()), std::task::Poll::Pending),
            "one more poll drives it into the capacity wait"
        );
        assert!(
            !accepted.load(Ordering::SeqCst),
            "acceptance must stay false while blocked at capacity"
        );
        drop(execute);
        assert!(
            !accepted.load(Ordering::SeqCst),
            "cancellation before acceptance leaves the flag false"
        );

        gated.open();

        // Positive control: a filler stalls the writer at the gate, the
        // encoded execute takes a queue slot behind it, and acceptance
        // is observed while the write is still blocked there.
        let (client2, transport2) = authed_iq_client().await;
        let gated2 = Arc::new(GatedTransport::new(transport2.clone()));
        let socket2 = install_gated_socket(&client2, Arc::clone(&gated2));
        stall_writer_and_fill_queue(&socket2, &gated2, 0).await;

        let scope = client2.capture_connection_scope().expect("scope capture");
        let accepted = std::sync::atomic::AtomicBool::new(false);
        let mut execute =
            Box::pin(client2.execute_in_scope_accepted(DirectProbeSpec, &scope, Some(&accepted)));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match futures::poll!(execute.as_mut()) {
                    std::task::Poll::Ready(result) => {
                        panic!("encoded execute finished before release: {result:?}")
                    }
                    std::task::Poll::Pending => {
                        if accepted.load(Ordering::SeqCst) {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                }
            }
        })
        .await
        .expect("acceptance should be observed while queued behind the filler");
        assert!(
            matches!(futures::poll!(execute.as_mut()), std::task::Poll::Pending),
            "the write is still blocked at the gate"
        );
        assert!(
            accepted.load(Ordering::SeqCst),
            "acceptance is set while the job is still queued"
        );
        assert_eq!(
            gated2.entered.load(Ordering::SeqCst),
            1,
            "only the filler entered the transport, the target is not dequeued"
        );
        assert!(
            transport2.sent().is_empty(),
            "no completed write while gated"
        );

        gated2.open();
        let request = decode_sent_iq(&transport2, 1).await;
        let id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        answer_iq(&client2, &id, &bare_result(&id)).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), execute)
            .await
            .expect("encoded execute should finish after release")
            .expect("encoded execute should succeed");
        assert!(accepted.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn cold_bare_result_is_not_an_empty_blocklist() {
        let (client, transport) = authed_iq_client().await;
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        answer_next(&client, &transport, 0, bare_result).await;
        let error = task.await.unwrap().unwrap_err();
        assert!(
            matches!(error, BlockingError::Iq(IqError::ParseError(_))),
            "a response with no <list> and no hash sent must error: {error:?}"
        );
        assert_eq!(transport.sent().len(), 1);
    }
}
